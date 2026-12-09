use crate::prelude::*;
use super::wad::{PsramVec, WadArchive};
use core::ffi::c_void;
use cyberdeck_sdk::{audio, sync::SpinMutex};

const MIX_RATE: u32 = 22050;
const TICK_HZ: u32 = 280; // 2x Doom MUS 140 Hz rate -> exact 78.75 frames/tick at 22050 Hz
const FRAMES_PER_TICK_FP: u32 = ((MIX_RATE << 16) + (TICK_HZ / 2)) / TICK_HZ; // 5_160_960
const MAX_VOICES: usize = 14;
const ENV_MAX: i32 = 1 << 20; // 1_048_576 (Q20)

#[derive(Clone, Copy)]
struct OpPatch {
    mult2: u8, // 2x OPL frequency multiple (1 = 0.5x, 2 = 1x, 4 = 2x, ...)
    wave: u8,  // 0..3 OPL2 waveform
    tl: u8,    // 0..63 (0 = 0 dB, 63 = -47.25 dB)
    atk: u8,   // 0..15
    dec: u8,   // 0..15
    sus: u8,   // 0..15 (0 = 0 dB max sustain, 15 = mute)
    rel: u8,   // 0..15
    hold: bool,
}

#[derive(Clone, Copy)]
struct FmPatch {
    fixed_pitch: bool,
    fixed_note: u8,
    fine_tune: i8,
    base_offset: i16,
    fb: u8,
    additive: bool,
    mod_op: OpPatch,
    car_op: OpPatch,
}

#[derive(Clone)]
struct GenMidiBank {
    patches: Vec<FmPatch>, // 0..127 GM melodic, 128..174 percussion notes 35..81
}

#[derive(Clone, Copy)]
enum SeqCmd {
    Delay(u16),
    NoteOn { chan: u8, note: u8, vel: u8 },
    NoteOff { chan: u8, note: u8 },
    Program { chan: u8, prog: u8 },
    Volume { chan: u8, vol: u8 },
    Expression { chan: u8, expr: u8 },
    Pan { chan: u8, pan: u8 },
    PitchBend { chan: u8, bend: i8 }, // -64..+63 => -2.0..+2.0 semitones
    AllNotesOff { chan: u8 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvStage {
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy)]
struct OpRuntime {
    phase: u32,
    step: u32,
    env: i32,
    stage: EnvStage,
    atk_step: i32,
    dec_mul_q20: u32,
    sus_level: i32,
    rel_mul_q20: u32,
    tl_gain_q12: i32,
    wave: u8,
    hold: bool,
    prev0: i32,
    prev1: i32,
}

impl Default for OpRuntime {
    fn default() -> Self {
        Self {
            phase: 0,
            step: 0,
            env: 0,
            stage: EnvStage::Off,
            atk_step: ENV_MAX,
            dec_mul_q20: 1 << 20,
            sus_level: ENV_MAX,
            rel_mul_q20: 1 << 20,
            tl_gain_q12: 4096,
            wave: 0,
            hold: true,
            prev0: 0,
            prev1: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct FmVoice {
    active: bool,
    chan: u8,
    note: u8,
    vel: u8,
    eff_note_x64: i32, // effective base pitch in 1/64 semitones (before pitch bend)
    mod_mult2: u8,
    car_mult2: u8,
    fb: u8,
    additive: bool,
    fixed_pitch: bool,
    noise_mix: u8,      // 0..255 percussive LFSR noise layer
    noise_env: i32,     // Q20
    noise_mul_q20: u32, // Q20 exponential decay
    pitch_drop: i32,    // Q16 pitch envelope for kick/tom punch
    age: u32,
    mod_op: OpRuntime,
    car_op: OpRuntime,
}

impl Default for FmVoice {
    fn default() -> Self {
        Self {
            active: false,
            chan: 0,
            note: 0,
            vel: 0,
            eff_note_x64: 60 * 64,
            mod_mult2: 2,
            car_mult2: 2,
            fb: 0,
            additive: false,
            fixed_pitch: false,
            noise_mix: 0,
            noise_env: 0,
            noise_mul_q20: 0,
            pitch_drop: 0,
            age: 0,
            mod_op: OpRuntime::default(),
            car_op: OpRuntime::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct ChanState {
    program: u8,
    volume: u8,
    expression: u8,
    pan: u8,
    bend: i8,
}

impl Default for ChanState {
    fn default() -> Self {
        Self {
            program: 0,
            volume: 100,
            expression: 127,
            pan: 64,
            bend: 0,
        }
    }
}

struct LookupTables {
    waves: Vec<i16>, // 4 * 1024 entries
    tl_gain_q12: Vec<i32>,
    sl_level_q20: Vec<i32>,
    atk_step_q20: Vec<i32>,
    dec_mul_q20: Vec<u32>,
}

impl LookupTables {
    #[inline]
    fn wave(&self, w: u8, idx: usize) -> i32 {
        self.waves[(((w & 3) as usize) << 10) | (idx & 1023)] as i32
    }
}

#[inline(never)]
fn init_luts() -> LookupTables {
    let mut waves = vec![0i16; 4 * 1024];
    for i in 0..1024 {
        let theta = (i as f32) * core::f32::consts::TAU / 1024.0;
        let s = (theta.sin() * 4096.0).round().clamp(-4096.0, 4096.0) as i16;
        waves[i] = s;
        waves[1024 + i] = if i < 512 { s } else { 0 };
        waves[2048 + i] = s.abs();
        waves[3072 + i] = if (i & 256) == 0 { s.abs() } else { 0 };
    }

    let mut tl_gain_q12 = vec![0i32; 64];
    for (tl, out) in tl_gain_q12.iter_mut().enumerate() {
        *out = (4096.0 * 2.0f32.powf(-(tl as f32) / 8.0)).round() as i32;
    }

    let mut sl_level_q20 = vec![0i32; 16];
    for (sl, out) in sl_level_q20.iter_mut().enumerate() {
        *out = if sl == 15 {
            0
        } else {
            ((ENV_MAX as f32) * 2.0f32.powf(-(sl as f32) * 0.5)).round() as i32
        };
    }

    const ATK_MS: [f32; 16] = [
        0.0, 2600.0, 1400.0, 950.0, 680.0, 460.0, 340.0, 230.0, 170.0, 115.0, 84.0, 56.0, 40.0,
        20.0, 9.0, 0.4,
    ];
    let mut atk_step_q20 = vec![0i32; 16];
    for r in 1..16 {
        if r == 15 {
            atk_step_q20[r] = ENV_MAX;
        } else {
            let samples = ((ATK_MS[r] * 0.001) * (MIX_RATE as f32)).max(1.0);
            atk_step_q20[r] = ((ENV_MAX as f32) / samples).round().max(8.0) as i32;
        }
    }

    const DEC_MS: [f32; 16] = [
        0.0, 7500.0, 4400.0, 3100.0, 2150.0, 1500.0, 1080.0, 750.0, 540.0, 375.0, 270.0, 185.0,
        132.0, 92.0, 62.0, 30.0,
    ];
    let mut dec_mul_q20 = vec![1u32 << 20; 16];
    for r in 1..16 {
        let samples = ((DEC_MS[r] * 0.001) * (MIX_RATE as f32)).max(16.0);
        let factor = (-5.545_177f32 / samples).exp();
        dec_mul_q20[r] = ((factor * (ENV_MAX as f32)).round() as u32).clamp(1, (1 << 20) - 1);
    }

    LookupTables {
        waves,
        tl_gain_q12,
        sl_level_q20,
        atk_step_q20,
        dec_mul_q20,
    }
}

const OPL_MULT2: [u8; 16] = [1, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 20, 24, 24, 30, 30];

impl GenMidiBank {
    #[inline(never)]
    fn load(wad: &WadArchive) -> Self {
        if let Some(mut f) = wad.open_wad_file() {
            if let Some(raw) = wad.read_lump_by_name(&mut f, b"GENMIDI") {
                if let Some(parsed) = Self::parse_genmidi(&raw) {
                    return parsed;
                }
            }
        }
        Self::builtin_fallback()
    }

    fn parse_genmidi(raw: &[u8]) -> Option<Self> {
        if raw.len() < 8 + 175 * 36 || &raw[0..8] != b"#OPL_II#" {
            return None;
        }
        let mut patches = vec![Self::default_melodic_patch(0); 175];
        for i in 0..175 {
            let base = 8 + i * 36;
            let rec = &raw[base..base + 36];
            let flags = u16::from_le_bytes([rec[0], rec[1]]);
            let fine_tune = (rec[2] as i16 - 128).clamp(-64, 63) as i8;
            let fixed_note = rec[3];
            let v = &rec[4..20];

            let mod_op = OpPatch {
                mult2: OPL_MULT2[(v[0] & 0x0F) as usize],
                hold: (v[0] & 0x20) != 0,
                atk: v[1] >> 4,
                dec: v[1] & 0x0F,
                sus: v[2] >> 4,
                rel: (v[2] & 0x0F).max(2),
                wave: v[3] & 0x03,
                tl: v[5] & 0x3F,
            };
            let fb = (v[6] >> 1) & 0x07;
            let additive = (v[6] & 0x01) != 0;
            let car_op = OpPatch {
                mult2: OPL_MULT2[(v[7] & 0x0F) as usize],
                hold: (v[7] & 0x20) != 0,
                atk: v[8] >> 4,
                dec: v[8] & 0x0F,
                sus: v[9] >> 4,
                rel: (v[9] & 0x0F).max(3),
                wave: v[10] & 0x03,
                tl: v[12] & 0x3F,
            };
            let base_offset = i16::from_le_bytes([v[14], v[15]]);

            patches[i] = FmPatch {
                fixed_pitch: (flags & 0x0001) != 0,
                fixed_note,
                fine_tune,
                base_offset,
                fb,
                additive,
                mod_op,
                car_op,
            };
        }
        Some(Self { patches })
    }

    fn builtin_fallback() -> Self {
        let mut patches = vec![Self::default_melodic_patch(0); 175];
        for prog in 0..128 {
            patches[prog] = Self::default_melodic_patch(prog as u8);
        }
        for d in 0..47 {
            patches[128 + d] = Self::default_drum_patch((35 + d) as u8);
        }
        Self { patches }
    }

    fn default_melodic_patch(prog: u8) -> FmPatch {
        match prog {
            // Overdriven / Distortion Guitars (Doom's signature lead & rhythm)
            29..=31 => FmPatch {
                fixed_pitch: false,
                fixed_note: 60,
                fine_tune: 0,
                base_offset: 0,
                fb: 6,
                additive: false,
                mod_op: OpPatch {
                    mult2: 2,
                    wave: 2,
                    tl: 11,
                    atk: 15,
                    dec: 5,
                    sus: 3,
                    rel: 7,
                    hold: true,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 1,
                    tl: 2,
                    atk: 15,
                    dec: 4,
                    sus: 2,
                    rel: 7,
                    hold: true,
                },
            },
            // Acoustic / Electric / Picked / Slap / Synth Basses
            32..=39 => FmPatch {
                fixed_pitch: false,
                fixed_note: 48,
                fine_tune: 0,
                base_offset: 0,
                fb: 5,
                additive: false,
                mod_op: OpPatch {
                    mult2: 4,
                    wave: 0,
                    tl: 14,
                    atk: 15,
                    dec: 8,
                    sus: 6,
                    rel: 8,
                    hold: false,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 0,
                    atk: 15,
                    dec: 6,
                    sus: 4,
                    rel: 8,
                    hold: true,
                },
            },
            // Strings / Choir / Pad
            48..=55 | 88..=95 => FmPatch {
                fixed_pitch: false,
                fixed_note: 60,
                fine_tune: 0,
                base_offset: 0,
                fb: 3,
                additive: false,
                mod_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 20,
                    atk: 9,
                    dec: 4,
                    sus: 2,
                    rel: 5,
                    hold: true,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 4,
                    atk: 8,
                    dec: 4,
                    sus: 2,
                    rel: 5,
                    hold: true,
                },
            },
            // Brass & SynthLeads
            56..=63 | 80..=87 => FmPatch {
                fixed_pitch: false,
                fixed_note: 60,
                fine_tune: 0,
                base_offset: 0,
                fb: 5,
                additive: false,
                mod_op: OpPatch {
                    mult2: 2,
                    wave: 1,
                    tl: 15,
                    atk: 13,
                    dec: 6,
                    sus: 3,
                    rel: 7,
                    hold: true,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 2,
                    atk: 13,
                    dec: 5,
                    sus: 2,
                    rel: 7,
                    hold: true,
                },
            },
            // Default FM Electric Piano / Organ / General
            _ => FmPatch {
                fixed_pitch: false,
                fixed_note: 60,
                fine_tune: 0,
                base_offset: 0,
                fb: 4,
                additive: false,
                mod_op: OpPatch {
                    mult2: 4,
                    wave: 0,
                    tl: 18,
                    atk: 15,
                    dec: 7,
                    sus: 5,
                    rel: 7,
                    hold: true,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 2,
                    atk: 15,
                    dec: 6,
                    sus: 4,
                    rel: 7,
                    hold: true,
                },
            },
        }
    }

    fn default_drum_patch(note: u8) -> FmPatch {
        match note {
            // Acoustic / Electric Bass Drum
            35 | 36 => FmPatch {
                fixed_pitch: true,
                fixed_note: 34,
                fine_tune: 0,
                base_offset: 0,
                fb: 5,
                additive: false,
                mod_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 10,
                    atk: 15,
                    dec: 12,
                    sus: 15,
                    rel: 11,
                    hold: false,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 0,
                    atk: 15,
                    dec: 10,
                    sus: 15,
                    rel: 10,
                    hold: false,
                },
            },
            // Snare / Clap
            38..=40 => FmPatch {
                fixed_pitch: true,
                fixed_note: 52,
                fine_tune: 0,
                base_offset: 0,
                fb: 7,
                additive: false,
                mod_op: OpPatch {
                    mult2: 6,
                    wave: 3,
                    tl: 6,
                    atk: 15,
                    dec: 11,
                    sus: 15,
                    rel: 10,
                    hold: false,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 2,
                    tl: 2,
                    atk: 15,
                    dec: 10,
                    sus: 15,
                    rel: 10,
                    hold: false,
                },
            },
            // Toms
            41 | 43 | 45 | 47 | 48 | 50 => FmPatch {
                fixed_pitch: true,
                fixed_note: note,
                fine_tune: 0,
                base_offset: 0,
                fb: 4,
                additive: false,
                mod_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 14,
                    atk: 15,
                    dec: 10,
                    sus: 15,
                    rel: 9,
                    hold: false,
                },
                car_op: OpPatch {
                    mult2: 2,
                    wave: 0,
                    tl: 2,
                    atk: 15,
                    dec: 9,
                    sus: 15,
                    rel: 9,
                    hold: false,
                },
            },
            // Hi-Hats & Cymbals
            _ => FmPatch {
                fixed_pitch: true,
                fixed_note: 76,
                fine_tune: 0,
                base_offset: 0,
                fb: 7,
                additive: false,
                mod_op: OpPatch {
                    mult2: 14,
                    wave: 3,
                    tl: 4,
                    atk: 15,
                    dec: 11,
                    sus: 15,
                    rel: 10,
                    hold: false,
                },
                car_op: OpPatch {
                    mult2: 10,
                    wave: 3,
                    tl: 6,
                    atk: 15,
                    dec: 11,
                    sus: 15,
                    rel: 10,
                    hold: false,
                },
            },
        }
    }
}

struct MusicSynth {
    luts: LookupTables,
    bank: GenMidiBank,
    track: PsramVec<SeqCmd>,
    cmd_idx: usize,
    wait_fp: u32,
    chans: Vec<ChanState>,
    voices: Vec<FmVoice>,
    voice_counter: u32,
    lfsr: u32,
    enabled: bool,
    master_vol: u8, // 0..100
}

impl MusicSynth {
    #[inline(never)]
    fn new(bank: GenMidiBank, enabled: bool, master_vol: u8) -> Self {
        Self {
            luts: init_luts(),
            bank,
            track: PsramVec::new(),
            cmd_idx: 0,
            wait_fp: 0,
            chans: vec![ChanState::default(); 16],
            voices: vec![FmVoice::default(); MAX_VOICES],
            voice_counter: 1,
            lfsr: 0xC0DE_CAFE,
            enabled,
            master_vol: master_vol.min(100),
        }
    }

    fn reset_playback(&mut self) {
        self.cmd_idx = 0;
        self.wait_fp = 0;
        self.chans.fill(ChanState::default());
        for v in &mut self.voices {
            v.active = false;
            v.car_op.stage = EnvStage::Off;
            v.mod_op.stage = EnvStage::Off;
        }
    }

    fn set_track(&mut self, cmds: PsramVec<SeqCmd>) {
        self.track = cmds;
        self.reset_playback();
    }

    #[inline]
    fn calc_step_fp(note_x64: i32, mult2: u8) -> u32 {
        let semitones = (note_x64 as f32) / 64.0;
        let hz = 440.0f32 * 2.0f32.powf((semitones - 69.0) / 12.0) * ((mult2 as f32) * 0.5);
        let clamped_hz = hz.clamp(12.0, (MIX_RATE as f32) * 0.46);
        // 32-bit phase wraps every period (2^32 = 1024 wave entries => index = phase >> 22)
        ((clamped_hz * (4_294_967_296.0f32 / (MIX_RATE as f32))) as u32).max(1)
    }

    fn setup_op(
        op: &mut OpRuntime,
        patch: &OpPatch,
        step: u32,
        tbl: &LookupTables,
        retrigger: bool,
    ) {
        op.step = step;
        op.wave = patch.wave & 0x03;
        op.hold = patch.hold;
        op.tl_gain_q12 = tbl.tl_gain_q12[(patch.tl & 0x3F) as usize];
        op.atk_step = tbl.atk_step_q20[(patch.atk & 0x0F) as usize];
        op.dec_mul_q20 = tbl.dec_mul_q20[(patch.dec & 0x0F) as usize];
        op.sus_level = tbl.sl_level_q20[(patch.sus & 0x0F) as usize];
        op.rel_mul_q20 = tbl.dec_mul_q20[(patch.rel & 0x0F).max(2) as usize];
        if !retrigger {
            op.phase = 0;
            op.prev0 = 0;
            op.prev1 = 0;
            op.env = 0;
        }
        if op.atk_step >= ENV_MAX {
            op.env = ENV_MAX;
            op.stage = EnvStage::Decay;
        } else if op.atk_step == 0 {
            op.env = 0;
            op.stage = EnvStage::Off;
        } else {
            op.stage = EnvStage::Attack;
        }
    }

    fn note_on(&mut self, chan: u8, note: u8, vel: u8) {
        let ch = (chan & 0x0F) as usize;
        let tbl = &self.luts;

        let (patch, is_drum) = if ch == 9 {
            if (35..=81).contains(&note) {
                (self.bank.patches[128 + (note - 35) as usize], true)
            } else {
                (GenMidiBank::default_drum_patch(note), true)
            }
        } else {
            let prog = (self.chans[ch].program & 0x7F) as usize;
            (self.bank.patches[prog], false)
        };

        let mut base_note = if patch.fixed_pitch {
            patch.fixed_note as i32
        } else {
            let mut n = (note as i32) + (patch.base_offset as i32);
            while n < 12 {
                n += 12;
            }
            while n > 118 {
                n -= 12;
            }
            n
        };
        base_note = base_note.clamp(12, 118);
        let eff_note_x64 = base_note * 64 + ((patch.fine_tune as i32) / 2);
        let bend_x64 = if patch.fixed_pitch {
            0
        } else {
            (self.chans[ch].bend as i32) * 2
        };

        // Reuse matching (chan, note) voice if active, otherwise allocate free or quietest releasing voice
        let mut slot: Option<usize> = None;
        for (i, v) in self.voices.iter().enumerate() {
            if v.active && v.chan == (ch as u8) && v.note == note {
                slot = Some(i);
                break;
            }
        }
        if slot.is_none() {
            for (i, v) in self.voices.iter().enumerate() {
                if !v.active {
                    slot = Some(i);
                    break;
                }
            }
        }
        let chosen = slot.unwrap_or_else(|| {
            let mut best_i = 0;
            let mut best_score = i64::MAX;
            for (i, v) in self.voices.iter().enumerate() {
                let releasing_bonus = if v.car_op.stage == EnvStage::Release {
                    0i64
                } else {
                    1_000_000_000i64
                };
                let drum_protect = if v.chan == 9 { 200_000_000i64 } else { 0 };
                let score =
                    releasing_bonus + drum_protect + (v.car_op.env as i64) * 256 + (v.age as i64);
                if score < best_score {
                    best_score = score;
                    best_i = i;
                }
            }
            best_i
        });

        let retrigger = self.voices[chosen].active
            && self.voices[chosen].chan == (ch as u8)
            && self.voices[chosen].note == note;

        let mod_step = Self::calc_step_fp(eff_note_x64 + bend_x64, patch.mod_op.mult2);
        let car_step = Self::calc_step_fp(eff_note_x64 + bend_x64, patch.car_op.mult2);

        let (noise_mix, noise_ms, pitch_drop) = if is_drum {
            match note {
                35 | 36 => (28, 18.0, 14 << 16),  // Kick punch + transient click
                38 | 40 => (195, 130.0, 4 << 16), // Snare body + crisp wires
                39 => (210, 105.0, 0),            // Hand clap
                37 => (140, 35.0, 0),             // Side stick
                42 | 44 => (185, 42.0, 0),        // Closed / pedal hi-hat
                46 => (180, 220.0, 0),            // Open hi-hat
                49 | 51 | 52 | 55 | 57 => (175, 360.0, 0), // Crash / ride cymbals
                41 | 43 | 45 | 47 | 48 | 50 => (25, 25.0, 7 << 16), // Toms
                _ => (95, 65.0, 0),
            }
        } else {
            (0, 0.0, 0)
        };

        let noise_mul_q20 = if noise_mix > 0 {
            let samples = ((noise_ms * 0.001) * (MIX_RATE as f32)).max(16.0);
            (((-5.545_177f32 / samples).exp() * (ENV_MAX as f32)).round() as u32)
                .clamp(1, (1 << 20) - 1)
        } else {
            0
        };

        self.voice_counter = self.voice_counter.wrapping_add(1);
        let v = &mut self.voices[chosen];
        v.active = true;
        v.chan = ch as u8;
        v.note = note;
        v.vel = vel.min(127);
        v.eff_note_x64 = eff_note_x64;
        v.mod_mult2 = patch.mod_op.mult2;
        v.car_mult2 = patch.car_op.mult2;
        v.fb = patch.fb;
        v.additive = patch.additive;
        v.fixed_pitch = patch.fixed_pitch;
        v.noise_mix = noise_mix;
        v.noise_env = if noise_mix > 0 { ENV_MAX } else { 0 };
        v.noise_mul_q20 = noise_mul_q20;
        v.pitch_drop = pitch_drop;
        v.age = self.voice_counter;

        Self::setup_op(&mut v.mod_op, &patch.mod_op, mod_step, tbl, retrigger);
        Self::setup_op(&mut v.car_op, &patch.car_op, car_step, tbl, retrigger);
    }

    fn note_off(&mut self, chan: u8, note: u8) {
        let ch = chan & 0x0F;
        for v in &mut self.voices {
            if v.active && v.chan == ch && v.note == note {
                if v.car_op.stage != EnvStage::Off {
                    v.car_op.stage = EnvStage::Release;
                }
                if v.mod_op.stage != EnvStage::Off {
                    v.mod_op.stage = EnvStage::Release;
                }
            }
        }
    }

    fn update_channel_bend(&mut self, chan: u8, bend: i8) {
        let ch = (chan & 0x0F) as usize;
        self.chans[ch].bend = bend;
        let bend_x64 = (bend as i32) * 2;
        for v in &mut self.voices {
            if v.active && v.chan == (ch as u8) && !v.fixed_pitch {
                v.mod_op.step = Self::calc_step_fp(v.eff_note_x64 + bend_x64, v.mod_mult2);
                v.car_op.step = Self::calc_step_fp(v.eff_note_x64 + bend_x64, v.car_mult2);
            }
        }
    }

    fn step_one_cmd(&mut self) -> bool {
        if self.track.is_empty() {
            return false;
        }
        if self.cmd_idx >= self.track.len() {
            self.cmd_idx = 0;
            for v in &mut self.voices {
                if v.active {
                    v.car_op.stage = EnvStage::Release;
                    v.mod_op.stage = EnvStage::Release;
                }
            }
        }
        let cmd = self.track[self.cmd_idx];
        self.cmd_idx += 1;

        match cmd {
            SeqCmd::Delay(ticks) => {
                self.wait_fp = self
                    .wait_fp
                    .saturating_add((ticks as u32).saturating_mul(FRAMES_PER_TICK_FP));
            }
            SeqCmd::NoteOn { chan, note, vel } => self.note_on(chan, note, vel),
            SeqCmd::NoteOff { chan, note } => self.note_off(chan, note),
            SeqCmd::Program { chan, prog } => {
                self.chans[(chan & 0x0F) as usize].program = prog & 0x7F;
            }
            SeqCmd::Volume { chan, vol } => {
                self.chans[(chan & 0x0F) as usize].volume = vol.min(127);
            }
            SeqCmd::Expression { chan, expr } => {
                self.chans[(chan & 0x0F) as usize].expression = expr.min(127);
            }
            SeqCmd::Pan { chan, pan } => {
                self.chans[(chan & 0x0F) as usize].pan = pan.min(127);
            }
            SeqCmd::PitchBend { chan, bend } => self.update_channel_bend(chan, bend),
            SeqCmd::AllNotesOff { chan } => {
                let ch = chan & 0x0F;
                for v in &mut self.voices {
                    if v.active && v.chan == ch {
                        v.car_op.stage = EnvStage::Release;
                        v.mod_op.stage = EnvStage::Release;
                    }
                }
            }
        }
        true
    }

    #[inline]
    fn step_op_env(op: &mut OpRuntime) -> i32 {
        match op.stage {
            EnvStage::Off => 0,
            EnvStage::Attack => {
                op.env += op.atk_step;
                if op.env >= ENV_MAX {
                    op.env = ENV_MAX;
                    op.stage = EnvStage::Decay;
                }
                op.env
            }
            EnvStage::Decay => {
                op.env = ((op.env as u64 * op.dec_mul_q20 as u64) >> 20) as i32;
                if op.env <= op.sus_level {
                    op.env = op.sus_level;
                    if op.env <= 512 {
                        op.env = 0;
                        op.stage = EnvStage::Off;
                    } else if op.hold {
                        op.stage = EnvStage::Sustain;
                    } else {
                        op.stage = EnvStage::Release;
                    }
                }
                op.env
            }
            EnvStage::Sustain => op.env,
            EnvStage::Release => {
                op.env = ((op.env as u64 * op.rel_mul_q20 as u64) >> 20) as i32;
                if op.env <= 512 {
                    op.env = 0;
                    op.stage = EnvStage::Off;
                }
                op.env
            }
        }
    }

    fn render_voices(&mut self, out: &mut [i16], frames: usize) {
        let tbl = &self.luts;
        let master_q8 = ((self.master_vol as i32) * 256) / 100; // 0..256

        // Precompute per-voice stereo gains for this sub-chunk
        let mut gain_l = [0i32; MAX_VOICES];
        let mut gain_r = [0i32; MAX_VOICES];
        let mut any_active = false;

        for (i, v) in self.voices.iter().enumerate() {
            if !v.active {
                continue;
            }
            any_active = true;
            let cs = &self.chans[v.chan as usize];
            // Perceptual gain curve (keeps quiet notes audible while preserving dynamics)
            let raw_lvl =
                ((v.vel as u32) * (cs.volume as u32) * (cs.expression as u32)) / (127 * 16); // 0..1008
            let boosted = ((raw_lvl + 160).min(1024)) as i32; // Q10
            let pan = cs.pan as i32; // 0..127
            let pl = (128 - pan).clamp(16, 128);
            let pr = (pan + 1).clamp(16, 128);
            gain_l[i] = (boosted * pl * master_q8) >> 14; // ~0..2048
            gain_r[i] = (boosted * pr * master_q8) >> 14;
        }

        if !any_active {
            out[..frames * 2].fill(0);
            return;
        }

        for f in 0..frames {
            self.lfsr ^= self.lfsr << 13;
            self.lfsr ^= self.lfsr >> 17;
            self.lfsr ^= self.lfsr << 5;
            let noise_s = (((self.lfsr & 0x1FFF) as i32) - 4096).clamp(-4096, 4096);

            let mut acc_l: i32 = 0;
            let mut acc_r: i32 = 0;

            for (i, v) in self.voices.iter_mut().enumerate() {
                if !v.active {
                    continue;
                }

                let c_env = Self::step_op_env(&mut v.car_op);
                let m_env = Self::step_op_env(&mut v.mod_op);
                if v.car_op.stage == EnvStage::Off && v.noise_env <= 1024 {
                    v.active = false;
                    continue;
                }

                // Pitch envelope boost for punchy kicks and toms
                let pitch_boost = if v.pitch_drop > 1024 {
                    let b = (v.pitch_drop >> 16) as u32;
                    v.pitch_drop = ((v.pitch_drop as i64 * 985) / 1000) as i32;
                    (v.car_op.step >> 4).saturating_mul(b)
                } else {
                    0
                };

                // 1. Modulator with 2-sample feedback
                let fb_off = if v.fb > 0 {
                    let shift = (10 - (v.fb as i32)).max(4);
                    ((v.mod_op.prev0 + v.mod_op.prev1) >> shift) as i32
                } else {
                    0
                };
                let m_idx = (((v.mod_op.phase >> 22) as i32 + fb_off) & 1023) as usize;
                let m_raw = tbl.wave(v.mod_op.wave, m_idx); // -4096..4096
                let m_scaled = (((m_raw * v.mod_op.tl_gain_q12) >> 12) * (m_env >> 8)) >> 12;
                v.mod_op.prev1 = v.mod_op.prev0;
                v.mod_op.prev0 = m_scaled;
                v.mod_op.phase = v
                    .mod_op
                    .phase
                    .wrapping_add(v.mod_op.step.wrapping_add(pitch_boost));

                // 2. Carrier (FM phase modulation or additive)
                let mut sample = if v.additive {
                    let c_idx = ((v.car_op.phase >> 22) & 1023) as usize;
                    let c_raw = tbl.wave(v.car_op.wave, c_idx);
                    let c_scaled = (((c_raw * v.car_op.tl_gain_q12) >> 12) * (c_env >> 8)) >> 12;
                    c_scaled + (m_scaled >> 1)
                } else {
                    // Gently tame FM index on very high carrier frequencies to prevent 22 kHz Nyquist aliasing
                    let fm_shift = if v.car_op.step > (1 << 29) {
                        m_scaled >> 2
                    } else {
                        (m_scaled * 3) >> 3
                    };
                    let c_idx = (((v.car_op.phase >> 22) as i32 + fm_shift) & 1023) as usize;
                    let c_raw = tbl.wave(v.car_op.wave, c_idx);
                    (((c_raw * v.car_op.tl_gain_q12) >> 12) * (c_env >> 8)) >> 12
                };
                v.car_op.phase = v
                    .car_op
                    .phase
                    .wrapping_add(v.car_op.step.wrapping_add(pitch_boost));

                // 3. Optional drum LFSR noise transient
                if v.noise_env > 1024 {
                    let n_amp =
                        (((noise_s * (v.noise_env >> 8)) >> 12) * (v.noise_mix as i32)) >> 7;
                    sample += n_amp;
                    v.noise_env = ((v.noise_env as u64 * v.noise_mul_q20 as u64) >> 20) as i32;
                }

                // Scale voice into stereo bus (target ~+-15000 peak for full band at vol=100)
                acc_l += (sample * gain_l[i]) >> 10;
                acc_r += (sample * gain_r[i]) >> 10;
            }

            out[f * 2] = acc_l.clamp(-24000, 24000) as i16;
            out[f * 2 + 1] = acc_r.clamp(-24000, 24000) as i16;
        }
    }

    fn render_stereo(&mut self, out: &mut [i16], frames: usize) -> bool {
        if !self.enabled || self.master_vol == 0 || self.track.is_empty() {
            return false;
        }
        let mut frame_idx = 0usize;
        while frame_idx < frames {
            let mut zero_delay_guard = 0u16;
            while self.wait_fp == 0 {
                if !self.step_one_cmd() {
                    return false;
                }
                zero_delay_guard += 1;
                if zero_delay_guard >= 256 {
                    self.wait_fp = FRAMES_PER_TICK_FP;
                    break;
                }
            }
            let rem = frames - frame_idx;
            let until_next = (((self.wait_fp + 0xFFFF) >> 16) as usize).max(1);
            let chunk = rem.min(until_next);
            self.render_voices(&mut out[frame_idx * 2..(frame_idx + chunk) * 2], chunk);
            let consumed_fp = (chunk as u32) << 16;
            self.wait_fp = self.wait_fp.saturating_sub(consumed_fp);
            frame_idx += chunk;
        }
        true
    }
}

unsafe extern "C" fn music_render_trampoline(
    stereo_out: *mut i16,
    frames: u32,
    ctx: *mut c_void,
) -> bool {
    if stereo_out.is_null() || ctx.is_null() || frames == 0 {
        return false;
    }
    let mutex = &*(ctx as *const SpinMutex<MusicSynth>);
    let Ok(mut synth) = mutex.try_lock() else {
        return false;
    };
    let slice = core::slice::from_raw_parts_mut(stereo_out, (frames as usize) * 2);
    synth.render_stereo(slice, frames as usize)
}

pub struct MusicPlayer {
    state: Arc<SpinMutex<MusicSynth>>,
    current_lump: String,
}

impl Drop for MusicPlayer {
    fn drop(&mut self) {
        unsafe {
            audio::set_music_cb(None, core::ptr::null_mut());
        }
    }
}

impl MusicPlayer {
    #[inline(never)]
    pub fn new(wad: &WadArchive, enabled: bool, master_vol: u8) -> Self {
        let bank = GenMidiBank::load(wad);
        let state = Arc::new(SpinMutex::new(MusicSynth::new(bank, enabled, master_vol)));
        let ctx = Arc::as_ptr(&state) as *mut c_void;
        unsafe {
            audio::set_music_cb(Some(music_render_trampoline), ctx);
        }
        Self {
            state,
            current_lump: String::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.state.lock().map(|s| s.enabled).unwrap_or(false)
    }

    pub fn set_config(&self, enabled: bool, master_vol: u8) {
        if let Ok(mut s) = self.state.lock() {
            let was_enabled = s.enabled;
            s.enabled = enabled;
            s.master_vol = master_vol.min(100);
            if !enabled && was_enabled {
                for v in &mut s.voices {
                    v.active = false;
                }
            }
        }
    }

    pub fn toggle_enabled(&self) -> bool {
        if let Ok(mut s) = self.state.lock() {
            s.enabled = !s.enabled;
            if !s.enabled {
                for v in &mut s.voices {
                    v.active = false;
                }
            }
            s.enabled
        } else {
            false
        }
    }

    pub fn unload_track(&mut self) {
        self.current_lump.clear();
        if let Ok(mut s) = self.state.lock() {
            s.set_track(PsramVec::new());
        }
    }

    #[inline(never)]
    pub fn play_for_map(&mut self, wad: &WadArchive, map_name: &str) {
        let candidates = candidate_music_lumps(map_name);
        if let Some(mut f) = wad.open_wad_file() {
            for cand in &candidates {
                if cand == &self.current_lump {
                    return;
                }
                if let Some(raw) = wad.read_lump_by_name(&mut f, cand.as_bytes()) {
                    if !self.current_lump.is_empty() {
                        self.unload_track();
                    }
                    if let Some(cmds) = parse_mus(&raw).or_else(|| parse_midi(&raw)) {
                        self.current_lump = cand.clone();
                        if let Ok(mut s) = self.state.lock() {
                            s.set_track(cmds);
                        }
                        return;
                    }
                }
            }
        }

        // Fallback procedural Doom-style FM metal riff when running built-in DEMO or custom map without MUS/MIDI
        if self.current_lump != "__BUILTIN_DEMO__" {
            self.current_lump = "__BUILTIN_DEMO__".to_string();
            let cmds = builtin_demo_track();
            if let Ok(mut s) = self.state.lock() {
                s.set_track(cmds);
            }
        }
    }
}

fn candidate_music_lumps(map_name: &str) -> Vec<String> {
    let up = map_name.trim().to_ascii_uppercase();
    let mut out = Vec::with_capacity(4);

    if up.len() <= 6 && !up.is_empty() {
        out.push(format!("D_{}", up));
    }

    // Ultimate Doom Episode 4 canonical music reuse table
    let ep4_fallback = match up.as_str() {
        "E4M1" => Some("D_E3M4"),
        "E4M2" => Some("D_E3M2"),
        "E4M3" => Some("D_E3M3"),
        "E4M4" => Some("D_E1M5"),
        "E4M5" => Some("D_E2M7"),
        "E4M6" => Some("D_E2M4"),
        "E4M7" => Some("D_E2M6"),
        "E4M8" => Some("D_E2M5"),
        "E4M9" => Some("D_E1M9"),
        _ => None,
    };
    if let Some(l) = ep4_fallback {
        out.push(l.to_string());
    }

    // DOOM II / Freedoom Phase 2 MAP01..MAP32 canonical music table
    const DOOM2_LUMPS: [&str; 32] = [
        "D_RUNNIN", "D_STALKS", "D_COUNTD", "D_BETWEE", "D_DOOM", "D_THE_DA", "D_SHAWN",
        "D_DDTBLU", "D_IN_CIT", "D_DEAD", "D_STLKS2", "D_THEDA2", "D_DOOM2", "D_DDTBL2",
        "D_RUNNI2", "D_DEAD2", "D_STLKS3", "D_ROMERO", "D_SHAWN2", "D_MESSAG", "D_COUNT2",
        "D_DDTBL3", "D_AMPIE", "D_THEDA3", "D_ADRIAN", "D_MESSG2", "D_ROMER2", "D_TENSE",
        "D_SHAWN3", "D_OPENIN", "D_EVIL", "D_ULTIMA",
    ];
    if let Some(num_str) = up.strip_prefix("MAP") {
        if let Ok(n) = num_str.parse::<usize>() {
            if (1..=32).contains(&n) {
                out.push(DOOM2_LUMPS[n - 1].to_string());
            }
        }
    }

    out.push("D_E1M1".to_string());
    out.push("D_RUNNIN".to_string());
    out
}

#[inline]
fn map_mus_chan(mus_ch: u8) -> u8 {
    match mus_ch & 0x0F {
        15 => 9,
        9 => 15,
        c => c,
    }
}

fn push_delay_280(cmds: &mut PsramVec<SeqCmd>, mut ticks_280: u64, total_ticks: &mut u64) {
    *total_ticks = total_ticks.saturating_add(ticks_280);
    while ticks_280 > 0 {
        let step = ticks_280.min(60_000) as u16;
        cmds.push(SeqCmd::Delay(step));
        ticks_280 -= step as u64;
    }
}

/// Parses DMX `MUS\x1A` score lump into unified 280 Hz `SeqCmd` stream in PSRAM.
fn parse_mus(raw: &[u8]) -> Option<PsramVec<SeqCmd>> {
    if raw.len() < 16 || &raw[0..4] != b"MUS\x1A" {
        return None;
    }
    let score_len = u16::from_le_bytes([raw[4], raw[5]]) as usize;
    let score_start = u16::from_le_bytes([raw[6], raw[7]]) as usize;
    if score_start >= raw.len() {
        return None;
    }
    let end = if score_len == 0 {
        raw.len()
    } else {
        raw.len().min(score_start.saturating_add(score_len))
    };

    let mut pos = score_start;
    let mut last_vol = [100u8; 16];
    let mut cmds = PsramVec::with_capacity(2048);
    let mut total_ticks = 0u64;

    while pos < end && cmds.len() < 65_536 {
        let desc = raw[pos];
        pos += 1;
        let has_delay = (desc & 0x80) != 0;
        let ev_type = (desc >> 4) & 0x07;
        let mus_ch = desc & 0x0F;
        let chan = map_mus_chan(mus_ch);

        match ev_type {
            0 => {
                let note = *raw.get(pos)? & 0x7F;
                pos += 1;
                cmds.push(SeqCmd::NoteOff { chan, note });
            }
            1 => {
                let b1 = *raw.get(pos)?;
                pos += 1;
                let note = b1 & 0x7F;
                if (b1 & 0x80) != 0 {
                    last_vol[mus_ch as usize] = *raw.get(pos)? & 0x7F;
                    pos += 1;
                }
                let vel = last_vol[mus_ch as usize];
                if vel == 0 {
                    cmds.push(SeqCmd::NoteOff { chan, note });
                } else {
                    cmds.push(SeqCmd::NoteOn { chan, note, vel });
                }
            }
            2 => {
                let wheel = *raw.get(pos)?;
                pos += 1;
                let bend = ((wheel as i16 - 128) / 2).clamp(-64, 63) as i8;
                cmds.push(SeqCmd::PitchBend { chan, bend });
            }
            3 => {
                let sys = *raw.get(pos)? & 0x7F;
                pos += 1;
                if matches!(sys, 10 | 11 | 14) {
                    cmds.push(SeqCmd::AllNotesOff { chan });
                }
            }
            4 => {
                let ctrl = *raw.get(pos)? & 0x7F;
                let val = *raw.get(pos + 1)? & 0x7F;
                pos += 2;
                match ctrl {
                    0 => cmds.push(SeqCmd::Program { chan, prog: val }),
                    3 => cmds.push(SeqCmd::Volume { chan, vol: val }),
                    4 => cmds.push(SeqCmd::Pan { chan, pan: val }),
                    11 => cmds.push(SeqCmd::Expression { chan, expr: val }),
                    _ => {}
                }
            }
            5 => {}
            6 => break,
            7 => {
                pos += 1;
            }
            _ => break,
        }

        if has_delay {
            let mut mus_ticks = 0u64;
            for _ in 0..5 {
                let b = *raw.get(pos)?;
                pos += 1;
                mus_ticks = (mus_ticks << 7) | ((b & 0x7F) as u64);
                if (b & 0x80) == 0 {
                    break;
                }
            }
            push_delay_280(&mut cmds, mus_ticks.saturating_mul(2), &mut total_ticks);
        }
    }

    if total_ticks == 0 || cmds.is_empty() {
        None
    } else {
        Some(cmds)
    }
}

#[derive(Clone, Copy)]
enum RawMidiEv {
    Tempo(u32),
    Cmd(SeqCmd),
}

fn read_midi_vlq(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut val = 0u32;
    for _ in 0..4 {
        let b = *data.get(*pos)?;
        *pos += 1;
        val = (val << 7) | ((b & 0x7F) as u32);
        if (b & 0x80) == 0 {
            return Some(val);
        }
    }
    Some(val)
}

/// Parses Standard MIDI (`MThd` format 0/1) lumps used by Freedoom and modern PWADs in PSRAM.
fn parse_midi(raw: &[u8]) -> Option<PsramVec<SeqCmd>> {
    if raw.len() < 14 || &raw[0..4] != b"MThd" {
        return None;
    }
    let hdr_len = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
    if hdr_len < 6 || raw.len() < 8 + hdr_len {
        return None;
    }
    let ntrks = u16::from_be_bytes([raw[10], raw[11]]) as usize;
    let division = u16::from_be_bytes([raw[12], raw[13]]);
    if (division & 0x8000) != 0 || division == 0 {
        return None;
    }
    let tpqn = division as u64;

    let mut pos = 8 + hdr_len;
    let mut events: PsramVec<(u32, u32, RawMidiEv)> = PsramVec::with_capacity(2048);
    let mut order = 0u32;

    for _ in 0..ntrks.min(64) {
        if pos + 8 > raw.len() {
            break;
        }
        let tag = &raw[pos..pos + 4];
        let trk_len =
            u32::from_be_bytes([raw[pos + 4], raw[pos + 5], raw[pos + 6], raw[pos + 7]]) as usize;
        pos += 8;
        let trk_end = raw.len().min(pos.saturating_add(trk_len));
        if tag != b"MTrk" {
            pos = trk_end;
            continue;
        }

        let mut tpos = pos;
        let mut abs_tick = 0u32;
        let mut running_status = 0u8;

        while tpos < trk_end && events.len() < 65_536 {
            let Some(delta) = read_midi_vlq(raw, &mut tpos) else {
                break;
            };
            abs_tick = abs_tick.saturating_add(delta);
            let Some(&first) = raw.get(tpos) else {
                break;
            };

            let status = if (first & 0x80) != 0 {
                tpos += 1;
                if first < 0xF0 {
                    running_status = first;
                }
                first
            } else if running_status != 0 {
                running_status
            } else {
                break;
            };

            if status == 0xFF {
                let Some(&meta_type) = raw.get(tpos) else {
                    break;
                };
                tpos += 1;
                let Some(mlen) = read_midi_vlq(raw, &mut tpos) else {
                    break;
                };
                let mlen = mlen as usize;
                if tpos + mlen > trk_end {
                    break;
                }
                if meta_type == 0x51 && mlen == 3 {
                    let us = ((raw[tpos] as u32) << 16)
                        | ((raw[tpos + 1] as u32) << 8)
                        | (raw[tpos + 2] as u32);
                    if us > 0 {
                        events.push((abs_tick, order, RawMidiEv::Tempo(us)));
                        order += 1;
                    }
                } else if meta_type == 0x2F {
                    break;
                }
                tpos += mlen;
                continue;
            }

            if status == 0xF0 || status == 0xF7 {
                let Some(slen) = read_midi_vlq(raw, &mut tpos) else {
                    break;
                };
                tpos = tpos.saturating_add(slen as usize);
                continue;
            }

            let kind = status & 0xF0;
            let chan = status & 0x0F;
            match kind {
                0x80 => {
                    if tpos + 2 > trk_end {
                        break;
                    }
                    let note = raw[tpos] & 0x7F;
                    tpos += 2;
                    events.push((
                        abs_tick,
                        order,
                        RawMidiEv::Cmd(SeqCmd::NoteOff { chan, note }),
                    ));
                    order += 1;
                }
                0x90 => {
                    if tpos + 2 > trk_end {
                        break;
                    }
                    let note = raw[tpos] & 0x7F;
                    let vel = raw[tpos + 1] & 0x7F;
                    tpos += 2;
                    let cmd = if vel == 0 {
                        SeqCmd::NoteOff { chan, note }
                    } else {
                        SeqCmd::NoteOn { chan, note, vel }
                    };
                    events.push((abs_tick, order, RawMidiEv::Cmd(cmd)));
                    order += 1;
                }
                0xA0 => {
                    tpos += 2;
                }
                0xB0 => {
                    if tpos + 2 > trk_end {
                        break;
                    }
                    let cc = raw[tpos] & 0x7F;
                    let val = raw[tpos + 1] & 0x7F;
                    tpos += 2;
                    let maybe_cmd = match cc {
                        7 => Some(SeqCmd::Volume { chan, vol: val }),
                        10 => Some(SeqCmd::Pan { chan, pan: val }),
                        11 => Some(SeqCmd::Expression { chan, expr: val }),
                        120 | 123 => Some(SeqCmd::AllNotesOff { chan }),
                        _ => None,
                    };
                    if let Some(c) = maybe_cmd {
                        events.push((abs_tick, order, RawMidiEv::Cmd(c)));
                        order += 1;
                    }
                }
                0xC0 => {
                    if tpos >= trk_end {
                        break;
                    }
                    let prog = raw[tpos] & 0x7F;
                    tpos += 1;
                    events.push((
                        abs_tick,
                        order,
                        RawMidiEv::Cmd(SeqCmd::Program { chan, prog }),
                    ));
                    order += 1;
                }
                0xD0 => {
                    tpos += 1;
                }
                0xE0 => {
                    if tpos + 2 > trk_end {
                        break;
                    }
                    let lsb = raw[tpos] & 0x7F;
                    let msb = raw[tpos + 1] & 0x7F;
                    tpos += 2;
                    let val14 = ((msb as i32) << 7) | (lsb as i32); // 0..16383, center 8192
                    let bend = ((val14 - 8192) / 128).clamp(-64, 63) as i8;
                    events.push((
                        abs_tick,
                        order,
                        RawMidiEv::Cmd(SeqCmd::PitchBend { chan, bend }),
                    ));
                    order += 1;
                }
                _ => break,
            }
        }
        pos = trk_end;
    }

    if events.is_empty() {
        return None;
    }
    events.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut cmds = PsramVec::with_capacity(events.len() + 256);
    let mut cur_tick = 0u64;
    let mut us_per_qn = 500_000u64; // 120 BPM default
    let mut rem_num = 0u128;
    let denom = (tpqn as u128) * 1_000_000u128;
    let mut total_ticks = 0u64;

    for &(ev_tick_u32, _, ev) in &events {
        let ev_tick = ev_tick_u32 as u64;
        if ev_tick > cur_tick {
            let delta = (ev_tick - cur_tick) as u128;
            cur_tick = ev_tick;
            rem_num += delta * (us_per_qn as u128) * (TICK_HZ as u128);
            let ticks_280 = (rem_num / denom) as u64;
            rem_num %= denom;
            if ticks_280 > 0 {
                push_delay_280(&mut cmds, ticks_280, &mut total_ticks);
            }
        }
        match ev {
            RawMidiEv::Tempo(us) => us_per_qn = us as u64,
            RawMidiEv::Cmd(c) => cmds.push(c),
        }
    }

    if total_ticks == 0 || cmds.is_empty() {
        None
    } else {
        Some(cmds)
    }
}

/// Built-in driving FM thrash-metal loop used only when no WAD is present (`DEMO` map).
fn builtin_demo_track() -> PsramVec<SeqCmd> {
    let mut cmds = PsramVec::from_slice(&[
        SeqCmd::Program { chan: 0, prog: 30 }, // Distortion Guitar
        SeqCmd::Volume { chan: 0, vol: 112 },
        SeqCmd::Pan { chan: 0, pan: 46 },
        SeqCmd::Program { chan: 1, prog: 34 }, // Picked Bass
        SeqCmd::Volume { chan: 1, vol: 118 },
        SeqCmd::Pan { chan: 1, pan: 64 },
        SeqCmd::Program { chan: 2, prog: 29 }, // Overdriven Guitar harmony
        SeqCmd::Volume { chan: 2, vol: 98 },
        SeqCmd::Pan { chan: 2, pan: 84 },
        SeqCmd::Volume { chan: 9, vol: 120 },
    ]);

    // 16-step driving E-minor riff bars (E2 pedal + chromatic power accents)
    const RIFF_BARS: [[u8; 8]; 4] = [
        [40, 40, 52, 40, 40, 50, 40, 48],
        [40, 40, 46, 40, 40, 47, 48, 46],
        [40, 40, 52, 40, 40, 50, 40, 48],
        [40, 40, 46, 40, 43, 43, 42, 42],
    ];
    let step_ticks: u16 = 34; // ~205 BPM eighth-note thrash pulse

    for (bar_idx, bar) in RIFF_BARS.iter().enumerate() {
        for (s, &n) in bar.iter().enumerate() {
            let accent = n > 40;
            let vel = if accent { 118 } else { 96 };
            cmds.push(SeqCmd::NoteOn {
                chan: 0,
                note: n + 12,
                vel,
            });
            if accent {
                cmds.push(SeqCmd::NoteOn {
                    chan: 2,
                    note: n + 19,
                    vel: 102,
                });
            }
            cmds.push(SeqCmd::NoteOn {
                chan: 1,
                note: n,
                vel: 112,
            });

            // Drums: kick on 0, 2, 5, snare on 4, closed/open hats every step
            if matches!(s, 0 | 2 | 5) {
                cmds.push(SeqCmd::NoteOn {
                    chan: 9,
                    note: 36,
                    vel: 124,
                });
            }
            if s == 4 {
                cmds.push(SeqCmd::NoteOn {
                    chan: 9,
                    note: 38,
                    vel: 122,
                });
            }
            let hat = if bar_idx == 3 && s == 7 {
                49
            } else if s % 2 == 0 {
                42
            } else {
                46
            };
            cmds.push(SeqCmd::NoteOn {
                chan: 9,
                note: hat,
                vel: if s % 2 == 0 { 96 } else { 82 },
            });

            cmds.push(SeqCmd::Delay(step_ticks - 6));

            cmds.push(SeqCmd::NoteOff {
                chan: 0,
                note: n + 12,
            });
            if accent {
                cmds.push(SeqCmd::NoteOff {
                    chan: 2,
                    note: n + 19,
                });
            }
            cmds.push(SeqCmd::NoteOff { chan: 1, note: n });
            cmds.push(SeqCmd::Delay(6));
        }
    }
    cmds
}
