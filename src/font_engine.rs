use crate::config::FONTS_DIR;
use ab_glyph_rasterizer::{point, Point as RastPoint, Rasterizer};
use core::ffi::c_void;
use embedded_graphics::{
    mono_font::{MonoFont, MonoTextStyleBuilder},
    pixelcolor::{Rgb666, RgbColor},
    prelude::*,
    text::{Baseline, Text},
};
use esp_idf_sys as sys;
use profont::{
    PROFONT_10_POINT, PROFONT_12_POINT, PROFONT_14_POINT, PROFONT_7_POINT, PROFONT_9_POINT,
};
use std::{
    fs,
    io::Read,
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
};

const MAX_FONT_FILE_BYTES: usize = 8 * 1024 * 1024; // 8 MB PSRAM streaming cap

/// TTF glyph edge rendering mode (`font_antialiasing` in config.ini).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontAntialiasing {
    /// Fractional positioning, soft coverage (original behavior).
    Smooth,
    /// Pixel-grid snapped stems + steep coverage curve.
    Sharp,
    /// Pixel-grid snapped, binary 1-bit coverage (no gray pixels).
    Mono,
}

impl FontAntialiasing {
    pub const DEFAULT: Self = Self::Smooth;

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "smooth" | "on" | "true" | "1" => Some(Self::Smooth),
            "sharp" => Some(Self::Sharp),
            "mono" | "off" | "false" | "0" | "none" => Some(Self::Mono),
            _ => None,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Smooth => 0,
            Self::Sharp => 1,
            Self::Mono => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Sharp,
            2 => Self::Mono,
            _ => Self::Smooth,
        }
    }

    /// Maps raw rasterizer coverage (0..1) to 8-bit alpha.
    #[inline]
    fn coverage_to_alpha(self, c: f32) -> u8 {
        let a = match self {
            // Subtle stem contrast boost for crisp readability on RGB666 LCD
            Self::Smooth => c * (1.30 - 0.30 * c),
            // Smoothstep over 0.25..0.75: drops faint fringes, saturates stems
            Self::Sharp => {
                let t = ((c - 0.25) * 2.0).clamp(0.0, 1.0);
                t * t * (3.0 - 2.0 * t)
            }
            Self::Mono => {
                if c >= 0.5 {
                    1.0
                } else {
                    0.0
                }
            }
        };
        (a * 255.0 + 0.5).clamp(0.0, 255.0) as u8
    }
}

static FONT_AA_MODE: AtomicU8 = AtomicU8::new(0);

pub fn set_font_antialiasing(mode: FontAntialiasing) {
    FONT_AA_MODE.store(mode.as_u8(), Ordering::Relaxed);
}

pub fn font_antialiasing() -> FontAntialiasing {
    FontAntialiasing::from_u8(FONT_AA_MODE.load(Ordering::Relaxed))
}

struct PsramBytes {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for PsramBytes {}
unsafe impl Sync for PsramBytes {}

impl PsramBytes {
    /// Strictly allocates in external 32 MB SPIRAM so large font files never touch internal SRAM.
    fn alloc_psram_only(len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        let ptr = unsafe {
            sys::heap_caps_malloc(
                len,
                (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32,
            ) as *mut u8
        };
        if ptr.is_null() {
            return None;
        }
        Some(Self { ptr, len })
    }

    fn alloc_zeroed(len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        let ptr = unsafe {
            let p = sys::heap_caps_malloc(
                len,
                (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32,
            ) as *mut u8;
            if !p.is_null() {
                p
            } else if len <= 64 * 1024 {
                sys::heap_caps_malloc(len, sys::MALLOC_CAP_8BIT as u32) as *mut u8
            } else {
                ptr::null_mut()
            }
        };
        if ptr.is_null() {
            return None;
        }
        unsafe {
            ptr::write_bytes(ptr, 0, len);
        }
        Some(Self { ptr, len })
    }

    /// Streams a file from FatFS into external PSRAM using a tiny 2 KB DMA-safe bounce buffer.
    fn read_file(path: &str, max_bytes: usize) -> Result<Self, &'static str> {
        let mut file = fs::File::open(path).map_err(|_| "open err")?;
        let meta = file.metadata().map_err(|_| "stat err")?;
        let len_u64 = meta.len();
        if len_u64 == 0 {
            return Err("empty font");
        }
        if len_u64 > (max_bytes as u64) {
            return Err("font > 8MB");
        }
        let len = len_u64 as usize;
        let mut out = Self::alloc_psram_only(len).ok_or("PSRAM full")?;
        let mut bounce = vec![0u8; 2048];
        let dst = out.as_mut_slice();
        let mut off = 0usize;
        while off < len {
            let want = (len - off).min(bounce.len());
            let n = file.read(&mut bounce[..want]).map_err(|_| "read err")?;
            if n == 0 {
                break;
            }
            dst[off..off + n].copy_from_slice(&bounce[..n]);
            off += n;
        }
        if off != len {
            return Err("short read");
        }
        Ok(out)
    }

    #[inline]
    fn as_slice(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for PsramBytes {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::heap_caps_free(self.ptr as *mut c_void);
            }
            self.ptr = ptr::null_mut();
            self.len = 0;
        }
    }
}

#[derive(Clone, Copy)]
enum PathSeg {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

struct OutlineCollector {
    segs: Vec<PathSeg>,
    cur_x: f32,
    cur_y: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    has_ink: bool,
}

impl OutlineCollector {
    fn with_capacity(cap: usize) -> Self {
        Self {
            segs: Vec::with_capacity(cap),
            cur_x: 0.0,
            cur_y: 0.0,
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
            has_ink: false,
        }
    }

    #[inline]
    fn reset(&mut self) {
        self.segs.clear();
        self.cur_x = 0.0;
        self.cur_y = 0.0;
        self.min_x = f32::INFINITY;
        self.max_x = f32::NEG_INFINITY;
        self.min_y = f32::INFINITY;
        self.max_y = f32::NEG_INFINITY;
        self.has_ink = false;
    }

    #[inline]
    fn touch(&mut self, x: f32, y: f32) {
        if x < self.min_x {
            self.min_x = x;
        }
        if x > self.max_x {
            self.max_x = x;
        }
        if y < self.min_y {
            self.min_y = y;
        }
        if y > self.max_y {
            self.max_y = y;
        }
        self.has_ink = true;
    }
}

impl ttf_parser::OutlineBuilder for OutlineCollector {
    fn move_to(&mut self, x: f32, y: f32) {
        self.cur_x = x;
        self.cur_y = y;
        self.segs.push(PathSeg::Move(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.touch(self.cur_x, self.cur_y);
        self.touch(x, y);
        self.cur_x = x;
        self.cur_y = y;
        self.segs.push(PathSeg::Line(x, y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.touch(self.cur_x, self.cur_y);
        // Tight quadratic Bezier extrema in X and Y so curved bowls aren't underestimated
        let (x0, y0) = (self.cur_x, self.cur_y);
        let denom_x = x0 - 2.0 * x1 + x;
        if denom_x.abs() > 1e-4 {
            let t = (x0 - x1) / denom_x;
            if t > 0.0 && t < 1.0 {
                let u = 1.0 - t;
                self.touch(u * u * x0 + 2.0 * u * t * x1 + t * t * x, y0);
            }
        }
        let denom_y = y0 - 2.0 * y1 + y;
        if denom_y.abs() > 1e-4 {
            let t = (y0 - y1) / denom_y;
            if t > 0.0 && t < 1.0 {
                let u = 1.0 - t;
                self.touch(x0, u * u * y0 + 2.0 * u * t * y1 + t * t * y);
            }
        }
        self.touch(x, y);
        self.cur_x = x;
        self.cur_y = y;
        self.segs.push(PathSeg::Quad(x1, y1, x, y));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.touch(self.cur_x, self.cur_y);
        self.touch(x1, y1);
        self.touch(x2, y2);
        self.touch(x, y);
        self.cur_x = x;
        self.cur_y = y;
        self.segs.push(PathSeg::Cubic(x1, y1, x2, y2, x, y));
    }

    fn close(&mut self) {
        self.segs.push(PathSeg::Close);
    }
}

pub struct BakedTtfFont {
    pub cell_w: u16,
    pub cell_h: u16,
    pub is_variable: bool,
    pub applied_weight: Option<u16>,
    ascii_idx: [u16; 95],           // 0x20..=0x7E -> glyph slot
    unicode_map: Box<[(u32, u16)]>, // sorted (codepoint, glyph slot)
    atlas: PsramBytes,              // glyph_count * (cell_w * cell_h) alpha bytes
}

impl BakedTtfFont {
    fn build(
        font_bytes: &[u8],
        font_size: u8,
        requested_weight: Option<f32>,
        aa: FontAntialiasing,
    ) -> Option<Self> {
        let sz = font_size.clamp(7, 14);
        let mut face = ttf_parser::Face::parse(font_bytes, 0).ok()?;

        let is_variable = face.is_variable();
        let mut applied_weight: Option<u16> = None;
        if is_variable {
            let mut axes_buf = [(ttf_parser::Tag(0), 0.0f32, 0.0f32, 0.0f32); 16];
            let mut axes_len = 0usize;
            for ax in face.variation_axes() {
                if axes_len < axes_buf.len() {
                    axes_buf[axes_len] = (ax.tag, ax.min_value, ax.def_value, ax.max_value);
                    axes_len += 1;
                }
            }
            for &(tag, min_v, def_v, max_v) in &axes_buf[..axes_len] {
                let bytes = tag.to_bytes();
                if &bytes == b"wght" {
                    let target = requested_weight
                        .unwrap_or_else(|| {
                            if def_v < 350.0 && max_v >= 400.0 {
                                400.0
                            } else {
                                def_v
                            }
                        })
                        .clamp(min_v, max_v);
                    let _ = face.set_variation(tag, target);
                    applied_weight = Some(target.round() as u16);
                } else if &bytes == b"opsz" {
                    let _ = face.set_variation(tag, (sz as f32).clamp(min_v, max_v));
                } else if &bytes == b"wdth" {
                    let _ = face.set_variation(tag, def_v.clamp(min_v, max_v));
                }
            }
        }

        let upem = (face.units_per_em() as f32).max(16.0);
        let em_px = (sz as f32) * 1.15;
        let scale = em_px / upem;

        // Compute uniform monospace cell width from representative glyphs (post-variation)
        let mut adv_sum = 0.0f32;
        let mut adv_cnt = 0u32;
        for sample in ['M', '0', 'e', '_'] {
            if let Some(gid) = face.glyph_index(sample) {
                if let Some(adv) = face.glyph_hor_advance(gid) {
                    let w_px = (adv as f32) * scale;
                    if w_px > 1.0 {
                        adv_sum += w_px;
                        adv_cnt += 1;
                    }
                }
            }
        }
        let avg_adv = if adv_cnt > 0 {
            adv_sum / (adv_cnt as f32)
        } else {
            em_px * 0.6
        };
        let cell_w = (avg_adv.round() as u16).clamp(4, (sz as u16) + 2);

        // Measure actual post-variation ink bounds on tall accented + descender glyphs
        let mut collector = OutlineCollector::with_capacity(128);
        let mut ink_top = em_px * 0.78;
        let mut ink_bot = em_px * 0.22;
        for sample in ['M', '0', 'g', 'y', '[', ']', 'Й', 'Ї', 'Ґ', 'щ', 'р'] {
            if let Some(gid) = face.glyph_index(sample) {
                collector.reset();
                let _ = face.outline_glyph(gid, &mut collector);
                if collector.has_ink {
                    let top = collector.max_y * scale;
                    let bot = (-collector.min_y) * scale;
                    if top > ink_top {
                        ink_top = top;
                    }
                    if bot > ink_bot {
                        ink_bot = bot;
                    }
                }
            }
        }

        let ascent = (ink_top.ceil() as i32).clamp((sz as i32) - 1, (sz as i32) + 4);
        let descent = (ink_bot.ceil() as i32).clamp(2, 5);
        let cell_h = (ascent + descent + 1).clamp((sz as i32) + 2, 21) as u16;
        let baseline_y = (ascent as f32).min((cell_h.saturating_sub(2)) as f32);

        // Build character set: ASCII + Latin-1 + Cyrillic (incl. Ukrainian) + UI symbols
        let mut chars: Vec<char> = Vec::with_capacity(310);
        for b in 0x20u8..=0x7Eu8 {
            chars.push(b as char);
        }
        for cp in 0x00A0u32..=0x00FFu32 {
            if let Some(c) = char::from_u32(cp) {
                chars.push(c);
            }
        }
        for cp in 0x0400u32..=0x045Fu32 {
            if let Some(c) = char::from_u32(cp) {
                chars.push(c);
            }
        }
        chars.extend([
            '\u{0490}', '\u{0491}', // Ukrainian Ge with upturn (Ґ, ґ)
            '←', '↑', '→', '↓', '▲', '▼', '◀', '▶', '•', '■', '□', '✓', '✕', '…', '—', '–',
        ]);

        let cell_bytes = (cell_w as usize) * (cell_h as usize);
        let total_bytes = chars.len() * cell_bytes;
        let mut atlas = PsramBytes::alloc_zeroed(total_bytes)?;
        let mut ascii_idx = [0u16; 95];
        let mut unicode_entries: Vec<(u32, u16)> = Vec::with_capacity(chars.len() - 95);
        let mut rasterizer = Rasterizer::new(cell_w as usize, cell_h as usize);
        let qmark_slot = (b'?' - 0x20) as u16;

        {
            let dst_all = atlas.as_mut_slice();
            for (slot, &ch) in chars.iter().enumerate() {
                let slot_u16 = slot as u16;
                if ch == ' ' {
                    ascii_idx[0] = slot_u16;
                    continue;
                }

                let Some(gid) = face.glyph_index(ch) else {
                    if ('\x20'..='\x7E').contains(&ch) {
                        ascii_idx[(ch as usize) - 0x20] = qmark_slot;
                    }
                    continue;
                };

                if ('\x20'..='\x7E').contains(&ch) {
                    ascii_idx[(ch as usize) - 0x20] = slot_u16;
                } else {
                    unicode_entries.push((ch as u32, slot_u16));
                }

                collector.reset();
                if face.outline_glyph(gid, &mut collector).is_none() || !collector.has_ink {
                    continue;
                }

                let cw_f = cell_w as f32;
                let ink_w = (collector.max_x - collector.min_x) * scale;
                // Gentle horizontal squeeze only for wide proportional glyphs (e.g. 'Щ', 'Ж', 'W')
                let x_scale = if ink_w > (cw_f - 0.35) && ink_w > 0.01 {
                    scale * ((cw_f - 0.35) / ink_w).max(0.58)
                } else {
                    scale
                };

                let adv_px = face
                    .glyph_hor_advance(gid)
                    .map(|a| (a as f32) * x_scale)
                    .unwrap_or(ink_w);
                let mut x_off = if adv_px > 0.5 && adv_px <= cw_f + 1.25 {
                    (cw_f - adv_px) * 0.5
                } else {
                    (cw_f - (collector.min_x + collector.max_x) * x_scale) * 0.5
                };
                let left_px = collector.min_x * x_scale + x_off;
                let right_px = collector.max_x * x_scale + x_off;
                if right_px - left_px <= cw_f {
                    if left_px < 0.0 {
                        x_off -= left_px;
                    } else if right_px > cw_f {
                        x_off -= right_px - cw_f;
                    }
                }
                if aa != FontAntialiasing::Smooth {
                    // Snap the left ink edge (usually a vertical stem) onto the pixel grid
                    let left = collector.min_x * x_scale + x_off;
                    let mut snapped = left.round();
                    let right = collector.max_x * x_scale + (x_off + snapped - left);
                    if right > cw_f + 0.01 && snapped >= 1.0 {
                        snapped -= 1.0;
                    }
                    x_off += snapped - left;
                }

                let map_pt = |fx: f32, fy: f32| -> RastPoint {
                    point(x_off + fx * x_scale, baseline_y - fy * scale)
                };

                rasterizer.clear();
                let mut start = point(0.0, 0.0);
                let mut last = point(0.0, 0.0);
                let mut has_open = false;

                for &seg in &collector.segs {
                    match seg {
                        PathSeg::Move(x, y) => {
                            if has_open && (last.x != start.x || last.y != start.y) {
                                rasterizer.draw_line(last, start);
                            }
                            start = map_pt(x, y);
                            last = start;
                            has_open = true;
                        }
                        PathSeg::Line(x, y) => {
                            let p = map_pt(x, y);
                            rasterizer.draw_line(last, p);
                            last = p;
                        }
                        PathSeg::Quad(x1, y1, x, y) => {
                            let c = map_pt(x1, y1);
                            let p = map_pt(x, y);
                            rasterizer.draw_quad(last, c, p);
                            last = p;
                        }
                        PathSeg::Cubic(x1, y1, x2, y2, x, y) => {
                            let c1 = map_pt(x1, y1);
                            let c2 = map_pt(x2, y2);
                            let p = map_pt(x, y);
                            rasterizer.draw_cubic(last, c1, c2, p);
                            last = p;
                        }
                        PathSeg::Close => {
                            if has_open {
                                if last.x != start.x || last.y != start.y {
                                    rasterizer.draw_line(last, start);
                                }
                                last = start;
                                has_open = false;
                            }
                        }
                    }
                }
                if has_open && (last.x != start.x || last.y != start.y) {
                    rasterizer.draw_line(last, start);
                }

                let cell_off = slot * cell_bytes;
                let cell_dst = &mut dst_all[cell_off..cell_off + cell_bytes];
                rasterizer.for_each_pixel(|idx, alpha| {
                    if idx < cell_dst.len() && alpha > 0.004 {
                        let a8 = aa.coverage_to_alpha(alpha.clamp(0.0, 1.0));
                        if a8 > cell_dst[idx] {
                            cell_dst[idx] = a8;
                        }
                    }
                });
            }
        }

        unicode_entries.sort_unstable_by_key(|&(cp, _)| cp);

        Some(Self {
            cell_w,
            cell_h,
            is_variable,
            applied_weight,
            ascii_idx,
            unicode_map: unicode_entries.into_boxed_slice(),
            atlas,
        })
    }

    #[inline]
    fn glyph_slice(&self, ch: char) -> &[u8] {
        let slot = if ('\x20'..='\x7E').contains(&ch) {
            self.ascii_idx[(ch as usize) - 0x20] as usize
        } else if let Ok(pos) = self
            .unicode_map
            .binary_search_by_key(&(ch as u32), |&(cp, _)| cp)
        {
            self.unicode_map[pos].1 as usize
        } else {
            self.ascii_idx[(b'?' - 0x20) as usize] as usize
        };
        let cell_bytes = (self.cell_w as usize) * (self.cell_h as usize);
        let off = slot * cell_bytes;
        &self.atlas.as_slice()[off..off + cell_bytes]
    }
}

pub enum SystemFont {
    Builtin {
        mono: &'static MonoFont<'static>,
        cell_w: u16,
        cell_h: u16,
    },
    Ttf(BakedTtfFont),
}

struct StripTarget<'a> {
    buf: &'a mut [u8],
    width: u16,
    height: u16,
    clip_x1: i32,
}

impl OriginDimensions for StripTarget<'_> {
    fn size(&self) -> Size {
        Size::new(self.width as u32, self.height as u32)
    }
}

impl DrawTarget for StripTarget<'_> {
    type Color = Rgb666;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let w = self.width as i32;
        let h = self.height as i32;
        let max_x = self.clip_x1.min(w);
        for Pixel(pt, color) in pixels {
            if pt.x >= 0 && pt.x < max_x && pt.y >= 0 && pt.y < h {
                let idx = ((pt.y as usize) * (w as usize) + (pt.x as usize)) * 3;
                self.buf[idx] = color.r() << 2;
                self.buf[idx + 1] = color.g() << 2;
                self.buf[idx + 2] = color.b() << 2;
            }
        }
        Ok(())
    }
}

impl SystemFont {
    pub fn builtin_for_size(font_size: u8) -> Self {
        let sz = font_size.clamp(7, 14);
        let mono: &'static MonoFont<'static> = match sz {
            0..=7 => &PROFONT_7_POINT,
            8..=9 => &PROFONT_9_POINT,
            10..=11 => &PROFONT_10_POINT,
            12..=13 => &PROFONT_12_POINT,
            _ => &PROFONT_14_POINT,
        };
        let cell_w = (mono.character_size.width + mono.character_spacing).max(5) as u16;
        let cell_h = (mono.character_size.height as u16 + 1).min(24);
        Self::Builtin {
            mono,
            cell_w,
            cell_h,
        }
    }

    #[inline]
    pub fn cell_w(&self) -> u16 {
        match self {
            Self::Builtin { cell_w, .. } => *cell_w,
            Self::Ttf(b) => b.cell_w,
        }
    }

    #[inline]
    pub fn cell_h(&self) -> u16 {
        match self {
            Self::Builtin { cell_h, .. } => *cell_h,
            Self::Ttf(b) => b.cell_h,
        }
    }

    /// Renders `text` into an RGB888 (6-bit aligned `& 0xFC`) strip buffer with optional solid
    /// background fill and optional pixel width clipping (`max_w == 0` -> full `buf_w - x`).
    /// Returns horizontal pixel advance drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_in_rgb_buf(
        &self,
        buf: &mut [u8],
        buf_w: u16,
        buf_h: u16,
        x: i32,
        y: i32,
        max_w: u16,
        text: &str,
        fg: Rgb666,
        bg: Option<Rgb666>,
    ) -> i32 {
        if text.is_empty() || buf_w == 0 || buf_h == 0 || y >= buf_h as i32 {
            return 0;
        }
        let clip_x1 = if max_w > 0 {
            (x + max_w as i32).min(buf_w as i32)
        } else {
            buf_w as i32
        };
        if clip_x1 <= 0 || x >= clip_x1 {
            return 0;
        }

        let cw = self.cell_w() as i32;
        let ch_h = self.cell_h() as i32;
        let n_chars = text.chars().count() as i32;
        let total_w = n_chars * cw;

        // Fill optional background box clipped to `(x..clip_x1, y..y+ch_h)`
        if let Some(bg_col) = bg {
            let bx0 = x.max(0);
            let bx1 = (x + total_w).min(clip_x1);
            let by0 = y.max(0);
            let by1 = (y + ch_h).min(buf_h as i32);
            if bx1 > bx0 && by1 > by0 {
                let br = bg_col.r() << 2;
                let bg_g = bg_col.g() << 2;
                let bb = bg_col.b() << 2;
                for py in by0..by1 {
                    let row_off = (py as usize) * (buf_w as usize) * 3;
                    for px in bx0..bx1 {
                        let o = row_off + (px as usize) * 3;
                        buf[o] = br;
                        buf[o + 1] = bg_g;
                        buf[o + 2] = bb;
                    }
                }
            }
        }

        match self {
            Self::Builtin { mono, .. } => {
                // Sanitize non-Latin-1 chars for ProFont so embedded-graphics doesn't draw tofu boxes wide
                let mut target = StripTarget {
                    buf,
                    width: buf_w,
                    height: buf_h,
                    clip_x1,
                };
                let style = MonoTextStyleBuilder::new()
                    .font(mono)
                    .text_color(fg)
                    .build();
                if text.is_ascii() {
                    let _ = Text::with_baseline(text, Point::new(x, y), style, Baseline::Top)
                        .draw(&mut target);
                } else {
                    let safe: String = text
                        .chars()
                        .map(|c| {
                            if ('\x20'..='\u{00FF}').contains(&c) {
                                c
                            } else {
                                '?'
                            }
                        })
                        .collect();
                    let _ = Text::with_baseline(&safe, Point::new(x, y), style, Baseline::Top)
                        .draw(&mut target);
                }
            }
            Self::Ttf(baked) => {
                let fr = (fg.r() << 2) as u32;
                let fg_g = (fg.g() << 2) as u32;
                let fb = (fg.b() << 2) as u32;
                let gw = baked.cell_w as i32;
                let gh = baked.cell_h as i32;

                let mut pen_x = x;
                for ch in text.chars() {
                    if pen_x >= clip_x1 {
                        break;
                    }
                    if pen_x + gw > 0 && ch != ' ' {
                        let glyph = baked.glyph_slice(ch);
                        let gx_start = 0.max(-pen_x) as usize;
                        let gx_end = (gw.min(clip_x1 - pen_x)).max(0) as usize;
                        let gy_start = 0.max(-y) as usize;
                        let gy_end = (gh.min(buf_h as i32 - y)).max(0) as usize;

                        for gy in gy_start..gy_end {
                            let dst_y = (y + gy as i32) as usize;
                            let dst_row = dst_y * (buf_w as usize) * 3;
                            let g_row = gy * (gw as usize);
                            for gx in gx_start..gx_end {
                                let a = glyph[g_row + gx] as u32;
                                if a == 0 {
                                    continue;
                                }
                                let dst_x = (pen_x + gx as i32) as usize;
                                let o = dst_row + dst_x * 3;
                                if a >= 250 {
                                    buf[o] = (fr as u8) & 0xFC;
                                    buf[o + 1] = (fg_g as u8) & 0xFC;
                                    buf[o + 2] = (fb as u8) & 0xFC;
                                } else {
                                    let inv = 255 - a;
                                    let r = ((fr * a + (buf[o] as u32) * inv) / 255) as u8;
                                    let g = ((fg_g * a + (buf[o + 1] as u32) * inv) / 255) as u8;
                                    let b = ((fb * a + (buf[o + 2] as u32) * inv) / 255) as u8;
                                    buf[o] = r & 0xFC;
                                    buf[o + 1] = g & 0xFC;
                                    buf[o + 2] = b & 0xFC;
                                }
                            }
                        }
                    }
                    pen_x += gw;
                }
            }
        }

        total_w.min((clip_x1 - x).max(0))
    }
}

struct CachedFontState {
    spec: String,
    size: u8,
    stamp: u64,
    aa: FontAntialiasing,
    font: Arc<SystemFont>,
}

fn font_cache() -> &'static Mutex<Option<CachedFontState>> {
    static CACHE: OnceLock<Mutex<Option<CachedFontState>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn parse_font_spec(spec: &str) -> (&str, Option<f32>) {
    let trimmed = spec.trim();
    if let Some((base, wt_raw)) = trimmed.rsplit_once(':') {
        let base_t = base.trim();
        let wt_t = wt_raw.trim();
        if !base_t.is_empty() && !wt_t.is_empty() {
            let named = match wt_t.to_ascii_lowercase().as_str() {
                "thin" | "hairline" => Some(100.0),
                "extralight" | "ultralight" => Some(200.0),
                "light" => Some(300.0),
                "regular" | "normal" | "book" => Some(400.0),
                "medium" => Some(500.0),
                "semibold" | "demibold" => Some(600.0),
                "bold" => Some(700.0),
                "extrabold" | "ultrabold" => Some(800.0),
                "black" | "heavy" => Some(900.0),
                _ => wt_t.parse::<f32>().ok().filter(|&v| (50.0..=1000.0).contains(&v)),
            };
            if let Some(w) = named {
                return (base_t, Some(w));
            }
        }
    }
    (trimmed, None)
}

fn resolve_font_path(spec: &str) -> Option<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("default")
        || trimmed.eq_ignore_ascii_case("profont")
        || trimmed.eq_ignore_ascii_case("builtin")
    {
        return None;
    }

    let candidates: Vec<String> = if trimmed.starts_with("/sdcard/") {
        vec![trimmed.to_string()]
    } else if trimmed.starts_with('/') {
        vec![format!("/sdcard{}", trimmed)]
    } else {
        vec![
            format!("{}/{}", FONTS_DIR, trimmed),
            format!("{}/{}.ttf", FONTS_DIR, trimmed),
            format!("{}/{}.otf", FONTS_DIR, trimmed),
        ]
    };

    for c in &candidates {
        if Path::new(c).is_file() {
            return Some(c.clone());
        }
    }

    // Case-insensitive filename match inside /sdcard/user/fonts
    if !trimmed.contains('/') {
        let target_low = trimmed.to_ascii_lowercase();
        let target_ttf = format!("{}.ttf", target_low);
        let target_otf = format!("{}.otf", target_low);
        if let Ok(rd) = fs::read_dir(FONTS_DIR) {
            for ent in rd.flatten() {
                let nm = ent.file_name().to_string_lossy().into_owned();
                let low = nm.to_ascii_lowercase();
                if low == target_low || low == target_ttf || low == target_otf {
                    return Some(format!("{}/{}", FONTS_DIR, nm));
                }
            }
        }
    }

    None
}

/// ttf-parser's `Face` is several KB and parsing nests deeply; the main task stack is too
/// small for it, so parse/bake on a short-lived worker thread with a dedicated stack.
const TTF_BUILD_STACK_BYTES: usize = 48 * 1024;

fn build_ttf_on_worker(
    font_bytes: &[u8],
    font_size: u8,
    requested_weight: Option<f32>,
    aa: FontAntialiasing,
) -> Option<BakedTtfFont> {
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("ttf_build".into())
            .stack_size(TTF_BUILD_STACK_BYTES)
            .spawn_scoped(s, || {
                BakedTtfFont::build(font_bytes, font_size, requested_weight, aa)
            })
            .ok()?
            .join()
            .ok()
            .flatten()
    })
}

pub fn reload_system_font(spec: &str, font_size: u8, force: bool) -> (Arc<SystemFont>, String) {
    let sz = font_size.clamp(7, 14);
    let norm_spec = spec.trim().to_string();
    let (file_spec, requested_weight) = parse_font_spec(&norm_spec);
    let aa = font_antialiasing();

    let resolved = if unsafe { crate::sdcard_is_mounted() } {
        resolve_font_path(file_spec)
    } else {
        None
    };

    let file_stamp = resolved
        .as_ref()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);

    if !force {
        if let Ok(guard) = font_cache().lock() {
            if let Some(ref st) = *guard {
                if st.spec == norm_spec && st.size == sz && st.stamp == file_stamp && st.aa == aa {
                    return (Arc::clone(&st.font), format!("{} ({}pt)", norm_spec, sz));
                }
            }
        }
    }

    let (loaded_font, status_desc) = if let Some(path) = resolved {
        match PsramBytes::read_file(&path, MAX_FONT_FILE_BYTES) {
            Ok(psram_bytes) => {
                match build_ttf_on_worker(psram_bytes.as_slice(), sz, requested_weight, aa) {
                    Some(baked) => {
                        let fname = path.rsplit('/').next().unwrap_or(&path);
                        let desc = match (baked.is_variable, baked.applied_weight) {
                            (true, Some(w)) => format!(
                                "{} ({}pt, VF w{}, {}x{}px)",
                                fname, sz, w, baked.cell_w, baked.cell_h
                            ),
                            (true, None) => format!(
                                "{} ({}pt, VF, {}x{}px)",
                                fname, sz, baked.cell_w, baked.cell_h
                            ),
                            _ => format!(
                                "{} ({}pt, {}x{}px)",
                                fname, sz, baked.cell_w, baked.cell_h
                            ),
                        };
                        (Arc::new(SystemFont::Ttf(baked)), desc)
                    }
                    None => (
                        Arc::new(SystemFont::builtin_for_size(sz)),
                        format!("ProFont {}pt (invalid TTF/OTF)", sz),
                    ),
                }
            }
            Err(reason) => (
                Arc::new(SystemFont::builtin_for_size(sz)),
                format!("ProFont {}pt ({})", sz, reason),
            ),
        }
    } else {
        (
            Arc::new(SystemFont::builtin_for_size(sz)),
            format!("ProFont {}pt", sz),
        )
    };

    if let Ok(mut guard) = font_cache().lock() {
        *guard = Some(CachedFontState {
            spec: norm_spec,
            size: sz,
            stamp: file_stamp,
            aa,
            font: Arc::clone(&loaded_font),
        });
    }

    (loaded_font, status_desc)
}

pub fn active_system_font(font_size: u8) -> Arc<SystemFont> {
    if let Ok(guard) = font_cache().lock() {
        if let Some(ref st) = *guard {
            if st.size == font_size.clamp(7, 14) {
                return Arc::clone(&st.font);
            }
        }
    }
    Arc::new(SystemFont::builtin_for_size(font_size))
}
