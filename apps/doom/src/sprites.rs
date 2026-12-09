use crate::prelude::*;
use super::wad::{PsramBuf, WadArchive};
use cyberdeck_sdk::fs::File;

pub struct SpritePatch {
    pub width: u16,
    pub height: u16,
    pub left_ofs: i16,
    pub top_ofs: i16,
    /// Column-major palette indices: `pixels[x * height + y]`
    pub pixels: PsramBuf,
    /// Column-major 1-bit opacity mask: `opaque[x * stride + (y >> 3)] & (1 << (y & 7))`
    pub opaque: PsramBuf,
    pub mask_stride: usize,
}

impl SpritePatch {
    pub fn empty() -> Self {
        Self {
            width: 1,
            height: 1,
            left_ofs: 0,
            top_ofs: 0,
            pixels: PsramBuf::zeroed(1, 0),
            opaque: PsramBuf::zeroed(1, 0),
            mask_stride: 1,
        }
    }

    pub fn from_patch_bytes(pb: &[u8], mirror_x: bool) -> Option<Self> {
        if pb.len() < 8 {
            return None;
        }
        let w = u16::from_le_bytes([pb[0], pb[1]]) as usize;
        let h = u16::from_le_bytes([pb[2], pb[3]]) as usize;
        let left_ofs = i16::from_le_bytes([pb[4], pb[5]]);
        let top_ofs = i16::from_le_bytes([pb[6], pb[7]]);
        if w == 0 || h == 0 || w > 512 || h > 512 || pb.len() < 8 + w * 4 {
            return None;
        }

        let mask_stride = (h + 7) >> 3;
        let mut pixels = PsramBuf::zeroed(w * h, 0);
        let mut opaque = PsramBuf::zeroed(w * mask_stride, 0);

        for src_x in 0..w {
            let dst_x = if mirror_x { w - 1 - src_x } else { src_x };
            let col_ofs = i32::from_le_bytes([
                pb[8 + src_x * 4],
                pb[9 + src_x * 4],
                pb[10 + src_x * 4],
                pb[11 + src_x * 4],
            ])
            .max(0) as usize;

            let mut cursor = col_ofs;
            let px_base = dst_x * h;
            let mk_base = dst_x * mask_stride;

            while cursor < pb.len() {
                let topdelta = pb[cursor];
                if topdelta == 0xFF {
                    break;
                }
                if cursor + 4 > pb.len() {
                    break;
                }
                let len = pb[cursor + 1] as usize;
                let data_start = cursor + 3;
                if data_start + len > pb.len() {
                    break;
                }
                for py in 0..len {
                    let y = (topdelta as usize) + py;
                    if y < h {
                        pixels[px_base + y] = pb[data_start + py];
                        opaque[mk_base + (y >> 3)] |= 1u8 << (y & 7);
                    }
                }
                cursor = data_start + len + 1;
            }
        }

        let final_left = if mirror_x {
            (w as i16) - left_ofs
        } else {
            left_ofs
        };

        Some(Self {
            width: w as u16,
            height: h as u16,
            left_ofs: final_left,
            top_ofs,
            pixels,
            opaque,
            mask_stride,
        })
    }

    pub fn procedural_box(w: u16, h: u16, cx: i16, cy: i16, fill: u8, border: u8) -> Self {
        let wu = w as usize;
        let hu = h as usize;
        let mask_stride = (hu + 7) >> 3;
        let mut pixels = PsramBuf::zeroed(wu * hu, fill);
        let mut opaque = PsramBuf::zeroed(wu * mask_stride, 0);
        for x in 0..wu {
            for y in 0..hu {
                let edge = x == 0 || x + 1 == wu || y == 0 || y + 1 == hu;
                pixels[x * hu + y] = if edge { border } else { fill };
                opaque[x * mask_stride + (y >> 3)] |= 1u8 << (y & 7);
            }
        }
        Self {
            width: w,
            height: h,
            left_ofs: cx,
            top_ofs: cy,
            pixels,
            opaque,
            mask_stride,
        }
    }

    #[inline]
    pub fn is_opaque(&self, x: usize, y: usize) -> bool {
        (self.opaque[x * self.mask_stride + (y >> 3)] & (1u8 << (y & 7))) != 0
    }

    #[inline]
    pub fn pixel(&self, x: usize, y: usize) -> u8 {
        self.pixels[x * (self.height as usize) + y]
    }
}

#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SpriteId {
    // First-person Weapons
    PungA = 0,
    PungB,
    PungC,
    PisgA,
    PisgB,
    PisgC,
    PisfA,
    ShtgA,
    ShtgB,
    ShtgC,
    ShtgD,
    ShtfA,
    ChggA,
    ChggB,
    ChgfA,
    ChgfB,

    // Zombieman (`POSS`)
    PossA,
    PossB,
    PossE,
    PossF,
    PossG,
    PossH,
    PossI,
    PossJ,
    PossK,
    PossL,

    // Shotgun Sergeant (`SPOS`)
    SposA,
    SposB,
    SposE,
    SposF,
    SposG,
    SposH,
    SposI,
    SposJ,
    SposK,
    SposL,

    // Imp (`TROO`)
    TrooA,
    TrooB,
    TrooE,
    TrooG,
    TrooH,
    TrooI,
    TrooJ,
    TrooK,
    TrooL,
    TrooM,

    // Demon / Pinky (`SARG`)
    SargA,
    SargB,
    SargE,
    SargG,
    SargH,
    SargI,
    SargJ,
    SargK,
    SargL,
    SargN,

    // Cacodemon (`HEAD`) & Baron (`BOSS`)
    HeadA,
    HeadC,
    HeadE,
    HeadG,
    HeadI,
    HeadL,
    BossA,
    BossE,
    BossH,
    BossI,
    BossK,
    BossO,

    // Projectiles & FX (`BAL1`, `PUFF`, `BLUD`)
    Bal1A,
    Bal1B,
    Bal1C,
    Bal1D,
    PuffA,
    PuffC,
    BludA,

    // Barrel (`BAR1`, `BEXP`)
    Bar1A,
    Bar1B,
    BexpA,
    BexpB,
    BexpC,
    BexpD,

    // Pickups & Keys
    KeyBlue,
    KeyYellow,
    KeyRed,
    StimA,
    MediA,
    Bon1A,
    Bon2A,
    SoulA,
    Arm1A,
    Arm2A,
    ClipA,
    AmmoA,
    ShelA,
    SboxA,
    BpakA,
    ShotA,
    MgunA,
    CsawA,

    // Decorations
    ColuA,
    TlmpA,
    CandA,
    CbraA,
    DeadMarine,

    Count,
}

impl SpriteId {
    #[inline]
    pub fn from_usize(v: usize) -> Option<Self> {
        if v < (Self::Count as usize) {
            Some(unsafe { core::mem::transmute::<usize, Self>(v) })
        } else {
            None
        }
    }
}

#[allow(dead_code)]
pub struct SpriteBank {
    pub world_sprites: Vec<SpritePatch>,
    pub stbar: Option<SpritePatch>,
    pub starms: Option<SpritePatch>,
    pub sttnum: [Option<SpritePatch>; 10],
    pub sttprcnt: Option<SpritePatch>,
    pub sttminus: Option<SpritePatch>,
    pub stysnum: [Option<SpritePatch>; 10],
    pub stgnum: [Option<SpritePatch>; 10],
    pub stkeys: [Option<SpritePatch>; 3],
    /// 42 Doomguy mugshot patches: 5 tiers * 8 states (`STFST*0..2, STFTL*, STFTR*, STFOUCH*, STFEVL*, STFKILL*`) + `40: STFGOD0`, `41: STFDEAD0`
    pub faces: Vec<Option<SpritePatch>>,
}

impl SpriteBank {
    #[inline(never)]
    pub fn load(wad: &WadArchive) -> Self {
        let mut file_opt = wad.open_wad_file();

        let load_ui = |f: &mut Option<File>, name: &[u8]| -> Option<SpritePatch> {
            let file = f.as_mut()?;
            let bytes = wad.read_lump_by_name(file, name)?;
            SpritePatch::from_patch_bytes(&bytes, false)
        };

        let stbar = load_ui(&mut file_opt, b"STBAR");
        let starms = load_ui(&mut file_opt, b"STARMS");
        let sttprcnt = load_ui(&mut file_opt, b"STTPRCNT");
        let sttminus = load_ui(&mut file_opt, b"STTMINUS");

        let mut sttnum: [Option<SpritePatch>; 10] = Default::default();
        let mut stysnum: [Option<SpritePatch>; 10] = Default::default();
        let mut stgnum: [Option<SpritePatch>; 10] = Default::default();
        for d in 0..10usize {
            let n1 = format!("STTNUM{}", d);
            let n2 = format!("STYSNUM{}", d);
            let n3 = format!("STGNUM{}", d);
            sttnum[d] = load_ui(&mut file_opt, n1.as_bytes());
            stysnum[d] = load_ui(&mut file_opt, n2.as_bytes());
            stgnum[d] = load_ui(&mut file_opt, n3.as_bytes());
        }

        let stkeys = [
            load_ui(&mut file_opt, b"STKEYS0"),
            load_ui(&mut file_opt, b"STKEYS1"),
            load_ui(&mut file_opt, b"STKEYS2"),
        ];
        let mut faces: Vec<Option<SpritePatch>> = Vec::with_capacity(42);
        for t in 0..5usize {
            faces.push(load_ui(&mut file_opt, format!("STFST{}0", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFST{}1", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFST{}2", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFTL{}0", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFTR{}0", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFOUCH{}", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFEVL{}", t).as_bytes()));
            faces.push(load_ui(&mut file_opt, format!("STFKILL{}", t).as_bytes()));
        }
        faces.push(load_ui(&mut file_opt, b"STFGOD0"));
        faces.push(load_ui(&mut file_opt, b"STFDEAD0"));

        let specs: &[(SpriteId, &[u8; 4], u8, (u16, u16, u8))] = &[
            (SpriteId::PungA, b"PUNG", b'A', (32, 36, 52)),
            (SpriteId::PungB, b"PUNG", b'B', (38, 48, 56)),
            (SpriteId::PungC, b"PUNG", b'C', (44, 56, 60)),
            (SpriteId::PisgA, b"PISG", b'A', (28, 46, 20)),
            (SpriteId::PisgB, b"PISG", b'B', (30, 52, 24)),
            (SpriteId::PisgC, b"PISG", b'C', (28, 48, 20)),
            (SpriteId::PisfA, b"PISF", b'A', (18, 18, 188)),
            (SpriteId::ShtgA, b"SHTG", b'A', (36, 54, 18)),
            (SpriteId::ShtgB, b"SHTG", b'B', (42, 60, 22)),
            (SpriteId::ShtgC, b"SHTG", b'C', (46, 64, 24)),
            (SpriteId::ShtgD, b"SHTG", b'D', (42, 60, 20)),
            (SpriteId::ShtfA, b"SHTF", b'A', (24, 22, 190)),
            (SpriteId::ChggA, b"CHGG", b'A', (48, 48, 22)),
            (SpriteId::ChggB, b"CHGG", b'B', (48, 50, 25)),
            (SpriteId::ChgfA, b"CHGF", b'A', (26, 20, 190)),
            (SpriteId::ChgfB, b"CHGF", b'B', (28, 22, 186)),
            // Zombieman
            (SpriteId::PossA, b"POSS", b'A', (24, 52, 144)),
            (SpriteId::PossB, b"POSS", b'B', (24, 52, 148)),
            (SpriteId::PossE, b"POSS", b'E', (26, 52, 152)),
            (SpriteId::PossF, b"POSS", b'F', (26, 52, 188)),
            (SpriteId::PossG, b"POSS", b'G', (26, 50, 118)),
            (SpriteId::PossH, b"POSS", b'H', (28, 44, 114)),
            (SpriteId::PossI, b"POSS", b'I', (30, 34, 110)),
            (SpriteId::PossJ, b"POSS", b'J', (32, 24, 108)),
            (SpriteId::PossK, b"POSS", b'K', (34, 16, 106)),
            (SpriteId::PossL, b"POSS", b'L', (36, 12, 104)),
            // Sergeant
            (SpriteId::SposA, b"SPOS", b'A', (24, 52, 18)),
            (SpriteId::SposB, b"SPOS", b'B', (24, 52, 22)),
            (SpriteId::SposE, b"SPOS", b'E', (26, 52, 26)),
            (SpriteId::SposF, b"SPOS", b'F', (26, 52, 188)),
            (SpriteId::SposG, b"SPOS", b'G', (26, 50, 118)),
            (SpriteId::SposH, b"SPOS", b'H', (28, 44, 114)),
            (SpriteId::SposI, b"SPOS", b'I', (30, 34, 110)),
            (SpriteId::SposJ, b"SPOS", b'J', (32, 24, 108)),
            (SpriteId::SposK, b"SPOS", b'K', (34, 16, 106)),
            (SpriteId::SposL, b"SPOS", b'L', (36, 12, 104)),
            // Imp
            (SpriteId::TrooA, b"TROO", b'A', (26, 54, 48)),
            (SpriteId::TrooB, b"TROO", b'B', (26, 54, 52)),
            (SpriteId::TrooE, b"TROO", b'E', (28, 54, 58)),
            (SpriteId::TrooG, b"TROO", b'G', (28, 54, 186)),
            (SpriteId::TrooH, b"TROO", b'H', (28, 50, 118)),
            (SpriteId::TrooI, b"TROO", b'I', (30, 44, 114)),
            (SpriteId::TrooJ, b"TROO", b'J', (32, 34, 112)),
            (SpriteId::TrooK, b"TROO", b'K', (34, 24, 108)),
            (SpriteId::TrooL, b"TROO", b'L', (36, 16, 106)),
            (SpriteId::TrooM, b"TROO", b'M', (38, 12, 104)),
            // Pinky Demon
            (SpriteId::SargA, b"SARG", b'A', (36, 52, 240)),
            (SpriteId::SargB, b"SARG", b'B', (36, 52, 244)),
            (SpriteId::SargE, b"SARG", b'E', (38, 54, 248)),
            (SpriteId::SargG, b"SARG", b'G', (38, 54, 120)),
            (SpriteId::SargH, b"SARG", b'H', (38, 50, 116)),
            (SpriteId::SargI, b"SARG", b'I', (40, 44, 114)),
            (SpriteId::SargJ, b"SARG", b'J', (42, 34, 110)),
            (SpriteId::SargK, b"SARG", b'K', (44, 24, 108)),
            (SpriteId::SargL, b"SARG", b'L', (44, 18, 106)),
            (SpriteId::SargN, b"SARG", b'N', (46, 14, 104)),
            // Cacodemon & Baron
            (SpriteId::HeadA, b"HEAD", b'A', (44, 52, 120)),
            (SpriteId::HeadC, b"HEAD", b'C', (44, 52, 186)),
            (SpriteId::HeadE, b"HEAD", b'E', (44, 50, 88)),
            (SpriteId::HeadG, b"HEAD", b'G', (44, 42, 112)),
            (SpriteId::HeadI, b"HEAD", b'I', (46, 28, 108)),
            (SpriteId::HeadL, b"HEAD", b'L', (48, 16, 104)),
            (SpriteId::BossA, b"BOSS", b'A', (36, 68, 118)),
            (SpriteId::BossE, b"BOSS", b'E', (38, 68, 148)),
            (SpriteId::BossH, b"BOSS", b'H', (38, 64, 116)),
            (SpriteId::BossI, b"BOSS", b'I', (40, 52, 112)),
            (SpriteId::BossK, b"BOSS", b'K', (42, 34, 108)),
            (SpriteId::BossO, b"BOSS", b'O', (46, 16, 104)),
            // Projectiles & Hit FX
            (SpriteId::Bal1A, b"BAL1", b'A', (12, 12, 188)),
            (SpriteId::Bal1B, b"BAL1", b'B', (14, 14, 190)),
            (SpriteId::Bal1C, b"BAL1", b'C', (20, 20, 186)),
            (SpriteId::Bal1D, b"BAL1", b'D', (26, 26, 180)),
            (SpriteId::PuffA, b"PUFF", b'A', (8, 8, 26)),
            (SpriteId::PuffC, b"PUFF", b'C', (10, 10, 18)),
            (SpriteId::BludA, b"BLUD", b'A', (10, 10, 118)),
            // Barrel
            (SpriteId::Bar1A, b"BAR1", b'A', (20, 32, 142)),
            (SpriteId::Bar1B, b"BAR1", b'B', (20, 32, 148)),
            (SpriteId::BexpA, b"BEXP", b'A', (24, 36, 188)),
            (SpriteId::BexpB, b"BEXP", b'B', (32, 44, 190)),
            (SpriteId::BexpC, b"BEXP", b'C', (40, 50, 184)),
            (SpriteId::BexpD, b"BEXP", b'D', (46, 54, 176)),
            // Pickups & Keys
            (SpriteId::KeyBlue, b"BKEY", b'A', (12, 16, 88)),
            (SpriteId::KeyYellow, b"YKEY", b'A', (12, 16, 188)),
            (SpriteId::KeyRed, b"RKEY", b'A', (12, 16, 120)),
            (SpriteId::StimA, b"STIM", b'A', (14, 14, 28)),
            (SpriteId::MediA, b"MEDI", b'A', (20, 18, 30)),
            (SpriteId::Bon1A, b"BON1", b'A', (10, 14, 86)),
            (SpriteId::Bon2A, b"BON2", b'A', (12, 14, 144)),
            (SpriteId::SoulA, b"SOUL", b'A', (20, 24, 90)),
            (SpriteId::Arm1A, b"ARM1", b'A', (24, 20, 148)),
            (SpriteId::Arm2A, b"ARM2", b'A', (24, 20, 90)),
            (SpriteId::ClipA, b"CLIP", b'A', (10, 14, 48)),
            (SpriteId::AmmoA, b"AMMO", b'A', (20, 16, 46)),
            (SpriteId::ShelA, b"SHEL", b'A', (14, 10, 116)),
            (SpriteId::SboxA, b"SBOX", b'A', (22, 16, 44)),
            (SpriteId::BpakA, b"BPAK", b'A', (18, 22, 50)),
            (SpriteId::ShotA, b"SHOT", b'A', (34, 12, 20)),
            (SpriteId::MgunA, b"MGUN", b'A', (34, 16, 22)),
            (SpriteId::CsawA, b"CSAW", b'A', (36, 16, 180)),
            // Decorations
            (SpriteId::ColuA, b"COLU", b'A', (16, 48, 188)),
            (SpriteId::TlmpA, b"TLMP", b'A', (16, 56, 88)),
            (SpriteId::CandA, b"CAND", b'A', (10, 16, 190)),
            (SpriteId::CbraA, b"CBRA", b'A', (16, 44, 186)),
            (SpriteId::DeadMarine, b"PLAY", b'N', (32, 14, 140)),
        ];

        let mut world_sprites: Vec<SpritePatch> =
            (0..(SpriteId::Count as usize)).map(|_| SpritePatch::empty()).collect();

        for &(id, prefix, frame, (fw, fh, fcol)) in specs {
            let loaded = file_opt
                .as_mut()
                .and_then(|f| wad.read_sprite_frame(f, prefix, frame))
                .and_then(|(bytes, mir)| SpritePatch::from_patch_bytes(&bytes, mir));

            let is_viewmodel = (id as usize) <= (SpriteId::ChgfB as usize);
            world_sprites[id as usize] = loaded.unwrap_or_else(|| {
                if is_viewmodel {
                    // Centered at bottom of 320x168 view (`left_ofs = -(160 - fw/2), top_ofs = -(168 - fh)`)
                    let lx = -((160 - (fw as i16) / 2));
                    let ty = -((168 - (fh as i16)));
                    SpritePatch::procedural_box(fw, fh, lx, ty, fcol, 8)
                } else {
                    SpritePatch::procedural_box(fw, fh, (fw / 2) as i16, fh as i16, fcol, 8)
                }
            });
        }

        Self {
            world_sprites,
            stbar,
            starms,
            sttnum,
            sttprcnt,
            sttminus,
            stysnum,
            stgnum,
            stkeys,
            faces,
        }
    }

    #[inline]
    pub fn get(&self, id: SpriteId) -> &SpritePatch {
        &self.world_sprites[id as usize]
    }

    #[inline]
    pub fn face_patch(&self, idx: u8) -> Option<&SpritePatch> {
        let i = idx as usize;
        if let Some(Some(p)) = self.faces.get(i) {
            return Some(p);
        }
        let tier_straight = (i / 8).min(4) * 8 + 1;
        self.faces
            .get(tier_straight)
            .and_then(|o| o.as_ref())
            .or_else(|| self.faces.get(1).and_then(|o| o.as_ref()))
            .or_else(|| self.faces.get(0).and_then(|o| o.as_ref()))
    }
}
