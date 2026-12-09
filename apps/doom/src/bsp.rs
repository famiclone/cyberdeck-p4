use crate::prelude::*;
use super::{
    combat::{HudSnapshot, RenderSprite},
    sprites::{SpriteBank, SpritePatch},
    wad::{MapData, PsramU16, WadArchive, WallTexture},
    world::Player,
};

pub const RENDER_W: usize = 320;
pub const RENDER_H: usize = 200;
pub const VIEW_H: usize = 168; // 320x168 3D viewport + 320x32 Classic Status Bar
const HALF_W: f32 = 160.0;
const HALF_H: f32 = 84.0;
const FOCAL: f32 = 160.0;
const NEAR_Z: f32 = 2.0;

const ML_DONTPEGTOP: u16 = 0x0008;
const ML_DONTPEGBOTTOM: u16 = 0x0010;

#[derive(Clone)]
pub struct PauseMenuView {
    pub title: &'static str,
    pub subtitle: String,
    pub items: Vec<String>,
    pub selected: usize,
}

struct MaskedSeg {
    x_start: usize,
    x_end: usize,
    clip_ofs: usize,
    tex_id: usize,
    v_anchor: f32,
    inv_z0: f32,
    d_inv_z: f32,
    uoz0: f32,
    d_uoz: f32,
    base_light: i32,
    wall_contrast: i32,
}

pub struct BspRenderer {
    upper_clip: Vec<i16>,
    lower_clip: Vec<i16>,
    solid_cols: usize,
    ceil_span_x0: Vec<u16>,
    floor_span_x0: Vec<u16>,
    row_slope: Vec<f32>,
    /// Per-pixel 16-bit depth (`(z * 4.0) as u16`) across `320x168` in 32 MB PSRAM
    zbuf: PsramU16,
    sprite_order: Vec<(usize, f32, f32)>, // (index, tx, tz)
    masked_segs: Vec<MaskedSeg>,
    masked_clips: Vec<i16>,
}

impl BspRenderer {
    pub fn new() -> Self {
        let mut row_slope = vec![0.0f32; VIEW_H];
        for (y, slot) in row_slope.iter_mut().enumerate() {
            let dy = ((y as f32) + 0.5 - HALF_H).abs().max(0.5);
            *slot = FOCAL / dy;
        }
        Self {
            upper_clip: vec![0; RENDER_W],
            lower_clip: vec![VIEW_H as i16; RENDER_W],
            solid_cols: 0,
            ceil_span_x0: vec![0; VIEW_H],
            floor_span_x0: vec![0; VIEW_H],
            row_slope,
            zbuf: PsramU16::fast_or_psram(RENDER_W * VIEW_H, u16::MAX),
            sprite_order: Vec::with_capacity(128),
            masked_segs: Vec::with_capacity(64),
            masked_clips: Vec::with_capacity(2048),
        }
    }

    #[inline]
    fn pack_z(dist: f32) -> u16 {
        (dist * 4.0).clamp(1.0, 65534.0) as u16
    }

    #[optimize(speed)]
    pub fn render_3d(
        &mut self,
        fb: &mut [u8],
        wad: &WadArchive,
        map: &MapData,
        sec_heights: &[(f32, f32)],
        player: &Player,
    ) {
        self.upper_clip.fill(0);
        self.lower_clip.fill(VIEW_H as i16);
        self.zbuf.fill(u16::MAX);
        self.solid_cols = 0;
        self.masked_segs.clear();
        self.masked_clips.clear();

        let (sin_a, cos_a) = player.angle.sin_cos();
        if map.nodes.is_empty() {
            for ssec_idx in 0..map.subsectors.len() {
                self.render_subsector(fb, ssec_idx, wad, map, sec_heights, player, sin_a, cos_a);
            }
        } else {
            let root = (map.nodes.len() - 1) as u16;
            self.traverse_bsp(fb, root, wad, map, sec_heights, player, sin_a, cos_a);
        }

        if !self.masked_segs.is_empty() {
            self.render_masked_segs(fb, wad, map, player);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn traverse_bsp(
        &mut self,
        fb: &mut [u8],
        child: u16,
        wad: &WadArchive,
        map: &MapData,
        sec_heights: &[(f32, f32)],
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) {
        if self.solid_cols >= RENDER_W {
            return;
        }
        if (child & 0x8000) != 0 {
            let ssec = (child & 0x7FFF) as usize;
            if ssec < map.subsectors.len() {
                self.render_subsector(fb, ssec, wad, map, sec_heights, player, sin_a, cos_a);
            }
            return;
        }
        let idx = child as usize;
        if idx >= map.nodes.len() {
            return;
        }
        let node = map.nodes[idx];
        let cross = (player.x - node.x) * node.dy - (player.y - node.y) * node.dx;
        let (front_child, back_child, back_bbox) = if cross >= 0.0 {
            (node.right_child, node.left_child, node.bbox_left)
        } else {
            (node.left_child, node.right_child, node.bbox_right)
        };

        self.traverse_bsp(fb, front_child, wad, map, sec_heights, player, sin_a, cos_a);
        if self.solid_cols < RENDER_W
            && self.bbox_potentially_visible(&back_bbox, player, sin_a, cos_a)
        {
            self.traverse_bsp(fb, back_child, wad, map, sec_heights, player, sin_a, cos_a);
        }
    }

    fn bbox_potentially_visible(
        &self,
        bbox: &[f32; 4],
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) -> bool {
        let (top, bot, left, right) = (bbox[0], bbox[1], bbox[2], bbox[3]);
        if player.x >= left && player.x <= right && player.y >= bot && player.y <= top {
            return true;
        }

        let corners = [(left, bot), (right, bot), (right, top), (left, top)];
        let mut any_in_front = false;
        let mut min_sx = RENDER_W as i32;
        let mut max_sx = -1i32;

        for &(wx, wy) in &corners {
            let dx = wx - player.x;
            let dy = wy - player.y;
            let tz = dx * cos_a + dy * sin_a;
            let tx = dx * sin_a - dy * cos_a;
            if tz >= NEAR_Z {
                any_in_front = true;
                let sx = (HALF_W + (tx * FOCAL) / tz) as i32;
                min_sx = min_sx.min(sx);
                max_sx = max_sx.max(sx);
            } else if tx < 0.0 {
                min_sx = 0;
            } else {
                max_sx = (RENDER_W - 1) as i32;
            }
        }
        if !any_in_front {
            let edges = [(0, 1), (1, 2), (2, 3), (3, 0)];
            for &(a, b) in &edges {
                let tza = (corners[a].0 - player.x) * cos_a + (corners[a].1 - player.y) * sin_a;
                let tzb = (corners[b].0 - player.x) * cos_a + (corners[b].1 - player.y) * sin_a;
                if tza >= NEAR_Z || tzb >= NEAR_Z {
                    any_in_front = true;
                    break;
                }
            }
            if !any_in_front {
                return false;
            }
            min_sx = 0;
            max_sx = (RENDER_W - 1) as i32;
        }

        let x0 = min_sx.clamp(0, (RENDER_W - 1) as i32) as usize;
        let x1 = max_sx.clamp(0, (RENDER_W - 1) as i32) as usize;
        if x0 > x1 {
            return false;
        }
        for x in x0..=x1 {
            if self.upper_clip[x] < self.lower_clip[x] {
                return true;
            }
        }
        false
    }

    #[allow(clippy::too_many_arguments)]
    fn render_subsector(
        &mut self,
        fb: &mut [u8],
        ssec_idx: usize,
        wad: &WadArchive,
        map: &MapData,
        sec_heights: &[(f32, f32)],
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) {
        let ssec = map.subsectors[ssec_idx];
        let end = (ssec.first_seg + ssec.num_segs).min(map.segs.len());
        for seg_idx in ssec.first_seg..end {
            if self.solid_cols >= RENDER_W {
                break;
            }
            self.render_seg(
                fb,
                &map.segs[seg_idx],
                wad,
                map,
                sec_heights,
                player,
                sin_a,
                cos_a,
            );
        }
    }

    #[optimize(speed)]
    #[allow(clippy::too_many_arguments)]
    fn render_seg(
        &mut self,
        fb: &mut [u8],
        seg: &super::wad::Seg,
        wad: &WadArchive,
        map: &MapData,
        sec_heights: &[(f32, f32)],
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) {
        let v1 = map.vertexes[seg.v1];
        let v2 = map.vertexes[seg.v2];

        let dx1 = v1.x - player.x;
        let dy1 = v1.y - player.y;
        let dx2 = v2.x - player.x;
        let dy2 = v2.y - player.y;

        let mut tx1 = dx1 * sin_a - dy1 * cos_a;
        let mut tz1 = dx1 * cos_a + dy1 * sin_a;
        let mut tx2 = dx2 * sin_a - dy2 * cos_a;
        let mut tz2 = dx2 * cos_a + dy2 * sin_a;

        if tz1 < NEAR_Z && tz2 < NEAR_Z {
            return;
        }
        if tx1 * tz2 - tx2 * tz1 >= -0.01 {
            return;
        }

        let line = &map.linedefs[seg.linedef];
        let (front_side_opt, back_side_opt) = if seg.direction == 0 {
            (line.right_side, line.left_side)
        } else {
            (line.left_side, line.right_side)
        };
        let Some(front_side_idx) = front_side_opt else {
            return;
        };
        let front_side = &map.sidedefs[front_side_idx];
        let front_sec = &map.sectors[front_side.sector];
        let (front_floor_h, front_ceil_h) = sec_heights[front_side.sector];

        let back_info = back_side_opt.map(|bs| {
            let sec_idx = map.sidedefs[bs].sector;
            let (bf, bc) = sec_heights[sec_idx];
            (&map.sectors[sec_idx], bf, bc)
        });

        let seg_len = ((v2.x - v1.x).hypot(v2.y - v1.y)).max(1.0);
        let mut u1 = seg.offset + front_side.x_offset;
        let mut u2 = u1 + seg_len;

        if tz1 < NEAR_Z {
            let t = (NEAR_Z - tz1) / (tz2 - tz1);
            tx1 += t * (tx2 - tx1);
            u1 += t * (u2 - u1);
            tz1 = NEAR_Z;
        } else if tz2 < NEAR_Z {
            let t = (NEAR_Z - tz2) / (tz1 - tz2);
            tx2 += t * (tx1 - tx2);
            u2 += t * (u1 - u2);
            tz2 = NEAR_Z;
        }

        let sx1_f = HALF_W + (tx1 * FOCAL) / tz1;
        let sx2_f = HALF_W + (tx2 * FOCAL) / tz2;
        if sx2_f <= 0.0 || sx1_f >= (RENDER_W as f32) || sx2_f - sx1_f < 0.25 {
            return;
        }

        let x_start = (sx1_f.ceil() as i32).max(0) as usize;
        let x_end = ((sx2_f.ceil() as i32) - 1).min((RENDER_W - 1) as i32);
        if x_end < x_start as i32 {
            return;
        }
        let x_end = x_end as usize;

        let mut any_open = false;
        for x in x_start..=x_end {
            if self.upper_clip[x] < self.lower_clip[x] {
                any_open = true;
                break;
            }
        }
        if !any_open {
            return;
        }

        let span_dx = (sx2_f - sx1_f).max(0.001);
        let inv_z1 = 1.0 / tz1;
        let inv_z2 = 1.0 / tz2;
        let uoz1 = u1 * inv_z1;
        let uoz2 = u2 * inv_z2;

        let d_inv_z = (inv_z2 - inv_z1) / span_dx;
        let d_uoz = (uoz2 - uoz1) / span_dx;
        let prestep = ((x_start as f32) - sx1_f).max(0.0);

        let mut inv_z = inv_z1 + prestep * d_inv_z;
        let mut uoz = uoz1 + prestep * d_uoz;
        let seg_inv_z0 = inv_z;
        let seg_uoz0 = uoz;

        let masked_mid = if let (Some((_, bf, bc)), Some(mid_tid)) = (back_info, front_side.mid_tex)
        {
            if bc > bf && bc > front_floor_h && bf < front_ceil_h {
                let clip_ofs = self.masked_clips.len();
                let cols = x_end - x_start + 1;
                self.masked_clips.resize(clip_ofs + cols * 2, 0);
                Some((mid_tid, bf, bc, clip_ofs))
            } else {
                None
            }
        } else {
            None
        };
        let mut masked_any_col = false;

        let base_light = (front_sec.light.clamp(0, 255) >> 3) as i32;
        let wall_contrast = if (v2.y - v1.y).abs() < 1.0 {
            -2
        } else if (v2.x - v1.x).abs() < 1.0 {
            2
        } else {
            0
        };

        let front_ceil_rel = front_ceil_h - player.eye_z;
        let front_floor_rel = front_floor_h - player.eye_z;

        let suppress_upper_sky = back_info
            .map(|(bs, _, _)| front_sec.ceil_is_sky && bs.ceil_is_sky)
            .unwrap_or(false);

        let effective_front_ceil_rel = if suppress_upper_sky {
            back_info
                .map(|(_, _, bc)| front_ceil_rel.max(bc - player.eye_z))
                .unwrap_or(front_ceil_rel)
        } else {
            front_ceil_rel
        };

        let mut prev_ct: i32 = 1;
        let mut prev_cb: i32 = 0;
        let mut prev_ft: i32 = 1;
        let mut prev_fb: i32 = 0;

        let draw_ceil_plane = front_sec.ceil_is_sky || front_ceil_h > player.eye_z;
        let draw_floor_plane = front_floor_h < player.eye_z;

        for x in x_start..=x_end {
            let uc = self.upper_clip[x] as i32;
            let lc = self.lower_clip[x] as i32;

            if uc >= lc {
                if let Some((_, _, _, clip_ofs)) = masked_mid {
                    let ci = clip_ofs + (x - x_start) * 2;
                    self.masked_clips[ci] = 1;
                    self.masked_clips[ci + 1] = 0;
                }
                if draw_ceil_plane && !front_sec.ceil_is_sky {
                    self.step_plane_spans(
                        fb,
                        x,
                        1,
                        0,
                        &mut prev_ct,
                        &mut prev_cb,
                        true,
                        front_sec.ceil_flat,
                        front_ceil_rel.abs(),
                        base_light,
                        wad,
                        map,
                        player,
                        sin_a,
                        cos_a,
                    );
                }
                if draw_floor_plane {
                    self.step_plane_spans(
                        fb,
                        x,
                        1,
                        0,
                        &mut prev_ft,
                        &mut prev_fb,
                        false,
                        front_sec.floor_flat,
                        front_floor_rel.abs(),
                        base_light,
                        wad,
                        map,
                        player,
                        sin_a,
                        cos_a,
                    );
                }
                inv_z += d_inv_z;
                uoz += d_uoz;
                continue;
            }

            let iz = inv_z.max(1e-5);
            let col_z_u16 = Self::pack_z(1.0 / iz);
            let scale = FOCAL * iz;
            let y_front_ceil = (HALF_H - effective_front_ceil_rel * scale).round() as i32;
            let y_front_floor = (HALF_H - front_floor_rel * scale).round() as i32;

            let ceil_end = y_front_ceil.clamp(uc, lc);
            if draw_ceil_plane {
                if front_sec.ceil_is_sky {
                    if ceil_end > uc {
                        Self::draw_sky_column(
                            fb,
                            &mut self.zbuf,
                            x,
                            uc as usize,
                            ceil_end as usize,
                            &map.textures[map.sky_tex],
                            wad.colormap(0),
                            player.angle,
                        );
                    }
                } else {
                    let (ct, cb) = if ceil_end > uc {
                        (uc, ceil_end - 1)
                    } else {
                        (1, 0)
                    };
                    self.step_plane_spans(
                        fb,
                        x,
                        ct,
                        cb,
                        &mut prev_ct,
                        &mut prev_cb,
                        true,
                        front_sec.ceil_flat,
                        front_ceil_rel.abs(),
                        base_light,
                        wad,
                        map,
                        player,
                        sin_a,
                        cos_a,
                    );
                }
            }

            let floor_start = y_front_floor.clamp(uc, lc);
            if draw_floor_plane {
                let (ft, fb_y) = if lc > floor_start {
                    (floor_start, lc - 1)
                } else {
                    (1, 0)
                };
                self.step_plane_spans(
                    fb,
                    x,
                    ft,
                    fb_y,
                    &mut prev_ft,
                    &mut prev_fb,
                    false,
                    front_sec.floor_flat,
                    front_floor_rel.abs(),
                    base_light,
                    wad,
                    map,
                    player,
                    sin_a,
                    cos_a,
                );
            }

            let dist_boost = ((iz * 950.0) as i32).clamp(0, 14);
            let cmap_idx =
                (31 - (base_light + wall_contrast + dist_boost - 6)).clamp(0, 31) as usize;
            let cmap = wad.colormap(cmap_idx);
            let tex_u = (uoz / iz).floor() as i32;

            let mut new_uc = ceil_end.max(uc);
            let mut new_lc = floor_start.min(lc);

            if let Some((_bs, back_floor_h, back_ceil_h)) = back_info {
                if !suppress_upper_sky && back_ceil_h < front_ceil_h {
                    let y_back_ceil =
                        (HALF_H - (back_ceil_h - player.eye_z) * scale).round() as i32;
                    let u_top = new_uc;
                    let u_bot = y_back_ceil.clamp(new_uc, new_lc);
                    if u_bot > u_top {
                        if let Some(tid) = front_side.upper_tex {
                            let tex = &map.textures[tid];
                            let v_anchor = if (line.flags & ML_DONTPEGTOP) != 0 {
                                front_ceil_h
                            } else {
                                back_ceil_h + tex.world_height
                            };
                            Self::draw_wall_column(
                                fb,
                                &mut self.zbuf,
                                col_z_u16,
                                x,
                                u_top as usize,
                                u_bot as usize,
                                tex,
                                tex_u,
                                v_anchor + front_side.y_offset,
                                player.eye_z,
                                scale,
                                cmap,
                            );
                        }
                    }
                    new_uc = new_uc.max(u_bot);
                }

                if back_floor_h > front_floor_h {
                    let y_back_floor =
                        (HALF_H - (back_floor_h - player.eye_z) * scale).round() as i32;
                    let l_top = y_back_floor.clamp(new_uc, new_lc);
                    let l_bot = new_lc;
                    if l_bot > l_top {
                        if let Some(tid) = front_side.lower_tex {
                            let tex = &map.textures[tid];
                            let v_anchor = if (line.flags & ML_DONTPEGBOTTOM) != 0 {
                                front_ceil_h
                            } else {
                                back_floor_h
                            };
                            Self::draw_wall_column(
                                fb,
                                &mut self.zbuf,
                                col_z_u16,
                                x,
                                l_top as usize,
                                l_bot as usize,
                                tex,
                                tex_u,
                                v_anchor + front_side.y_offset,
                                player.eye_z,
                                scale,
                                cmap,
                            );
                        }
                    }
                    new_lc = new_lc.min(l_top);
                }

                if let Some((_, _, _, clip_ofs)) = masked_mid {
                    let ci = clip_ofs + (x - x_start) * 2;
                    self.masked_clips[ci] = new_uc as i16;
                    self.masked_clips[ci + 1] = new_lc as i16;
                    if new_lc > new_uc {
                        masked_any_col = true;
                    }
                }

                if back_ceil_h <= back_floor_h
                    || back_ceil_h <= front_floor_h
                    || back_floor_h >= front_ceil_h
                {
                    new_uc = new_lc;
                }
            } else {
                if new_lc > new_uc {
                    if let Some(tid) = front_side.mid_tex {
                        let tex = &map.textures[tid];
                        let v_anchor = if (line.flags & ML_DONTPEGBOTTOM) != 0 {
                            front_floor_h + tex.world_height
                        } else {
                            front_ceil_h
                        };
                        Self::draw_wall_column(
                            fb,
                            &mut self.zbuf,
                            col_z_u16,
                            x,
                            new_uc as usize,
                            new_lc as usize,
                            tex,
                            tex_u,
                            v_anchor + front_side.y_offset,
                            player.eye_z,
                            scale,
                            cmap,
                        );
                    }
                }
                new_uc = new_lc;
            }

            self.upper_clip[x] = new_uc as i16;
            self.lower_clip[x] = new_lc as i16;
            if new_uc >= new_lc {
                self.solid_cols += 1;
            }

            inv_z += d_inv_z;
            uoz += d_uoz;
        }

        if let Some((mid_tid, back_floor_h, back_ceil_h, clip_ofs)) = masked_mid {
            if masked_any_col {
                let tex = &map.textures[mid_tid];
                let open_bot = front_floor_h.max(back_floor_h);
                let open_top = front_ceil_h.min(back_ceil_h);
                let v_anchor = if (line.flags & ML_DONTPEGBOTTOM) != 0 {
                    open_bot + tex.world_height + front_side.y_offset
                } else {
                    open_top + front_side.y_offset
                };
                self.masked_segs.push(MaskedSeg {
                    x_start,
                    x_end,
                    clip_ofs,
                    tex_id: mid_tid,
                    v_anchor,
                    inv_z0: seg_inv_z0,
                    d_inv_z,
                    uoz0: seg_uoz0,
                    d_uoz,
                    base_light,
                    wall_contrast,
                });
            } else {
                self.masked_clips.truncate(clip_ofs);
            }
        }

        if draw_ceil_plane && !front_sec.ceil_is_sky && prev_ct <= prev_cb {
            self.step_plane_spans(
                fb,
                x_end + 1,
                1,
                0,
                &mut prev_ct,
                &mut prev_cb,
                true,
                front_sec.ceil_flat,
                front_ceil_rel.abs(),
                base_light,
                wad,
                map,
                player,
                sin_a,
                cos_a,
            );
        }
        if draw_floor_plane && prev_ft <= prev_fb {
            self.step_plane_spans(
                fb,
                x_end + 1,
                1,
                0,
                &mut prev_ft,
                &mut prev_fb,
                false,
                front_sec.floor_flat,
                front_floor_rel.abs(),
                base_light,
                wad,
                map,
                player,
                sin_a,
                cos_a,
            );
        }
    }

    #[optimize(speed)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn draw_wall_column(
        fb: &mut [u8],
        zbuf: &mut [u16],
        col_z_u16: u16,
        x: usize,
        y_top: usize,
        y_bot: usize,
        tex: &WallTexture,
        tex_u: i32,
        v_anchor: f32,
        eye_z: f32,
        scale: f32,
        cmap: &[u8; 256],
    ) {
        let u_ratio = (tex.width as f32) / tex.world_width.max(1.0);
        let v_ratio = (tex.height as f32) / tex.world_height.max(1.0);
        let scaled_u = ((tex_u as f32) * u_ratio).floor() as i32;
        let col_idx = scaled_u.rem_euclid(tex.width as i32) as usize;
        let col_slice = &tex.columns[col_idx * tex.height..(col_idx + 1) * tex.height];
        let inv_scale = 1.0 / scale;
        let step_fp = ((inv_scale * v_ratio * 65536.0) as i32).max(1);
        let z_top = eye_z + (HALF_H - ((y_top as f32) + 0.5)) * inv_scale;
        let mut v_fp = (((v_anchor - z_top) * v_ratio) * 65536.0) as i32;
        let th = tex.height as i32;
        let is_pow2 = tex.height.is_power_of_two();
        let mask = th - 1;

        let mut dst = y_top * RENDER_W + x;
        if is_pow2 {
            for _ in y_top..y_bot {
                let ty = ((v_fp >> 16) & mask) as usize;
                fb[dst] = cmap[col_slice[ty] as usize];
                zbuf[dst] = col_z_u16;
                v_fp = v_fp.wrapping_add(step_fp);
                dst += RENDER_W;
            }
        } else {
            for _ in y_top..y_bot {
                let ty = (v_fp >> 16).rem_euclid(th) as usize;
                fb[dst] = cmap[col_slice[ty] as usize];
                zbuf[dst] = col_z_u16;
                v_fp = v_fp.wrapping_add(step_fp);
                dst += RENDER_W;
            }
        }
    }

    /// Renders deferred 2-sided mid-textures (grates, railings, bars) back-to-front (`R_RenderMaskedSegRange`)
    #[optimize(speed)]
    fn render_masked_segs(
        &mut self,
        fb: &mut [u8],
        wad: &WadArchive,
        map: &MapData,
        player: &Player,
    ) {
        for ms in self.masked_segs.iter().rev() {
            let tex = &map.textures[ms.tex_id];
            let th = tex.height as i32;
            if tex.width == 0 || th <= 0 {
                continue;
            }
            let u_ratio = (tex.width as f32) / tex.world_width.max(1.0);
            let v_ratio = (tex.height as f32) / tex.world_height.max(1.0);
            let world_top = ms.v_anchor;
            let world_bot = ms.v_anchor - tex.world_height;

            let mut inv_z = ms.inv_z0;
            let mut uoz = ms.uoz0;
            for x in ms.x_start..=ms.x_end {
                let ci = ms.clip_ofs + (x - ms.x_start) * 2;
                let uc = self.masked_clips[ci] as i32;
                let lc = self.masked_clips[ci + 1] as i32;
                if uc < lc {
                    let iz = inv_z.max(1e-5);
                    let col_z_u16 = Self::pack_z(1.0 / iz);
                    let scale = FOCAL * iz;
                    let y_top_f = HALF_H - (world_top - player.eye_z) * scale;
                    let y_bot_f = HALF_H - (world_bot - player.eye_z) * scale;
                    let y_top = (y_top_f.floor() as i32).max(uc).max(0);
                    let y_bot = (y_bot_f.ceil() as i32).min(lc).min(VIEW_H as i32);

                    if y_bot > y_top {
                        let dist_boost = ((iz * 950.0) as i32).clamp(0, 14);
                        let cmap_idx = (31 - (ms.base_light + ms.wall_contrast + dist_boost - 6))
                            .clamp(0, 31) as usize;
                        let cmap = wad.colormap(cmap_idx);
                        let tex_u = (uoz / iz).floor() as i32;
                        let scaled_u = ((tex_u as f32) * u_ratio).floor() as i32;
                        let col_idx = scaled_u.rem_euclid(tex.width as i32) as usize;
                        let col_base = col_idx * tex.height;
                        let col_slice = &tex.columns[col_base..col_base + tex.height];

                        let inv_scale = 1.0 / scale;
                        let step_fp = ((inv_scale * v_ratio * 65536.0) as i32).max(1);
                        let z_top = player.eye_z + (HALF_H - ((y_top as f32) + 0.5)) * inv_scale;
                        let mut v_fp = (((ms.v_anchor - z_top) * v_ratio) * 65536.0) as i32;

                        let mut dst = (y_top as usize) * RENDER_W + x;
                        for _ in y_top..y_bot {
                            let ty = v_fp >> 16;
                            if ty >= 0 && ty < th && col_z_u16 <= self.zbuf[dst] {
                                let ty_u = ty as usize;
                                if tex.is_opaque(col_base + ty_u) {
                                    fb[dst] = cmap[col_slice[ty_u] as usize];
                                    self.zbuf[dst] = col_z_u16;
                                }
                            }
                            v_fp = v_fp.wrapping_add(step_fp);
                            dst += RENDER_W;
                        }
                    }
                }
                inv_z += ms.d_inv_z;
                uoz += ms.d_uoz;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn draw_sky_column(
        fb: &mut [u8],
        zbuf: &mut [u16],
        x: usize,
        y_top: usize,
        y_bot: usize,
        sky_tex: &WallTexture,
        cmap: &[u8; 256],
        angle: f32,
    ) {
        let angle_cols = (-angle * (512.0 / core::f32::consts::TAU)) as i32;
        let u_ratio = (sky_tex.width as f32) / sky_tex.world_width.max(1.0);
        let u = (((angle_cols + (x as i32)) as f32 * u_ratio).floor() as i32)
            .rem_euclid(sky_tex.width as i32) as usize;
        let col = &sky_tex.columns[u * sky_tex.height..(u + 1) * sky_tex.height];
        let sh = sky_tex.height;
        let mut dst = y_top * RENDER_W + x;
        for y in y_top..y_bot {
            let ty = ((y * sh) / 136).min(sh - 1);
            fb[dst] = cmap[col[ty] as usize];
            zbuf[dst] = u16::MAX;
            dst += RENDER_W;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_plane_spans(
        &mut self,
        fb: &mut [u8],
        x: usize,
        t2: i32,
        b2: i32,
        t1: &mut i32,
        b1: &mut i32,
        is_ceil: bool,
        flat_id: Option<usize>,
        height_abs: f32,
        base_light: i32,
        wad: &WadArchive,
        map: &MapData,
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) {
        while *t1 < t2 && *t1 <= *b1 {
            let y = *t1 as usize;
            let x0 = if is_ceil {
                self.ceil_span_x0[y]
            } else {
                self.floor_span_x0[y]
            } as usize;
            self.draw_flat_span(
                fb, y, x0, x, flat_id, height_abs, base_light, wad, map, player, sin_a, cos_a,
            );
            *t1 += 1;
        }
        while *b1 > b2 && *b1 >= *t1 {
            let y = *b1 as usize;
            let x0 = if is_ceil {
                self.ceil_span_x0[y]
            } else {
                self.floor_span_x0[y]
            } as usize;
            self.draw_flat_span(
                fb, y, x0, x, flat_id, height_abs, base_light, wad, map, player, sin_a, cos_a,
            );
            *b1 -= 1;
        }
        while t2 < *t1 && t2 <= b2 {
            *t1 -= 1;
            let y = *t1 as usize;
            if is_ceil {
                self.ceil_span_x0[y] = x as u16;
            } else {
                self.floor_span_x0[y] = x as u16;
            }
        }
        while b2 > *b1 && b2 >= t2 {
            *b1 += 1;
            let y = *b1 as usize;
            if is_ceil {
                self.ceil_span_x0[y] = x as u16;
            } else {
                self.floor_span_x0[y] = x as u16;
            }
        }
        *t1 = t2;
        *b1 = b2;
    }

    #[optimize(speed)]
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn draw_flat_span(
        &mut self,
        fb: &mut [u8],
        y: usize,
        x0: usize,
        x1: usize,
        flat_id: Option<usize>,
        height_abs: f32,
        base_light: i32,
        wad: &WadArchive,
        map: &MapData,
        player: &Player,
        sin_a: f32,
        cos_a: f32,
    ) {
        if x1 <= x0 || y >= VIEW_H {
            return;
        }
        let Some(fid) = flat_id else {
            return;
        };
        let flat = &map.flats[fid];
        let dist = (height_abs * self.row_slope[y]).max(1.0);
        let z_u16 = Self::pack_z(dist);
        let dist_boost = ((950.0 / dist) as i32).clamp(0, 14);
        let cmap_idx = (31 - (base_light + dist_boost - 6)).clamp(0, 31) as usize;
        let cmap = wad.colormap(cmap_idx);

        let step = dist / FOCAL;
        let step_wx = (sin_a * step * 65536.0) as i32;
        let step_wy = (-cos_a * step * 65536.0) as i32;

        let rel_x0 = ((x0 as f32) + 0.5) - HALF_W;
        let start_wx = player.x + cos_a * dist + sin_a * step * rel_x0;
        let start_wy = player.y + sin_a * dist - cos_a * step * rel_x0;

        let mut wx_fp = (start_wx * 65536.0) as i32;
        let mut wy_fp = (start_wy * 65536.0) as i32;

        let base = y * RENDER_W;
        let row_slice = &mut fb[base + x0..base + x1];
        let z_slice = &mut self.zbuf[base + x0..base + x1];
        for (px, zv) in row_slice.iter_mut().zip(z_slice.iter_mut()) {
            let tx = ((wx_fp >> 16) & 63) as usize;
            let ty = (((-wy_fp) >> 16) & 63) as usize;
            *px = cmap[flat[(ty << 6) | tx] as usize];
            *zv = z_u16;
            wx_fp = wx_fp.wrapping_add(step_wx);
            wy_fp = wy_fp.wrapping_add(step_wy);
        }
    }

    /// Renders all 3D world sprites sorted back-to-front with per-pixel `zbuf` occlusion
    #[optimize(speed)]
    pub fn render_sprites(
        &mut self,
        fb: &mut [u8],
        wad: &WadArchive,
        map: &MapData,
        bank: &SpriteBank,
        sprites: &[RenderSprite],
        player: &Player,
    ) {
        self.sprite_order.clear();
        let (sin_a, cos_a) = player.angle.sin_cos();

        for (i, sp) in sprites.iter().enumerate() {
            let dx = sp.x - player.x;
            let dy = sp.y - player.y;
            let tz = dx * cos_a + dy * sin_a;
            if tz < 6.0 {
                continue;
            }
            let tx = dx * sin_a - dy * cos_a;
            if tx.abs() > tz * 1.45 {
                continue;
            }
            self.sprite_order.push((i, tx, tz));
        }

        // Back-to-front painter's order
        self.sprite_order
            .sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(core::cmp::Ordering::Equal));

        for &(idx, tx, tz) in &self.sprite_order {
            let sp = &sprites[idx];
            let patch = bank.get(sp.sprite);
            let pw = patch.width as usize;
            let ph = patch.height as usize;
            if pw == 0 || ph == 0 {
                continue;
            }

            let scale = FOCAL / tz;
            let sx_center = HALF_W + tx * scale;
            let x1_f = sx_center - (patch.left_ofs as f32) * scale;
            let x2_f = x1_f + (pw as f32) * scale;

            let world_top = sp.z + (patch.top_ofs as f32);
            let y1_f = HALF_H - (world_top - player.eye_z) * scale;
            let y2_f = y1_f + (ph as f32) * scale;

            if x2_f <= 0.0 || x1_f >= (RENDER_W as f32) || y2_f <= 0.0 || y1_f >= (VIEW_H as f32) {
                continue;
            }

            let x_start = (x1_f.floor() as i32).max(0) as usize;
            let x_end = (x2_f.ceil() as i32).min(RENDER_W as i32) as usize;
            let y_start = (y1_f.floor() as i32).max(0) as usize;
            let y_end = (y2_f.ceil() as i32).min(VIEW_H as i32) as usize;
            if x_start >= x_end || y_start >= y_end {
                continue;
            }

            let spr_z_u16 = Self::pack_z(tz - 1.5);
            let cmap = if sp.fullbright {
                wad.colormap(0)
            } else {
                let sec_light = map
                    .sectors
                    .get(sp.sector)
                    .map(|s| (s.light.clamp(0, 255) >> 3) as i32)
                    .unwrap_or(20);
                let dist_boost = ((950.0 / tz) as i32).clamp(0, 14);
                let cidx = (31 - (sec_light + dist_boost - 6)).clamp(0, 31) as usize;
                wad.colormap(cidx)
            };

            let inv_scale_fp = ((65536.0 / scale) as i32).max(1);
            let mut u_fp = ((((x_start as f32) + 0.5 - x1_f) / scale) * 65536.0).max(0.0) as i32;
            let v_start_fp = ((((y_start as f32) + 0.5 - y1_f) / scale) * 65536.0).max(0.0) as i32;

            for sx in x_start..x_end {
                let tx_idx = (u_fp >> 16) as usize;
                u_fp = u_fp.wrapping_add(inv_scale_fp);
                if tx_idx >= pw {
                    continue;
                }

                let mut v_fp = v_start_fp;
                let mut dst = y_start * RENDER_W + sx;
                for _ in y_start..y_end {
                    let ty_idx = (v_fp >> 16) as usize;
                    if ty_idx < ph && spr_z_u16 <= self.zbuf[dst] && patch.is_opaque(tx_idx, ty_idx)
                    {
                        fb[dst] = cmap[patch.pixel(tx_idx, ty_idx) as usize];
                    }
                    v_fp = v_fp.wrapping_add(inv_scale_fp);
                    dst += RENDER_W;
                }
            }
        }
    }

    /// Draws first-person weapon (when `draw_weapon == true`), screen tint, and `320x32` Status Bar
    pub fn render_viewmodel_and_hud(
        fb: &mut [u8],
        wad: &WadArchive,
        map: &MapData,
        bank: &SpriteBank,
        hud: &HudSnapshot,
        player_sec: usize,
        draw_weapon: bool,
    ) {
        if draw_weapon {
            let sec_light = map
                .sectors
                .get(player_sec)
                .map(|s| (s.light.clamp(0, 255) >> 3) as i32)
                .unwrap_or(24);
            let gun_cmap = if hud.flash_sprite.is_some() {
                wad.colormap(0)
            } else {
                let idx = (31 - (sec_light + 4)).clamp(0, 28) as usize;
                wad.colormap(idx)
            };

            // 1. First-person weapon (`R_DrawPSprite` coordinates clipped to `VIEW_H = 168`)
            let wp = bank.get(hud.weapon_sprite);
            let wx = -(wp.left_ofs as i32) + (hud.weapon_bob_x as i32);
            let wy = if wp.top_ofs < 0 {
                16 - (wp.top_ofs as i32) + (hud.weapon_bob_y as i32)
            } else {
                (VIEW_H as i32) - (wp.height as i32) + (hud.weapon_bob_y as i32)
            };
            Self::draw_patch_2d(fb, wp, wx, wy, VIEW_H, Some(gun_cmap));

            if let Some(fid) = hud.flash_sprite {
                let fp = bank.get(fid);
                let fx = -(fp.left_ofs as i32) + (hud.weapon_bob_x as i32);
                let fy = if fp.top_ofs < 0 {
                    16 - (fp.top_ofs as i32) + (hud.weapon_bob_y as i32)
                } else {
                    wy - (fp.height as i32) + 8
                };
                Self::draw_patch_2d(fb, fp, fx, fy, VIEW_H, Some(wad.colormap(0)));
            }
        }

        // 3. Classic `320x32` Doom Status Bar at `y = 168..200`
        if let Some(stbar) = &bank.stbar {
            Self::draw_patch_2d(fb, stbar, 0, VIEW_H as i32, RENDER_H, None);
            if let Some(starms) = &bank.starms {
                Self::draw_patch_2d(fb, starms, 104, VIEW_H as i32, RENDER_H, None);
            }

            if hud.uses_ammo {
                Self::draw_big_num(fb, bank, hud.cur_ammo, 44, 171);
            }
            Self::draw_big_num(fb, bank, hud.health.max(0), 90, 171);
            if let Some(pct) = &bank.sttprcnt {
                Self::draw_patch_2d(fb, pct, 90, 171, RENDER_H, None);
                Self::draw_patch_2d(fb, pct, 221, 171, RENDER_H, None);
            }
            Self::draw_big_num(fb, bank, hud.armor.max(0), 221, 171);

            // Weapon slots 2, 3, 4 in ARMS panel
            for &(slot_idx, num_d, sx) in &[(1usize, 2usize, 111i32), (2, 3, 123), (3, 4, 135)] {
                let owned = hud.owned_weapons[slot_idx];
                let patch_opt = if owned {
                    bank.stysnum[num_d].as_ref()
                } else {
                    bank.stgnum[num_d].as_ref()
                };
                if let Some(p) = patch_opt {
                    Self::draw_patch_2d(fb, p, sx, 172, RENDER_H, None);
                }
            }

            // Doomguy animated Mugshot at `(143, 168)`
            if let Some(face) = bank.face_patch(hud.face_index) {
                let fx = 143 - (face.left_ofs as i32);
                let fy = 169 - (face.top_ofs as i32);
                Self::draw_patch_2d(fb, face, fx, fy, RENDER_H, None);
            }

            // Keycards (`239, 171 / 181 / 191`)
            let key_ys = [171, 181, 191];
            for k in 0..3 {
                if hud.keys[k] {
                    if let Some(kp) = &bank.stkeys[k] {
                        Self::draw_patch_2d(fb, kp, 239, key_ys[k], RENDER_H, None);
                    }
                }
            }

            // Right-hand ammo tallies (`Bullets` & `Shells`)
            Self::draw_small_num(fb, bank, hud.bullets, 288, 173);
            Self::draw_small_num(fb, bank, 200, 314, 173);
            Self::draw_small_num(fb, bank, hud.shells, 288, 179);
            Self::draw_small_num(fb, bank, 50, 314, 179);
        } else {
            Self::draw_fallback_stbar(fb, &wad.rgb666_pal, hud);
        }
    }

    fn draw_patch_2d(
        fb: &mut [u8],
        patch: &SpritePatch,
        x0: i32,
        y0: i32,
        clip_h: usize,
        cmap: Option<&[u8; 256]>,
    ) {
        let pw = patch.width as i32;
        let ph = patch.height as i32;
        for px in 0..pw {
            let sx = x0 + px;
            if sx < 0 || sx >= (RENDER_W as i32) {
                continue;
            }
            for py in 0..ph {
                let sy = y0 + py;
                if sy < 0 || sy >= (clip_h as i32) {
                    continue;
                }
                if patch.is_opaque(px as usize, py as usize) {
                    let raw = patch.pixel(px as usize, py as usize);
                    let col = cmap.map_or(raw, |m| m[raw as usize]);
                    fb[(sy as usize) * RENDER_W + (sx as usize)] = col;
                }
            }
        }
    }

    fn draw_big_num(fb: &mut [u8], bank: &SpriteBank, val: i32, mut right_x: i32, y: i32) {
        let mut n = val.clamp(0, 999);
        loop {
            let d = (n % 10) as usize;
            if let Some(p) = &bank.sttnum[d] {
                right_x -= p.width as i32;
                Self::draw_patch_2d(fb, p, right_x, y, RENDER_H, None);
            } else {
                right_x -= 14;
            }
            n /= 10;
            if n == 0 {
                break;
            }
        }
    }

    fn draw_small_num(fb: &mut [u8], bank: &SpriteBank, val: i32, mut right_x: i32, y: i32) {
        let mut n = val.clamp(0, 999);
        loop {
            let d = (n % 10) as usize;
            if let Some(p) = &bank.stysnum[d] {
                right_x -= (p.width as i32) + 1;
                Self::draw_patch_2d(fb, p, right_x, y, RENDER_H, None);
            } else {
                right_x -= 5;
            }
            n /= 10;
            if n == 0 {
                break;
            }
        }
    }

    fn draw_fallback_stbar(fb: &mut [u8], pal: &[[u8; 3]; 256], hud: &HudSnapshot) {
        let bg = Self::nearest_pal_color(pal, 36, 38, 42);
        let top_line = Self::nearest_pal_color(pal, 110, 114, 120);
        fb[VIEW_H * RENDER_W..(VIEW_H + 1) * RENDER_W].fill(top_line);
        fb[(VIEW_H + 1) * RENDER_W..RENDER_H * RENDER_W].fill(bg);

        let red = Self::nearest_pal_color(pal, 232, 48, 40);
        let yel = Self::nearest_pal_color(pal, 244, 216, 68);
        let lbl = Self::nearest_pal_color(pal, 160, 164, 170);

        let ammo_str = if hud.uses_ammo {
            format!("{:3}", hud.cur_ammo)
        } else {
            String::from(" --")
        };
        Self::draw_text_at(fb, 10, 173, &ammo_str, red);
        Self::draw_text_at(fb, 10, 185, "AMMO", lbl);

        Self::draw_text_at(fb, 66, 173, &format!("{:3}%", hud.health.max(0)), red);
        Self::draw_text_at(fb, 66, 185, "HEALTH", lbl);

        Self::draw_text_at(fb, 128, 173, &format!("WPN:{}", hud.cur_weapon + 1), yel);
        Self::draw_text_at(
            fb,
            128,
            185,
            &format!(
                "{}{}{}{}",
                if hud.owned_weapons[0] { "1" } else { "-" },
                if hud.owned_weapons[1] { "2" } else { "-" },
                if hud.owned_weapons[2] { "3" } else { "-" },
                if hud.owned_weapons[3] { "4" } else { "-" }
            ),
            lbl,
        );

        Self::draw_text_at(fb, 190, 173, &format!("{:3}%", hud.armor.max(0)), red);
        Self::draw_text_at(fb, 190, 185, "ARMOR", lbl);

        let keys_str = format!(
            "{}{}{}",
            if hud.keys[0] { "B" } else { "-" },
            if hud.keys[1] { "Y" } else { "-" },
            if hud.keys[2] { "R" } else { "-" },
        );
        Self::draw_text_at(fb, 250, 173, &keys_str, yel);
        Self::draw_text_at(fb, 250, 185, "KEYS", lbl);
    }

    pub fn render_automap(
        fb: &mut [u8],
        wad: &WadArchive,
        map: &MapData,
        sec_heights: &[(f32, f32)],
        player: &Player,
        zoom: f32,
    ) {
        let bg = Self::nearest_pal_color(&wad.rgb666_pal, 0, 0, 0);
        let c_wall = Self::nearest_pal_color(&wad.rgb666_pal, 210, 36, 36);
        let c_step = Self::nearest_pal_color(&wad.rgb666_pal, 156, 110, 56);
        let c_door = Self::nearest_pal_color(&wad.rgb666_pal, 236, 210, 56);
        let c_plr = Self::nearest_pal_color(&wad.rgb666_pal, 80, 248, 96);

        fb[..RENDER_W * VIEW_H].fill(bg);

        for line in &map.linedefs {
            let v1 = map.vertexes[line.v1];
            let v2 = map.vertexes[line.v2];
            let col = if line.special != 0 {
                c_door
            } else if line.left_side.is_none() {
                c_wall
            } else {
                let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
                    continue;
                };
                let s1 = sec_heights[map.sidedefs[rs].sector];
                let s2 = sec_heights[map.sidedefs[ls].sector];
                if (s1.0 - s2.0).abs() > 0.5 || (s1.1 - s2.1).abs() > 0.5 {
                    c_step
                } else {
                    continue;
                }
            };

            let x0 = (HALF_W + (v1.x - player.x) * zoom) as i32;
            let y0 = (HALF_H - (v1.y - player.y) * zoom) as i32;
            let x1 = (HALF_W + (v2.x - player.x) * zoom) as i32;
            let y1 = (HALF_H - (v2.y - player.y) * zoom) as i32;
            Self::draw_line(fb, x0, y0, x1, y1, col);
        }

        let (sin_a, cos_a) = player.angle.sin_cos();
        let tip_x = (HALF_W + cos_a * 8.0) as i32;
        let tip_y = (HALF_H - sin_a * 8.0) as i32;
        let tail_x = (HALF_W - cos_a * 6.0) as i32;
        let tail_y = (HALF_H + sin_a * 6.0) as i32;
        let lw_x = (HALF_W - cos_a * 2.0 - sin_a * 4.5) as i32;
        let lw_y = (HALF_H + sin_a * 2.0 - cos_a * 4.5) as i32;
        let rw_x = (HALF_W - cos_a * 2.0 + sin_a * 4.5) as i32;
        let rw_y = (HALF_H + sin_a * 2.0 + cos_a * 4.5) as i32;

        Self::draw_line(fb, tail_x, tail_y, tip_x, tip_y, c_plr);
        Self::draw_line(fb, tip_x, tip_y, lw_x, lw_y, c_plr);
        Self::draw_line(fb, tip_x, tip_y, rw_x, rw_y, c_plr);
    }

    pub fn draw_crosshair(fb: &mut [u8], pal: &[[u8; 3]; 256]) {
        let col = Self::nearest_pal_color(pal, 240, 240, 120);
        let cx = (RENDER_W / 2) as i32;
        let cy = (VIEW_H / 2) as i32;
        for d in -2..=2 {
            if d != 0 {
                Self::put_px(fb, cx + d, cy, col);
                Self::put_px(fb, cx, cy + d, col);
            }
        }
    }

    pub fn draw_hud_banner(fb: &mut [u8], pal: &[[u8; 3]; 256], text: &str) {
        if text.is_empty() {
            return;
        }
        let fg = Self::nearest_pal_color(pal, 224, 48, 40);
        let sh = Self::nearest_pal_color(pal, 8, 8, 8);
        let mut x = 4i32;
        for ch in text.chars().take(52) {
            Self::draw_glyph_5x7(fb, x + 1, 5, ch, sh);
            Self::draw_glyph_5x7(fb, x, 4, ch, fg);
            x += 6;
        }
    }

    pub fn draw_pause_menu(fb: &mut [u8], wad: &WadArchive, menu: &PauseMenuView) {
        // Darken frozen 3D scene via colormap lookup
        let dark_map = wad.colormap(20);
        for px in fb.iter_mut() {
            *px = dark_map[*px as usize];
        }

        let pal = &wad.rgb666_pal;
        let bg = Self::nearest_pal_color(pal, 18, 16, 18);
        let border_outer = Self::nearest_pal_color(pal, 180, 32, 28);
        let border_inner = Self::nearest_pal_color(pal, 92, 84, 76);
        let title_col = Self::nearest_pal_color(pal, 236, 48, 36);
        let sub_col = Self::nearest_pal_color(pal, 152, 152, 156);
        let sel_bg = Self::nearest_pal_color(pal, 64, 20, 18);
        let sel_fg = Self::nearest_pal_color(pal, 248, 220, 72);
        let norm_fg = Self::nearest_pal_color(pal, 208, 204, 196);
        let sh = Self::nearest_pal_color(pal, 4, 4, 4);

        let box_w = 216i32;
        let rows = menu.items.len() as i32;
        let box_h = (52 + rows * 16).min(176);
        let x0 = (RENDER_W as i32 - box_w) / 2;
        let y0 = ((RENDER_H as i32 - box_h) / 2).max(8);
        let x1 = x0 + box_w - 1;
        let y1 = y0 + box_h - 1;

        for y in y0..=y1 {
            for x in x0..=x1 {
                let c = if x == x0 || x == x1 || y == y0 || y == y1 {
                    border_outer
                } else if x == x0 + 2 || x == x1 - 2 || y == y0 + 2 || y == y1 - 2 {
                    border_inner
                } else {
                    bg
                };
                Self::put_px(fb, x, y, c);
            }
        }

        let title_x = x0 + (box_w - (menu.title.len() as i32) * 6) / 2;
        Self::draw_text_at(fb, title_x + 1, y0 + 9, menu.title, sh);
        Self::draw_text_at(fb, title_x, y0 + 8, menu.title, title_col);

        if !menu.subtitle.is_empty() {
            let sx = x0 + (box_w - (menu.subtitle.len() as i32) * 6) / 2;
            Self::draw_text_at(fb, sx, y0 + 19, &menu.subtitle, sub_col);
        }

        for x in (x0 + 8)..=(x1 - 8) {
            Self::put_px(fb, x, y0 + 29, border_inner);
        }

        for (idx, item) in menu.items.iter().enumerate() {
            let ry = y0 + 35 + (idx as i32) * 15;
            let is_sel = idx == menu.selected;
            if is_sel {
                for yy in (ry - 2)..=(ry + 9) {
                    for xx in (x0 + 8)..=(x1 - 8) {
                        Self::put_px(fb, xx, yy, sel_bg);
                    }
                }
                Self::draw_text_at(fb, x0 + 13, ry + 1, ">", sh);
                Self::draw_text_at(fb, x0 + 12, ry, ">", title_col);
            }
            let fg = if is_sel { sel_fg } else { norm_fg };
            Self::draw_text_at(fb, x0 + 25, ry + 1, item, sh);
            Self::draw_text_at(fb, x0 + 24, ry, item, fg);
        }

        let hint = "W/S:MOVE  ENTER:OK  ESC:BACK";
        let hx = x0 + (box_w - (hint.len() as i32) * 6) / 2;
        Self::draw_text_at(fb, hx, y1 - 10, hint, sub_col);
    }

    fn draw_text_at(fb: &mut [u8], mut x: i32, y: i32, text: &str, col: u8) {
        for ch in text.chars() {
            Self::draw_glyph_5x7(fb, x, y, ch, col);
            x += 6;
        }
    }

    #[inline]
    fn put_px(fb: &mut [u8], x: i32, y: i32, c: u8) {
        if x >= 0 && x < (RENDER_W as i32) && y >= 0 && y < (RENDER_H as i32) {
            fb[(y as usize) * RENDER_W + (x as usize)] = c;
        }
    }

    fn draw_line(fb: &mut [u8], mut x0: i32, mut y0: i32, x1: i32, y1: i32, col: u8) {
        if (x0 < 0 && x1 < 0)
            || (x0 >= RENDER_W as i32 && x1 >= RENDER_W as i32)
            || (y0 < 0 && y1 < 0)
            || (y0 >= VIEW_H as i32 && y1 >= VIEW_H as i32)
        {
            return;
        }
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        for _ in 0..640 {
            if y0 >= 0 && y0 < VIEW_H as i32 {
                Self::put_px(fb, x0, y0, col);
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    fn nearest_pal_color(pal: &[[u8; 3]; 256], r: u8, g: u8, b: u8) -> u8 {
        let mut best = 0u8;
        let mut best_d = u32::MAX;
        for (i, p) in pal.iter().enumerate() {
            let dr = (p[0] as i32) - (r as i32);
            let dg = (p[1] as i32) - (g as i32);
            let db = (p[2] as i32) - (b as i32);
            let d = (dr * dr + dg * dg + db * db) as u32;
            if d < best_d {
                best_d = d;
                best = i as u8;
            }
        }
        best
    }

    fn draw_glyph_5x7(fb: &mut [u8], x: i32, y: i32, ch: char, col: u8) {
        let rows: [u8; 7] = match ch.to_ascii_uppercase() {
            '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
            '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
            '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
            '3' => [0x1F, 0x02, 0x04, 0x06, 0x01, 0x11, 0x0E],
            '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
            '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
            '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
            '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
            '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
            '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
            'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
            'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
            'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
            'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
            'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
            'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
            'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'J' => [0x01, 0x01, 0x01, 0x01, 0x11, 0x11, 0x0E],
            'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
            'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
            'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
            'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
            'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
            'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
            'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
            'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
            'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
            'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
            'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
            'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
            'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
            '%' => [0x19, 0x19, 0x02, 0x04, 0x08, 0x13, 0x13],
            '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
            ':' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x00],
            '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
            '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
            '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
            '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
            ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
            '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
            ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
            '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
            '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
            '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
            '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
            ',' => [0x00, 0x00, 0x00, 0x00, 0x06, 0x04, 0x08],
            '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            _ => [0; 7],
        };
        for (ry, &mask) in rows.iter().enumerate() {
            if mask == 0 {
                continue;
            }
            for rx in 0..5 {
                if (mask & (1 << (4 - rx))) != 0 {
                    Self::put_px(fb, x + rx, y + (ry as i32), col);
                }
            }
        }
    }
}
