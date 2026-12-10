#![no_std]
#![no_main]

extern crate alloc;

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use cyberdeck_sdk::{
    abi::{APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK, APP_FLAG_SINGLETON},
    config as sdk_cfg, export_app, fs,
    gfx::ThemeRgb666,
    launch_command, modbay, path, AppAction, CyberdeckApp, HostContext, MenuItem, MenuRole,
};
use embedded_graphics::{
    pixelcolor::Rgb666,
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};

const LCD_WIDTH: i32 = 480;
const WORKSPACE_Y: i32 = 18;
const WORKSPACE_H: i32 = 284; // y = 18..302 (no top/bottom extra bars)
const WORKSPACE_BOTTOM: i32 = WORKSPACE_Y + WORKSPACE_H;

const MAX_STRIP_PIXELS: i32 = 8640; // <= CHUNK_PIXELS (11520) & MAX_SPI_TX (9600)
const DRAG_THRESHOLD_PX: i32 = 8;

const ICON_W: usize = 16;
const ICON_H: usize = 16;
const TRANSPARENT: u8 = 0xFF;

const ALIASES_PATH: &str = "/sdcard/user/aliases.ini";
const ALT_ALIASES_PATH: &str = "/sdcard/users/aliases.ini";
const ICONS_DIR: &str = "/sdcard/user/icons";
const DESKTOP_CONFIG_PATH: &str = "/sdcard/user/.config/desktop.ini";

const ICO_HEADER: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
";

const DEFAULT_PAINT_ICO: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
............99..
...........9AA9.
..........9AA9..
...555555.669...
..5FFFFFF464....
.5FF88FFCC45....
.5FF88FFCCFF5...
5FFFFFFFFFFBB5..
5FFAAFFFFFFBB5..
5FFAAFFFF55FF5..
.5FFFFFF5..5FF5.
..5FFFFEE5..55..
...5FFEEFF5.....
....55FFFF5.....
......5555......
................
";

const DEFAULT_VIM_ICO: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
.......33.......
......3BB3......
.77773BBBB37777.
.76667BBBB76667.
..7667BBBB7667..
..37667BB76673..
.3BB76677667BB3.
3BBBB766667BBBB3
.3BBBB7667BBBB3.
..3BBBB77BBBB3..
...3BB7667BB3...
....37666673....
.....766667.....
......7667......
.......77.......
................
";

const DEFAULT_DOOM_ICO: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
....88....88....
...89A8..8A98...
..895555555598..
..566666666665..
.56677766777665.
.56008A000A8065.
.56008800088065.
.56666600666665.
..566550055665..
..546575575645..
...5457777545...
....54070745....
....89500598....
...89A8558A98...
....88....88....
................
";

const DEFAULT_LTOP_ICO: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
.55555555555555.
5666666666666665
5600000000000065
56000000B0000065
56000000B0080065
5600B00BB0880065
560BB0BBB0888065
560BBBBBBBB88065
560CCCCCCCCCC065
5600000000000065
5666666666666665
.55555566555555.
......5665......
....55666655....
....55555555....
................
";

const DEFAULT_JELLY_ICO: &str = "\
# 16x16 icon (. = transp, 0=blk 1=nav 2=pur 3=dgrn 4=brn 5=dgry 6=slv 7=wht)
# (8=red 9=org A=yel B=grn C=cyn D=lav E=pnk F=pch)
....22222222....
...2EEEEEEEE2...
..2EE77EEEEEE2..
.2EE777EEEEEEE2.
.2EEEEEEEEEEEE2.
2EEE00EEEE00EEE2
2EEE07EEEE07EEE2
2EEEEEEEEEEEEEE2
2EE88EE8888EE882
2EEEEEEEEEEEEEE2
.2EECCCCCCCCEE2.
.2E22EE22EE22E2.
..2..22..22..2..
.....CC..CC.....
................
................
";

const fn build_palette_256() -> [(u8, u8, u8); 256] {
    let base16: [(u8, u8, u8); 16] = [
        (0x07, 0x0A, 0x10), // 0: Deep Black
        (0x1D, 0x2B, 0x53), // 1: Dark Navy
        (0x7E, 0x25, 0x53), // 2: Burgundy
        (0x00, 0x87, 0x51), // 3: Dark Green
        (0xAB, 0x52, 0x36), // 4: Brown / Rust
        (0x5F, 0x57, 0x4F), // 5: Dark Gray
        (0xC2, 0xC3, 0xC7), // 6: Silver
        (0xFF, 0xF1, 0xE8), // 7: White
        (0xFF, 0x00, 0x4D), // 8: Cyber Red
        (0xFF, 0xA3, 0x00), // 9: Orange
        (0xFF, 0xEC, 0x27), // A: Yellow
        (0x00, 0xF5, 0x9B), // B: Cyber Neon Green
        (0x29, 0xAD, 0xFF), // C: Cyan Blue
        (0x83, 0x76, 0x9C), // D: Lavender
        (0xFF, 0x77, 0xA8), // E: Pink
        (0xFF, 0xCC, 0xAA), // F: Peach
    ];
    let mut pal = [(0u8, 0u8, 0u8); 256];
    let mut i = 0usize;
    while i < 16 {
        pal[i] = base16[i];
        i += 1;
    }

    let mut row = 0usize;
    while row < 14 {
        let mut col = 0usize;
        while col < 16 {
            let h = (col as u32) * 96; // 0..1536 (16 evenly spaced hues)
            let sector = h / 256;
            let frac = (h % 256) as u32;
            let (hr, hg, hb) = match sector {
                0 => (255u32, frac, 0u32),
                1 => (255 - frac, 255, 0),
                2 => (0, 255, frac),
                3 => (0, 255 - frac, 255),
                4 => (frac, 0, 255),
                _ => (255, 0, 255 - frac),
            };
            let (r, g, b) = if row < 6 {
                let factor = 52 + (row as u32) * 36; // 52..232
                ((hr * factor) / 255, (hg * factor) / 255, (hb * factor) / 255)
            } else if row == 6 {
                (hr, hg, hb)
            } else if row < 11 {
                let tint = 56 + ((row - 7) as u32) * 51; // 56..209
                (
                    hr + ((255 - hr) * tint) / 255,
                    hg + ((255 - hg) * tint) / 255,
                    hb + ((255 - hb) * tint) / 255,
                )
            } else {
                let gray = 72 + ((row - 11) as u32) * 56; // 72, 128, 184
                (
                    (hr * 115 + gray * 140) / 255,
                    (hg * 115 + gray * 140) / 255,
                    (hb * 115 + gray * 140) / 255,
                )
            };
            pal[16 + row * 16 + col] = (r as u8, g as u8, b as u8);
            col += 1;
        }
        row += 1;
    }

    let mut g_idx = 0usize;
    while g_idx < 15 {
        let v = ((g_idx as u32) * 255 / 14) as u8;
        pal[240 + g_idx] = (v, v, v);
        g_idx += 1;
    }
    pal[255] = (0xE0, 0xE8, 0xF0);
    pal
}

const ICON_PALETTE_256: [(u8, u8, u8); 256] = build_palette_256();

#[inline]
fn icon_color(idx: u8) -> Rgb666 {
    let (r, g, b) = ICON_PALETTE_256[idx as usize];
    Rgb666::new(r >> 2, g >> 2, b >> 2)
}

#[inline]
fn nearest_icon_palette_idx(r: u8, g: u8, b: u8) -> u8 {
    let ri = r as i32;
    let gi = g as i32;
    let bi = b as i32;
    let mut best_i = 0u8;
    let mut best_d = i32::MAX;
    for (pi, &(pr, pg, pb)) in ICON_PALETTE_256[..=254].iter().enumerate() {
        let dr = ri - pr as i32;
        let dg = gi - pg as i32;
        let db = bi - pb as i32;
        let d = dr * dr + dg * dg + db * db;
        if d < best_d {
            best_d = d;
            best_i = pi as u8;
        }
    }
    best_i
}

fn parse_hex_rgb666(s: &str) -> Option<Rgb666> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(Rgb666::new(r >> 2, g >> 2, b >> 2))
}

#[derive(Clone, Copy)]
struct Icon16 {
    px: [u8; ICON_W * ICON_H],
}

impl Icon16 {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() >= 22 && bytes[0..4] == [0, 0, 1, 0] {
            return Self::parse_binary_win_ico(bytes);
        }
        let text = core::str::from_utf8(bytes).ok()?;
        Some(Self::parse(text))
    }

    fn parse_binary_win_ico(bytes: &[u8]) -> Option<Self> {
        let count = u16::from_le_bytes([bytes[4], bytes[5]]) as usize;
        if count == 0 || bytes.len() < 6 + 16 {
            return None;
        }

        let mut chosen: Option<&[u8]> = None;
        for i in 0..count {
            let eoff = 6 + i * 16;
            if eoff + 16 > bytes.len() {
                break;
            }
            let ew = if bytes[eoff] == 0 { 256usize } else { bytes[eoff] as usize };
            let eh = if bytes[eoff + 1] == 0 { 256usize } else { bytes[eoff + 1] as usize };
            let img_sz =
                u32::from_le_bytes([bytes[eoff + 8], bytes[eoff + 9], bytes[eoff + 10], bytes[eoff + 11]])
                    as usize;
            let img_off =
                u32::from_le_bytes([bytes[eoff + 12], bytes[eoff + 13], bytes[eoff + 14], bytes[eoff + 15]])
                    as usize;
            if img_sz < 40 || img_off.saturating_add(img_sz) > bytes.len() {
                continue;
            }
            let slice = &bytes[img_off..img_off + img_sz];
            if slice.starts_with(&[0x89, b'P', b'N', b'G']) {
                continue;
            }
            if ew == ICON_W && eh == ICON_H {
                chosen = Some(slice);
                break;
            }
            if chosen.is_none() {
                chosen = Some(slice);
            }
        }

        let dib = chosen?;
        let hdr_sz = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
        if hdr_sz < 40 || hdr_sz > dib.len() {
            return None;
        }
        let w = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]).unsigned_abs() as usize;
        let h_raw = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
        let h = (h_raw.unsigned_abs() as usize) / 2;
        let top_down = h_raw < 0;
        let bpp = u16::from_le_bytes([dib[14], dib[15]]);
        let clr_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
        if w == 0 || h == 0 || !matches!(bpp, 1 | 4 | 8 | 24 | 32) {
            return None;
        }

        let pal_entries = if bpp <= 8 {
            let max_pal = 1usize << bpp;
            if clr_used > 0 && clr_used <= max_pal {
                clr_used
            } else {
                max_pal
            }
        } else {
            clr_used
        };
        let pal_off = hdr_sz;
        let px_off = pal_off.saturating_add(pal_entries.saturating_mul(4));
        let xor_stride = ((w * (bpp as usize) + 31) / 32) * 4;
        let xor_end = px_off.saturating_add(xor_stride.saturating_mul(h));
        if xor_end > dib.len() {
            return None;
        }
        let and_stride = ((w + 31) / 32) * 4;
        let has_and = xor_end.saturating_add(and_stride.saturating_mul(h)) <= dib.len();

        let mut has_alpha = false;
        if bpp == 32 {
            for r in 0..h {
                let roff = px_off + r * xor_stride;
                for c in 0..w {
                    if dib[roff + c * 4 + 3] != 0 {
                        has_alpha = true;
                        break;
                    }
                }
                if has_alpha {
                    break;
                }
            }
        }

        let mut px = [TRANSPARENT; ICON_W * ICON_H];
        for ty in 0..ICON_H {
            let sy = (ty * h) / ICON_H;
            let dib_row = if top_down { sy } else { h - 1 - sy };
            let row_off = px_off + dib_row * xor_stride;
            for tx in 0..ICON_W {
                let sx = (tx * w) / ICON_W;
                if (bpp < 32 || !has_alpha) && has_and {
                    let ab = dib[xor_end + dib_row * and_stride + (sx >> 3)];
                    if (ab >> (7 - (sx & 7))) & 1 != 0 {
                        px[ty * ICON_W + tx] = TRANSPARENT;
                        continue;
                    }
                }
                let (r, g, b, a) = match bpp {
                    32 => {
                        let off = row_off + sx * 4;
                        (dib[off + 2], dib[off + 1], dib[off], if has_alpha { dib[off + 3] } else { 255 })
                    }
                    24 => {
                        let off = row_off + sx * 3;
                        (dib[off + 2], dib[off + 1], dib[off], 255)
                    }
                    8 => {
                        let ci = (dib[row_off + sx] as usize).min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                    4 => {
                        let byte = dib[row_off + (sx >> 1)];
                        let nib = if sx & 1 == 0 { byte >> 4 } else { byte & 0x0F } as usize;
                        let ci = nib.min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                    _ => {
                        let byte = dib[row_off + (sx >> 3)];
                        let bit = ((byte >> (7 - (sx & 7))) & 1) as usize;
                        let ci = bit.min(pal_entries.saturating_sub(1));
                        let poff = pal_off + ci * 4;
                        (dib[poff + 2], dib[poff + 1], dib[poff], 255)
                    }
                };
                px[ty * ICON_W + tx] = if a < 96 {
                    TRANSPARENT
                } else {
                    nearest_icon_palette_idx(r, g, b)
                };
            }
        }
        Some(Self { px })
    }

    fn parse(text: &str) -> Self {
        let mut px = [TRANSPARENT; ICON_W * ICON_H];
        let is_ico8 = text.lines().any(|l| l.trim_start().starts_with("#ICO8"));
        let mut row = 0usize;
        for raw_line in text.lines() {
            if row >= ICON_H {
                break;
            }
            let line = raw_line.trim_end_matches('\r');
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if is_ico8 || trimmed.contains(' ') {
                for (col, tok) in trimmed.split_whitespace().take(ICON_W).enumerate() {
                    px[row * ICON_W + col] = if tok == "." || tok == ".." {
                        TRANSPARENT
                    } else {
                        u8::from_str_radix(tok, 16).unwrap_or(TRANSPARENT)
                    };
                }
            } else {
                for (col, ch) in line.chars().take(ICON_W).enumerate() {
                    px[row * ICON_W + col] = match ch {
                        '0'..='9' => (ch as u8) - b'0',
                        'A'..='F' => (ch as u8) - b'A' + 10,
                        'a'..='f' => (ch as u8) - b'a' + 10,
                        _ => TRANSPARENT,
                    };
                }
            }
            row += 1;
        }
        Self { px }
    }

    fn to_ico_text(&self) -> String {
        let mut out = String::with_capacity(ICO_HEADER.len() + 16 * 17);
        out.push_str(ICO_HEADER);
        for r in 0..ICON_H {
            for c in 0..ICON_W {
                let v = self.px[r * ICON_W + c];
                let ch = match v {
                    0..=9 => (b'0' + v) as char,
                    10..=15 => (b'A' + (v - 10)) as char,
                    _ => '.',
                };
                out.push(ch);
            }
            out.push('\n');
        }
        out
    }

    /// Classic Windows `.exe` floating mini-window icon (transparent exterior, titlebar + client area + glyph).
    fn procedural_badge(name: &str) -> Self {
        const TITLE_COLORS: [u8; 6] = [0x0C, 0x03, 0x09, 0x02, 0x01, 0x08];
        let mut hash = 2166136261u32;
        for b in name.bytes() {
            hash ^= b.to_ascii_lowercase() as u32;
            hash = hash.wrapping_mul(16777619);
        }
        let bar_col = TITLE_COLORS[(hash as usize) % TITLE_COLORS.len()];

        let mut px = [TRANSPARENT; ICON_W * ICON_H];
        // Window body: cols 1..=13, rows 2..=13, with 1px drop shadow at col 14 / row 14
        for r in 2..=13 {
            for c in 1..=13 {
                let is_outline = r == 2 || r == 13 || c == 1 || c == 13;
                px[r * ICON_W + c] = if is_outline {
                    0 // black window outline
                } else if r == 3 || r == 4 {
                    if c == 12 && r == 3 {
                        8 // red close dot
                    } else if c == 10 && r == 3 {
                        7 // minimize dot
                    } else {
                        bar_col // colored window titlebar
                    }
                } else if r == 5 {
                    6 // silver bevel
                } else {
                    7 // white client area
                };
            }
        }
        // Subtle 1px drop shadow on bottom & right
        for c in 2..=14 {
            px[14 * ICON_W + c] = 0;
        }
        for r in 3..=14 {
            px[r * ICON_W + 14] = 0;
        }

        // 5x5 / 5x7 letter inside client area (rows 6..=12, cols 5..=9)
        let first_ch = name
            .chars()
            .find(|c| c.is_ascii_alphanumeric())
            .map(|c| c.to_ascii_uppercase())
            .unwrap_or('?');
        let glyph = glyph_5x7(first_ch);
        for (gr, &bits) in glyph.iter().enumerate() {
            let r = 6 + gr;
            if r >= 13 {
                break;
            }
            for gc in 0..5 {
                if (bits >> (4 - gc)) & 1 != 0 {
                    px[r * ICON_W + (5 + gc)] = 1; // dark navy glyph
                }
            }
        }

        Self { px }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x00],
        'B' => [0x1E, 0x11, 0x1E, 0x11, 0x11, 0x1E, 0x00],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x11, 0x0E, 0x00],
        'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x1E, 0x00],
        'E' => [0x1F, 0x10, 0x1E, 0x10, 0x10, 0x1F, 0x00],
        'F' => [0x1F, 0x10, 0x1E, 0x10, 0x10, 0x10, 0x00],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x0F, 0x00],
        'H' => [0x11, 0x11, 0x1F, 0x11, 0x11, 0x11, 0x00],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x0E, 0x00],
        'J' => [0x07, 0x02, 0x02, 0x12, 0x12, 0x0C, 0x00],
        'K' => [0x11, 0x12, 0x1C, 0x14, 0x12, 0x11, 0x00],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x1F, 0x00],
        'M' => [0x11, 0x1B, 0x15, 0x11, 0x11, 0x11, 0x00],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x00],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x0E, 0x00],
        'P' => [0x1E, 0x11, 0x1E, 0x10, 0x10, 0x10, 0x00],
        'Q' => [0x0E, 0x11, 0x11, 0x15, 0x12, 0x0D, 0x00],
        'R' => [0x1E, 0x11, 0x1E, 0x14, 0x12, 0x11, 0x00],
        'S' => [0x0F, 0x10, 0x0E, 0x01, 0x01, 0x1E, 0x00],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x00],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0E, 0x00],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x0A, 0x04, 0x00],
        'W' => [0x11, 0x11, 0x15, 0x15, 0x1B, 0x11, 0x00],
        'X' => [0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11, 0x00],
        'Y' => [0x11, 0x0A, 0x04, 0x04, 0x04, 0x04, 0x00],
        'Z' => [0x1F, 0x02, 0x04, 0x08, 0x10, 0x1F, 0x00],
        '0' => [0x0E, 0x11, 0x15, 0x15, 0x11, 0x0E, 0x00],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x0E, 0x00],
        '2' => [0x0E, 0x11, 0x02, 0x04, 0x08, 0x1F, 0x00],
        '3' => [0x1F, 0x02, 0x06, 0x01, 0x11, 0x0E, 0x00],
        '4' => [0x02, 0x06, 0x0A, 0x1F, 0x02, 0x02, 0x00],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x11, 0x0E, 0x00],
        '6' => [0x06, 0x08, 0x1E, 0x11, 0x11, 0x0E, 0x00],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x00],
        '8' => [0x0E, 0x11, 0x0E, 0x11, 0x11, 0x0E, 0x00],
        '9' => [0x0E, 0x11, 0x0F, 0x01, 0x02, 0x0C, 0x00],
        _ => [0x0E, 0x11, 0x02, 0x04, 0x00, 0x04, 0x00],
    }
}

struct DesktopEntry {
    alias: String,
    dedup_key: String,
    has_exact_icon: bool,
    icon: Icon16,
    x: i32,
    y: i32,
    /// `false` for module-bound apps (rear bay) whose module is not connected.
    available: bool,
}

#[derive(Clone, Copy)]
struct DragState {
    idx: usize,
    start_px: i32,
    start_py: i32,
    grab_off_x: i32,
    grab_off_y: i32,
    dragging: bool,
}

fn strip_ini_comment(raw_val: &str) -> &str {
    let s = raw_val.trim();
    let bytes = s.as_bytes();
    let mut in_quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        match in_quote {
            Some(q) if b == q => in_quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => in_quote = Some(b),
            None if b == b';' || (b == b'#' && i > 0 && bytes[i - 1].is_ascii_whitespace()) => {
                return s[..i].trim();
            }
            None => {}
        }
    }
    s
}

fn strip_outer_quotes(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 {
        let bytes = t.as_bytes();
        let first = bytes[0];
        if (first == b'"' || first == b'\'') && bytes[t.len() - 1] == first {
            let inner = &t[1..t.len() - 1];
            let mut escaped = false;
            let mut mid_quote = false;
            for ch in inner.chars() {
                if escaped {
                    escaped = false;
                } else if ch == '\\' && first == b'"' {
                    escaped = true;
                } else if ch as u8 == first {
                    mid_quote = true;
                    break;
                }
            }
            if !mid_quote {
                let mut out = String::with_capacity(inner.len());
                let mut chars = inner.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' && first == b'"' {
                        if let Some(nc) = chars.next() {
                            out.push(nc);
                        } else {
                            out.push('\\');
                        }
                    } else {
                        out.push(c);
                    }
                }
                return out;
            }
        }
    }
    t.to_string()
}

fn tokenize_cmd(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_tok = false;
    for ch in s.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {
                cur.push(ch);
                has_tok = true;
            }
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                has_tok = true;
            }
            None if ch.is_whitespace() => {
                if has_tok {
                    if cur == "$HOME" {
                        tokens.push(String::from("/sdcard/user"));
                    } else {
                        tokens.push(core::mem::take(&mut cur));
                    }
                    cur.clear();
                    has_tok = false;
                }
            }
            None => {
                cur.push(ch);
                has_tok = true;
            }
        }
    }
    if has_tok {
        if cur == "$HOME" {
            tokens.push(String::from("/sdcard/user"));
        } else {
            tokens.push(cur);
        }
    }
    tokens
}

fn normalize_rel_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("/sdcard/")
        .or_else(|| trimmed.strip_prefix("/sdcard"))
        .unwrap_or(trimmed);
    let mut stack: Vec<&str> = Vec::new();
    for seg in stripped.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

fn parse_aliases_ordered(raw: &str, list: &mut Vec<(String, String)>) {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with(';')
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            continue;
        }
        let body = trimmed
            .strip_prefix("alias ")
            .map(|s| s.trim_start())
            .unwrap_or(trimmed);
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let name = k.trim();
        if name.is_empty()
            || name
                .chars()
                .any(|c| c.is_whitespace() || c == '/' || c == '=')
        {
            continue;
        }
        let val = strip_outer_quotes(strip_ini_comment(v));
        if val.is_empty() {
            continue;
        }
        if let Some(existing) = list.iter_mut().find(|(n, _)| n == name) {
            existing.1 = val;
        } else {
            list.push((name.to_string(), val));
        }
    }
}

fn read_utf8_file(p: &str) -> Option<String> {
    let bytes = fs::read(p).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn seed_default_icons() {
    fs::ensure_sd();
    let _ = fs::create_dir_all(ICONS_DIR);
    for (stem, content) in [
        ("paint", DEFAULT_PAINT_ICO),
        ("vim", DEFAULT_VIM_ICO),
        ("doom", DEFAULT_DOOM_ICO),
        ("ltop", DEFAULT_LTOP_ICO),
        ("jelly", DEFAULT_JELLY_ICO),
    ] {
        let p = format!("{}/{}.ico", ICONS_DIR, stem);
        if !fs::exists(&p) {
            let _ = fs::write(&p, content.as_bytes());
        }
    }
}

fn load_icon_for(alias: &str, app_stem: &str) -> (Icon16, bool) {
    let exact_path = format!("{}/{}.ico", ICONS_DIR, alias);
    if let Ok(bytes) = fs::read(&exact_path) {
        if let Some(ico) = Icon16::from_bytes(&bytes) {
            return (ico, true);
        }
    }
    if !app_stem.is_empty() && app_stem != alias {
        let stem_path = format!("{}/{}.ico", ICONS_DIR, app_stem);
        if let Ok(bytes) = fs::read(&stem_path) {
            if let Some(ico) = Icon16::from_bytes(&bytes) {
                return (ico, false);
            }
        }
    }
    (Icon16::procedural_badge(alias), false)
}

#[inline]
fn rects_intersect(ax: i32, ay: i32, aw: i32, ah: i32, bx: i32, by: i32, bw: i32, bh: i32) -> bool {
    ax < bx + bw && ax + aw > bx && ay < by + bh && ay + ah > by
}

pub struct DesktopApp {
    entries: Vec<DesktopEntry>,
    saved_positions: Vec<(String, i32, i32)>,
    icon_scale: i32,
    font_w: i32,
    font_h: i32,
    custom_bg: Option<Rgb666>,
    selected: Option<usize>,
    drag: Option<DragState>,
    tick_n: u32,
    bay_connected: bool,
}

impl DesktopApp {
    fn sync_font_metrics(&mut self, ctx: &HostContext<'_>) {
        let ui = ctx.ui_config();
        self.font_w = (ui.term_char_w as i32).clamp(5, 12);
        self.font_h = (ui.font_h as i32).clamp(9, 22);
    }

    #[inline]
    fn sprite_px(&self) -> i32 {
        (ICON_W as i32) * self.icon_scale
    }

    #[inline]
    fn item_w(&self) -> i32 {
        let base = if self.icon_scale >= 3 { 76 } else { 66 };
        (self.font_w * 9 + 10).clamp(base, 96)
    }

    #[inline]
    fn item_h(&self) -> i32 {
        self.sprite_px() + 6 + self.font_h
    }

    #[inline]
    fn max_label_chars(&self) -> usize {
        ((self.item_w() - 6) / self.font_w.max(5)).clamp(7, 12) as usize
    }

    fn clamp_pos(&self, x: i32, y: i32) -> (i32, i32) {
        let iw = self.item_w();
        let ih = self.item_h();
        let cx = x.clamp(2, (LCD_WIDTH - iw - 2).max(2));
        let cy = y.clamp(WORKSPACE_Y + 2, (WORKSPACE_BOTTOM - ih - 2).max(WORKSPACE_Y + 2));
        (cx, cy)
    }

    fn desktop_bg(&self, theme: &ThemeRgb666) -> Rgb666 {
        self.custom_bg.unwrap_or(theme.bg)
    }

    fn load_desktop_config(&mut self) -> bool {
        let _ = sdk_cfg::ensure_config_dir();
        self.icon_scale = 2;
        self.custom_bg = None;
        self.saved_positions.clear();

        let Some(raw) = read_utf8_file(DESKTOP_CONFIG_PATH) else {
            return false;
        };

        let mut in_positions = false;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                let sec = trimmed[1..trimmed.len() - 1].trim();
                in_positions = sec.eq_ignore_ascii_case("positions");
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = strip_outer_quotes(strip_ini_comment(v));

            if !in_positions {
                if key.eq_ignore_ascii_case("icon_scale") {
                    if let Ok(sc) = val.parse::<i32>() {
                        self.icon_scale = sc.clamp(2, 3);
                    }
                    continue;
                }
                if key.eq_ignore_ascii_case("bg") {
                    self.custom_bg = parse_hex_rgb666(&val);
                    continue;
                }
            }

            if let Some((xs, ys)) = val.split_once(',') {
                if let (Ok(px), Ok(py)) = (xs.trim().parse::<i32>(), ys.trim().parse::<i32>()) {
                    if let Some(ex) = self.saved_positions.iter_mut().find(|(n, _, _)| n == key) {
                        ex.1 = px;
                        ex.2 = py;
                    } else {
                        self.saved_positions.push((key.to_string(), px, py));
                    }
                }
            }
        }
        true
    }

    fn save_desktop_config(&mut self) {
        for ent in &self.entries {
            if let Some(ex) = self
                .saved_positions
                .iter_mut()
                .find(|(n, _, _)| n == &ent.alias)
            {
                ex.1 = ent.x;
                ex.2 = ent.y;
            } else {
                self.saved_positions.push((ent.alias.clone(), ent.x, ent.y));
            }
        }

        let _ = sdk_cfg::ensure_config_dir();
        let mut out = String::from(
            "# P4 Cyberdeck Desktop Configuration (/sdcard/user/.config/desktop.ini)\n\
             # icon_scale: 2 (32x32 classic Windows) or 3 (48x48 large)\n",
        );
        out.push_str(&format!("icon_scale = {}\n", self.icon_scale));
        if let Some(bg) = self.custom_bg {
            out.push_str(&format!(
                "bg = #{:02X}{:02X}{:02X}\n",
                (bg.r() << 2) | (bg.r() >> 4),
                (bg.g() << 2) | (bg.g() >> 4),
                (bg.b() << 2) | (bg.b() >> 4),
            ));
        }
        out.push_str("\n[positions]\n");
        for (name, x, y) in &self.saved_positions {
            out.push_str(&format!("{} = {},{}\n", name, x, y));
        }
        let _ = fs::write(DESKTOP_CONFIG_PATH, out.as_bytes());
    }

    fn next_free_grid_pos(&self, placed: &[(i32, i32)]) -> (i32, i32) {
        let step_x = self.item_w() + 8;
        let step_y = self.item_h() + 6;
        let x0 = 10;
        let y0 = WORKSPACE_Y + 6;

        for col in 0..8 {
            let gx = x0 + col * step_x;
            if gx + self.item_w() > LCD_WIDTH - 2 {
                break;
            }
            let mut gy = y0;
            while gy + self.item_h() <= WORKSPACE_BOTTOM - 2 {
                let clash = placed
                    .iter()
                    .any(|&(px, py)| (px - gx).abs() < self.item_w() / 2 && (py - gy).abs() < self.item_h() / 2);
                if !clash {
                    return (gx, gy);
                }
                gy += step_y;
            }
        }
        self.clamp_pos(x0, y0)
    }

    fn reload_all(&mut self) {
        fs::ensure_sd();
        let had_cfg_file = self.load_desktop_config();

        let mut raw_aliases: Vec<(String, String)> = Vec::new();
        if let Some(txt) = read_utf8_file(ALIASES_PATH) {
            parse_aliases_ordered(&txt, &mut raw_aliases);
        }
        if let Some(txt_alt) = read_utf8_file(ALT_ALIASES_PATH) {
            parse_aliases_ordered(&txt_alt, &mut raw_aliases);
        }

        let mut entries: Vec<DesktopEntry> = Vec::new();
        let mut need_save = !had_cfg_file;

        for (alias_name, _) in &raw_aliases {
            let mut tokens = Vec::new();
            tokens.push(alias_name.clone());
            let mut seen: Vec<String> = Vec::new();
            for _ in 0..4 {
                let head = &tokens[0];
                if seen.iter().any(|s| s == head) {
                    break;
                }
                let Some((_, target)) = raw_aliases.iter().find(|(k, _)| k == head) else {
                    break;
                };
                let exp = tokenize_cmd(target);
                if exp.is_empty() {
                    break;
                }
                seen.push(head.clone());
                let mut next = exp;
                next.extend(tokens.drain(1..));
                tokens = next;
            }

            if tokens.is_empty() {
                continue;
            }
            if tokens[0] == "lazybox" && tokens.len() > 1 {
                tokens.remove(0);
            }
            if tokens[0] == "elf" && tokens.len() > 1 {
                tokens.remove(0);
            }

            let head = &tokens[0];
            let head_low = head.to_ascii_lowercase();
            let file_part = path::file_name(&head_low);
            let stem = file_part
                .strip_suffix(".elf")
                .unwrap_or(file_part)
                .to_string();

            if stem == "desktop" {
                continue;
            }

            let canon_app = if head.contains('/') || head_low.ends_with(".elf") {
                let mut rel = normalize_rel_path(head);
                if !rel.to_ascii_lowercase().ends_with(".elf") {
                    rel.push_str(".elf");
                }
                rel
            } else {
                let probe = format!("/sdcard/apps/{}.elf", head);
                if fs::exists(&probe) {
                    format!("apps/{}.elf", head_low)
                } else {
                    continue;
                }
            };

            let rest = &tokens[1..];
            let mut norm_args: Vec<String> = Vec::with_capacity(rest.len());
            for a in rest {
                if a.starts_with('-') {
                    norm_args.push(a.clone());
                } else {
                    norm_args.push(normalize_rel_path(a).to_ascii_lowercase());
                }
            }
            let dedup_key = format!(
                "{}::{}",
                canon_app.to_ascii_lowercase(),
                norm_args.join("\x1f")
            );
            let (icon, has_exact_icon) = load_icon_for(alias_name, &stem);
            let app_path = format!("/sdcard/{}", canon_app.trim_start_matches('/'));
            let available = modbay::app_available(&app_path);

            if let Some(existing) = entries.iter_mut().find(|e| e.dedup_key == dedup_key) {
                let replace = (has_exact_icon && !existing.has_exact_icon)
                    || (has_exact_icon == existing.has_exact_icon
                        && alias_name.len() > existing.alias.len());
                if replace {
                    existing.alias = alias_name.clone();
                    existing.has_exact_icon = has_exact_icon;
                    existing.icon = icon;
                }
            } else {
                entries.push(DesktopEntry {
                    alias: alias_name.clone(),
                    dedup_key,
                    has_exact_icon,
                    icon,
                    x: -1,
                    y: -1,
                    available,
                });
            }
        }

        // First assign saved positions, then auto-place any new entries
        let mut placed: Vec<(i32, i32)> = Vec::with_capacity(entries.len());
        for ent in &mut entries {
            if let Some(&(_, sx, sy)) = self
                .saved_positions
                .iter()
                .find(|(n, _, _)| n == &ent.alias)
            {
                let (cx, cy) = self.clamp_pos(sx, sy);
                ent.x = cx;
                ent.y = cy;
                placed.push((cx, cy));
            }
        }
        for ent in &mut entries {
            if ent.x < 0 {
                let (gx, gy) = self.next_free_grid_pos(&placed);
                ent.x = gx;
                ent.y = gy;
                placed.push((gx, gy));
                need_save = true;
            }
        }

        self.entries = entries;
        if let Some(sel) = self.selected {
            if sel >= self.entries.len() {
                self.selected = if self.entries.is_empty() {
                    None
                } else {
                    Some(self.entries.len() - 1)
                };
            }
        }
        if need_save && !self.entries.is_empty() {
            self.save_desktop_config();
        }
    }

    fn theme(ctx: &HostContext<'_>) -> ThemeRgb666 {
        ThemeRgb666::from(ctx.ui_config().theme)
    }

    fn draw_entry_into_strip(
        &self,
        canvas: &mut cyberdeck_sdk::gfx::StripCanvas<'_>,
        theme: &ThemeRgb666,
        entry: &DesktopEntry,
        is_sel: bool,
        strip_x: i32,
        strip_y: i32,
        strip_h: i32,
    ) {
        let iw = self.item_w();
        let sc = self.icon_scale;
        let sp_w = self.sprite_px();
        let rel_x = entry.x - strip_x;
        let rel_y = entry.y - strip_y;

        // 1. Borderless transparent 16x16 sprite centered horizontally
        let sx0 = rel_x + (iw - sp_w) / 2;
        let sy0 = rel_y + 2;
        if sy0 < strip_h && sy0 + sp_w > 0 {
            for ir in 0..ICON_H {
                let py = sy0 + (ir as i32) * sc;
                if py + sc <= 0 || py >= strip_h {
                    continue;
                }
                let mut ic = 0usize;
                while ic < ICON_W {
                    let p = entry.icon.px[ir * ICON_W + ic];
                    let mut run = 1usize;
                    while ic + run < ICON_W && entry.icon.px[ir * ICON_W + ic + run] == p {
                        run += 1;
                    }
                    if p != TRANSPARENT {
                        let color = if entry.available {
                            icon_color(p)
                        } else {
                            theme.mid
                        };
                        let _ = Rectangle::new(
                            Point::new(sx0 + (ic as i32) * sc, py),
                            Size::new((run as u32) * (sc as u32), sc as u32),
                        )
                        .into_styled(
                            PrimitiveStyleBuilder::new()
                                .fill_color(color)
                                .build(),
                        )
                        .draw(canvas);
                    }
                    ic += run;
                }
            }
        }

        // 2. Windows-style label below sprite rendered with active system font
        let max_chars = self.max_label_chars();
        let mut label = String::new();
        for (i, ch) in entry.alias.chars().enumerate() {
            if i >= max_chars {
                break;
            }
            label.push(ch);
        }
        let fw = (canvas.font_w() as i32).max(5);
        let fh = (canvas.font_h() as i32).max(9);
        let char_cnt = label.chars().count() as i32;
        let text_w = (char_cnt * fw).max(fw).min(iw - 6);
        let tx = rel_x + (iw - text_w) / 2;
        let ty = sy0 + sp_w + 2;
        let pill_h = (fh + 2) as u32;

        let label_fg = if entry.available { theme.fg } else { theme.mid };
        if ty - 1 < strip_h && ty + (pill_h as i32) > 0 {
            if is_sel {
                let pill_x = tx - 3;
                let pill_y = ty - 1;
                let pill_w = (text_w + 6) as u32;
                let _ = Rectangle::new(Point::new(pill_x, pill_y), Size::new(pill_w, pill_h))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.accent)
                            .build(),
                    )
                    .draw(canvas);

                let dot_style = PrimitiveStyleBuilder::new()
                    .fill_color(theme.info)
                    .build();
                let mut dx = 0i32;
                while dx < pill_w as i32 {
                    let _ = Rectangle::new(Point::new(pill_x + dx, pill_y), Size::new(1, 1))
                        .into_styled(dot_style)
                        .draw(canvas);
                    let _ = Rectangle::new(
                        Point::new(pill_x + dx, pill_y + pill_h as i32 - 1),
                        Size::new(1, 1),
                    )
                    .into_styled(dot_style)
                    .draw(canvas);
                    dx += 2;
                }

                let _ = canvas.draw_text_clipped(tx, ty, text_w as u16, &label, label_fg, None);
            } else {
                // Unselected: 1px dark drop shadow + theme.fg text
                let _ = canvas.draw_text_clipped(
                    tx + 1,
                    ty + 1,
                    text_w as u16,
                    &label,
                    theme.bg,
                    None,
                );
                let _ = canvas.draw_text_clipped(tx, ty, text_w as u16, &label, label_fg, None);
            }
        }
    }

    /// Composites any dirty screen region `(rx, ry, rw, rh)` without flicker.
    fn render_region(
        &self,
        ctx: &mut HostContext<'_>,
        theme: &ThemeRgb666,
        rx: i32,
        ry: i32,
        rw: i32,
        rh: i32,
    ) {
        let x0 = rx.clamp(0, LCD_WIDTH);
        let y0 = ry.clamp(WORKSPACE_Y, WORKSPACE_BOTTOM);
        let x1 = (rx + rw).clamp(0, LCD_WIDTH);
        let y1 = (ry + rh).clamp(WORKSPACE_Y, WORKSPACE_BOTTOM);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let w = x1 - x0;
        let total_h = y1 - y0;
        let max_strip_h = (MAX_STRIP_PIXELS / w).max(1);
        let bg = self.desktop_bg(theme);
        let iw = self.item_w();
        let ih = self.item_h();
        let top_idx = self.drag.map(|d| d.idx).or(self.selected);

        let mut cur_y = y0;
        while cur_y < y1 {
            let sh = (y1 - cur_y).min(max_strip_h);
            ctx.draw_wallpaper_strip(x0 as u16, cur_y as u16, w as u16, sh as u16, bg, |canvas| {
                // Draw non-top icons first
                for (i, ent) in self.entries.iter().enumerate() {
                    if Some(i) == top_idx {
                        continue;
                    }
                    if rects_intersect(ent.x, ent.y, iw, ih, x0, cur_y, w, sh) {
                        self.draw_entry_into_strip(
                            canvas,
                            theme,
                            ent,
                            self.selected == Some(i),
                            x0,
                            cur_y,
                            sh,
                        );
                    }
                }
                // Draw selected / dragged icon on top
                if let Some(ti) = top_idx {
                    if let Some(ent) = self.entries.get(ti) {
                        if rects_intersect(ent.x, ent.y, iw, ih, x0, cur_y, w, sh) {
                            self.draw_entry_into_strip(
                                canvas,
                                theme,
                                ent,
                                self.selected == Some(ti),
                                x0,
                                cur_y,
                                sh,
                            );
                        }
                    }
                }
            });
            cur_y += sh;
        }
        let _ = total_h;
    }

    fn render_icon(&self, ctx: &mut HostContext<'_>, theme: &ThemeRgb666, idx: usize) {
        if let Some(ent) = self.entries.get(idx) {
            self.render_region(ctx, theme, ent.x, ent.y, self.item_w(), self.item_h());
        }
    }

    fn move_entry_visual(&mut self, ctx: &mut HostContext<'_>, idx: usize, new_x: i32, new_y: i32) {
        let (cx, cy) = self.clamp_pos(new_x, new_y);
        let Some(ent) = self.entries.get_mut(idx) else {
            return;
        };
        let old_x = ent.x;
        let old_y = ent.y;
        if cx == old_x && cy == old_y {
            return;
        }
        ent.x = cx;
        ent.y = cy;

        let iw = self.item_w();
        let ih = self.item_h();
        let theme = Self::theme(ctx);

        let ux0 = old_x.min(cx);
        let uy0 = old_y.min(cy);
        let ux1 = (old_x + iw).max(cx + iw);
        let uy1 = (old_y + ih).max(cy + ih);
        let uw = ux1 - ux0;
        let uh = uy1 - uy0;

        if uw * uh <= iw * ih * 3 {
            self.render_region(ctx, &theme, ux0, uy0, uw, uh);
        } else {
            self.render_region(ctx, &theme, old_x, old_y, iw, ih);
            self.render_region(ctx, &theme, cx, cy, iw, ih);
        }
    }

    fn set_selected(&mut self, ctx: &mut HostContext<'_>, next: Option<usize>) {
        if self.selected == next {
            return;
        }
        let prev = self.selected;
        self.selected = next;
        let theme = Self::theme(ctx);
        if let Some(p) = prev {
            self.render_icon(ctx, &theme, p);
        }
        if let Some(n) = next {
            self.render_icon(ctx, &theme, n);
        }
    }

    fn hit_test(&self, px: i32, py: i32) -> Option<usize> {
        if py < WORKSPACE_Y || py >= WORKSPACE_BOTTOM {
            return None;
        }
        let iw = self.item_w();
        let ih = self.item_h();
        // Check currently selected icon first (drawn on top), then reverse order
        if let Some(sel) = self.selected {
            if let Some(ent) = self.entries.get(sel) {
                if px >= ent.x && px < ent.x + iw && py >= ent.y && py < ent.y + ih {
                    return Some(sel);
                }
            }
        }
        for (i, ent) in self.entries.iter().enumerate().rev() {
            if px >= ent.x && px < ent.x + iw && py >= ent.y && py < ent.y + ih {
                return Some(i);
            }
        }
        None
    }

    fn select_spatial(&mut self, ctx: &mut HostContext<'_>, dir_x: i32, dir_y: i32) {
        if self.entries.is_empty() {
            return;
        }
        let Some(cur) = self.selected else {
            self.set_selected(ctx, Some(0));
            return;
        };
        let cx = self.entries[cur].x;
        let cy = self.entries[cur].y;
        let mut best: Option<(usize, i32)> = None;

        for (i, ent) in self.entries.iter().enumerate() {
            if i == cur {
                continue;
            }
            let dx = ent.x - cx;
            let dy = ent.y - cy;
            let primary = dx * dir_x + dy * dir_y;
            if primary <= 4 {
                continue;
            }
            let ortho = (dx * dir_y - dy * dir_x).abs();
            let score = primary + ortho * 2;
            if best.map_or(true, |(_, bs)| score < bs) {
                best = Some((i, score));
            }
        }

        if let Some((target, _)) = best {
            self.set_selected(ctx, Some(target));
        }
    }

    fn launch_entry(&self, ctx: &HostContext<'_>, idx: usize) {
        let Some(ent) = self.entries.get(idx) else {
            return;
        };
        if ent.available {
            let _ = launch_command(&ent.alias);
        } else {
            let items = [
                MenuItem::new(90, "RP2040 module not connected").disabled(),
                MenuItem::new(91, "Plug it into the rear expansion bay").disabled(),
                MenuItem::new(92, "OK").role(MenuRole::Info),
            ];
            let title = format!("{} // INACTIVE", ent.alias);
            let _ = ctx.open_menu(&title, &items, 2);
        }
    }

    fn launch_selected(&self, ctx: &HostContext<'_>) {
        if let Some(idx) = self.selected {
            self.launch_entry(ctx, idx);
        }
    }

    fn edit_selected_icon(&self) {
        let Some(idx) = self.selected else {
            return;
        };
        let Some(ent) = self.entries.get(idx) else {
            return;
        };
        fs::ensure_sd();
        let _ = fs::create_dir_all(ICONS_DIR);
        let disk_path = format!("{}/{}.ico", ICONS_DIR, ent.alias);
        if !fs::exists(&disk_path) {
            let serialized = ent.icon.to_ico_text();
            let _ = fs::write(&disk_path, serialized.as_bytes());
        }
        let cmd = format!("/apps/paint.elf /user/icons/{}.ico", ent.alias);
        let _ = launch_command(&cmd);
    }

    fn open_desktop_menu(&self, ctx: &HostContext<'_>) {
        if let Some(idx) = self.selected {
            if let Some(ent) = self.entries.get(idx) {
                let title = format!("DESKTOP // {}", ent.alias);
                let items = [
                    MenuItem::new(1, "Launch App").hint("Enter").role(MenuRole::Success),
                    MenuItem::new(2, "Edit Icon").hint("Paint").role(MenuRole::Info),
                    MenuItem::new(3, "Edit Aliases").hint("Vim").role(MenuRole::Info),
                    MenuItem::new(4, "Edit System Config").hint("Vim"),
                    MenuItem::new(5, "Reload Desktop").hint("R"),
                    MenuItem::new(6, "Close Desktop").hint("Q").role(MenuRole::Error),
                ];
                let _ = ctx.open_menu(&title, &items, 0);
                return;
            }
        }
        let items = [
            MenuItem::new(3, "Edit Aliases").hint("Vim").role(MenuRole::Info),
            MenuItem::new(4, "Edit System Config").hint("Vim").role(MenuRole::Info),
            MenuItem::new(7, "Process Monitor").hint("ltop"),
            MenuItem::new(5, "Reload Desktop").hint("R"),
            MenuItem::new(6, "Close Desktop").hint("Q").role(MenuRole::Error),
        ];
        let _ = ctx.open_menu("DESKTOP", &items, 0);
    }
}

impl CyberdeckApp for DesktopApp {
    fn new(ctx: &mut HostContext<'_>, _arg: &str) -> Self {
        seed_default_icons();
        let mut app = Self {
            entries: Vec::new(),
            saved_positions: Vec::new(),
            icon_scale: 2,
            font_w: 6,
            font_h: 12,
            custom_bg: None,
            selected: None,
            drag: None,
            tick_n: 0,
            bay_connected: modbay::is_connected(),
        };
        app.sync_font_metrics(ctx);
        app.reload_all();
        app
    }

    fn tab_title(&self) -> String {
        String::from("desktop")
    }

    fn flags(&self) -> u32 {
        APP_FLAG_SINGLETON | APP_FLAG_FAST_TOUCH | APP_FLAG_NEEDS_TICK
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        self.tick_n = self.tick_n.wrapping_add(1);
        if self.tick_n % 16 != 0 || self.drag.is_some() {
            return AppAction::None;
        }
        let now = modbay::is_connected();
        if now != self.bay_connected {
            // Module plugged/unplugged: re-scan aliases (new app may be installed) and redraw.
            self.bay_connected = now;
            self.reload_all();
            let theme = Self::theme(ctx);
            self.render_region(ctx, &theme, 0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H);
        }
        AppAction::None
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.drag = None;
        self.sync_font_metrics(ctx);
        self.reload_all();
        let theme = Self::theme(ctx);
        self.render_region(ctx, &theme, 0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H);
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        if !pressed {
            if let Some(drag) = self.drag.take() {
                if drag.dragging {
                    self.save_desktop_config();
                } else if drag.idx < self.entries.len() {
                    self.launch_entry(ctx, drag.idx);
                }
            }
            return AppAction::None;
        }

        if just_pressed {
            if let Some(hit_idx) = self.hit_test(px, py) {
                self.set_selected(ctx, Some(hit_idx));
                let ent = &self.entries[hit_idx];
                self.drag = Some(DragState {
                    idx: hit_idx,
                    start_px: px,
                    start_py: py,
                    grab_off_x: px - ent.x,
                    grab_off_y: py - ent.y,
                    dragging: false,
                });
            } else {
                self.drag = None;
                self.set_selected(ctx, None);
            }
            return AppAction::None;
        }

        if let Some(mut drag) = self.drag {
            if !drag.dragging {
                let dx = (px - drag.start_px).abs();
                let dy = (py - drag.start_py).abs();
                if dx >= DRAG_THRESHOLD_PX || dy >= DRAG_THRESHOLD_PX {
                    drag.dragging = true;
                    self.drag = Some(drag);
                }
            }
            if drag.dragging && drag.idx < self.entries.len() {
                let target_x = px - drag.grab_off_x;
                let target_y = py - drag.grab_off_y;
                let cur_x = self.entries[drag.idx].x;
                let cur_y = self.entries[drag.idx].y;
                if (target_x - cur_x).abs() >= 2 || (target_y - cur_y).abs() >= 2 {
                    self.move_entry_visual(ctx, drag.idx, target_x, target_y);
                }
            }
        }

        AppAction::None
    }

    fn on_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> AppAction {
        if event_type != 3 || keycode >= 0xE0 {
            return AppAction::None;
        }

        let shift = (modifiers & 0x22) != 0;

        // Arrow keys: move focus spatially, or Shift+Arrow nudges selected icon by 8px & saves
        let arrow_dir = match keycode {
            0x50 => Some((-1, 0)),
            0x4F => Some((1, 0)),
            0x52 => Some((0, -1)),
            0x51 => Some((0, 1)),
            _ => None,
        };
        if let Some((dx, dy)) = arrow_dir {
            if shift {
                if let Some(idx) = self.selected {
                    let nx = self.entries[idx].x + dx * 8;
                    let ny = self.entries[idx].y + dy * 8;
                    self.move_entry_visual(ctx, idx, nx, ny);
                    self.save_desktop_config();
                }
            } else {
                self.select_spatial(ctx, dx, dy);
            }
            return AppAction::None;
        }

        match ascii {
            b'h' | b'H' | b'a' | b'A' => self.select_spatial(ctx, -1, 0),
            b'l' | b'L' | b'd' | b'D' => self.select_spatial(ctx, 1, 0),
            b'k' | b'K' | b'w' | b'W' => self.select_spatial(ctx, 0, -1),
            b'j' | b'J' | b's' | b'S' => self.select_spatial(ctx, 0, 1),
            b'\t' => {
                if !self.entries.is_empty() {
                    let next = match self.selected {
                        Some(i) => (i + 1) % self.entries.len(),
                        None => 0,
                    };
                    self.set_selected(ctx, Some(next));
                }
            }
            b'\n' | b'\r' | b' ' => {
                if self.selected.is_none() && !self.entries.is_empty() {
                    self.set_selected(ctx, Some(0));
                } else {
                    self.launch_selected(ctx);
                }
            }
            b'1'..=b'9' => {
                let idx = (ascii - b'1') as usize;
                if idx < self.entries.len() {
                    self.set_selected(ctx, Some(idx));
                    self.launch_selected(ctx);
                }
            }
            b'i' | b'I' | b'e' | b'E' => {
                self.edit_selected_icon();
            }
            b'm' | b'M' | 0x1B => {
                self.open_desktop_menu(ctx);
            }
            b'r' | b'R' => {
                self.render_full(ctx);
            }
            b'q' | b'Q' => {
                return AppAction::Close;
            }
            _ => {}
        }

        if keycode == 0x29 {
            self.open_desktop_menu(ctx);
        }

        AppAction::None
    }

    fn on_menu_select(&mut self, ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        match selected_id {
            Some(1) => self.launch_selected(ctx),
            Some(2) => self.edit_selected_icon(),
            Some(3) => {
                let _ = launch_command("vim /sdcard/user/aliases.ini");
            }
            Some(4) => {
                let _ = launch_command("vim /sdcard/user/config.ini");
            }
            Some(5) => {
                self.reload_all();
                let _ = ctx;
            }
            Some(6) => return AppAction::Close,
            Some(7) => {
                let _ = launch_command("ltop");
            }
            _ => {}
        }
        AppAction::None
    }
}

export_app!(DesktopApp);
