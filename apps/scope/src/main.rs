//! scope - RP2040 lab module app: oscilloscope + multimeter / component tester.
//! Talks to the module on the rear expansion bay through `sdk::modbay` (ABI v8).
#![no_std]
#![no_main]

extern crate alloc;

use alloc::{format, string::String, sync::Arc, vec, vec::Vec};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU8, Ordering::Relaxed};
use cyberdeck_sdk::{
    abi::{APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK, APP_FLAG_SINGLETON},
    audio, export_app, fs,
    gfx::{StripCanvas, ThemeRgb666},
    modbay, sleep_ms,
    sync::{slot_channel, SlotReceiver, SlotSender, WorkerThread},
    time_us, AppAction, CyberdeckApp, HostContext,
};
use embedded_graphics::{
    pixelcolor::Rgb666,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};

const LCD_W: i32 = 480;
const HDR_Y: i32 = 18;
const HDR_H: i32 = 20;
const PLOT_Y: i32 = 40;
const PLOT_H: i32 = 200;
const INFO_Y: i32 = 242;
const INFO_H: i32 = 20;
const BTN_Y: i32 = 264;
const BTN_H: i32 = 36;
const STRIP_MAX_H: i32 = 18; // 480 * 18 px fits the host DMA strip buffer

const MAX_SAMPLES: usize = 480;
const MAX_RATE: u32 = 500_000;
const TIMEBASES_US: [u32; 11] = [20, 50, 100, 200, 500, 1000, 2000, 5000, 10_000, 20_000, 50_000];
const DEFAULT_TB: u8 = 5; // 1 ms/div
const CFG_PATH: &str = "/sdcard/user/.config/scope.ini";

const MODE_SCOPE: u8 = 0;
const MODE_DMM: u8 = 1;
const DMM_NAMES: [&str; 4] = ["V", "OHM", "DIODE", "CONT"];
const TRIG_NAMES: [&str; 3] = ["AUTO", "RISE", "FALL"];
const SCOPE_BTNS: [&str; 6] = ["TB-", "TB+", "TRIG", "LVL-", "LVL+", "HOLD"];

struct Shared {
    stop: AtomicBool,
    mode: AtomicU8,
    dmm: AtomicU8,
    tb: AtomicU8,
    trig: AtomicU8,
    level: AtomicU16,
    hold: AtomicBool,
}

enum Msg {
    Scope {
        rate: u32,
        samples: Vec<u16>,
    },
    Dmm {
        mode: u8,
        value: i32,
    },
    Err(i32),
}

/// `rx` is declared first so it drops before the worker is joined (unblocks `send`).
struct Acq {
    rx: SlotReceiver<Msg>,
    _worker: WorkerThread,
}

struct Cfg {
    vref_mv: f32,
    probe_scale: f32,
    dmm_v_scale: f32,
    dmm_v_offset: f32,
}

fn load_cfg() -> Cfg {
    let mut c = Cfg {
        vref_mv: 3300.0,
        probe_scale: 1.0,
        dmm_v_scale: 1.0,
        dmm_v_offset: 0.0,
    };
    if let Ok(raw) = fs::read(CFG_PATH) {
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines() {
            let t = line.trim();
            if t.starts_with('#') || t.starts_with(';') {
                continue;
            }
            if let Some((k, v)) = t.split_once('=') {
                let Ok(f) = v.trim().parse::<f32>() else {
                    continue;
                };
                match k.trim() {
                    "vref_mv" if f > 100.0 => c.vref_mv = f,
                    "probe_scale" if f > 0.0 => c.probe_scale = f,
                    "dmm_v_scale" if f > 0.0 => c.dmm_v_scale = f,
                    "dmm_v_offset" => c.dmm_v_offset = f,
                    _ => {}
                }
            }
        }
    }
    c
}

fn kv_i32(text: &str, key: &str) -> Option<i32> {
    text.split(';').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if k.trim() == key {
            v.trim().parse().ok()
        } else {
            None
        }
    })
}

fn worker_loop(sh: Arc<Shared>, tx: SlotSender<Msg>) {
    let mut buf = vec![0u8; 8 + 2 * MAX_SAMPLES];
    while !sh.stop.load(Relaxed) {
        if !modbay::is_connected() {
            if tx.send(Msg::Err(modbay::ERR_NOT_CONNECTED)).is_err() {
                break;
            }
            sleep_ms(300);
            continue;
        }
        if sh.mode.load(Relaxed) == MODE_SCOPE {
            if sh.hold.load(Relaxed) {
                sleep_ms(60);
                continue;
            }
            let tb_us = TIMEBASES_US[sh.tb.load(Relaxed) as usize % TIMEBASES_US.len()];
            let span_us = tb_us * 10;
            let n = ((span_us as u64 * MAX_RATE as u64 / 1_000_000) as usize).clamp(32, MAX_SAMPLES);
            let rate = ((n as u64 * 1_000_000) / span_us as u64) as u32;
            let cmd = format!(
                "SC {} {} {} {}",
                rate,
                n,
                sh.trig.load(Relaxed),
                sh.level.load(Relaxed)
            );
            let timeout = (span_us / 1000) * 3 + 400;
            let msg = match modbay::cmd(&cmd, &mut buf, timeout) {
                Ok(len) if len >= 6 => {
                    let rate_got = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]).max(1);
                    let cnt = (len - 6) / 2;
                    let samples: Vec<u16> = (0..cnt)
                        .map(|i| u16::from_le_bytes([buf[6 + 2 * i], buf[7 + 2 * i]]) & 0x0FFF)
                        .collect();
                    Msg::Scope {
                        rate: rate_got,
                        samples,
                    }
                }
                Ok(_) => Msg::Err(modbay::ERR_DEVICE),
                Err(e) => Msg::Err(e),
            };
            let failed = matches!(msg, Msg::Err(_));
            if tx.send(msg).is_err() {
                break;
            }
            if failed {
                sleep_ms(200);
            }
        } else {
            let m = sh.dmm.load(Relaxed) % 4;
            let cmd = ["DM V", "DM R", "DM D", "DM C"][m as usize];
            let msg = match modbay::cmd(cmd, &mut buf[..128], 600) {
                Ok(len) => {
                    let txt = core::str::from_utf8(&buf[..len]).unwrap_or("");
                    match kv_i32(txt, "val") {
                        Some(v) => Msg::Dmm { mode: m, value: v },
                        None => Msg::Err(modbay::ERR_DEVICE),
                    }
                }
                Err(e) => Msg::Err(e),
            };
            if tx.send(msg).is_err() {
                break;
            }
            sleep_ms(120);
        }
    }
}

// ---------------------------------------------------------------------------
// Drawing helpers
// ---------------------------------------------------------------------------

/// Fills `(x, y, w, h)` in absolute screen coords, clipped to the current strip.
fn rect(c: &mut StripCanvas<'_>, sy: i32, x: i32, y: i32, w: i32, h: i32, color: Rgb666) {
    let sh = c.size().height as i32;
    let y0 = (y - sy).max(0);
    let y1 = (y + h - sy).min(sh);
    let x0 = x.max(0);
    let x1 = (x + w).min(LCD_W);
    if y1 <= y0 || x1 <= x0 {
        return;
    }
    let _ = Rectangle::new(Point::new(x0, y0), Size::new((x1 - x0) as u32, (y1 - y0) as u32))
        .into_styled(PrimitiveStyleBuilder::new().fill_color(color).build())
        .draw(c);
}

fn text(c: &mut StripCanvas<'_>, sy: i32, x: i32, y: i32, s: &str, color: Rgb666) {
    let _ = c.draw_text(x, y - sy, s, color);
}

fn text_in_box(c: &mut StripCanvas<'_>, sy: i32, x: i32, y: i32, w: i32, h: i32, s: &str, color: Rgb666) {
    c.draw_text_in_box(x, y - sy, w, h, s, color);
}

/// Renders region `[y, y+h)` across the full width in strips; `f(canvas, strip_y)`.
fn draw_region(
    ctx: &mut HostContext<'_>,
    y: i32,
    h: i32,
    bg: Rgb666,
    f: &dyn Fn(&mut StripCanvas<'_>, i32),
) {
    let mut sy = y;
    while sy < y + h {
        let sh = (y + h - sy).min(STRIP_MAX_H);
        ctx.draw_canvas_strip(0, sy as u16, LCD_W as u16, sh as u16, bg, |c| f(c, sy));
        sy += sh;
    }
}

const SEG_W: i32 = 40;
const SEG_H: i32 = 80;
const SEG_T: i32 = 8;

fn seg_mask(ch: char) -> u8 {
    match ch {
        '0' | 'O' => 0x3F,
        '1' => 0x06,
        '2' => 0x5B,
        '3' => 0x4F,
        '4' => 0x66,
        '5' => 0x6D,
        '6' => 0x7D,
        '7' => 0x07,
        '8' => 0x7F,
        '9' => 0x6F,
        '-' => 0x40,
        'L' => 0x38,
        'E' => 0x79,
        'r' => 0x50,
        _ => 0,
    }
}

fn seg_text_width(s: &str) -> i32 {
    s.chars()
        .map(|c| if c == '.' { SEG_T + 6 } else { SEG_W + 10 })
        .sum::<i32>()
        - 10
}

fn draw_seg_text(c: &mut StripCanvas<'_>, sy: i32, x: i32, y: i32, s: &str, color: Rgb666) {
    let (w, h, t) = (SEG_W, SEG_H, SEG_T);
    let mut cx = x;
    for ch in s.chars() {
        if ch == '.' {
            rect(c, sy, cx, y + h - t, t, t, color);
            cx += t + 6;
            continue;
        }
        let m = seg_mask(ch);
        let segs = [
            (t, 0, w - 2 * t, t),
            (w - t, t, t, h / 2 - t),
            (w - t, h / 2, t, h / 2 - t),
            (t, h - t, w - 2 * t, t),
            (0, h / 2, t, h / 2 - t),
            (0, t, t, h / 2 - t),
            (t, h / 2 - t / 2, w - 2 * t, t),
        ];
        for (i, (sx, syy, sw, shh)) in segs.iter().enumerate() {
            if m & (1 << i) != 0 {
                rect(c, sy, cx + sx, y + syy, *sw, *shh, color);
            }
        }
        cx += w + 10;
    }
}

fn fmt_volts(v: f32) -> String {
    if v.abs() < 10.0 {
        format!("{:.3}", v)
    } else {
        format!("{:.2}", v)
    }
}

fn fmt_freq(f: f32) -> String {
    if f >= 1_000_000.0 {
        format!("{:.2}MHz", f / 1_000_000.0)
    } else if f >= 1000.0 {
        format!("{:.2}kHz", f / 1000.0)
    } else {
        format!("{:.1}Hz", f)
    }
}

fn fmt_tb(us: u32) -> String {
    if us >= 1000 {
        format!("{}ms/div", us / 1000)
    } else {
        format!("{}us/div", us)
    }
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

struct ScopeApp {
    sh: Arc<Shared>,
    acq: Option<Acq>,
    cfg: Cfg,
    samples: Vec<u16>,
    rate: u32,
    dmm_value: Option<(u8, i32)>,
    connected: bool,
    last_err: i32,
    dirty_chrome: bool,
    dirty_main: bool,
    dirty_info: bool,
    beep_pcm: Vec<u8>,
    beep_last_us: i64,
    mixer_on: bool,
}

impl Drop for ScopeApp {
    fn drop(&mut self) {
        self.sh.stop.store(true, Relaxed);
        if self.mixer_on {
            audio::mixer_stop();
        }
    }
}

impl ScopeApp {
    fn mode(&self) -> u8 {
        self.sh.mode.load(Relaxed)
    }

    fn counts_to_v(&self, c: f32) -> f32 {
        c * self.cfg.vref_mv / 4095.0 / 1000.0 * self.cfg.probe_scale
    }

    fn mark_all(&mut self) {
        self.dirty_chrome = true;
        self.dirty_main = true;
        self.dirty_info = true;
    }

    fn set_mode(&mut self, m: u8) {
        if self.mode() != m {
            self.sh.mode.store(m, Relaxed);
            self.dmm_value = None;
            self.mark_all();
        }
    }

    fn set_dmm(&mut self, m: u8) {
        self.sh.dmm.store(m % 4, Relaxed);
        self.dmm_value = None;
        self.mark_all();
    }

    fn step_tb(&mut self, up: bool) {
        let cur = self.sh.tb.load(Relaxed) as i32;
        let next = (cur + if up { 1 } else { -1 }).clamp(0, TIMEBASES_US.len() as i32 - 1);
        self.sh.tb.store(next as u8, Relaxed);
        self.dirty_info = true;
    }

    fn step_level(&mut self, up: bool) {
        let cur = self.sh.level.load(Relaxed) as i32;
        let next = (cur + if up { 128 } else { -128 }).clamp(0, 4095);
        self.sh.level.store(next as u16, Relaxed);
        self.dirty_main = true;
        self.dirty_info = true;
    }

    fn cycle_trig(&mut self) {
        let t = (self.sh.trig.load(Relaxed) + 1) % 3;
        self.sh.trig.store(t, Relaxed);
        self.dirty_info = true;
        self.dirty_main = true;
    }

    fn toggle_hold(&mut self) {
        let h = !self.sh.hold.load(Relaxed);
        self.sh.hold.store(h, Relaxed);
        self.dirty_chrome = true;
    }

    fn handle_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Scope { rate, samples } => {
                if !self.connected {
                    self.dirty_chrome = true;
                }
                self.connected = true;
                self.last_err = 0;
                self.rate = rate;
                self.samples = samples;
                self.dirty_main = true;
                self.dirty_info = true;
            }
            Msg::Dmm { mode, value } => {
                if !self.connected {
                    self.dirty_chrome = true;
                }
                self.connected = true;
                self.last_err = 0;
                if self.dmm_value != Some((mode, value)) {
                    self.dmm_value = Some((mode, value));
                    self.dirty_main = true;
                }
                if mode == 3 && (0..50).contains(&value) {
                    self.beep();
                }
            }
            Msg::Err(e) => {
                let was_connected = self.connected;
                self.connected = e != modbay::ERR_NOT_CONNECTED && modbay::is_connected();
                if was_connected != self.connected || self.last_err != e {
                    self.last_err = e;
                    self.mark_all();
                }
            }
        }
    }

    fn beep(&mut self) {
        let now = time_us();
        if now - self.beep_last_us < 250_000 {
            return;
        }
        self.beep_last_us = now;
        if !self.mixer_on {
            self.mixer_on = audio::mixer_start() == 0;
        }
        if self.mixer_on {
            unsafe {
                audio::sfx_submit(self.beep_pcm.as_ptr(), self.beep_pcm.len() as u32, 8000, 70, 70);
            }
        }
    }

    // ---- rendering ----

    fn render(&mut self, ctx: &mut HostContext<'_>) {
        let theme = ThemeRgb666::from(ctx.ui_config().theme);
        if self.dirty_chrome {
            self.dirty_chrome = false;
            self.render_header(ctx, &theme);
            self.render_buttons(ctx, &theme);
        }
        if self.dirty_main {
            self.dirty_main = false;
            if self.mode() == MODE_SCOPE {
                self.render_plot(ctx, &theme);
            } else {
                self.render_dmm(ctx, &theme);
            }
        }
        if self.dirty_info {
            self.dirty_info = false;
            self.render_info(ctx, &theme);
        }
    }

    fn render_header(&self, ctx: &mut HostContext<'_>, th: &ThemeRgb666) {
        let mode = self.mode();
        let hold = self.sh.hold.load(Relaxed);
        let connected = self.connected;
        draw_region(ctx, HDR_Y, HDR_H, th.surface, &|c, sy| {
            for (i, label) in ["1 SCOPE", "2 DMM"].iter().enumerate() {
                let x = i as i32 * 110;
                let active = i as u8 == mode;
                if active {
                    rect(c, sy, x, HDR_Y, 108, HDR_H, th.accent);
                }
                text_in_box(c, sy, x, HDR_Y, 108, HDR_H, label, if active { th.fg } else { th.mid });
            }
            if hold && mode == MODE_SCOPE {
                text(c, sy, 240, HDR_Y + 3, "HOLD", th.warning);
            }
            let (st, col) = if connected {
                ("RP2040 LAB  OK", th.success)
            } else {
                ("NO MODULE", th.error)
            };
            let w = st.chars().count() as i32 * c.font_w() as i32;
            text(c, sy, LCD_W - w - 6, HDR_Y + 3, st, col);
        });
    }

    fn render_buttons(&self, ctx: &mut HostContext<'_>, th: &ThemeRgb666) {
        let mode = self.mode();
        let dmm = self.sh.dmm.load(Relaxed);
        let hold = self.sh.hold.load(Relaxed);
        draw_region(ctx, BTN_Y, BTN_H, th.bg, &|c, sy| {
            if mode == MODE_SCOPE {
                for (i, label) in SCOPE_BTNS.iter().enumerate() {
                    let x = i as i32 * 80;
                    let on = i == 5 && hold;
                    rect(c, sy, x + 2, BTN_Y + 2, 76, BTN_H - 4, th.border);
                    rect(c, sy, x + 3, BTN_Y + 3, 74, BTN_H - 6, if on { th.warning } else { th.surface });
                    text_in_box(c, sy, x + 2, BTN_Y + 2, 76, BTN_H - 4, label, if on { th.bg } else { th.fg });
                }
            } else {
                for (i, label) in DMM_NAMES.iter().enumerate() {
                    let x = i as i32 * 120;
                    let on = i as u8 == dmm;
                    rect(c, sy, x + 2, BTN_Y + 2, 116, BTN_H - 4, th.border);
                    rect(c, sy, x + 3, BTN_Y + 3, 114, BTN_H - 6, if on { th.accent } else { th.surface });
                    text_in_box(c, sy, x + 2, BTN_Y + 2, 116, BTN_H - 4, label, if on { th.fg } else { th.mid });
                }
            }
        });
    }

    fn render_plot(&self, ctx: &mut HostContext<'_>, th: &ThemeRgb666) {
        let n = self.samples.len();
        let show_wave = self.connected && n >= 2;
        let mut ys: Vec<i32> = Vec::new();
        if show_wave {
            ys.reserve(LCD_W as usize);
            for x in 0..LCD_W as usize {
                let idx = x * (n - 1) / (LCD_W as usize - 1);
                let v = self.samples[idx] as i32;
                ys.push(PLOT_Y + (PLOT_H - 1) - v * (PLOT_H - 1) / 4095);
            }
        }
        let lvl = self.sh.level.load(Relaxed) as i32;
        let lvl_y = PLOT_Y + (PLOT_H - 1) - lvl * (PLOT_H - 1) / 4095;
        let trig_on = self.sh.trig.load(Relaxed) != 0;
        let connected = self.connected;
        draw_region(ctx, PLOT_Y, PLOT_H, th.bg, &|c, sy| {
            // Grid: 10 x 8 divisions, dotted
            for gx in 0..=10 {
                let x = (gx * (LCD_W - 1)) / 10;
                let col = if gx == 5 { th.mid } else { th.border };
                let mut y = PLOT_Y;
                while y < PLOT_Y + PLOT_H {
                    rect(c, sy, x, y, 1, 1, col);
                    y += 3;
                }
            }
            for gy in 0..=8 {
                let y = PLOT_Y + (gy * (PLOT_H - 1)) / 8;
                let col = if gy == 4 { th.mid } else { th.border };
                let mut x = 0;
                while x < LCD_W {
                    rect(c, sy, x, y, 1, 1, col);
                    x += 3;
                }
            }
            if trig_on {
                let mut x = 0;
                while x < LCD_W {
                    rect(c, sy, x, lvl_y, 4, 1, th.warning);
                    x += 8;
                }
            }
            if show_wave {
                let mut prev = ys[0];
                for (x, &y) in ys.iter().enumerate() {
                    let (a, b) = if y < prev { (y, prev) } else { (prev, y) };
                    rect(c, sy, x as i32, a, 1, (b - a + 1).max(1), th.info);
                    prev = y;
                }
            } else {
                let msg = if connected {
                    "Waiting for samples..."
                } else {
                    "RP2040 module not connected - plug it into the rear bay"
                };
                text_in_box(c, sy, 0, PLOT_Y + PLOT_H / 2 - 10, LCD_W, 20, msg, th.mid);
            }
        });
    }

    fn scope_stats(&self) -> Option<(f32, f32, f32)> {
        let n = self.samples.len();
        if n < 2 {
            return None;
        }
        let mut mn = 4095u16;
        let mut mx = 0u16;
        for &s in &self.samples {
            mn = mn.min(s);
            mx = mx.max(s);
        }
        let mid = (mn as i32 + mx as i32) / 2;
        let hyst = ((mx as i32 - mn as i32) / 10).max(8);
        let mut armed = false;
        let mut first: Option<usize> = None;
        let mut last = 0usize;
        let mut edges = 0u32;
        for (i, &s) in self.samples.iter().enumerate() {
            let s = s as i32;
            if s < mid - hyst {
                armed = true;
            } else if armed && s > mid + hyst {
                armed = false;
                edges += 1;
                if first.is_none() {
                    first = Some(i);
                }
                last = i;
            }
        }
        let freq = match first {
            Some(f) if edges >= 2 && last > f => {
                (edges - 1) as f32 * self.rate as f32 / (last - f) as f32
            }
            _ => 0.0,
        };
        Some((self.counts_to_v(mn as f32), self.counts_to_v(mx as f32), freq))
    }

    fn render_info(&self, ctx: &mut HostContext<'_>, th: &ThemeRgb666) {
        let left: String;
        let right: String;
        if self.mode() == MODE_SCOPE {
            left = match self.scope_stats() {
                Some((mn, mx, f)) if self.connected => {
                    let fs = if f > 0.0 { fmt_freq(f) } else { String::from("--") };
                    format!(
                        "Vpp {}V  min {}  max {}  f {}",
                        fmt_volts(mx - mn),
                        fmt_volts(mn),
                        fmt_volts(mx),
                        fs
                    )
                }
                _ => String::from("Probe: GP26 (0..3.3V x probe_scale)"),
            };
            let tb = TIMEBASES_US[self.sh.tb.load(Relaxed) as usize % TIMEBASES_US.len()];
            let trig = self.sh.trig.load(Relaxed) as usize % 3;
            let lvl_v = self.counts_to_v(self.sh.level.load(Relaxed) as f32);
            right = format!("{} {} {}V", fmt_tb(tb), TRIG_NAMES[trig], fmt_volts(lvl_v));
        } else {
            left = String::from("V: GP27   R/DIODE/CONT: part between GP28 and GND");
            right = String::new();
        }
        draw_region(ctx, INFO_Y, INFO_H, th.surface, &|c, sy| {
            text(c, sy, 4, INFO_Y + 3, &left, th.fg);
            if !right.is_empty() {
                let w = right.chars().count() as i32 * c.font_w() as i32;
                text(c, sy, LCD_W - w - 4, INFO_Y + 3, &right, th.warning);
            }
        });
    }

    fn render_dmm(&self, ctx: &mut HostContext<'_>, th: &ThemeRgb666) {
        let dmm = self.sh.dmm.load(Relaxed) % 4;
        let title = ["DC VOLTAGE", "RESISTANCE", "DIODE TEST", "CONTINUITY"][dmm as usize];
        let (value, unit, verdict, vcol): (String, &str, &str, Rgb666) = match self.dmm_value {
            _ if !self.connected => (String::from("----"), "", "Module not connected", th.error),
            Some((m, v)) if m == dmm => match m {
                0 => {
                    let volts = (v as f32 / 1000.0 * self.cfg.dmm_v_scale + self.cfg.dmm_v_offset)
                        .max(0.0);
                    (fmt_volts(volts), "V", "", th.info)
                }
                1 => {
                    if v < 0 {
                        (String::from("OL"), "Ohm", "Open circuit", th.mid)
                    } else if v < 1000 {
                        (format!("{}", v), "Ohm", "", th.info)
                    } else if v < 1_000_000 {
                        (format!("{:.2}", v as f32 / 1000.0), "kOhm", "", th.info)
                    } else {
                        (format!("{:.2}", v as f32 / 1_000_000.0), "MOhm", "", th.info)
                    }
                }
                2 => {
                    if v < 0 {
                        (String::from("OL"), "V", "Open / reversed", th.mid)
                    } else if v < 100 {
                        (fmt_volts(v as f32 / 1000.0), "V", "Short", th.error)
                    } else {
                        (fmt_volts(v as f32 / 1000.0), "V", "Diode OK (Vf)", th.success)
                    }
                }
                _ => {
                    if v >= 0 && v < 50 {
                        (format!("{}", v), "Ohm", "CONNECTED", th.success)
                    } else if v < 0 {
                        (String::from("OL"), "Ohm", "Open", th.mid)
                    } else {
                        (format!("{}", v), "Ohm", "Open", th.mid)
                    }
                }
            },
            _ => (String::from("----"), "", "Measuring...", th.mid),
        };
        let vw = seg_text_width(&value);
        draw_region(ctx, PLOT_Y, PLOT_H, th.bg, &|c, sy| {
            text(c, sy, 8, PLOT_Y + 6, title, th.mid);
            let fw = c.font_w() as i32;
            let unit_w = unit.chars().count() as i32 * fw;
            let total = vw + 12 + unit_w;
            let x0 = ((LCD_W - total) / 2).max(4);
            let y0 = PLOT_Y + 40;
            draw_seg_text(c, sy, x0, y0, &value, vcol);
            text(c, sy, x0 + vw + 12, y0 + SEG_H - c.font_h() as i32, unit, th.fg);
            if !verdict.is_empty() {
                text_in_box(c, sy, 0, y0 + SEG_H + 16, LCD_W, 20, verdict, vcol);
            }
        });
    }

    // ---- input ----

    fn handle_tap(&mut self, px: i32, py: i32) {
        if py >= HDR_Y && py < HDR_Y + HDR_H {
            if px < 110 {
                self.set_mode(MODE_SCOPE);
            } else if px < 220 {
                self.set_mode(MODE_DMM);
            }
        } else if py >= BTN_Y && py < BTN_Y + BTN_H {
            if self.mode() == MODE_SCOPE {
                match px / 80 {
                    0 => self.step_tb(false),
                    1 => self.step_tb(true),
                    2 => self.cycle_trig(),
                    3 => self.step_level(false),
                    4 => self.step_level(true),
                    _ => self.toggle_hold(),
                }
            } else {
                self.set_dmm((px / 120).clamp(0, 3) as u8);
            }
        } else if py >= PLOT_Y && py < PLOT_Y + PLOT_H && self.mode() == MODE_SCOPE {
            self.toggle_hold();
        }
    }
}

impl CyberdeckApp for ScopeApp {
    fn new(_ctx: &mut HostContext<'_>, arg: &str) -> Self {
        let start_mode = if arg.trim().eq_ignore_ascii_case("dmm") {
            MODE_DMM
        } else {
            MODE_SCOPE
        };
        let sh = Arc::new(Shared {
            stop: AtomicBool::new(false),
            mode: AtomicU8::new(start_mode),
            dmm: AtomicU8::new(0),
            tb: AtomicU8::new(DEFAULT_TB),
            trig: AtomicU8::new(1),
            level: AtomicU16::new(2048),
            hold: AtomicBool::new(false),
        });
        let (tx, rx) = slot_channel::<Msg>();
        let sh_w = Arc::clone(&sh);
        let worker = WorkerThread::spawn_pinned(12 * 1024, -1, move || worker_loop(sh_w, tx));

        // 2 kHz square-wave beep, 80 ms @ 8 kHz, unsigned 8-bit PCM
        let beep_pcm: Vec<u8> = (0..640).map(|i| if (i / 2) % 2 == 0 { 200 } else { 56 }).collect();

        Self {
            sh,
            acq: Some(Acq {
                rx,
                _worker: worker,
            }),
            cfg: load_cfg(),
            samples: Vec::new(),
            rate: 1,
            dmm_value: None,
            connected: modbay::is_connected(),
            last_err: 0,
            dirty_chrome: true,
            dirty_main: true,
            dirty_info: true,
            beep_pcm,
            beep_last_us: 0,
            mixer_on: false,
        }
    }

    fn tab_title(&self) -> String {
        String::from("scope")
    }

    fn flags(&self) -> u32 {
        APP_FLAG_NEEDS_TICK | APP_FLAG_FAST_TOUCH | APP_FLAG_SINGLETON
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.mark_all();
        self.render(ctx);
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        let msg = self.acq.as_ref().and_then(|a| a.rx.try_recv().ok());
        if let Some(m) = msg {
            self.handle_msg(m);
        }
        if self.dirty_chrome || self.dirty_main || self.dirty_info {
            self.render(ctx);
        }
        AppAction::None
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        _pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        if just_pressed {
            self.handle_tap(px, py);
            self.render(ctx);
        }
        AppAction::None
    }

    fn on_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        _modifiers: u8,
    ) -> AppAction {
        if event_type != 3 || keycode >= 0xE0 {
            return AppAction::None;
        }
        let scope = self.mode() == MODE_SCOPE;
        match keycode {
            0x50 if scope => self.step_tb(false),
            0x4F if scope => self.step_tb(true),
            0x52 if scope => self.step_level(true),
            0x51 if scope => self.step_level(false),
            0x50 => self.set_dmm((self.sh.dmm.load(Relaxed) + 3) % 4),
            0x4F => self.set_dmm((self.sh.dmm.load(Relaxed) + 1) % 4),
            _ => match ascii {
                b'1' => self.set_mode(MODE_SCOPE),
                b'2' => self.set_mode(MODE_DMM),
                b'[' if scope => self.step_tb(false),
                b']' if scope => self.step_tb(true),
                b't' if scope => self.cycle_trig(),
                b' ' | b'h' if scope => self.toggle_hold(),
                b'v' => {
                    self.set_mode(MODE_DMM);
                    self.set_dmm(0);
                }
                b'r' => {
                    self.set_mode(MODE_DMM);
                    self.set_dmm(1);
                }
                b'd' => {
                    self.set_mode(MODE_DMM);
                    self.set_dmm(2);
                }
                b'c' => {
                    self.set_mode(MODE_DMM);
                    self.set_dmm(3);
                }
                b'q' => return AppAction::Close,
                _ => {}
            },
        }
        self.render(ctx);
        AppAction::None
    }
}

export_app!(ScopeApp);
