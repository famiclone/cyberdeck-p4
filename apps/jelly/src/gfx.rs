use crate::cart::{Cartridge, GFX_H, GFX_W, MAP_H, MAP_W, NUM_SPRITES};
use alloc::{boxed::Box, vec, vec::Vec};
use core::ops::{Deref, DerefMut};
use cyberdeck_sdk::{
    abi::{MEM_CAP_FAST_OR_PSRAM, MEM_CAP_PSRAM},
    mem,
};

pub const PHYS_W: usize = 320;
pub const PHYS_H: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResMode {
    Wide160x100 = 0, // Default Cyberdeck 16:10 widescreen (2x integer scale -> 320x200 -> 480x280)
    Pico128x128 = 1, // Classic PICO-8 128x128 square (1.5x -> 192x192 centered in 320x200)
    HiRes320x200 = 2, // Playdate / Hi-Res 320x200 (1:1 -> 320x200 -> 480x280)
}

impl ResMode {
    pub fn from_i32(m: i32) -> Self {
        match m {
            1 => Self::Pico128x128,
            2 => Self::HiRes320x200,
            _ => Self::Wide160x100,
        }
    }

    #[inline]
    pub const fn dims(self) -> (i32, i32) {
        match self {
            Self::Wide160x100 => (160, 100),
            Self::Pico128x128 => (128, 128),
            Self::HiRes320x200 => (320, 200),
        }
    }
}

pub struct FastBuf {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for FastBuf {}
unsafe impl Sync for FastBuf {}

impl FastBuf {
    pub fn new_fast(len: usize, fill: u8) -> Self {
        if len == 0 {
            return Self {
                ptr: core::ptr::NonNull::dangling().as_ptr(),
                len: 0,
            };
        }
        unsafe {
            let mut p = mem::alloc_caps(len, 4, MEM_CAP_FAST_OR_PSRAM);
            if p.is_null() {
                p = mem::alloc_caps(len, 4, MEM_CAP_PSRAM);
            }
            assert!(!p.is_null(), "Jelly FastBuf OOM");
            core::ptr::write_bytes(p, fill, len);
            Self { ptr: p, len }
        }
    }

    pub fn new_psram(len: usize, fill: u8) -> Self {
        if len == 0 {
            return Self {
                ptr: core::ptr::NonNull::dangling().as_ptr(),
                len: 0,
            };
        }
        unsafe {
            let p = mem::alloc_caps(len, 4, MEM_CAP_PSRAM);
            assert!(!p.is_null(), "Jelly FastBuf PSRAM OOM");
            core::ptr::write_bytes(p, fill, len);
            Self { ptr: p, len }
        }
    }
}

impl Deref for FastBuf {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl DerefMut for FastBuf {
    #[inline]
    fn deref_mut(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for FastBuf {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            unsafe {
                mem::free_raw(self.ptr);
            }
        }
    }
}

static BASE16_RGB888: [[u8; 3]; 16] = [
    [0x07, 0x0A, 0x10], // 0: Deep Black (transparent by default in sprites)
    [0x1D, 0x2B, 0x53], // 1: Dark Navy
    [0x7E, 0x25, 0x53], // 2: Burgundy
    [0x00, 0x87, 0x51], // 3: Dark Green
    [0xAB, 0x52, 0x36], // 4: Brown / Rust
    [0x5F, 0x57, 0x4F], // 5: Dark Gray
    [0xC2, 0xC3, 0xC7], // 6: Silver
    [0xFF, 0xF1, 0xE8], // 7: Warm White
    [0xFF, 0x00, 0x4D], // 8: Cyber Red
    [0xFF, 0xA3, 0x00], // 9: Orange
    [0xFF, 0xEC, 0x27], // 10: Yellow
    [0x00, 0xF5, 0x9B], // 11: Cyber Neon Green
    [0x29, 0xAD, 0xFF], // 12: Cyan Blue
    [0x83, 0x76, 0x9C], // 13: Lavender
    [0xFF, 0x77, 0xA8], // 14: Pink
    [0xFF, 0xCC, 0xAA], // 15: Peach
];

fn alloc_pal256_box() -> Box<[[u8; 3]; 256]> {
    let v: Vec<[u8; 3]> = vec![[0u8; 3]; 256];
    let bs: Box<[[u8; 3]]> = v.into_boxed_slice();
    let raw = Box::into_raw(bs) as *mut [[u8; 3]; 256];
    unsafe { Box::from_raw(raw) }
}

/// Unified Cyberdeck 256-color 8-bit palette (100% identical to `paint.elf` PALETTE_256!).
/// - `0..15`: Classic 16 Cyberdeck/PICO-8 colors
/// - `16..239`: 14x16 HSV shade/tint/pastel ramp
/// - `240..254`: 15-step grayscale ramp (`240` = `#000000` opaque pure black, `254` = `#FFFFFF`)
/// - `255`: `#E0E8F0`
#[inline(never)]
pub fn fill_default_palette_rgb888(pal: &mut [[u8; 3]; 256]) {
    for i in 0..16 {
        pal[i] = BASE16_RGB888[i];
    }

    for row in 0..14usize {
        for col in 0..16usize {
            let h = (col as u32) * 96; // 0..1536
            let sector = h / 256;
            let frac = h % 256;
            let (hr, hg, hb) = match sector {
                0 => (255u32, frac, 0u32),
                1 => (255 - frac, 255, 0),
                2 => (0, 255, frac),
                3 => (0, 255 - frac, 255),
                4 => (frac, 0, 255),
                _ => (255, 0, 255 - frac),
            };
            let (r, g, b) = if row < 6 {
                let factor = 52 + (row as u32) * 36;
                ((hr * factor) / 255, (hg * factor) / 255, (hb * factor) / 255)
            } else if row == 6 {
                (hr, hg, hb)
            } else if row < 11 {
                let tint = 56 + ((row - 7) as u32) * 51;
                (
                    hr + ((255 - hr) * tint) / 255,
                    hg + ((255 - hg) * tint) / 255,
                    hb + ((255 - hb) * tint) / 255,
                )
            } else {
                let gray = 72 + ((row - 11) as u32) * 56;
                (
                    (hr * 115 + gray * 140) / 255,
                    (hg * 115 + gray * 140) / 255,
                    (hb * 115 + gray * 140) / 255,
                )
            };
            pal[16 + row * 16 + col] = [r as u8, g as u8, b as u8];
        }
    }

    for g_idx in 0..15usize {
        let v = ((g_idx as u32) * 255 / 14) as u8;
        pal[240 + g_idx] = [v, v, v];
    }
    pal[255] = [0xE0, 0xE8, 0xF0];
}

#[inline]
const fn to_dma_rgb666(rgb: [u8; 3]) -> [u8; 3] {
    [rgb[0] & 0xFC, rgb[1] & 0xFC, rgb[2] & 0xFC]
}

pub struct Gfx {
    pub vbuf: FastBuf,
    pub fb320: FastBuf,
    pub res_mode: ResMode,
    pub vw: i32,
    pub vh: i32,
    pub cam_x: i32,
    pub cam_y: i32,
    pub clip_x0: i32,
    pub clip_y0: i32,
    pub clip_x1: i32,
    pub clip_y1: i32,
    pub pen_col: u8,
    pub cursor_x: i32,
    pub cursor_y: i32,
    pub line_last: Option<(i32, i32)>,
    pub draw_pal: Box<[u8]>,
    pub transp: Box<[bool]>,
    pub base_rgb888: Box<[[u8; 3]; 256]>,
    pub dma_pal: Box<[[u8; 3]; 256]>,
    pub pal_dirty: bool,
}

impl Gfx {
    #[inline(never)]
    pub fn new() -> Self {
        let mut base_rgb888 = alloc_pal256_box();
        fill_default_palette_rgb888(&mut base_rgb888);
        let mut dma_pal = alloc_pal256_box();
        let mut draw_pal = vec![0u8; 256].into_boxed_slice();
        let mut transp = vec![false; 256].into_boxed_slice();
        for i in 0..256 {
            dma_pal[i] = to_dma_rgb666(base_rgb888[i]);
            draw_pal[i] = i as u8;
        }
        transp[0] = true;

        let res_mode = ResMode::Wide160x100;
        let (vw, vh) = res_mode.dims();
        Self {
            vbuf: FastBuf::new_fast(PHYS_W * PHYS_H, 0),
            fb320: FastBuf::new_psram(PHYS_W * PHYS_H, 0),
            res_mode,
            vw,
            vh,
            cam_x: 0,
            cam_y: 0,
            clip_x0: 0,
            clip_y0: 0,
            clip_x1: vw,
            clip_y1: vh,
            pen_col: 7,
            cursor_x: 0,
            cursor_y: 0,
            line_last: None,
            draw_pal,
            transp,
            base_rgb888,
            dma_pal,
            pal_dirty: true,
        }
    }

    #[inline(never)]
    pub fn reset_runtime_state(&mut self) {
        fill_default_palette_rgb888(&mut self.base_rgb888);
        self.set_res_mode(ResMode::Wide160x100);
        self.cam_x = 0;
        self.cam_y = 0;
        self.pen_col = 7;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.line_last = None;
        self.reset_pal();
        self.vbuf.fill(0);
        self.fb320.fill(0);
    }

    pub fn set_res_mode(&mut self, mode: ResMode) {
        let (vw, vh) = mode.dims();
        if self.res_mode != mode {
            self.res_mode = mode;
            self.vw = vw;
            self.vh = vh;
            self.vbuf.fill(0);
            self.fb320.fill(0);
            self.pal_dirty = true;
        } else {
            self.vw = vw;
            self.vh = vh;
        }
        self.clip_x0 = 0;
        self.clip_y0 = 0;
        self.clip_x1 = vw;
        self.clip_y1 = vh;
    }

    pub fn reset_pal(&mut self) {
        for i in 0..256 {
            self.draw_pal[i] = i as u8;
            self.dma_pal[i] = to_dma_rgb666(self.base_rgb888[i]);
            self.transp[i] = i == 0;
        }
        self.pal_dirty = true;
    }

    pub fn set_pal(&mut self, c0: u8, c1: u8, p: u8) {
        if p == 1 {
            self.dma_pal[c0 as usize] = to_dma_rgb666(self.base_rgb888[c1 as usize]);
            self.pal_dirty = true;
        } else {
            self.draw_pal[c0 as usize] = c1;
        }
    }

    pub fn set_palt_mask(&mut self, mask: u16) {
        for i in 0..16 {
            self.transp[i] = ((mask >> (15 - i)) & 1) != 0;
        }
    }

    pub fn set_palt(&mut self, col: u8, t: bool) {
        self.transp[col as usize] = t;
    }

    pub fn set_rgb(&mut self, idx: u8, r: u8, g: u8, b: u8) {
        let rgb = [r, g, b];
        self.base_rgb888[idx as usize] = rgb;
        self.dma_pal[idx as usize] = to_dma_rgb666(rgb);
        self.pal_dirty = true;
    }

    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.clip_x0 = x.clamp(0, self.vw);
        self.clip_y0 = y.clamp(0, self.vh);
        self.clip_x1 = (x + w.max(0)).clamp(0, self.vw);
        self.clip_y1 = (y + h.max(0)).clamp(0, self.vh);
    }

    pub fn reset_clip(&mut self) {
        self.clip_x0 = 0;
        self.clip_y0 = 0;
        self.clip_x1 = self.vw;
        self.clip_y1 = self.vh;
    }

    pub fn cls(&mut self, col: u8) {
        let c = self.draw_pal[col as usize];
        let n = (self.vw as usize) * (self.vh as usize);
        self.vbuf[..n].fill(c);
        self.cursor_x = 0;
        self.cursor_y = 0;
    }

    #[inline(always)]
    fn put_raw(&mut self, sx: i32, sy: i32, mapped_col: u8) {
        if sx >= self.clip_x0 && sx < self.clip_x1 && sy >= self.clip_y0 && sy < self.clip_y1 {
            let idx = (sy as usize) * (self.vw as usize) + (sx as usize);
            self.vbuf[idx] = mapped_col;
        }
    }

    #[inline(always)]
    pub fn pset(&mut self, x: i32, y: i32, col: u8) {
        let sx = x - self.cam_x;
        let sy = y - self.cam_y;
        let mc = self.draw_pal[col as usize];
        self.put_raw(sx, sy, mc);
    }

    #[inline(always)]
    pub fn pget(&self, x: i32, y: i32) -> u8 {
        let sx = x - self.cam_x;
        let sy = y - self.cam_y;
        if sx >= 0 && sx < self.vw && sy >= 0 && sy < self.vh {
            self.vbuf[(sy as usize) * (self.vw as usize) + (sx as usize)]
        } else {
            0
        }
    }

    #[inline]
    fn hspan_raw(&mut self, x0: i32, x1: i32, sy: i32, mapped_col: u8) {
        if sy < self.clip_y0 || sy >= self.clip_y1 {
            return;
        }
        let xa = x0.min(x1).max(self.clip_x0);
        let xb = x0.max(x1).min(self.clip_x1 - 1);
        if xa > xb {
            return;
        }
        let row_off = (sy as usize) * (self.vw as usize);
        self.vbuf[row_off + (xa as usize)..=row_off + (xb as usize)].fill(mapped_col);
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8) {
        self.line_last = Some((x1, y1));
        let mc = self.draw_pal[col as usize];
        let mut sx0 = x0 - self.cam_x;
        let mut sy0 = y0 - self.cam_y;
        let sx1 = x1 - self.cam_x;
        let sy1 = y1 - self.cam_y;

        if sy0 == sy1 {
            self.hspan_raw(sx0, sx1, sy0, mc);
            return;
        }

        let dx = (sx1 - sx0).abs();
        let sx = if sx0 < sx1 { 1 } else { -1 };
        let dy = -(sy1 - sy0).abs();
        let sy = if sy0 < sy1 { 1 } else { -1 };
        let mut err = dx + dy;

        loop {
            self.put_raw(sx0, sy0, mc);
            if sx0 == sx1 && sy0 == sy1 {
                break;
            }
            let e2 = err * 2;
            if e2 >= dy {
                err += dy;
                sx0 += sx;
            }
            if e2 <= dx {
                err += dx;
                sy0 += sy;
            }
        }
    }

    pub fn rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8) {
        let mc = self.draw_pal[col as usize];
        let xa = (x0.min(x1)) - self.cam_x;
        let xb = (x0.max(x1)) - self.cam_x;
        let ya = (y0.min(y1)) - self.cam_y;
        let yb = (y0.max(y1)) - self.cam_y;

        self.hspan_raw(xa, xb, ya, mc);
        self.hspan_raw(xa, xb, yb, mc);
        for sy in (ya + 1)..yb {
            self.put_raw(xa, sy, mc);
            self.put_raw(xb, sy, mc);
        }
    }

    pub fn rectfill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8) {
        let mc = self.draw_pal[col as usize];
        let xa = ((x0.min(x1)) - self.cam_x).max(self.clip_x0);
        let xb = ((x0.max(x1)) - self.cam_x).min(self.clip_x1 - 1);
        let ya = ((y0.min(y1)) - self.cam_y).max(self.clip_y0);
        let yb = ((y0.max(y1)) - self.cam_y).min(self.clip_y1 - 1);
        if xa > xb || ya > yb {
            return;
        }
        let stride = self.vw as usize;
        let ua = xa as usize;
        let ub = xb as usize;
        for sy in (ya as usize)..=(yb as usize) {
            let base = sy * stride;
            self.vbuf[base + ua..=base + ub].fill(mc);
        }
    }

    pub fn circ(&mut self, cx: i32, cy: i32, r: i32, col: u8) {
        if r < 0 {
            return;
        }
        let mc = self.draw_pal[col as usize];
        let scx = cx - self.cam_x;
        let scy = cy - self.cam_y;
        if r == 0 {
            self.put_raw(scx, scy, mc);
            return;
        }
        let mut x = r;
        let mut y = 0;
        let mut err = 1 - x;
        while x >= y {
            self.put_raw(scx + x, scy + y, mc);
            self.put_raw(scx + y, scy + x, mc);
            self.put_raw(scx - y, scy + x, mc);
            self.put_raw(scx - x, scy + y, mc);
            self.put_raw(scx - x, scy - y, mc);
            self.put_raw(scx - y, scy - x, mc);
            self.put_raw(scx + y, scy - x, mc);
            self.put_raw(scx + x, scy - y, mc);
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    pub fn circfill(&mut self, cx: i32, cy: i32, r: i32, col: u8) {
        if r < 0 {
            return;
        }
        let mc = self.draw_pal[col as usize];
        let scx = cx - self.cam_x;
        let scy = cy - self.cam_y;
        if r == 0 {
            self.put_raw(scx, scy, mc);
            return;
        }
        let mut x = r;
        let mut y = 0;
        let mut err = 1 - x;
        while x >= y {
            self.hspan_raw(scx - x, scx + x, scy + y, mc);
            self.hspan_raw(scx - x, scx + x, scy - y, mc);
            self.hspan_raw(scx - y, scx + y, scy + x, mc);
            self.hspan_raw(scx - y, scx + y, scy - x, mc);
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }
    }

    pub fn oval(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8, fill: bool) {
        let mc = self.draw_pal[col as usize];
        let xa = (x0.min(x1)) - self.cam_x;
        let xb = (x0.max(x1)) - self.cam_x;
        let ya = (y0.min(y1)) - self.cam_y;
        let yb = (y0.max(y1)) - self.cam_y;
        let w = xb - xa;
        let h = yb - ya;
        if w <= 0 || h <= 0 {
            if fill {
                self.rectfill(x0, y0, x1, y1, col);
            } else {
                self.rect(x0, y0, x1, y1, col);
            }
            return;
        }
        let cx2 = xa + xb; // 2 * center_x
        let cy2 = ya + yb; // 2 * center_y
        let rx2 = (w as i64) * (w as i64);
        let ry2 = (h as i64) * (h as i64);
        let limit = rx2 * ry2;

        let mut prev_dx = -1i32;
        for sy in ya..=yb {
            let dy2 = (2 * sy - cy2) as i64;
            let rem = limit - dy2 * dy2 * rx2;
            if rem < 0 {
                continue;
            }
            // Integer binary search for max dx2 where dx2^2 * ry2 <= rem
            let mut lo = 0i32;
            let mut hi = w;
            while lo < hi {
                let mid = (lo + hi + 1) / 2;
                if (mid as i64) * (mid as i64) * ry2 <= rem {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let lx = (cx2 - lo) / 2;
            let rx = (cx2 + lo) / 2;
            if fill {
                self.hspan_raw(lx, rx, sy, mc);
            } else {
                if sy == ya || sy == yb || prev_dx < 0 {
                    self.hspan_raw(lx, rx, sy, mc);
                } else {
                    let plx = (cx2 - prev_dx) / 2;
                    let prx = (cx2 + prev_dx) / 2;
                    self.hspan_raw(lx.min(plx), lx.max(plx), sy, mc);
                    self.hspan_raw(rx.min(prx), rx.max(prx), sy, mc);
                }
                prev_dx = lo;
            }
        }
    }

    pub fn trifill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, x2: i32, y2: i32, col: u8) {
        let mc = self.draw_pal[col as usize];
        let mut pts = [
            (x0 - self.cam_x, y0 - self.cam_y),
            (x1 - self.cam_x, y1 - self.cam_y),
            (x2 - self.cam_x, y2 - self.cam_y),
        ];
        if pts[0].1 > pts[1].1 {
            pts.swap(0, 1);
        }
        if pts[1].1 > pts[2].1 {
            pts.swap(1, 2);
        }
        if pts[0].1 > pts[1].1 {
            pts.swap(0, 1);
        }
        let (ax, ay) = pts[0];
        let (bx, by) = pts[1];
        let (cx, cy) = pts[2];
        let total_h = cy - ay;
        if total_h == 0 {
            let min_x = ax.min(bx).min(cx);
            let max_x = ax.max(bx).max(cx);
            self.hspan_raw(min_x, max_x, ay, mc);
            return;
        }
        let y_start = ay.max(self.clip_y0);
        let y_end = cy.min(self.clip_y1 - 1);
        for sy in y_start..=y_end {
            let second_half = sy > by || by == ay;
            let seg_h = if second_half { cy - by } else { by - ay };
            if seg_h == 0 {
                continue;
            }
            let xa = ax + ((cx - ax) * (sy - ay)) / total_h;
            let xb = if second_half {
                bx + ((cx - bx) * (sy - by)) / seg_h
            } else {
                ax + ((bx - ax) * (sy - ay)) / seg_h
            };
            self.hspan_raw(xa, xb, sy, mc);
        }
    }

    pub fn spr(
        &mut self,
        cart: &Cartridge,
        n: i32,
        x: i32,
        y: i32,
        w_tiles: i32,
        h_tiles: i32,
        flip_x: bool,
        flip_y: bool,
    ) {
        if n < 0 || n >= (NUM_SPRITES as i32) || w_tiles <= 0 || h_tiles <= 0 {
            return;
        }
        let sx = (n % 16) * 8;
        let sy = (n / 16) * 8;
        let pw = w_tiles * 8;
        let ph = h_tiles * 8;
        self.sspr(cart, sx, sy, pw, ph, x, y, pw, ph, flip_x, flip_y);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sspr(
        &mut self,
        cart: &Cartridge,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        dx: i32,
        dy: i32,
        dw: i32,
        dh: i32,
        flip_x: bool,
        flip_y: bool,
    ) {
        if sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0 {
            return;
        }
        let dst_x0 = dx - self.cam_x;
        let dst_y0 = dy - self.cam_y;
        let vis_x0 = dst_x0.max(self.clip_x0);
        let vis_y0 = dst_y0.max(self.clip_y0);
        let vis_x1 = (dst_x0 + dw).min(self.clip_x1);
        let vis_y1 = (dst_y0 + dh).min(self.clip_y1);
        if vis_x0 >= vis_x1 || vis_y0 >= vis_y1 {
            return;
        }

        let stride = self.vw as usize;

        // Fast 1:1 unscaled path (most common in games!)
        if sw == dw && sh == dh {
            for py in vis_y0..vis_y1 {
                let rel_y = py - dst_y0;
                let src_y = if flip_y {
                    sy + (sh - 1 - rel_y)
                } else {
                    sy + rel_y
                };
                if src_y < 0 || src_y >= (GFX_H as i32) {
                    continue;
                }
                let src_row = (src_y as usize) * GFX_W;
                let dst_row = (py as usize) * stride;
                for px in vis_x0..vis_x1 {
                    let rel_x = px - dst_x0;
                    let src_x = if flip_x {
                        sx + (sw - 1 - rel_x)
                    } else {
                        sx + rel_x
                    };
                    if src_x >= 0 && src_x < (GFX_W as i32) {
                        let c = cart.gfx[src_row + (src_x as usize)];
                        if !self.transp[c as usize] {
                            self.vbuf[dst_row + (px as usize)] = self.draw_pal[c as usize];
                        }
                    }
                }
            }
            return;
        }

        // Fixed-point 16.16 nearest-neighbor scaled path
        let step_x = ((sw << 16) / dw).max(1);
        let step_y = ((sh << 16) / dh).max(1);
        for py in vis_y0..vis_y1 {
            let rel_y = py - dst_y0;
            let sy_off = (rel_y * step_y) >> 16;
            let src_y = if flip_y {
                sy + (sh - 1 - sy_off)
            } else {
                sy + sy_off
            };
            if src_y < 0 || src_y >= (GFX_H as i32) {
                continue;
            }
            let src_row = (src_y as usize) * GFX_W;
            let dst_row = (py as usize) * stride;
            let mut u_fp = (vis_x0 - dst_x0) * step_x;
            for px in vis_x0..vis_x1 {
                let sx_off = u_fp >> 16;
                u_fp += step_x;
                let src_x = if flip_x {
                    sx + (sw - 1 - sx_off)
                } else {
                    sx + sx_off
                };
                if src_x >= 0 && src_x < (GFX_W as i32) {
                    let c = cart.gfx[src_row + (src_x as usize)];
                    if !self.transp[c as usize] {
                        self.vbuf[dst_row + (px as usize)] = self.draw_pal[c as usize];
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_map(
        &mut self,
        cart: &Cartridge,
        cel_x: i32,
        cel_y: i32,
        sx: i32,
        sy: i32,
        cel_w: i32,
        cel_h: i32,
        layer: u8,
    ) {
        if cel_w <= 0 || cel_h <= 0 {
            return;
        }
        // Cull tiles outside clip rect
        let min_tx = ((self.clip_x0 - (sx - self.cam_x) - 7) / 8).max(0);
        let max_tx = ((self.clip_x1 - (sx - self.cam_x) + 7) / 8).min(cel_w);
        let min_ty = ((self.clip_y0 - (sy - self.cam_y) - 7) / 8).max(0);
        let max_ty = ((self.clip_y1 - (sy - self.cam_y) + 7) / 8).min(cel_h);

        for ty in min_ty..max_ty {
            let my = cel_y + ty;
            if my < 0 || my >= (MAP_H as i32) {
                continue;
            }
            let map_row = (my as usize) * MAP_W;
            let draw_y = sy + ty * 8;
            for tx in min_tx..max_tx {
                let mx = cel_x + tx;
                if mx < 0 || mx >= (MAP_W as i32) {
                    continue;
                }
                let tile = cart.map[map_row + (mx as usize)];
                if tile == 0 {
                    continue;
                }
                if layer != 0 && (cart.gff[tile as usize] & layer) != layer {
                    continue;
                }
                self.spr(cart, tile as i32, sx + tx * 8, draw_y, 1, 1, false, false);
            }
        }
    }

    pub fn print_str(&mut self, text: &str, x: i32, y: i32, col: u8) -> i32 {
        let mc = self.draw_pal[col as usize];
        let mut cx = x;
        let mut cy = y;
        let mut max_x = cx;
        for ch in text.chars() {
            if ch == '\n' {
                if cx > max_x {
                    max_x = cx;
                }
                cx = x;
                cy += 6;
                continue;
            }
            let sx = cx - self.cam_x;
            let sy = cy - self.cam_y;
            if sx + 3 >= self.clip_x0
                && sx < self.clip_x1
                && sy + 5 >= self.clip_y0
                && sy < self.clip_y1
            {
                let glyph = glyph_3x5(ch);
                for row in 0..5 {
                    let bits = (glyph >> (12 - row * 3)) & 0x7;
                    if bits != 0 {
                        if (bits & 4) != 0 {
                            self.put_raw(sx, sy + row, mc);
                        }
                        if (bits & 2) != 0 {
                            self.put_raw(sx + 1, sy + row, mc);
                        }
                        if (bits & 1) != 0 {
                            self.put_raw(sx + 2, sy + row, mc);
                        }
                    }
                }
            }
            cx += 4;
        }
        self.cursor_x = x;
        self.cursor_y = cy + 6;
        cx.max(max_x)
    }

    /// Upscale/copy virtual canvas (`vbuf`) into physical `320x200` DMA buffer (`fb320`).
    pub fn present_to_320x200(&mut self) {
        match self.res_mode {
            ResMode::HiRes320x200 => {
                self.fb320.copy_from_slice(&self.vbuf);
            }
            ResMode::Wide160x100 => {
                // Fast 2x integer upscale: 160x100 -> 320x200
                let src_ptr = self.vbuf.as_ptr() as *const u32;
                let dst_ptr = self.fb320.as_mut_ptr() as *mut u32;
                unsafe {
                    for y in 0..100usize {
                        let srow = src_ptr.add(y * 40); // 160 bytes = 40 u32
                        let drow0 = dst_ptr.add(y * 2 * 80); // 320 bytes = 80 u32
                        let drow1 = drow0.add(80);
                        for xw in 0..40usize {
                            let v = *srow.add(xw);
                            let b0 = v & 0xFF;
                            let b1 = (v >> 8) & 0xFF;
                            let b2 = (v >> 16) & 0xFF;
                            let b3 = (v >> 24) & 0xFF;
                            let lo = b0 | (b0 << 8) | (b1 << 16) | (b1 << 24);
                            let hi = b2 | (b2 << 8) | (b3 << 16) | (b3 << 24);
                            *drow0.add(xw * 2) = lo;
                            *drow0.add(xw * 2 + 1) = hi;
                        }
                        core::ptr::copy_nonoverlapping(drow0, drow1, 80);
                    }
                }
            }
            ResMode::Pico128x128 => {
                // 128x128 -> 192x192 (1.5x nearest) centered at (64, 4) inside 320x200
                self.fb320.fill(0);
                // Draw subtle bezel frame at (63, 3)..(256, 196)
                let frame_col = 1u8;
                for x in 63..=256 {
                    self.fb320[3 * PHYS_W + x] = frame_col;
                    self.fb320[196 * PHYS_W + x] = frame_col;
                }
                for dy in 0..192usize {
                    let sy = (dy * 2) / 3;
                    let src_row = &self.vbuf[sy * 128..(sy + 1) * 128];
                    let dst_off = (dy + 4) * PHYS_W;
                    self.fb320[dst_off + 63] = frame_col;
                    self.fb320[dst_off + 256] = frame_col;
                    let dst_slice = &mut self.fb320[dst_off + 64..dst_off + 256];
                    // Unroll 2->3 pixel groups (64 groups of 2 -> 64 groups of 3 = 192 px)
                    for g in 0..64usize {
                        let p0 = src_row[g * 2];
                        let p1 = src_row[g * 2 + 1];
                        dst_slice[g * 3] = p0;
                        dst_slice[g * 3 + 1] = if (g & 1) == 0 { p0 } else { p1 };
                        dst_slice[g * 3 + 2] = p1;
                    }
                }
            }
        }
    }

    // =========================================================================
    // Direct 320x200 UI primitives (used by Jelly IDE & Pause Menu overlay)
    // =========================================================================

    pub fn ui_cls(&mut self, col: u8) {
        self.fb320.fill(col);
    }

    #[inline]
    pub fn ui_pset(&mut self, x: i32, y: i32, col: u8) {
        if x >= 0 && x < (PHYS_W as i32) && y >= 0 && y < (PHYS_H as i32) {
            self.fb320[(y as usize) * PHYS_W + (x as usize)] = col;
        }
    }

    pub fn ui_rectfill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8) {
        let xa = x0.min(x1).max(0);
        let xb = x0.max(x1).min(PHYS_W as i32 - 1);
        let ya = y0.min(y1).max(0);
        let yb = y0.max(y1).min(PHYS_H as i32 - 1);
        if xa > xb || ya > yb {
            return;
        }
        let ua = xa as usize;
        let ub = xb as usize;
        for y in (ya as usize)..=(yb as usize) {
            let off = y * PHYS_W;
            self.fb320[off + ua..=off + ub].fill(col);
        }
    }

    pub fn ui_rect(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, col: u8) {
        let xa = x0.min(x1);
        let xb = x0.max(x1);
        let ya = y0.min(y1);
        let yb = y0.max(y1);
        self.ui_rectfill(xa, ya, xb, ya, col);
        self.ui_rectfill(xa, yb, xb, yb, col);
        self.ui_rectfill(xa, ya, xa, yb, col);
        self.ui_rectfill(xb, ya, xb, yb, col);
    }

    pub fn ui_print(&mut self, text: &str, x: i32, y: i32, col: u8) -> i32 {
        let mut cx = x;
        for ch in text.chars() {
            if cx >= (PHYS_W as i32) {
                break;
            }
            if cx + 3 >= 0 && y + 5 >= 0 && y < (PHYS_H as i32) {
                let g = glyph_3x5(ch);
                for r in 0..5 {
                    let bits = (g >> (12 - r * 3)) & 7;
                    if bits != 0 {
                        if (bits & 4) != 0 {
                            self.ui_pset(cx, y + r, col);
                        }
                        if (bits & 2) != 0 {
                            self.ui_pset(cx + 1, y + r, col);
                        }
                        if (bits & 1) != 0 {
                            self.ui_pset(cx + 2, y + r, col);
                        }
                    }
                }
            }
            cx += 4;
        }
        cx
    }

    #[allow(dead_code)]
    pub fn ui_spr_scaled(
        &mut self,
        cart: &Cartridge,
        spr_id: usize,
        dx: i32,
        dy: i32,
        scale: i32,
        show_transp_zero: bool,
    ) {
        if spr_id >= NUM_SPRITES || scale <= 0 {
            return;
        }
        let sx0 = (spr_id % 16) * 8;
        let sy0 = (spr_id / 16) * 8;
        for py in 0..8 {
            for px in 0..8 {
                let c = cart.gfx[(sy0 + py) * GFX_W + (sx0 + px)];
                if c == 0 && !show_transp_zero {
                    continue;
                }
                let x0 = dx + (px as i32) * scale;
                let y0 = dy + (py as i32) * scale;
                self.ui_rectfill(x0, y0, x0 + scale - 1, y0 + scale - 1, c);
            }
        }
    }
}

/// Compact 15-bit `3x5` pixel font covering ASCII `0x20..=0x7E` (case-insensitive uppercase crisp PICO-8 style + lowercase distinct readability).
#[inline]
pub const fn glyph_3x5(ch: char) -> u16 {
    let b = if ch.is_ascii() { ch as u8 } else { b'?' };
    // Map lowercase a..z to crisp uppercase 3x5 glyphs (PICO-8 default 3x5 print style!)
    let u = if b >= b'a' && b <= b'z' { b - 32 } else { b };
    match u {
        b' ' => 0b000_000_000_000_000,
        b'!' => 0b010_010_010_000_010,
        b'"' => 0b101_101_000_000_000,
        b'#' => 0b101_111_101_111_101,
        b'$' => 0b011_110_011_011_110,
        b'%' => 0b101_001_010_100_101,
        b'&' => 0b110_101_110_101_111,
        b'\'' => 0b010_010_000_000_000,
        b'(' => 0b001_010_010_010_001,
        b')' => 0b100_010_010_010_100,
        b'*' => 0b101_010_111_010_101,
        b'+' => 0b000_010_111_010_000,
        b',' => 0b000_000_000_010_100,
        b'-' => 0b000_000_111_000_000,
        b'.' => 0b000_000_000_000_010,
        b'/' => 0b001_001_010_100_100,
        b'0' => 0b111_101_101_101_111,
        b'1' => 0b010_110_010_010_111,
        b'2' => 0b111_001_111_100_111,
        b'3' => 0b111_001_011_001_111,
        b'4' => 0b101_101_111_001_001,
        b'5' => 0b111_100_111_001_111,
        b'6' => 0b111_100_111_101_111,
        b'7' => 0b111_001_001_010_010,
        b'8' => 0b111_101_111_101_111,
        b'9' => 0b111_101_111_001_111,
        b':' => 0b000_010_000_010_000,
        b';' => 0b000_010_000_010_100,
        b'<' => 0b001_010_100_010_001,
        b'=' => 0b000_111_000_111_000,
        b'>' => 0b100_010_001_010_100,
        b'?' => 0b111_001_011_000_010,
        b'@' => 0b111_101_111_100_111,
        b'A' => 0b010_101_111_101_101,
        b'B' => 0b110_101_110_101_110,
        b'C' => 0b011_100_100_100_011,
        b'D' => 0b110_101_101_101_110,
        b'E' => 0b111_100_110_100_111,
        b'F' => 0b111_100_110_100_100,
        b'G' => 0b011_100_101_101_011,
        b'H' => 0b101_101_111_101_101,
        b'I' => 0b111_010_010_010_111,
        b'J' => 0b011_001_001_101_010,
        b'K' => 0b101_101_110_101_101,
        b'L' => 0b100_100_100_100_111,
        b'M' => 0b101_111_101_101_101,
        b'N' => 0b111_101_101_101_101,
        b'O' => 0b010_101_101_101_010,
        b'P' => 0b110_101_110_100_100,
        b'Q' => 0b010_101_101_011_001,
        b'R' => 0b110_101_110_101_101,
        b'S' => 0b011_100_010_001_110,
        b'T' => 0b111_010_010_010_010,
        b'U' => 0b101_101_101_101_111,
        b'V' => 0b101_101_101_101_010,
        b'W' => 0b101_101_101_111_101,
        b'X' => 0b101_101_010_101_101,
        b'Y' => 0b101_101_010_010_010,
        b'Z' => 0b111_001_010_100_111,
        b'[' => 0b110_100_100_100_110,
        b'\\' => 0b100_100_010_001_001,
        b']' => 0b011_001_001_001_011,
        b'^' => 0b010_101_000_000_000,
        b'_' => 0b000_000_000_000_111,
        b'`' => 0b100_010_000_000_000,
        b'{' => 0b011_010_110_010_011,
        b'|' => 0b010_010_010_010_010,
        b'}' => 0b110_010_011_010_110,
        b'~' => 0b000_011_110_000_000,
        _ => 0b111_101_011_000_010,
    }
}
