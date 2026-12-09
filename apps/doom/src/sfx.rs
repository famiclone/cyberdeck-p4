use crate::prelude::*;
use super::{
    wad::{PsramBuf, WadArchive},
    world::Player,
};
use cyberdeck_sdk::audio;

#[repr(usize)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SfxId {
    Punch = 0,
    Pistol,
    Shotgun,
    WeaponUp,
    ItemUp,
    PowerUp,
    PlayerPain,
    PlayerDeath,
    Oof,
    DoorOpen,
    DoorClose,
    LiftStart,
    LiftStop,
    SwitchOn,
    SwitchExit,
    BarrelExplode,
    ZombieWake,
    ImpWake,
    DemonWake,
    BossWake,
    ClawAttack,
    FireballCast,
    FireballHit,
    MonsterPain,
    ZombieDeath,
    ImpDeath,
    HeavyDeath,
    Count,
}

pub struct SfxSample {
    pub rate: u32,
    pub pcm: PsramBuf,
}

pub struct SfxBank {
    samples: Vec<SfxSample>,
    pub enabled: bool,
    pub master_vol: u8, // 0..100
}

#[inline]
pub fn audio_sfx_mixer_start() -> i32 {
    audio::mixer_start()
}

#[inline]
pub fn audio_sfx_mixer_stop() {
    audio::mixer_stop();
}

#[inline]
pub unsafe fn audio_sfx_submit(pcm8: *const u8, len: u32, rate_hz: u32, vol_l: u8, vol_r: u8) {
    audio::sfx_submit(pcm8, len, rate_hz, vol_l, vol_r);
}

impl SfxBank {
    pub fn load(wad: &WadArchive, enabled: bool, master_vol: u8) -> Self {
        let mut file_opt = wad.open_wad_file();

        let table: &[(SfxId, &[u8], (u16, u16, u8))] = &[
            (SfxId::Punch, b"DSPUNCH", (140, 70, 90)),
            (SfxId::Pistol, b"DSPISTOL", (320, 90, 140)),
            (SfxId::Shotgun, b"DSSHOTGN", (260, 55, 230)),
            (SfxId::WeaponUp, b"DSWPNUP", (340, 580, 140)),
            (SfxId::ItemUp, b"DSITEMUP", (520, 880, 95)),
            (SfxId::PowerUp, b"DSGETPOW", (440, 990, 190)),
            (SfxId::PlayerPain, b"DSPLPAIN", (210, 130, 180)),
            (SfxId::PlayerDeath, b"DSPLDETH", (240, 75, 250)),
            (SfxId::Oof, b"DSNOWAY", (135, 95, 110)),
            (SfxId::DoorOpen, b"DSDOROPN", (120, 185, 220)),
            (SfxId::DoorClose, b"DSDORCLS", (185, 105, 220)),
            (SfxId::LiftStart, b"DSPSTART", (145, 160, 180)),
            (SfxId::LiftStop, b"DSPSTOP", (160, 90, 130)),
            (SfxId::SwitchOn, b"DSSWTCHN", (640, 420, 90)),
            (SfxId::SwitchExit, b"DSSWTCHX", (480, 760, 180)),
            (SfxId::BarrelExplode, b"DSBAREXP", (180, 40, 255)),
            (SfxId::ZombieWake, b"DSPOSIT1", (175, 145, 170)),
            (SfxId::ImpWake, b"DSBGSIT1", (240, 170, 180)),
            (SfxId::DemonWake, b"DSSGTSIT", (130, 95, 210)),
            (SfxId::BossWake, b"DSBRSSIT", (115, 80, 240)),
            (SfxId::ClawAttack, b"DSCLAW", (390, 160, 120)),
            (SfxId::FireballCast, b"DSFIRSHT", (360, 180, 160)),
            (SfxId::FireballHit, b"DSFIRXPL", (200, 65, 200)),
            (SfxId::MonsterPain, b"DSPOPAIN", (260, 180, 140)),
            (SfxId::ZombieDeath, b"DSPODTH1", (195, 85, 210)),
            (SfxId::ImpDeath, b"DSBGDTH1", (220, 95, 210)),
            (SfxId::HeavyDeath, b"DSSGTDTH", (150, 60, 245)),
        ];

        let mut samples: Vec<SfxSample> = (0..(SfxId::Count as usize))
            .map(|_| SfxSample {
                rate: 11025,
                pcm: PsramBuf::zeroed(0, 128),
            })
            .collect();

        for &(id, lump_name, (f0, f1, dur_ms)) in table {
            let parsed = file_opt
                .as_mut()
                .and_then(|f| {
                    wad.read_lump_by_name(f, lump_name).or_else(|| {
                        if id == SfxId::Oof {
                            wad.read_lump_by_name(f, b"DSOOF")
                        } else if id == SfxId::BossWake {
                            wad.read_lump_by_name(f, b"DSCACSIT")
                        } else if id == SfxId::MonsterPain {
                            wad.read_lump_by_name(f, b"DSDMPAIN")
                        } else {
                            None
                        }
                    })
                })
                .and_then(|raw| Self::parse_dmx_pcm(&raw));

            samples[id as usize] =
                parsed.unwrap_or_else(|| Self::synth_fallback(id, f0, f1, dur_ms));
        }

        if enabled {
            let _ = audio_sfx_mixer_start();
        }

        Self {
            samples,
            enabled,
            master_vol: master_vol.min(100),
        }
    }

    /// Parses Doom DMX sound lump (`format == 3`, `u16 rate`, `u32 count`, 16-byte pad trimmed)
    fn parse_dmx_pcm(raw: &[u8]) -> Option<SfxSample> {
        if raw.len() < 16 {
            return None;
        }
        let fmt = u16::from_le_bytes([raw[0], raw[1]]);
        if fmt != 3 {
            return None;
        }
        let rate = (u16::from_le_bytes([raw[2], raw[3]]) as u32).clamp(4000, 48000);
        let declared_len =
            u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
        let avail = raw.len().saturating_sub(8).min(declared_len);
        if avail < 8 {
            return None;
        }

        let (start, end) = if avail > 40 {
            (8 + 16, 8 + avail - 16)
        } else {
            (8, 8 + avail)
        };
        let len = end - start;
        let mut pcm = PsramBuf::zeroed(len, 128);
        pcm.copy_from_slice(&raw[start..end]);
        Some(SfxSample { rate, pcm })
    }

    fn synth_fallback(id: SfxId, f0: u16, f1: u16, dur_ms: u8) -> SfxSample {
        let rate = 11025u32;
        let len = ((rate * (dur_ms as u32) * 2) / 1000).max(256) as usize;
        let mut pcm = PsramBuf::zeroed(len, 128);
        let noisy = matches!(
            id,
            SfxId::Pistol
                | SfxId::Shotgun
                | SfxId::BarrelExplode
                | SfxId::FireballCast
                | SfxId::FireballHit
                | SfxId::Punch
        );
        let mut lfsr: u32 = 0xACE1_u32 ^ ((id as u32) * 0x1357);
        let mut phase: f32 = 0.0;

        for i in 0..len {
            let t = (i as f32) / (len as f32);
            let env = (1.0 - t) * (1.0 - t);
            let freq = (f0 as f32) + ((f1 as f32) - (f0 as f32)) * t;
            phase += (core::f32::consts::TAU * freq) / (rate as f32);

            lfsr ^= lfsr << 13;
            lfsr ^= lfsr >> 17;
            lfsr ^= lfsr << 5;
            let noise = (((lfsr & 0xFF) as f32) - 128.0) / 128.0;
            let tone = if phase.sin() >= 0.0 { 0.7 } else { -0.7 };
            let sig = if noisy {
                noise * 0.72 + tone * 0.28
            } else {
                tone * 0.8 + noise * 0.15
            };
            let val = (128.0 + sig * env * 110.0).clamp(4.0, 252.0) as u8;
            pcm[i] = val;
        }
        SfxSample { rate, pcm }
    }

    pub fn play_2d(&self, id: SfxId, gain_0_255: u8) {
        if !self.enabled || self.master_vol == 0 {
            return;
        }
        let s = &self.samples[id as usize];
        if s.pcm.is_empty() {
            return;
        }
        let vol = ((gain_0_255 as u32 * self.master_vol as u32) / 100).min(255) as u8;
        if vol == 0 {
            return;
        }
        unsafe {
            audio_sfx_submit(s.pcm.as_ptr(), s.pcm.len() as u32, s.rate, vol, vol);
        }
    }

    pub fn play_3d(&self, id: SfxId, wx: f32, wy: f32, player: &Player) {
        if !self.enabled || self.master_vol == 0 {
            return;
        }
        let s = &self.samples[id as usize];
        if s.pcm.is_empty() {
            return;
        }
        let dx = wx - player.x;
        let dy = wy - player.y;
        let dist = dx.hypot(dy);
        if dist > 1400.0 {
            return;
        }

        // Doom attenuation: full volume inside 140 units, linear falloff to 1400 units
        let atten = if dist <= 140.0 {
            1.0
        } else {
            ((1400.0 - dist) / (1400.0 - 140.0)).clamp(0.0, 1.0)
        };
        let base_vol = (230.0 * atten * ((self.master_vol as f32) / 100.0)) as i32;
        if base_vol <= 3 {
            return;
        }

        // Stereo pan from player's right vector `(sin_a, -cos_a)`
        let (sin_a, cos_a) = player.angle.sin_cos();
        let right_dot = if dist > 1.0 {
            ((dx * sin_a - dy * cos_a) / dist).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let pan_l = (1.0 - right_dot * 0.55).clamp(0.25, 1.3);
        let pan_r = (1.0 + right_dot * 0.55).clamp(0.25, 1.3);

        let vol_l = ((base_vol as f32 * pan_l) as i32).clamp(1, 255) as u8;
        let vol_r = ((base_vol as f32 * pan_r) as i32).clamp(1, 255) as u8;

        unsafe {
            audio_sfx_submit(s.pcm.as_ptr(), s.pcm.len() as u32, s.rate, vol_l, vol_r);
        }
    }
}
