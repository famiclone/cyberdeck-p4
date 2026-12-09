use crate::cart::{Cartridge, SfxPattern, NOTES_PER_SFX, NUM_SFX};
use alloc::{boxed::Box, vec, vec::Vec};
use cyberdeck_sdk::audio;
use libm::powf;

pub const SFX_RATE_HZ: u32 = 11_025;
const SAMPLES_PER_SPEED_UNIT: usize = 92; // ~8.34 ms at 11025 Hz (matches PICO-8 183 @ 22050 Hz)
const MAX_TONE_SAMPLES: usize = 11_025; // up to 1.0s procedural tone per voice
const TONE_RING_SLOTS: usize = 6;

pub struct SfxEngine {
    mixer_started: bool,
    pub muted: bool,
    pitch_hz: Box<[f32]>,
    cache: Vec<Option<Box<[u8]>>>,
    tone_ring: Vec<Box<[u8]>>,
    tone_cursor: usize,
}

impl SfxEngine {
    #[inline(never)]
    pub fn new() -> Self {
        let mut pitch_hz = vec![65.40639f32; 64].into_boxed_slice();
        for (i, slot) in pitch_hz.iter_mut().enumerate() {
            *slot = 65.40639f32 * powf(2.0f32, ((i as f32) - 24.0f32) / 12.0f32);
        }
        let mut tone_ring = Vec::with_capacity(TONE_RING_SLOTS);
        for _ in 0..TONE_RING_SLOTS {
            tone_ring.push(vec![128u8; MAX_TONE_SAMPLES].into_boxed_slice());
        }
        Self {
            mixer_started: false,
            muted: false,
            pitch_hz,
            cache: vec![None; NUM_SFX],
            tone_ring,
            tone_cursor: 0,
        }
    }

    pub fn ensure_started(&mut self) {
        if !self.muted && !self.mixer_started {
            let _ = audio::mixer_start();
            self.mixer_started = true;
        }
    }

    pub fn stop_all(&mut self) {
        if self.mixer_started {
            audio::mixer_stop();
            self.mixer_started = false;
        }
    }

    /// Safely invalidates all cached SFX buffers (stops mixer first so no audio thread reads freed PCM).
    #[inline(never)]
    pub fn rebuild_from_cart(&mut self, cart: &Cartridge) {
        self.stop_all();
        for i in 0..NUM_SFX {
            if cart.sfx[i].is_empty() {
                self.cache[i] = None;
            } else {
                self.cache[i] = Some(self.bake_pattern(&cart.sfx[i], 0, NOTES_PER_SFX));
            }
        }
    }

    /// Re-bakes a single SFX slot.
    #[allow(dead_code)]
    #[inline(never)]
    pub fn invalidate_slot(&mut self, slot: usize, pat: &SfxPattern) {
        if slot >= NUM_SFX {
            return;
        }
        self.stop_all();
        if pat.is_empty() {
            self.cache[slot] = None;
        } else {
            self.cache[slot] = Some(self.bake_pattern(pat, 0, NOTES_PER_SFX));
        }
    }

    #[inline(never)]
    pub fn play_sfx(&mut self, idx: i32, cart: &Cartridge, offset: usize, length: usize) {
        if self.muted {
            return;
        }
        if idx < 0 {
            self.stop_all();
            return;
        }
        let slot = idx as usize;
        if slot >= NUM_SFX {
            return;
        }

        if offset == 0 && length >= NOTES_PER_SFX {
            if self.cache[slot].is_none() && !cart.sfx[slot].is_empty() {
                self.cache[slot] = Some(self.bake_pattern(&cart.sfx[slot], 0, NOTES_PER_SFX));
            }
            let ptr_len = self.cache[slot]
                .as_ref()
                .filter(|pcm| !pcm.is_empty())
                .map(|pcm| (pcm.as_ptr(), pcm.len() as u32));
            if let Some((ptr, len)) = ptr_len {
                self.ensure_started();
                unsafe {
                    audio::sfx_submit(ptr, len, SFX_RATE_HZ, 210, 210);
                }
            }
        } else {
            // Sub-slice play via fixed-address ring buffer
            let pat = &cart.sfx[slot];
            if pat.is_empty() {
                return;
            }
            let pcm = self.bake_pattern(pat, offset.min(31), length.clamp(1, 32));
            self.submit_ring_slice(&pcm, 210);
        }
    }

    #[inline(never)]
    pub fn play_tone(&mut self, freq_hz: f32, dur_ms: u32, wave: u8, vol: u8) {
        if self.muted || freq_hz <= 8.0 || dur_ms == 0 || vol == 0 {
            return;
        }
        let samples = (((dur_ms as usize) * (SFX_RATE_HZ as usize)) / 1000)
            .clamp(32, MAX_TONE_SAMPLES);
        let slot_idx = self.tone_cursor;
        self.tone_cursor = (self.tone_cursor + 1) % TONE_RING_SLOTS;

        let buf = &mut self.tone_ring[slot_idx];
        let amp = ((vol.min(7) as f32) / 7.0) * 96.0;
        let dt = 1.0 / (SFX_RATE_HZ as f32);
        let mut phase = 0.0f32;
        let mut lfsr: u32 = 0xACE1_1337;
        let mut noise_out = 0.0f32;

        for i in 0..samples {
            // Short anti-click envelope at start/end
            let env = if i < 24 {
                (i as f32) / 24.0
            } else if i + 48 > samples {
                ((samples - i) as f32) / 48.0
            } else {
                1.0
            };
            let s = osc_sample(wave & 7, phase, &mut lfsr, &mut noise_out);
            let v = (128.0 + s * amp * env).clamp(4.0, 251.0) as u8;
            buf[i] = v;
            phase += freq_hz * dt;
            if phase >= 1.0 {
                phase -= (phase as u32) as f32;
            }
        }

        let ptr = buf.as_ptr();
        self.ensure_started();
        unsafe {
            audio::sfx_submit(ptr, samples as u32, SFX_RATE_HZ, 200, 200);
        }
    }

    fn submit_ring_slice(&mut self, data: &[u8], vol: u8) {
        if data.is_empty() {
            return;
        }
        let n = data.len().min(MAX_TONE_SAMPLES);
        let slot_idx = self.tone_cursor;
        self.tone_cursor = (self.tone_cursor + 1) % TONE_RING_SLOTS;
        let ptr = {
            let buf = &mut self.tone_ring[slot_idx];
            buf[..n].copy_from_slice(&data[..n]);
            buf.as_ptr()
        };
        self.ensure_started();
        unsafe {
            audio::sfx_submit(ptr, n as u32, SFX_RATE_HZ, vol, vol);
        }
    }

    #[inline(never)]
    fn bake_pattern(&self, pat: &SfxPattern, start_note: usize, max_notes: usize) -> Box<[u8]> {
        let end_limit = (start_note + max_notes).min(NOTES_PER_SFX);
        // Trim trailing silent notes so SFX finishes cleanly
        let mut last_active = start_note;
        for i in start_note..end_limit {
            if pat.notes[i].vol > 0 {
                last_active = i + 1;
            }
        }
        if last_active <= start_note {
            return Vec::new().into_boxed_slice();
        }

        let spd = (pat.speed.max(1) as usize).min(64);
        let note_samples = spd * SAMPLES_PER_SPEED_UNIT;
        let total_samples = (last_active - start_note) * note_samples;
        let mut out = Vec::with_capacity(total_samples);

        let dt = 1.0f32 / (SFX_RATE_HZ as f32);
        let mut phase = 0.0f32;
        let mut lfsr: u32 = 0xBEEF_CAFE;
        let mut noise_out = 0.0f32;
        let mut prev_freq = self.pitch_hz[(pat.notes[start_note].pitch & 0x3F) as usize];

        for idx in start_note..last_active {
            let note = pat.notes[idx];
            if note.vol == 0 {
                out.resize(out.len() + note_samples, 128u8);
                continue;
            }

            let base_freq = self.pitch_hz[(note.pitch & 0x3F) as usize];
            let base_amp = ((note.vol.min(7) as f32) / 7.0f32) * 102.0f32;
            let group_base = (idx / 4) * 4;

            for s in 0..note_samples {
                let t = (s as f32) / (note_samples as f32);
                let mut freq = base_freq;
                let mut amp = base_amp;

                match note.effect & 7 {
                    1 => {
                        // Slide from previous note
                        freq = prev_freq + (base_freq - prev_freq) * t;
                    }
                    2 => {
                        // Vibrato
                        let vib = tri_wave(t * 6.0) * 0.035;
                        freq = base_freq * (1.0 + vib);
                    }
                    3 => {
                        // Drop (laser / kick drum sweep to zero)
                        freq = base_freq * (1.0 - t * 0.88);
                    }
                    4 => {
                        // Fade in
                        amp *= t;
                    }
                    5 => {
                        // Fade out
                        amp *= 1.0 - t;
                    }
                    6 | 7 => {
                        // Arpeggio fast / slow across 4-note group
                        let div = if (note.effect & 7) == 6 { 230 } else { 460 };
                        let sub = (s / div) & 3;
                        let arp_note = pat.notes[(group_base + sub).min(NOTES_PER_SFX - 1)];
                        freq = self.pitch_hz[(arp_note.pitch & 0x3F) as usize];
                    }
                    _ => {}
                }

                // Subtle de-click edge fade if next note is silent
                if s < 12 {
                    amp *= (s as f32) / 12.0;
                } else if s + 16 > note_samples
                    && (idx + 1 >= last_active || pat.notes[idx + 1].vol == 0)
                {
                    amp *= ((note_samples - s) as f32) / 16.0;
                }

                let osc = osc_sample(note.wave & 7, phase, &mut lfsr, &mut noise_out);
                let pcm = (128.0 + osc * amp).clamp(4.0, 251.0) as u8;
                out.push(pcm);

                phase += freq * dt;
                if phase >= 1.0 {
                    let wraps = phase as u32;
                    phase -= wraps as f32;
                    // Step LFSR on phase wrap for pitched retro noise
                    for _ in 0..wraps.min(4) {
                        let bit = ((lfsr >> 0) ^ (lfsr >> 1) ^ (lfsr >> 21) ^ (lfsr >> 31)) & 1;
                        lfsr = (lfsr >> 1) | (bit << 31);
                    }
                }
            }

            prev_freq = base_freq;
        }

        out.into_boxed_slice()
    }
}

impl Drop for SfxEngine {
    fn drop(&mut self) {
        self.stop_all();
    }
}

#[inline]
fn tri_wave(p: f32) -> f32 {
    let f = p - ((p as i32) as f32);
    let x = if f < 0.0 { f + 1.0 } else { f };
    if x < 0.5 {
        x * 4.0 - 1.0
    } else {
        3.0 - x * 4.0
    }
}

#[inline]
fn osc_sample(wave: u8, phase: f32, lfsr: &mut u32, noise_state: &mut f32) -> f32 {
    match wave {
        0 => {
            // Triangle
            tri_wave(phase)
        }
        1 => {
            // Tilted saw
            if phase < 0.875 {
                (phase / 0.875) * 2.0 - 1.0
            } else {
                1.0 - ((phase - 0.875) / 0.125) * 2.0
            }
        }
        2 => {
            // Sawtooth
            phase * 2.0 - 1.0
        }
        3 => {
            // Square (50% duty)
            if phase < 0.5 {
                0.85
            } else {
                -0.85
            }
        }
        4 => {
            // Pulse (25% duty)
            if phase < 0.25 {
                0.88
            } else {
                -0.88
            }
        }
        5 => {
            // Organ (triangle + octave triangle)
            let a = tri_wave(phase);
            let b = tri_wave(phase * 2.0);
            (a * 0.65 + b * 0.35).clamp(-1.0, 1.0)
        }
        6 => {
            // Pitched filtered LFSR noise
            let bit = ((*lfsr) ^ (*lfsr >> 2) ^ (*lfsr >> 6)) & 1;
            *lfsr = (*lfsr >> 1) | (bit << 15);
            let target = (((*lfsr & 0xFF) as f32) / 127.5) - 1.0;
            *noise_state += (target - *noise_state) * 0.42;
            *noise_state
        }
        _ => {
            // Phaser (detuned dual triangle)
            let a = tri_wave(phase);
            let b = tri_wave(phase * 1.985 + 0.25);
            (a + b) * 0.5
        }
    }
}
