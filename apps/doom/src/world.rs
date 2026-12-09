use crate::prelude::*;
use super::{
    sfx::{SfxBank, SfxId},
    wad::MapData,
};

pub const PLAYER_RADIUS: f32 = 16.0;
pub const PLAYER_HEIGHT: f32 = 56.0;
pub const EYE_HEIGHT: f32 = 41.0;
pub const MAX_STEP_HEIGHT: f32 = 24.0;
pub const ML_BLOCKING: u16 = 0x0001;

#[derive(Clone, Copy)]
pub struct SolidBody {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub radius: f32,
    pub height: f32,
}

#[derive(Clone, Copy)]
enum MoverKind {
    Door {
        top_h: f32,
        closed_h: f32,
        speed: f32,
        state: DoorPhase,
        stay_open: bool,
    },
    Lift {
        low_h: f32,
        high_h: f32,
        speed: f32,
        state: LiftPhase,
    },
    FloorRaise {
        target_h: f32,
        speed: f32,
    },
    CeilMove {
        target_h: f32,
        speed: f32,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum DoorPhase {
    Opening,
    OpenWait(f32),
    Closing,
}

#[derive(Clone, Copy, PartialEq)]
enum LiftPhase {
    Lowering,
    BottomWait(f32),
    Raising,
}

#[derive(Clone, Copy)]
struct SectorMover {
    sector: usize,
    kind: MoverKind,
}

#[derive(Clone, Copy, Default)]
pub struct MoveInput {
    pub forward: f32,
    pub strafe: f32,
    pub turn: f32,
    pub run: bool,
    pub use_pressed: bool,
    pub keys: [bool; 3], // [Blue, Yellow, Red]
}

pub enum WorldEvent {
    None,
    Message(&'static str),
    ExitLevel,
}

#[derive(Clone, Copy)]
pub struct Player {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub vz: f32,
    pub angle: f32,
    pub vx: f32,
    pub vy: f32,
    pub bob_phase: f32,
    pub eye_z: f32,
    pub sector: usize,
}

pub struct World {
    pub map: Arc<MapData>,
    /// Live `(floor_h, ceil_h)` per sector so `Arc<MapData>` stays immutable for Core 1
    pub sec_heights: Vec<(f32, f32)>,
    used_lines: Vec<bool>,
    pub player: Player,
    movers: Vec<SectorMover>,
    pub noclip: bool,
}

impl World {
    #[inline(never)]
    pub fn new(map: Arc<MapData>) -> Self {
        let (mut sx, mut sy, mut sang) = (0.0f32, 0.0f32, core::f32::consts::FRAC_PI_2);
        if let Some(p1) = map.things.iter().find(|t| t.thing_type == 1) {
            sx = p1.x;
            sy = p1.y;
            sang = p1.angle_deg.to_radians();
        } else if let Some(first) = map.things.first() {
            sx = first.x;
            sy = first.y;
            sang = first.angle_deg.to_radians();
        }

        let sec_heights: Vec<(f32, f32)> =
            map.sectors.iter().map(|s| (s.floor_h, s.ceil_h)).collect();
        let used_lines = vec![false; map.linedefs.len()];
        let sec = Self::find_sector_in(&map, sx, sy);
        let floor_z = sec_heights.get(sec).map(|h| h.0).unwrap_or(0.0);

        Self {
            map,
            sec_heights,
            used_lines,
            player: Player {
                x: sx,
                y: sy,
                z: floor_z,
                vz: 0.0,
                angle: sang,
                vx: 0.0,
                vy: 0.0,
                bob_phase: 0.0,
                eye_z: floor_z + EYE_HEIGHT,
                sector: sec,
            },
            movers: Vec::new(),
            noclip: false,
        }
    }

    pub fn find_sector_in(map: &MapData, px: f32, py: f32) -> usize {
        if map.nodes.is_empty() {
            return 0;
        }
        let mut child = (map.nodes.len() - 1) as u16;
        let mut guard = 0usize;
        while (child & 0x8000) == 0 && guard <= map.nodes.len() {
            let n = &map.nodes[child as usize];
            let cross = (px - n.x) * n.dy - (py - n.y) * n.dx;
            child = if cross >= 0.0 {
                n.right_child
            } else {
                n.left_child
            };
            guard += 1;
        }
        let ssec_idx = ((child & 0x7FFF) as usize).min(map.subsectors.len().saturating_sub(1));
        if let Some(ssec) = map.subsectors.get(ssec_idx) {
            if let Some(seg) = map.segs.get(ssec.first_seg) {
                let line = &map.linedefs[seg.linedef];
                let side_opt = if seg.direction == 0 {
                    line.right_side
                } else {
                    line.left_side
                };
                if let Some(side_idx) = side_opt.or(line.right_side).or(line.left_side) {
                    return map.sidedefs[side_idx].sector;
                }
            }
        }
        0
    }

    pub fn step(
        &mut self,
        input: MoveInput,
        solids: &[SolidBody],
        dt: f32,
        sfx: &SfxBank,
    ) -> WorldEvent {
        let dt = dt.clamp(0.001, 0.1);
        let mut event = WorldEvent::None;

        let turn_speed = if input.run { 2.8 } else { 2.1 };
        self.player.angle += input.turn * turn_speed * dt;
        if self.player.angle < 0.0 {
            self.player.angle += core::f32::consts::TAU;
        } else if self.player.angle >= core::f32::consts::TAU {
            self.player.angle -= core::f32::consts::TAU;
        }

        let move_accel = if input.run { 1450.0 } else { 920.0 };
        let (sin_a, cos_a) = self.player.angle.sin_cos();
        let wish_x = cos_a * input.forward + sin_a * input.strafe;
        let wish_y = sin_a * input.forward - cos_a * input.strafe;

        self.player.vx += wish_x * move_accel * dt;
        self.player.vy += wish_y * move_accel * dt;

        let friction = (0.032f32).powf(dt);
        self.player.vx *= friction;
        self.player.vy *= friction;
        if self.player.vx.abs() < 1.0 {
            self.player.vx = 0.0;
        }
        if self.player.vy.abs() < 1.0 {
            self.player.vy = 0.0;
        }

        let old_x = self.player.x;
        let old_y = self.player.y;
        self.move_with_slide(self.player.vx * dt, self.player.vy * dt, solids);
        self.check_walk_triggers(old_x, old_y, self.player.x, self.player.y, sfx);

        self.player.sector = Self::find_sector_in(&self.map, self.player.x, self.player.y);
        let cur_floor = self.current_support_floor(self.player.x, self.player.y);
        let cur_ceil = self
            .sec_heights
            .get(self.player.sector)
            .map(|h| h.1)
            .unwrap_or(cur_floor + 128.0);

        if self.player.z <= cur_floor + 0.5 {
            self.player.z = cur_floor;
            self.player.vz = 0.0;
        } else {
            self.player.vz -= 820.0 * dt;
            self.player.z += self.player.vz * dt;
            if self.player.z < cur_floor {
                self.player.z = cur_floor;
                self.player.vz = 0.0;
            }
        }
        if self.player.z + PLAYER_HEIGHT > cur_ceil {
            self.player.z = (cur_ceil - PLAYER_HEIGHT).max(cur_floor);
        }

        let speed = (self.player.vx * self.player.vx + self.player.vy * self.player.vy).sqrt();
        if speed > 15.0 && (self.player.z - cur_floor).abs() < 1.0 {
            self.player.bob_phase += dt * 10.5;
        }
        let bob_amp = (speed / 260.0).min(1.0) * 3.5;
        let bob = self.player.bob_phase.sin() * bob_amp;
        self.player.eye_z = (self.player.z + EYE_HEIGHT + bob).min(cur_ceil - 4.0);

        if input.use_pressed {
            event = self.try_use(input.keys, sfx);
        }

        self.update_movers(dt, sfx);
        event
    }

    fn current_support_floor(&self, px: f32, py: f32) -> f32 {
        let center_sec = Self::find_sector_in(&self.map, px, py);
        let mut best_floor = self.sec_heights.get(center_sec).map(|h| h.0).unwrap_or(0.0);

        if self.noclip {
            return best_floor;
        }

        let r2 = PLAYER_RADIUS * PLAYER_RADIUS;
        for line in &self.map.linedefs {
            let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
                continue;
            };
            let v1 = self.map.vertexes[line.v1];
            let v2 = self.map.vertexes[line.v2];
            if dist_sq_point_segment(px, py, v1.x, v1.y, v2.x, v2.y) < r2 {
                let f1 = self.sec_heights[self.map.sidedefs[rs].sector].0;
                let f2 = self.sec_heights[self.map.sidedefs[ls].sector].0;
                let high = f1.max(f2);
                if high <= self.player.z + MAX_STEP_HEIGHT && high > best_floor {
                    best_floor = high;
                }
            }
        }
        best_floor
    }

    fn move_with_slide(&mut self, dx: f32, dy: f32, solids: &[SolidBody]) {
        if self.noclip {
            self.player.x += dx;
            self.player.y += dy;
            return;
        }
        let steps = (((dx.abs().max(dy.abs())) / 8.0).ceil() as usize).clamp(1, 4);
        let sx = dx / (steps as f32);
        let sy = dy / (steps as f32);

        for _ in 0..steps {
            let mut nx = self.player.x + sx;
            let mut ny = self.player.y + sy;

            for _iter in 0..3 {
                let mut pushed = false;

                // Push out from solid world actors (barrels, candlesticks, lamps, live monsters)
                for s in solids {
                    if self.player.z + PLAYER_HEIGHT <= s.z || s.z + s.height <= self.player.z {
                        continue;
                    }
                    let min_r = PLAYER_RADIUS + s.radius;
                    let ddx = nx - s.x;
                    let ddy = ny - s.y;
                    let d2 = ddx * ddx + ddy * ddy;
                    if d2 < min_r * min_r {
                        let d = d2.sqrt();
                        let (push_nx, push_ny) = if d > 0.001 {
                            (ddx / d, ddy / d)
                        } else {
                            (1.0, 0.0)
                        };
                        let pen = min_r - d + 0.05;
                        nx += push_nx * pen;
                        ny += push_ny * pen;
                        let vn = self.player.vx * push_nx + self.player.vy * push_ny;
                        if vn < 0.0 {
                            self.player.vx -= push_nx * vn;
                            self.player.vy -= push_ny * vn;
                        }
                        pushed = true;
                    }
                }

                for line in &self.map.linedefs {
                    if !self.is_line_blocking(line) {
                        continue;
                    }
                    let v1 = self.map.vertexes[line.v1];
                    let v2 = self.map.vertexes[line.v2];
                    let (cx, cy, d2) = closest_point_on_segment(nx, ny, v1.x, v1.y, v2.x, v2.y);
                    if d2 < PLAYER_RADIUS * PLAYER_RADIUS {
                        let d = d2.sqrt();
                        let (push_nx, push_ny) = if d > 0.001 {
                            ((nx - cx) / d, (ny - cy) / d)
                        } else {
                            let lx = v2.x - v1.x;
                            let ly = v2.y - v1.y;
                            let ll = (lx * lx + ly * ly).sqrt().max(0.001);
                            (ly / ll, -lx / ll)
                        };
                        let pen = PLAYER_RADIUS - d + 0.05;
                        nx += push_nx * pen;
                        ny += push_ny * pen;
                        let vn = self.player.vx * push_nx + self.player.vy * push_ny;
                        if vn < 0.0 {
                            self.player.vx -= push_nx * vn;
                            self.player.vy -= push_ny * vn;
                        }
                        pushed = true;
                    }
                }
                if !pushed {
                    break;
                }
            }
            self.player.x = nx;
            self.player.y = ny;
        }
    }

    fn is_line_blocking(&self, line: &super::wad::Linedef) -> bool {
        if (line.flags & ML_BLOCKING) != 0 {
            return true;
        }
        let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
            return true;
        };
        let s1 = self.sec_heights[self.map.sidedefs[rs].sector];
        let s2 = self.sec_heights[self.map.sidedefs[ls].sector];
        let open_bottom = s1.0.max(s2.0);
        let open_top = s1.1.min(s2.1);

        if open_top - open_bottom < PLAYER_HEIGHT {
            return true;
        }
        if open_bottom - self.player.z > MAX_STEP_HEIGHT {
            return true;
        }
        false
    }

    fn is_manual_special(sp: u16) -> bool {
        matches!(
            sp,
            1 | 11
                | 14
                | 15
                | 18
                | 20
                | 21
                | 23
                | 26..=29
                | 31..=34
                | 41..=43
                | 45
                | 49..=51
                | 55
                | 60..=71
                | 99
                | 101..=103
                | 111..=118
                | 122
                | 123
                | 131..=138
        )
    }

    fn is_walk_special(sp: u16) -> bool {
        matches!(
            sp,
            2..=5
                | 10
                | 16
                | 19
                | 22
                | 36..=38
                | 40
                | 52
                | 58
                | 59
                | 75
                | 76
                | 82
                | 83
                | 86
                | 88
                | 90
                | 91
                | 98
                | 105..=110
                | 119..=121
                | 124
                | 128..=130
        )
    }

    fn try_use(&mut self, keys: [bool; 3], sfx: &SfxBank) -> WorldEvent {
        let reach = 68.0;
        let (sin_a, cos_a) = self.player.angle.sin_cos();
        let p0x = self.player.x;
        let p0y = self.player.y;
        let p1x = p0x + cos_a * reach;
        let p1y = p0y + sin_a * reach;

        let mut hits: Vec<(f32, usize)> = Vec::new();
        for (idx, line) in self.map.linedefs.iter().enumerate() {
            let v1 = self.map.vertexes[line.v1];
            let v2 = self.map.vertexes[line.v2];
            if let Some(t) = segment_intersect_t(p0x, p0y, p1x, p1y, v1.x, v1.y, v2.x, v2.y) {
                hits.push((t, idx));
            }
        }
        hits.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(core::cmp::Ordering::Equal));

        for (_t, idx) in hits {
            let line = self.map.linedefs[idx];
            if Self::is_manual_special(line.special) && !self.used_lines[idx] {
                let ev = self.activate_special(idx, true, keys, sfx);
                if !matches!(ev, WorldEvent::None) {
                    return ev;
                }
            }
            // Match classic Doom `PTR_UseTraverse`: pass through open 2-sided portals
            // (recessed switch niches, steps, railings, walkover triggers) and stop only on solid walls.
            let blocks_use = match (line.right_side, line.left_side) {
                (Some(rs), Some(ls)) => {
                    let s1 = self.sec_heights[self.map.sidedefs[rs].sector];
                    let s2 = self.sec_heights[self.map.sidedefs[ls].sector];
                    s1.1.min(s2.1) <= s1.0.max(s2.0)
                }
                _ => true,
            };
            if blocks_use {
                sfx.play_2d(SfxId::Oof, 195);
                break;
            }
        }
        WorldEvent::None
    }

    fn check_walk_triggers(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, sfx: &SfxBank) {
        if (x1 - x0).abs() + (y1 - y0).abs() < 0.01 {
            return;
        }
        for idx in 0..self.map.linedefs.len() {
            if self.used_lines[idx] {
                continue;
            }
            let line = self.map.linedefs[idx];
            if !Self::is_walk_special(line.special) {
                continue;
            }
            let v1 = self.map.vertexes[line.v1];
            let v2 = self.map.vertexes[line.v2];
            if segment_intersect_t(x0, y0, x1, y1, v1.x, v1.y, v2.x, v2.y).is_some() {
                let _ = self.activate_special(idx, false, [true; 3], sfx);
            }
        }
    }

    fn sector_sound_pos(&self, sec: usize) -> (f32, f32) {
        for line in &self.map.linedefs {
            let r_match = line
                .right_side
                .map(|s| self.map.sidedefs[s].sector == sec)
                .unwrap_or(false);
            let l_match = line
                .left_side
                .map(|s| self.map.sidedefs[s].sector == sec)
                .unwrap_or(false);
            if r_match || l_match {
                let v1 = self.map.vertexes[line.v1];
                let v2 = self.map.vertexes[line.v2];
                return ((v1.x + v2.x) * 0.5, (v1.y + v2.y) * 0.5);
            }
        }
        (self.player.x, self.player.y)
    }

    fn tagged_sectors(&self, tag: u16) -> Vec<usize> {
        if tag == 0 {
            return Vec::new();
        }
        self.map
            .sectors
            .iter()
            .enumerate()
            .filter(|(_, s)| s.tag == tag)
            .map(|(i, _)| i)
            .collect()
    }

    fn activate_special(
        &mut self,
        line_idx: usize,
        manual_use: bool,
        keys: [bool; 3],
        sfx: &SfxBank,
    ) -> WorldEvent {
        let line = self.map.linedefs[line_idx];
        let sp = line.special;
        if manual_use != Self::is_manual_special(sp) {
            return WorldEvent::None;
        }

        match sp {
            // Level exit switches (`11, 51`) & walkover exits (`52, 124`)
            11 | 51 | 52 | 124 => {
                sfx.play_2d(SfxId::SwitchExit, 245);
                return WorldEvent::ExitLevel;
            }

            // Local manual doors (`DR`/`D1`, normal & Doom II blaze, keycard & unlocked)
            1 | 26 | 27 | 28 | 31 | 32 | 33 | 34 | 117 | 118 => {
                match sp {
                    26 | 32 if !keys[0] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A BLUE KEY");
                    }
                    27 | 34 if !keys[1] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A YELLOW KEY");
                    }
                    28 | 33 if !keys[2] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A RED KEY");
                    }
                    _ => {}
                }
                let sec_opt = match (line.left_side, line.right_side) {
                    (Some(ls), Some(rs)) => {
                        let l_sec = self.map.sidedefs[ls].sector;
                        let r_sec = self.map.sidedefs[rs].sector;
                        let (lf, lc) = self.sec_heights[l_sec];
                        let (rf, rc) = self.sec_heights[r_sec];
                        if self.player.sector == l_sec && (rc - rf) < (lc - lf) {
                            Some(r_sec)
                        } else {
                            Some(l_sec)
                        }
                    }
                    (Some(ls), None) => Some(self.map.sidedefs[ls].sector),
                    _ => None,
                };
                if let Some(sec) = sec_opt {
                    let stay = matches!(sp, 31..=34 | 118);
                    let fast = matches!(sp, 117 | 118);
                    self.trigger_door(sec, stay, if fast { 240.0 } else { 80.0 }, sfx);
                    if stay {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("DOOR");
                }
            }

            // Doom II locked blaze switch doors (`99, 133..=137`)
            99 | 133..=137 => {
                match sp {
                    99 | 133 if !keys[0] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A BLUE KEY");
                    }
                    136 | 137 if !keys[1] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A YELLOW KEY");
                    }
                    134 | 135 if !keys[2] => {
                        sfx.play_2d(SfxId::Oof, 210);
                        return WorldEvent::Message("YOU NEED A RED KEY");
                    }
                    _ => {}
                }
                let secs = self.tagged_sectors(line.tag);
                if !secs.is_empty() {
                    sfx.play_2d(SfxId::SwitchOn, 215);
                    for s in secs {
                        self.trigger_door(s, true, 240.0, sfx);
                    }
                    if matches!(sp, 133 | 135 | 137) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("SWITCH");
                }
            }

            // Remote switch & walkover open doors (standard & Doom II blaze `105,106,108,109,111,112,114,115`)
            2 | 4 | 29 | 61 | 63 | 86 | 90 | 103 | 105 | 106 | 108 | 109 | 111 | 112 | 114
            | 115 => {
                let secs = self.tagged_sectors(line.tag);
                if !secs.is_empty() {
                    if manual_use {
                        sfx.play_2d(SfxId::SwitchOn, 215);
                    }
                    let stay = matches!(sp, 2 | 61 | 86 | 103 | 106 | 109 | 112 | 115);
                    let fast = matches!(sp, 105..=115);
                    for s in secs {
                        self.trigger_door(s, stay, if fast { 240.0 } else { 90.0 }, sfx);
                    }
                    if matches!(sp, 2 | 4 | 29 | 103 | 108 | 109 | 111 | 112) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("SWITCH");
                }
            }

            // Remote door close (`3, 16, 42, 50, 75, 76, 107, 110, 113, 116`) & ceiling lower (`41, 43, 49`)
            3 | 16 | 41..=43 | 49 | 50 | 75 | 76 | 107 | 110 | 113 | 116 => {
                let secs = self.tagged_sectors(line.tag);
                if !secs.is_empty() {
                    if manual_use {
                        sfx.play_2d(SfxId::SwitchOn, 215);
                    }
                    let fast = matches!(sp, 107 | 110 | 113 | 116);
                    for s in secs {
                        let floor_h = self.sec_heights[s].0;
                        let target = if sp == 49 { floor_h + 8.0 } else { floor_h };
                        self.trigger_ceil_move(s, target, if fast { 240.0 } else { 90.0 }, sfx);
                    }
                    if matches!(sp, 3 | 16 | 41 | 49 | 50 | 110 | 113) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("SWITCH");
                }
            }

            // Lifts / Plat down-wait-up (`10, 21, 62, 88, 120..=123`)
            10 | 21 | 62 | 88 | 120..=123 => {
                let mut secs = self.tagged_sectors(line.tag);
                if secs.is_empty() {
                    if let Some(ls) = line.left_side {
                        secs.push(self.map.sidedefs[ls].sector);
                    }
                }
                if !secs.is_empty() {
                    if manual_use {
                        sfx.play_2d(SfxId::SwitchOn, 215);
                    }
                    let fast = matches!(sp, 120..=123);
                    for s in secs {
                        self.trigger_lift(s, if fast { 280.0 } else { 140.0 }, sfx);
                    }
                    if matches!(sp, 10 | 21 | 121 | 122) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("LIFT");
                }
            }

            // Floor lower (`19, 23, 36..=38, 45, 60, 70, 71, 82, 83, 98, 102`)
            19 | 23 | 36..=38 | 45 | 60 | 70 | 71 | 82 | 83 | 98 | 102 => {
                let secs = self.tagged_sectors(line.tag);
                if !secs.is_empty() {
                    if manual_use {
                        sfx.play_2d(SfxId::SwitchOn, 215);
                    }
                    let highest_mode = matches!(sp, 19 | 36 | 45 | 70 | 71 | 83 | 98 | 102);
                    let fast = matches!(sp, 36 | 70 | 71 | 98);
                    for s in secs {
                        let mut target = if highest_mode {
                            self.highest_neighbor_floor_below(s)
                        } else {
                            self.lowest_neighbor_floor(s)
                        };
                        if matches!(sp, 36 | 70 | 71 | 98) && target > self.lowest_neighbor_floor(s)
                        {
                            target = self.highest_neighbor_floor(s) + 8.0;
                            if target >= self.sec_heights[s].0 {
                                target = self.lowest_neighbor_floor(s);
                            }
                        }
                        self.trigger_floor_lower(s, target, if fast { 160.0 } else { 70.0 }, sfx);
                    }
                    if matches!(sp, 19 | 23 | 36..=38 | 71 | 102) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("MECHANISM");
                }
            }

            // Floor & ceiling raise (`5, 14, 15, 18, 20, 22, 40, 55, 58, 59, 64..=69, 91, 101, 119, 128..=132`)
            5 | 14 | 15 | 18 | 20 | 22 | 40 | 55 | 58 | 59 | 64..=69 | 91 | 101 | 119
            | 128..=132 => {
                let secs = self.tagged_sectors(line.tag);
                if !secs.is_empty() {
                    if manual_use {
                        sfx.play_2d(SfxId::SwitchOn, 215);
                    }
                    if sp == 40 {
                        for s in secs {
                            let target = self.highest_neighbor_ceil(s);
                            self.trigger_ceil_move(s, target, 70.0, sfx);
                        }
                    } else {
                        let fast = matches!(sp, 129..=132);
                        for s in secs {
                            let cur = self.sec_heights[s].0;
                            let target = match sp {
                                14 | 66 => cur + 32.0,
                                15 | 58 | 59 | 67 => cur + 24.0,
                                5 | 64 | 91 | 101 => self.lowest_neighbor_ceil(s) + 4.0,
                                55 | 65 => self.lowest_neighbor_ceil(s) - 4.0,
                                _ => self.next_higher_neighbor_floor(s),
                            };
                            self.trigger_floor_raise(
                                s,
                                target,
                                if fast { 160.0 } else { 70.0 },
                                sfx,
                            );
                        }
                    }
                    if matches!(
                        sp,
                        5 | 14 | 15 | 18 | 20 | 22 | 40 | 55 | 58 | 59 | 101 | 119 | 128 | 129
                            | 131
                    ) {
                        self.used_lines[line_idx] = true;
                    }
                    return WorldEvent::Message("MECHANISM");
                }
            }

            // Light switches (`138`)
            138 => {
                sfx.play_2d(SfxId::SwitchOn, 215);
                return WorldEvent::Message("SWITCH");
            }

            _ => {}
        }
        WorldEvent::None
    }

    fn lowest_neighbor_floor(&self, sec: usize) -> f32 {
        let mut low = self.sec_heights[sec].0;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                if s1 == sec {
                    low = low.min(self.sec_heights[s2].0);
                } else if s2 == sec {
                    low = low.min(self.sec_heights[s1].0);
                }
            }
        }
        low
    }

    fn highest_neighbor_floor(&self, sec: usize) -> f32 {
        let mut best: Option<f32> = None;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                let other = if s1 == sec && s2 != sec {
                    Some(s2)
                } else if s2 == sec && s1 != sec {
                    Some(s1)
                } else {
                    None
                };
                if let Some(o) = other {
                    let fh = self.sec_heights[o].0;
                    best = Some(best.map_or(fh, |b| b.max(fh)));
                }
            }
        }
        best.unwrap_or(self.sec_heights[sec].0)
    }

    fn highest_neighbor_floor_below(&self, sec: usize) -> f32 {
        let cur = self.sec_heights[sec].0;
        let mut best: Option<f32> = None;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                let other = if s1 == sec && s2 != sec {
                    Some(s2)
                } else if s2 == sec && s1 != sec {
                    Some(s1)
                } else {
                    None
                };
                if let Some(o) = other {
                    let fh = self.sec_heights[o].0;
                    if fh < cur {
                        best = Some(best.map_or(fh, |b| b.max(fh)));
                    }
                }
            }
        }
        best.unwrap_or_else(|| self.lowest_neighbor_floor(sec))
    }

    fn next_higher_neighbor_floor(&self, sec: usize) -> f32 {
        let cur = self.sec_heights[sec].0;
        let mut best: Option<f32> = None;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                let other = if s1 == sec && s2 != sec {
                    Some(s2)
                } else if s2 == sec && s1 != sec {
                    Some(s1)
                } else {
                    None
                };
                if let Some(o) = other {
                    let fh = self.sec_heights[o].0;
                    if fh > cur {
                        best = Some(best.map_or(fh, |b| b.min(fh)));
                    }
                }
            }
        }
        best.unwrap_or(cur)
    }

    fn highest_neighbor_ceil(&self, sec: usize) -> f32 {
        let mut best = self.sec_heights[sec].1;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                if s1 == sec {
                    best = best.max(self.sec_heights[s2].1);
                } else if s2 == sec {
                    best = best.max(self.sec_heights[s1].1);
                }
            }
        }
        best
    }

    fn lowest_neighbor_ceil(&self, sec: usize) -> f32 {
        let floor_h = self.sec_heights[sec].0;
        let mut best: Option<f32> = None;
        for line in &self.map.linedefs {
            if let (Some(rs), Some(ls)) = (line.right_side, line.left_side) {
                let s1 = self.map.sidedefs[rs].sector;
                let s2 = self.map.sidedefs[ls].sector;
                let other = if s1 == sec && s2 != sec {
                    Some(s2)
                } else if s2 == sec && s1 != sec {
                    Some(s1)
                } else {
                    None
                };
                if let Some(o) = other {
                    let ch = self.sec_heights[o].1;
                    if ch > floor_h + 4.0 {
                        best = Some(best.map_or(ch, |b| b.min(ch)));
                    }
                }
            }
        }
        best.unwrap_or(floor_h + 128.0) - 4.0
    }

    fn trigger_door(&mut self, sec: usize, stay_open: bool, speed: f32, sfx: &SfxBank) {
        let (sx, sy) = self.sector_sound_pos(sec);
        if let Some(existing) = self.movers.iter_mut().find(|m| m.sector == sec) {
            if let MoverKind::Door {
                state,
                stay_open: st,
                ..
            } = &mut existing.kind
            {
                if !*st {
                    match *state {
                        DoorPhase::Closing => {
                            *state = DoorPhase::Opening;
                            sfx.play_3d(SfxId::DoorOpen, sx, sy, &self.player);
                        }
                        DoorPhase::OpenWait(_) => {
                            *state = DoorPhase::Closing;
                            sfx.play_3d(SfxId::DoorClose, sx, sy, &self.player);
                        }
                        DoorPhase::Opening => {}
                    }
                }
            }
            return;
        }
        let closed_h = self.sec_heights[sec].0;
        let top_h = self.lowest_neighbor_ceil(sec).max(closed_h + 64.0);
        sfx.play_3d(SfxId::DoorOpen, sx, sy, &self.player);
        self.movers.push(SectorMover {
            sector: sec,
            kind: MoverKind::Door {
                top_h,
                closed_h,
                speed,
                state: DoorPhase::Opening,
                stay_open,
            },
        });
    }

    fn trigger_lift(&mut self, sec: usize, speed: f32, sfx: &SfxBank) {
        if self.movers.iter().any(|m| m.sector == sec) {
            return;
        }
        let high_h = self.sec_heights[sec].0;
        let low_h = self.lowest_neighbor_floor(sec);
        if (high_h - low_h).abs() < 1.0 {
            return;
        }
        let (sx, sy) = self.sector_sound_pos(sec);
        sfx.play_3d(SfxId::LiftStart, sx, sy, &self.player);
        self.movers.push(SectorMover {
            sector: sec,
            kind: MoverKind::Lift {
                low_h,
                high_h,
                speed,
                state: LiftPhase::Lowering,
            },
        });
    }

    fn trigger_floor_lower(&mut self, sec: usize, target_h: f32, speed: f32, sfx: &SfxBank) {
        if self.movers.iter().any(|m| m.sector == sec) {
            return;
        }
        let cur_h = self.sec_heights[sec].0;
        if target_h >= cur_h {
            return;
        }
        let (sx, sy) = self.sector_sound_pos(sec);
        sfx.play_3d(SfxId::LiftStart, sx, sy, &self.player);
        self.movers.push(SectorMover {
            sector: sec,
            kind: MoverKind::Lift {
                low_h: target_h,
                high_h: target_h,
                speed,
                state: LiftPhase::Lowering,
            },
        });
    }

    fn trigger_floor_raise(&mut self, sec: usize, target_h: f32, speed: f32, sfx: &SfxBank) {
        if self.movers.iter().any(|m| m.sector == sec) {
            return;
        }
        let cur_h = self.sec_heights[sec].0;
        if target_h <= cur_h {
            return;
        }
        let (sx, sy) = self.sector_sound_pos(sec);
        sfx.play_3d(SfxId::LiftStart, sx, sy, &self.player);
        self.movers.push(SectorMover {
            sector: sec,
            kind: MoverKind::FloorRaise { target_h, speed },
        });
    }

    fn trigger_ceil_move(&mut self, sec: usize, target_h: f32, speed: f32, sfx: &SfxBank) {
        self.movers.retain(|m| m.sector != sec);
        if (self.sec_heights[sec].1 - target_h).abs() < 0.5 {
            return;
        }
        let (sx, sy) = self.sector_sound_pos(sec);
        let snd = if target_h < self.sec_heights[sec].1 {
            SfxId::DoorClose
        } else {
            SfxId::DoorOpen
        };
        sfx.play_3d(snd, sx, sy, &self.player);
        self.movers.push(SectorMover {
            sector: sec,
            kind: MoverKind::CeilMove { target_h, speed },
        });
    }

    fn update_movers(&mut self, dt: f32, sfx: &SfxBank) {
        let mut i = 0;
        while i < self.movers.len() {
            let sec = self.movers[i].sector;
            let (sx, sy) = self.sector_sound_pos(sec);
            let mut finished = false;
            let mut emit_sfx: Option<SfxId> = None;

            match &mut self.movers[i].kind {
                MoverKind::Door {
                    top_h,
                    closed_h,
                    speed,
                    state,
                    stay_open,
                } => {
                    let (floor_h, ceil_h) = &mut self.sec_heights[sec];
                    match state {
                        DoorPhase::Opening => {
                            *ceil_h += *speed * dt;
                            if *ceil_h >= *top_h {
                                *ceil_h = *top_h;
                                if *stay_open {
                                    finished = true;
                                } else {
                                    *state = DoorPhase::OpenWait(4.0);
                                }
                            }
                        }
                        DoorPhase::OpenWait(rem) => {
                            *rem -= dt;
                            if *rem <= 0.0 {
                                *state = DoorPhase::Closing;
                                emit_sfx = Some(SfxId::DoorClose);
                            }
                        }
                        DoorPhase::Closing => {
                            if self.player.sector == sec
                                && *ceil_h - *floor_h <= PLAYER_HEIGHT + 4.0
                            {
                                *state = DoorPhase::Opening;
                                emit_sfx = Some(SfxId::DoorOpen);
                            } else {
                                *ceil_h -= *speed * dt;
                                if *ceil_h <= *closed_h {
                                    *ceil_h = *closed_h;
                                    finished = true;
                                }
                            }
                        }
                    }
                }
                MoverKind::Lift {
                    low_h,
                    high_h,
                    speed,
                    state,
                } => {
                    let (floor_h, _ceil_h) = &mut self.sec_heights[sec];
                    match state {
                        LiftPhase::Lowering => {
                            *floor_h -= *speed * dt;
                            if *floor_h <= *low_h {
                                *floor_h = *low_h;
                                emit_sfx = Some(SfxId::LiftStop);
                                if (*high_h - *low_h).abs() < 0.5 {
                                    finished = true;
                                } else {
                                    *state = LiftPhase::BottomWait(3.0);
                                }
                            }
                        }
                        LiftPhase::BottomWait(rem) => {
                            *rem -= dt;
                            if *rem <= 0.0 {
                                *state = LiftPhase::Raising;
                                emit_sfx = Some(SfxId::LiftStart);
                            }
                        }
                        LiftPhase::Raising => {
                            *floor_h += *speed * dt;
                            if self.player.sector == sec && self.player.z < *floor_h {
                                self.player.z = *floor_h;
                            }
                            if *floor_h >= *high_h {
                                *floor_h = *high_h;
                                emit_sfx = Some(SfxId::LiftStop);
                                finished = true;
                            }
                        }
                    }
                }
                MoverKind::FloorRaise { target_h, speed } => {
                    let (floor_h, ceil_h) = &mut self.sec_heights[sec];
                    let limit = (*target_h).min(*ceil_h);
                    *floor_h += *speed * dt;
                    if self.player.sector == sec && self.player.z < *floor_h {
                        self.player.z = *floor_h;
                    }
                    if *floor_h >= limit {
                        *floor_h = limit;
                        emit_sfx = Some(SfxId::LiftStop);
                        finished = true;
                    }
                }
                MoverKind::CeilMove { target_h, speed } => {
                    let (floor_h, ceil_h) = &mut self.sec_heights[sec];
                    if *ceil_h < *target_h {
                        *ceil_h = (*ceil_h + *speed * dt).min(*target_h);
                        if (*ceil_h - *target_h).abs() < 0.1 {
                            finished = true;
                        }
                    } else if self.player.sector != sec || *ceil_h - *floor_h > PLAYER_HEIGHT + 4.0
                    {
                        *ceil_h = (*ceil_h - *speed * dt).max(*target_h);
                        if (*ceil_h - *target_h).abs() < 0.1 {
                            finished = true;
                        }
                    }
                }
            }

            if let Some(snd) = emit_sfx {
                sfx.play_3d(snd, sx, sy, &self.player);
            }

            if finished {
                self.movers.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    pub fn write_save(&self, out: &mut Vec<u8>) {
        let put_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        let put_f32 = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());

        put_f32(out, self.player.x);
        put_f32(out, self.player.y);
        put_f32(out, self.player.z);
        put_f32(out, self.player.vz);
        put_f32(out, self.player.angle);
        put_f32(out, self.player.vx);
        put_f32(out, self.player.vy);
        put_f32(out, self.player.bob_phase);
        put_f32(out, self.player.eye_z);
        put_u32(out, self.player.sector as u32);
        out.push(self.noclip as u8);

        put_u32(out, self.sec_heights.len() as u32);
        for &(fh, ch) in &self.sec_heights {
            put_f32(out, fh);
            put_f32(out, ch);
        }

        put_u32(out, self.used_lines.len() as u32);
        for &u in &self.used_lines {
            out.push(u as u8);
        }

        put_u32(out, self.movers.len() as u32);
        for m in &self.movers {
            put_u32(out, m.sector as u32);
            match m.kind {
                MoverKind::Door {
                    top_h,
                    closed_h,
                    speed,
                    state,
                    stay_open,
                } => {
                    out.push(0);
                    put_f32(out, top_h);
                    put_f32(out, closed_h);
                    put_f32(out, speed);
                    out.push(stay_open as u8);
                    match state {
                        DoorPhase::Opening => {
                            out.push(0);
                            put_f32(out, 0.0);
                        }
                        DoorPhase::OpenWait(t) => {
                            out.push(1);
                            put_f32(out, t);
                        }
                        DoorPhase::Closing => {
                            out.push(2);
                            put_f32(out, 0.0);
                        }
                    }
                }
                MoverKind::Lift {
                    low_h,
                    high_h,
                    speed,
                    state,
                } => {
                    out.push(1);
                    put_f32(out, low_h);
                    put_f32(out, high_h);
                    put_f32(out, speed);
                    match state {
                        LiftPhase::Lowering => {
                            out.push(0);
                            put_f32(out, 0.0);
                        }
                        LiftPhase::BottomWait(t) => {
                            out.push(1);
                            put_f32(out, t);
                        }
                        LiftPhase::Raising => {
                            out.push(2);
                            put_f32(out, 0.0);
                        }
                    }
                }
                MoverKind::FloorRaise { target_h, speed } => {
                    out.push(2);
                    put_f32(out, target_h);
                    put_f32(out, speed);
                }
                MoverKind::CeilMove { target_h, speed } => {
                    out.push(3);
                    put_f32(out, target_h);
                    put_f32(out, speed);
                }
            }
        }
    }

    pub fn apply_save(&mut self, cur: &mut &[u8]) -> bool {
        fn take_u8(c: &mut &[u8]) -> Option<u8> {
            let (&b, rest) = c.split_first()?;
            *c = rest;
            Some(b)
        }
        fn take_u32(c: &mut &[u8]) -> Option<u32> {
            if c.len() < 4 {
                return None;
            }
            let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            *c = &c[4..];
            Some(v)
        }
        fn take_f32(c: &mut &[u8]) -> Option<f32> {
            Some(f32::from_bits(take_u32(c)?))
        }

        let px = match take_f32(cur) {
            Some(v) => v,
            None => return false,
        };
        let (Some(py), Some(pz), Some(pvz), Some(pang), Some(pvx), Some(pvy), Some(pbob), Some(peye), Some(psec), Some(noclip_b)) = (
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_f32(cur),
            take_u32(cur),
            take_u8(cur),
        ) else {
            return false;
        };

        let Some(sec_len) = take_u32(cur) else {
            return false;
        };
        if (sec_len as usize) != self.sec_heights.len() {
            return false;
        }
        let mut new_heights = Vec::with_capacity(sec_len as usize);
        for _ in 0..sec_len {
            let (Some(fh), Some(ch)) = (take_f32(cur), take_f32(cur)) else {
                return false;
            };
            new_heights.push((fh, ch));
        }

        let Some(lines_len) = take_u32(cur) else {
            return false;
        };
        if (lines_len as usize) != self.used_lines.len() {
            return false;
        }
        let mut new_used = Vec::with_capacity(lines_len as usize);
        for _ in 0..lines_len {
            let Some(u) = take_u8(cur) else {
                return false;
            };
            new_used.push(u != 0);
        }

        let Some(mov_len) = take_u32(cur) else {
            return false;
        };
        if mov_len > 4096 {
            return false;
        }
        let mut new_movers = Vec::with_capacity(mov_len as usize);
        for _ in 0..mov_len {
            let (Some(sec), Some(ktag)) = (take_u32(cur), take_u8(cur)) else {
                return false;
            };
            let sec = (sec as usize).min(new_heights.len().saturating_sub(1));
            let kind = match ktag {
                0 => {
                    let (Some(top_h), Some(closed_h), Some(speed), Some(stay_b), Some(st), Some(rem)) = (
                        take_f32(cur),
                        take_f32(cur),
                        take_f32(cur),
                        take_u8(cur),
                        take_u8(cur),
                        take_f32(cur),
                    ) else {
                        return false;
                    };
                    let state = match st {
                        0 => DoorPhase::Opening,
                        1 => DoorPhase::OpenWait(rem),
                        _ => DoorPhase::Closing,
                    };
                    MoverKind::Door {
                        top_h,
                        closed_h,
                        speed,
                        state,
                        stay_open: stay_b != 0,
                    }
                }
                1 => {
                    let (Some(low_h), Some(high_h), Some(speed), Some(st), Some(rem)) = (
                        take_f32(cur),
                        take_f32(cur),
                        take_f32(cur),
                        take_u8(cur),
                        take_f32(cur),
                    ) else {
                        return false;
                    };
                    let state = match st {
                        0 => LiftPhase::Lowering,
                        1 => LiftPhase::BottomWait(rem),
                        _ => LiftPhase::Raising,
                    };
                    MoverKind::Lift {
                        low_h,
                        high_h,
                        speed,
                        state,
                    }
                }
                2 => {
                    let (Some(target_h), Some(speed)) = (take_f32(cur), take_f32(cur)) else {
                        return false;
                    };
                    MoverKind::FloorRaise { target_h, speed }
                }
                3 => {
                    let (Some(target_h), Some(speed)) = (take_f32(cur), take_f32(cur)) else {
                        return false;
                    };
                    MoverKind::CeilMove { target_h, speed }
                }
                _ => return false,
            };
            new_movers.push(SectorMover { sector: sec, kind });
        }

        self.player = Player {
            x: px,
            y: py,
            z: pz,
            vz: pvz,
            angle: pang,
            vx: pvx,
            vy: pvy,
            bob_phase: pbob,
            eye_z: peye,
            sector: (psec as usize).min(new_heights.len().saturating_sub(1)),
        };
        self.noclip = noclip_b != 0;
        self.sec_heights = new_heights;
        self.used_lines = new_used;
        self.movers = new_movers;
        true
    }
}

#[inline]
fn closest_point_on_segment(
    px: f32,
    py: f32,
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
) -> (f32, f32, f32) {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-6 {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    let dx = px - cx;
    let dy = py - cy;
    (cx, cy, dx * dx + dy * dy)
}

#[inline]
fn dist_sq_point_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    closest_point_on_segment(px, py, ax, ay, bx, by).2
}

#[inline]
fn segment_intersect_t(
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    cx: f32,
    cy: f32,
    dx: f32,
    dy: f32,
) -> Option<f32> {
    let rx = bx - ax;
    let ry = by - ay;
    let sx = dx - cx;
    let sy = dy - cy;
    let denom = rx * sy - ry * sx;
    if denom.abs() < 1e-5 {
        return None;
    }
    let qpx = cx - ax;
    let qpy = cy - ay;
    let t = (qpx * sy - qpy * sx) / denom;
    let u = (qpx * ry - qpy * rx) / denom;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        Some(t)
    } else {
        None
    }
}
