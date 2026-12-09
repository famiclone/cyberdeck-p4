use crate::{config::UserConfig, LCD_WIDTH, WORKSPACE_H, WORKSPACE_Y};
use core::ffi::c_void;
use embedded_graphics::pixelcolor::{Rgb666, RgbColor};
use esp_idf_sys as sys;
use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    ptr,
    sync::{Mutex, OnceLock},
    thread,
    time::Duration,
};

const WP_W: usize = LCD_WIDTH as usize; // 480
const WP_H: usize = WORKSPACE_H as usize; // 284
const WP_BYTES: usize = WP_W * WP_H * 3; // 408,960 B

// Safe memory & CPU budgets so oversized images are cleanly skipped instead of causing OOM/WDT reboots
const MIN_FREE_INTERNAL_SRAM: usize = 64 * 1024;
const PSRAM_SAFETY_RESERVE: usize = 2 * 1024 * 1024;
const MAX_PNG_FILE_BYTES: usize = 512 * 1024;
const MAX_BMP_FILE_BYTES: usize = 1600 * 1024;
const MAX_IMAGE_DIM: usize = 1280;
const MAX_IMAGE_PIXELS: usize = 1024 * 768; // 786,432 px (~2.35 MB RGB888)

struct PsramBuf {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for PsramBuf {}
unsafe impl Sync for PsramBuf {}

impl PsramBuf {
    /// Allocates strictly from external SPIRAM (never touches internal SRAM).
    fn alloc_psram(len: usize) -> Option<Self> {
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
        unsafe {
            ptr::write_bytes(ptr, 0, len);
        }
        Some(Self { ptr, len })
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

impl Drop for PsramBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::heap_caps_free(self.ptr as *mut c_void);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

struct PsramBox<T> {
    ptr: *mut T,
}

impl<T> PsramBox<T> {
    fn new_zeroed() -> Option<Self> {
        let sz = core::mem::size_of::<T>().max(1);
        let align = core::mem::align_of::<T>().max(4);
        let raw = unsafe {
            sys::heap_caps_aligned_alloc(
                align,
                (sz + align - 1) & !(align - 1),
                (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32,
            ) as *mut T
        };
        if raw.is_null() {
            return None;
        }
        unsafe {
            ptr::write_bytes(raw as *mut u8, 0, sz);
        }
        Some(Self { ptr: raw })
    }
}

impl<T> core::ops::Deref for PsramBox<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        unsafe { &*self.ptr }
    }
}

impl<T> core::ops::DerefMut for PsramBox<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.ptr }
    }
}

impl<T> Drop for PsramBox<T> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::heap_caps_free(self.ptr as *mut c_void);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

struct WallpaperData {
    resolved_path: String,
    file_len: u64,
    bg_key: [u8; 3],
    raw_rgb666: PsramBuf,
    term_rgb666: PsramBuf,
}

fn store() -> &'static Mutex<Option<WallpaperData>> {
    static WP: OnceLock<Mutex<Option<WallpaperData>>> = OnceLock::new();
    WP.get_or_init(|| Mutex::new(None))
}

#[inline]
fn theme_bg_rgb888(bg: Rgb666) -> [u8; 3] {
    [
        (bg.r() << 2) | (bg.r() >> 4),
        (bg.g() << 2) | (bg.g() >> 4),
        (bg.b() << 2) | (bg.b() >> 4),
    ]
}

pub fn resolve_vfs_wallpaper_path(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty()
        || t.eq_ignore_ascii_case("none")
        || t.eq_ignore_ascii_case("off")
        || t.eq_ignore_ascii_case("false")
    {
        return None;
    }
    if t.starts_with("/sdcard/") || t == "/sdcard" {
        return Some(t.to_string());
    }
    if t.starts_with('/') {
        return Some(format!("/sdcard{}", t));
    }
    let user_rel = format!("/sdcard/user/{}", t);
    if Path::new(&user_rel).is_file() {
        return Some(user_rel);
    }
    let img_rel = format!("/sdcard/img/{}", t);
    if Path::new(&img_rel).is_file() {
        return Some(img_rel);
    }
    let root_rel = format!("/sdcard/{}", t);
    if Path::new(&root_rel).is_file() {
        return Some(root_rel);
    }
    Some(user_rel)
}

pub fn has_wallpaper() -> bool {
    store().lock().map(|g| g.is_some()).unwrap_or(false)
}

pub fn copy_strip(
    dst: &mut [u8],
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    term_layer: bool,
) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let x0 = x as usize;
    let y0 = y as usize;
    let ww = w as usize;
    let hh = h as usize;
    if x0 + ww > WP_W
        || y0 < WORKSPACE_Y as usize
        || y0 + hh > (WORKSPACE_Y as usize + WP_H)
        || dst.len() < ww * hh * 3
    {
        return false;
    }
    let Ok(guard) = store().lock() else {
        return false;
    };
    let Some(wp) = guard.as_ref() else {
        return false;
    };
    let src = if term_layer {
        wp.term_rgb666.as_slice()
    } else {
        wp.raw_rgb666.as_slice()
    };
    let wy0 = y0 - WORKSPACE_Y as usize;
    let row_bytes = ww * 3;
    for r in 0..hh {
        let src_off = ((wy0 + r) * WP_W + x0) * 3;
        let dst_off = r * row_bytes;
        dst[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
    }
    true
}

/// Inspects the first <=64 bytes of an image header (zero heap allocation) and verifies
/// that file size, dimensions, and peak decode buffers fit safely within available RAM.
fn preflight_header_and_ram(hdr: &[u8], file_len: usize) -> Result<(), &'static str> {
    let (free_sram, free_psram, largest_psram) = unsafe {
        (
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL as _),
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM as _),
            sys::heap_caps_get_largest_free_block(sys::MALLOC_CAP_SPIRAM as _),
        )
    };
    if free_sram < MIN_FREE_INTERNAL_SRAM || free_psram < PSRAM_SAFETY_RESERVE + WP_BYTES * 2 {
        return Err("insufficient free RAM for wallpaper");
    }
    let budget = free_psram.saturating_sub(PSRAM_SAFETY_RESERVE);

    if hdr.starts_with(b"\x89PNG\r\n\x1a\n") {
        if file_len > MAX_PNG_FILE_BYTES {
            return Err("PNG > 512 KB (compress in Web UI -> Images)");
        }
        if hdr.len() < 29 || &hdr[12..16] != b"IHDR" {
            return Err("invalid PNG header");
        }
        let w = u32::from_be_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]) as usize;
        let h = u32::from_be_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]) as usize;
        if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || w * h > MAX_IMAGE_PIXELS {
            return Err("PNG resolution too large (resize in Web UI -> Images)");
        }
        let peak = file_len
            .saturating_mul(2)
            .saturating_add(w * h * 7)
            .saturating_add(WP_BYTES * 2);
        if peak > budget || w * h * 4 > largest_psram {
            return Err("PNG needs more RAM than available");
        }
        Ok(())
    } else if hdr.starts_with(b"BM") {
        if file_len > MAX_BMP_FILE_BYTES {
            return Err("BMP > 1.5 MB (compress in Web UI -> Images)");
        }
        if hdr.len() < 30 {
            return Err("BMP header too short");
        }
        let w_i = i32::from_le_bytes([hdr[18], hdr[19], hdr[20], hdr[21]]);
        let h_i = i32::from_le_bytes([hdr[22], hdr[23], hdr[24], hdr[25]]);
        if w_i <= 0 || h_i == 0 {
            return Err("invalid BMP dimensions");
        }
        let w = w_i as usize;
        let h = h_i.unsigned_abs() as usize;
        if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || w * h > MAX_IMAGE_PIXELS {
            return Err("BMP resolution too large (resize in Web UI -> Images)");
        }
        let peak = file_len
            .saturating_add(w * h * 3)
            .saturating_add(WP_BYTES * 2);
        if peak > budget || w * h * 3 > largest_psram {
            return Err("BMP needs more RAM than available");
        }
        Ok(())
    } else if hdr.starts_with(b"P6") {
        if file_len > MAX_BMP_FILE_BYTES || file_len * 2 + WP_BYTES * 2 > budget {
            return Err("PPM too large for RAM");
        }
        Ok(())
    } else {
        Err("unsupported format (use BMP or PNG)")
    }
}

/// Streams file into PSRAM using a tiny 4 KB stack buffer (zero `Vec` allocation in internal SRAM).
fn read_file_to_psram(mut f: File, file_len: usize) -> Result<PsramBuf, &'static str> {
    let mut buf = PsramBuf::alloc_psram(file_len).ok_or("not enough PSRAM for file")?;
    let dst = buf.as_mut_slice();
    let mut off = 0usize;
    let mut chunk = [0u8; 4096];
    while off < file_len {
        let want = (file_len - off).min(chunk.len());
        let n = f.read(&mut chunk[..want]).map_err(|_| "SD read error")?;
        if n == 0 {
            break;
        }
        dst[off..off + n].copy_from_slice(&chunk[..n]);
        off += n;
    }
    if off < file_len {
        return Err("truncated file read");
    }
    Ok(buf)
}

pub fn reload(cfg: &UserConfig, force: bool) -> String {
    let raw_setting = crate::config::wallpaper_setting();
    let Some(resolved) = resolve_vfs_wallpaper_path(&raw_setting) else {
        if let Ok(mut g) = store().lock() {
            *g = None;
        }
        return String::from("none");
    };

    let bg8 = theme_bg_rgb888(cfg.theme.bg);
    let file_len_u64 = match fs::metadata(&resolved) {
        Ok(m) if m.is_file() => m.len(),
        _ => {
            if let Ok(mut g) = store().lock() {
                *g = None;
            }
            return format!("not found ({})", resolved);
        }
    };

    if file_len_u64 == 0 || file_len_u64 > (MAX_BMP_FILE_BYTES as u64) {
        if let Ok(mut g) = store().lock() {
            *g = None;
        }
        println!(
            "Wallpaper skipped ({} KB exceeds memory limit): {}",
            file_len_u64 / 1024,
            resolved
        );
        return format!("skipped ({} KB too large)", file_len_u64 / 1024);
    }
    let file_len = file_len_u64 as usize;

    if !force {
        if let Ok(g) = store().lock() {
            if let Some(existing) = g.as_ref() {
                if existing.resolved_path == resolved
                    && existing.file_len == file_len_u64
                    && existing.bg_key == bg8
                {
                    return format!("ok ({})", resolved);
                }
            }
        }
    }

    // Drop old cached wallpaper BEFORE allocating new decode buffers so peak PSRAM stays low
    if let Ok(mut g) = store().lock() {
        *g = None;
    }

    let mut file = match File::open(&resolved) {
        Ok(f) => f,
        Err(e) => return format!("open err: {}", e),
    };

    let mut hdr64 = [0u8; 64];
    let hdr_n = file.read(&mut hdr64).unwrap_or(0);
    if let Err(reason) = preflight_header_and_ram(&hdr64[..hdr_n], file_len) {
        println!("Wallpaper skipped ({}): {}", reason, resolved);
        return format!("skipped: {}", reason);
    }
    drop(file);

    let file = match File::open(&resolved) {
        Ok(f) => f,
        Err(e) => return format!("open err: {}", e),
    };
    let psram_bytes = match read_file_to_psram(file, file_len) {
        Ok(b) => b,
        Err(msg) => return format!("skipped: {}", msg),
    };

    let (src_w, src_h, src_rgb) = match decode_image(psram_bytes.as_slice(), bg8) {
        Ok(img) => img,
        Err(msg) => {
            println!("Wallpaper decode skipped ({}): {}", msg, resolved);
            return format!("err: {}", msg);
        }
    };
    drop(psram_bytes);

    let (Some(mut raw_buf), Some(mut term_buf)) =
        (PsramBuf::alloc_psram(WP_BYTES), PsramBuf::alloc_psram(WP_BYTES))
    else {
        return String::from("skipped: out of PSRAM");
    };

    scale_and_blend(
        src_rgb.as_slice(),
        src_w,
        src_h,
        bg8,
        raw_buf.as_mut_slice(),
        term_buf.as_mut_slice(),
    );
    drop(src_rgb);

    if let Ok(mut g) = store().lock() {
        *g = Some(WallpaperData {
            resolved_path: resolved.clone(),
            file_len: file_len_u64,
            bg_key: bg8,
            raw_rgb666: raw_buf,
            term_rgb666: term_buf,
        });
    }

    format!("{} ({}x{})", resolved, src_w, src_h)
}

#[optimize(speed)]
fn scale_and_blend(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    bg8: [u8; 3],
    raw_out: &mut [u8],
    term_out: &mut [u8],
) {
    let (crop_x, crop_y, crop_w, crop_h) = if src_w * WP_H >= WP_W * src_h {
        let cw = ((src_h * WP_W) / WP_H).max(1).min(src_w);
        ((src_w - cw) / 2, 0usize, cw, src_h.max(1))
    } else {
        let ch = ((src_w * WP_H) / WP_W).max(1).min(src_h);
        (0usize, (src_h - ch) / 2, src_w.max(1), ch)
    };

    let exact_1to1 = crop_w == WP_W && crop_h == WP_H;
    let nearest_pixel_art = src_w <= 240 && src_h <= 142;
    const BAYER_2X2: [[u16; 2]; 2] = [[0, 2], [3, 1]];

    let bg_r = bg8[0] as u32;
    let bg_g = bg8[1] as u32;
    let bg_b = bg8[2] as u32;

    for dy in 0..WP_H {
        let dither_row = BAYER_2X2[dy & 1];
        for dx in 0..WP_W {
            let (r, g, b) = if exact_1to1 {
                let sx = crop_x + dx;
                let sy = crop_y + dy;
                let off = (sy * src_w + sx) * 3;
                (src[off], src[off + 1], src[off + 2])
            } else if nearest_pixel_art {
                let sx = (crop_x + (dx * crop_w) / WP_W).min(src_w - 1);
                let sy = (crop_y + (dy * crop_h) / WP_H).min(src_h - 1);
                let off = (sy * src_w + sx) * 3;
                (src[off], src[off + 1], src[off + 2])
            } else {
                let fx256 = ((dx * 2 + 1) * crop_w * 128) / WP_W;
                let fy256 = ((dy * 2 + 1) * crop_h * 128) / WP_H;
                let sx0 = (crop_x + (fx256 >> 8)).min(src_w - 1);
                let sy0 = (crop_y + (fy256 >> 8)).min(src_h - 1);
                let sx1 = (sx0 + 1).min(src_w - 1);
                let sy1 = (sy0 + 1).min(src_h - 1);
                let wx1 = (fx256 & 0xFF) as u32;
                let wy1 = (fy256 & 0xFF) as u32;
                let wx0 = 256 - wx1;
                let wy0 = 256 - wy1;

                let o00 = (sy0 * src_w + sx0) * 3;
                let o10 = (sy0 * src_w + sx1) * 3;
                let o01 = (sy1 * src_w + sx0) * 3;
                let o11 = (sy1 * src_w + sx1) * 3;

                let w00 = wx0 * wy0;
                let w10 = wx1 * wy0;
                let w01 = wx0 * wy1;
                let w11 = wx1 * wy1;

                let r = ((src[o00] as u32 * w00
                    + src[o10] as u32 * w10
                    + src[o01] as u32 * w01
                    + src[o11] as u32 * w11
                    + 32768)
                    >> 16) as u8;
                let g = ((src[o00 + 1] as u32 * w00
                    + src[o10 + 1] as u32 * w10
                    + src[o01 + 1] as u32 * w01
                    + src[o11 + 1] as u32 * w11
                    + 32768)
                    >> 16) as u8;
                let b = ((src[o00 + 2] as u32 * w00
                    + src[o10 + 2] as u32 * w10
                    + src[o01 + 2] as u32 * w01
                    + src[o11 + 2] as u32 * w11
                    + 32768)
                    >> 16) as u8;
                (r, g, b)
            };

            let d = dither_row[dx & 1];
            let dst_off = (dy * WP_W + dx) * 3;

            raw_out[dst_off] = (r as u16 + d).min(255) as u8 & 0xFC;
            raw_out[dst_off + 1] = (g as u16 + d).min(255) as u8 & 0xFC;
            raw_out[dst_off + 2] = (b as u16 + d).min(255) as u8 & 0xFC;

            let tr = ((bg_r * 9 + r as u32 + 5) / 10) as u16;
            let tg = ((bg_g * 9 + g as u32 + 5) / 10) as u16;
            let tb = ((bg_b * 9 + b as u32 + 5) / 10) as u16;
            term_out[dst_off] = (tr + d).min(255) as u8 & 0xFC;
            term_out[dst_off + 1] = (tg + d).min(255) as u8 & 0xFC;
            term_out[dst_off + 2] = (tb + d).min(255) as u8 & 0xFC;
        }
    }
}

fn decode_image(bytes: &[u8], bg8: [u8; 3]) -> Result<(usize, usize, PsramBuf), &'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(bytes, bg8)
    } else if bytes.starts_with(b"BM") {
        decode_bmp(bytes, bg8)
    } else if bytes.starts_with(b"P6") {
        decode_ppm(bytes)
    } else {
        Err("unsupported format (use BMP or PNG)")
    }
}

// ------------------------- BMP Decoder (1/4/8/16/24/32-bit, heap-only) -------------------------

#[inline]
fn extract_masked_u8(val: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted = (val & mask) >> shift;
    let max_v = mask >> shift;
    if max_v == 0 {
        0
    } else {
        ((shifted as u64 * 255 + (max_v as u64 / 2)) / (max_v as u64)) as u8
    }
}

#[optimize(speed)]
fn decode_bmp(bytes: &[u8], bg8: [u8; 3]) -> Result<(usize, usize, PsramBuf), &'static str> {
    if bytes.len() < 54 {
        return Err("BMP header too short");
    }
    let data_off = u32::from_le_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]) as usize;
    let dib_sz = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]) as usize;
    if dib_sz < 40 || 14 + dib_sz > bytes.len() {
        return Err("unsupported BMP DIB header");
    }
    let w_i = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
    let h_i = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
    if w_i <= 0 || h_i == 0 {
        return Err("invalid BMP dimensions");
    }
    let w = w_i as usize;
    let h = h_i.unsigned_abs() as usize;
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || w * h > MAX_IMAGE_PIXELS {
        return Err("BMP exceeds memory budget");
    }
    let top_down = h_i < 0;
    let bpp = u16::from_le_bytes([bytes[28], bytes[29]]);
    let compression = u32::from_le_bytes([bytes[30], bytes[31], bytes[32], bytes[33]]);
    let clr_used = u32::from_le_bytes([bytes[46], bytes[47], bytes[48], bytes[49]]) as usize;

    if compression != 0 && compression != 3 && compression != 6 {
        return Err("compressed BMP not supported");
    }

    let (r_mask, g_mask, b_mask, a_mask) = if (compression == 3 || compression == 6)
        && (bpp == 16 || bpp == 32)
    {
        let m_off = if dib_sz >= 56 { 54 } else { 14 + dib_sz };
        if m_off + 12 > bytes.len() {
            return Err("truncated BMP bitfields");
        }
        let rm = u32::from_le_bytes([bytes[m_off], bytes[m_off + 1], bytes[m_off + 2], bytes[m_off + 3]]);
        let gm = u32::from_le_bytes([bytes[m_off + 4], bytes[m_off + 5], bytes[m_off + 6], bytes[m_off + 7]]);
        let bm = u32::from_le_bytes([bytes[m_off + 8], bytes[m_off + 9], bytes[m_off + 10], bytes[m_off + 11]]);
        let am = if (compression == 6 || dib_sz >= 56) && m_off + 16 <= bytes.len() {
            u32::from_le_bytes([bytes[m_off + 12], bytes[m_off + 13], bytes[m_off + 14], bytes[m_off + 15]])
        } else {
            0
        };
        (rm, gm, bm, am)
    } else if bpp == 16 {
        (0x7C00, 0x03E0, 0x001F, 0)
    } else {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000)
    };

    let mut pal = PsramBox::<[(u8, u8, u8); 256]>::new_zeroed().ok_or("out of PSRAM")?;
    if bpp <= 8 {
        let max_entries = 1usize << bpp;
        let entries = if clr_used == 0 || clr_used > max_entries {
            max_entries
        } else {
            clr_used
        };
        let pal_off = 14 + dib_sz;
        if pal_off + entries * 4 > bytes.len() {
            return Err("truncated BMP palette");
        }
        for i in 0..entries {
            let p = pal_off + i * 4;
            pal[i] = (bytes[p + 2], bytes[p + 1], bytes[p]);
        }
    }

    let stride = ((w * (bpp as usize) + 31) / 32) * 4;
    if data_off.saturating_add(stride.saturating_mul(h)) > bytes.len() {
        return Err("truncated BMP pixel data");
    }

    let mut out = PsramBuf::alloc_psram(w * h * 3).ok_or("out of PSRAM")?;
    let dst = out.as_mut_slice();

    for row_idx in 0..h {
        let y = if top_down { row_idx } else { h - 1 - row_idx };
        let srow = &bytes[data_off + row_idx * stride..data_off + (row_idx + 1) * stride];
        let drow_off = y * w * 3;
        for x in 0..w {
            let (r, g, b) = match bpp {
                24 => {
                    let o = x * 3;
                    (srow[o + 2], srow[o + 1], srow[o])
                }
                32 => {
                    let o = x * 4;
                    let px = u32::from_le_bytes([srow[o], srow[o + 1], srow[o + 2], srow[o + 3]]);
                    let r = extract_masked_u8(px, r_mask);
                    let g = extract_masked_u8(px, g_mask);
                    let b = extract_masked_u8(px, b_mask);
                    if a_mask != 0 {
                        let a = extract_masked_u8(px, a_mask) as u32;
                        if a > 0 && a < 255 {
                            (
                                ((r as u32 * a + bg8[0] as u32 * (255 - a)) / 255) as u8,
                                ((g as u32 * a + bg8[1] as u32 * (255 - a)) / 255) as u8,
                                ((b as u32 * a + bg8[2] as u32 * (255 - a)) / 255) as u8,
                            )
                        } else {
                            (r, g, b)
                        }
                    } else {
                        (r, g, b)
                    }
                }
                16 => {
                    let o = x * 2;
                    let px = u16::from_le_bytes([srow[o], srow[o + 1]]) as u32;
                    (
                        extract_masked_u8(px, r_mask),
                        extract_masked_u8(px, g_mask),
                        extract_masked_u8(px, b_mask),
                    )
                }
                8 => pal[srow[x] as usize],
                4 => {
                    let byte = srow[x >> 1];
                    let nib = if x & 1 == 0 { byte >> 4 } else { byte & 0x0F };
                    pal[nib as usize]
                }
                1 => {
                    let byte = srow[x >> 3];
                    let bit = (byte >> (7 - (x & 7))) & 1;
                    pal[bit as usize]
                }
                _ => return Err("unsupported BMP bpp"),
            };
            let doff = drow_off + x * 3;
            dst[doff] = r;
            dst[doff + 1] = g;
            dst[doff + 2] = b;
        }
    }

    Ok((w, h, out))
}

fn decode_ppm(bytes: &[u8]) -> Result<(usize, usize, PsramBuf), &'static str> {
    let mut idx = 2usize;
    let mut nums = [0usize; 3];
    for slot in &mut nums {
        while idx < bytes.len() {
            if bytes[idx] == b'#' {
                while idx < bytes.len() && bytes[idx] != b'\n' {
                    idx += 1;
                }
            } else if bytes[idx].is_ascii_whitespace() {
                idx += 1;
            } else {
                break;
            }
        }
        let start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == start {
            return Err("invalid PPM header");
        }
        *slot = core::str::from_utf8(&bytes[start..idx])
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or("invalid PPM number")?;
    }
    if idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let (w, h, maxv) = (nums[0], nums[1], nums[2]);
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || w * h > MAX_IMAGE_PIXELS || maxv == 0 {
        return Err("PPM exceeds memory budget");
    }
    let need = w * h * 3;
    if idx + need > bytes.len() {
        return Err("truncated PPM");
    }
    let mut out = PsramBuf::alloc_psram(need).ok_or("out of PSRAM")?;
    out.as_mut_slice().copy_from_slice(&bytes[idx..idx + need]);
    Ok((w, h, out))
}

// ------------------------- Fast PSRAM-Backed PNG + DEFLATE Decoder -------------------------

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline(always)]
    fn ensure_bits(&mut self, n: u8) {
        while self.bit_cnt < n && self.byte_pos < self.data.len() {
            self.bit_buf |= (self.data[self.byte_pos] as u32) << self.bit_cnt;
            self.byte_pos += 1;
            self.bit_cnt += 8;
        }
    }

    #[inline(always)]
    fn read_bits(&mut self, n: u8) -> Result<u32, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure_bits(n);
        if self.bit_cnt < n {
            return Err("unexpected EOF in deflate");
        }
        let mask = (1u32 << n) - 1;
        let val = self.bit_buf & mask;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bit_cnt & 7;
        self.bit_buf >>= drop_bits;
        self.bit_cnt -= drop_bits;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, &'static str> {
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }
}

const FAST_BITS: usize = 9;
const FAST_SIZE: usize = 1 << FAST_BITS;

struct HuffTable {
    /// 9-bit reversed lookup: `(len << 9) | sym` when `len <= 9`, else `0`
    fast: [u16; FAST_SIZE],
    counts: [u16; 16],
    symbols: [u16; 288],
}

#[repr(C)]
struct InflateScratch {
    lit: HuffTable,
    dist: HuffTable,
    cl: HuffTable,
    lens: [u8; 320],
}

#[inline]
fn reverse_bits_15(mut v: u16, len: usize) -> u16 {
    let mut r = 0u16;
    for _ in 0..len {
        r = (r << 1) | (v & 1);
        v >>= 1;
    }
    r
}

impl HuffTable {
    #[optimize(speed)]
    fn build_into(&mut self, lengths: &[u8]) -> Result<(), &'static str> {
        self.fast.fill(0);
        self.counts.fill(0);
        for &len in lengths {
            if len as usize >= 16 {
                return Err("bad huffman length");
            }
            if len > 0 {
                self.counts[len as usize] += 1;
            }
        }
        let mut offsets = [0u16; 16];
        let mut next_code = [0u16; 16];
        let mut sum = 0u16;
        let mut code = 0u16;
        for bits in 1..16 {
            offsets[bits] = sum;
            sum = sum.saturating_add(self.counts[bits]);
            code = (code + self.counts[bits - 1]) << 1;
            next_code[bits] = code;
        }
        if sum as usize > 288 {
            return Err("too many huffman symbols");
        }
        for (sym, &len) in lengths.iter().enumerate() {
            let l = len as usize;
            if l > 0 {
                let idx = offsets[l] as usize;
                offsets[l] += 1;
                self.symbols[idx] = sym as u16;

                let c = next_code[l];
                next_code[l] = next_code[l].wrapping_add(1);
                if l <= FAST_BITS {
                    let rev = reverse_bits_15(c, l) as usize;
                    let entry = ((l as u16) << 9) | (sym as u16);
                    let step = 1usize << l;
                    let mut slot = rev;
                    while slot < FAST_SIZE {
                        self.fast[slot] = entry;
                        slot += step;
                    }
                }
            }
        }
        Ok(())
    }

    #[inline(always)]
    #[optimize(speed)]
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, &'static str> {
        br.ensure_bits(15);
        let entry = self.fast[(br.bit_buf as usize) & (FAST_SIZE - 1)];
        if entry != 0 {
            let len = (entry >> 9) as u8;
            if br.bit_cnt >= len {
                br.bit_buf >>= len;
                br.bit_cnt -= len;
                return Ok(entry & 0x1FF);
            }
        }

        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16usize {
            let bit = br.read_bits(1)? as i32;
            code |= bit;
            let count = self.counts[len] as i32;
            if code - count < first {
                let sym_idx = (index + (code - first)) as usize;
                return Ok(self.symbols[sym_idx]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("invalid huffman code")
    }
}

#[optimize(speed)]
fn inflate_zlib_into(zlib_data: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    if zlib_data.len() < 6 {
        return Err("zlib stream too short");
    }
    let cmf = zlib_data[0];
    let flg = zlib_data[1];
    if (cmf & 0x0F) != 8 || ((cmf as u16 * 256 + flg as u16) % 31) != 0 {
        return Err("invalid zlib header");
    }
    let start = if (flg & 0x20) != 0 { 6 } else { 2 };
    if start >= zlib_data.len() {
        return Err("truncated zlib header");
    }

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut scratch = PsramBox::<InflateScratch>::new_zeroed().ok_or("out of PSRAM")?;
    let mut br = BitReader::new(&zlib_data[start..]);
    let mut out_pos = 0usize;
    let mut next_yield = 65536usize;

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;

        match btype {
            0 => {
                br.align_byte();
                let len = br.read_aligned_u16()? as usize;
                let nlen = br.read_aligned_u16()?;
                if (len as u16) != !nlen {
                    return Err("corrupt stored deflate block");
                }
                if out_pos + len > out.len() {
                    return Err("deflate output overflow");
                }
                for _ in 0..len {
                    out[out_pos] = br.read_bits(8)? as u8;
                    out_pos += 1;
                }
            }
            1 | 2 => {
                if btype == 1 {
                    scratch.lens[0..144].fill(8);
                    scratch.lens[144..256].fill(9);
                    scratch.lens[256..280].fill(7);
                    scratch.lens[280..288].fill(8);
                    scratch.lens[288..320].fill(5);
                    let s = &mut *scratch;
                    s.lit.build_into(&s.lens[0..288])?;
                    s.dist.build_into(&s.lens[288..320])?;
                } else {
                    let hlit = br.read_bits(5)? as usize + 257;
                    let hdist = br.read_bits(5)? as usize + 1;
                    let hclen = br.read_bits(4)? as usize + 4;
                    if hlit > 286 || hdist > 30 {
                        return Err("bad dynamic huffman counts");
                    }
                    let mut cl_lens = [0u8; 19];
                    for i in 0..hclen {
                        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
                    }
                    scratch.cl.build_into(&cl_lens)?;
                    scratch.lens.fill(0);
                    let total = hlit + hdist;
                    let mut idx = 0usize;
                    while idx < total {
                        let sym = scratch.cl.decode(&mut br)?;
                        match sym {
                            0..=15 => {
                                scratch.lens[idx] = sym as u8;
                                idx += 1;
                            }
                            16 => {
                                if idx == 0 {
                                    return Err("bad huffman repeat");
                                }
                                let prev = scratch.lens[idx - 1];
                                let rep = br.read_bits(2)? as usize + 3;
                                if idx + rep > total {
                                    return Err("huffman repeat overflow");
                                }
                                for _ in 0..rep {
                                    scratch.lens[idx] = prev;
                                    idx += 1;
                                }
                            }
                            17 => {
                                let rep = br.read_bits(3)? as usize + 3;
                                if idx + rep > total {
                                    return Err("huffman zero repeat overflow");
                                }
                                idx += rep;
                            }
                            18 => {
                                let rep = br.read_bits(7)? as usize + 11;
                                if idx + rep > total {
                                    return Err("huffman zero18 overflow");
                                }
                                idx += rep;
                            }
                            _ => return Err("invalid cl symbol"),
                        }
                    }
                    let s = &mut *scratch;
                    s.lit.build_into(&s.lens[..hlit])?;
                    s.dist.build_into(&s.lens[hlit..total])?;
                }

                loop {
                    if out_pos >= next_yield {
                        next_yield = out_pos + 65536;
                        thread::sleep(Duration::from_millis(1));
                    }
                    let sym = scratch.lit.decode(&mut br)? as usize;
                    if sym < 256 {
                        if out_pos >= out.len() {
                            return Err("deflate literal overflow");
                        }
                        out[out_pos] = sym as u8;
                        out_pos += 1;
                    } else if sym == 256 {
                        break;
                    } else {
                        let l_idx = sym - 257;
                        if l_idx >= LEN_BASE.len() {
                            return Err("invalid length code");
                        }
                        let length =
                            LEN_BASE[l_idx] as usize + br.read_bits(LEN_EXTRA[l_idx])? as usize;
                        let d_sym = scratch.dist.decode(&mut br)? as usize;
                        if d_sym >= DIST_BASE.len() {
                            return Err("invalid dist code");
                        }
                        let dist =
                            DIST_BASE[d_sym] as usize + br.read_bits(DIST_EXTRA[d_sym])? as usize;
                        if dist == 0 || dist > out_pos || out_pos + length > out.len() {
                            return Err("invalid LZ77 back-reference");
                        }
                        for _ in 0..length {
                            let b = out[out_pos - dist];
                            out[out_pos] = b;
                            out_pos += 1;
                        }
                    }
                }
            }
            _ => return Err("invalid deflate block type"),
        }

        if bfinal != 0 {
            break;
        }
    }

    Ok(out_pos)
}

#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

#[repr(C)]
struct PngPaletteScratch {
    pal: [(u8, u8, u8); 256],
    alpha: [u8; 256],
}

#[optimize(speed)]
fn decode_png(bytes: &[u8], bg8: [u8; 3]) -> Result<(usize, usize, PsramBuf), &'static str> {
    let mut pos = 8usize;
    let mut w = 0usize;
    let mut h = 0usize;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut interlace = 0u8;
    let mut got_ihdr = false;

    let mut pal_box = PsramBox::<PngPaletteScratch>::new_zeroed().ok_or("out of PSRAM")?;
    pal_box.alpha.fill(255);
    let mut has_plte = false;
    let mut idat_total = 0usize;

    while pos + 12 <= bytes.len() {
        let clen = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let cdata_start = pos + 8;
        let cdata_end = cdata_start.saturating_add(clen);
        if cdata_end + 4 > bytes.len() {
            return Err("truncated PNG chunk");
        }
        let cdata = &bytes[cdata_start..cdata_end];
        match ctype {
            b"IHDR" => {
                if clen < 13 {
                    return Err("bad PNG IHDR");
                }
                w = u32::from_be_bytes([cdata[0], cdata[1], cdata[2], cdata[3]]) as usize;
                h = u32::from_be_bytes([cdata[4], cdata[5], cdata[6], cdata[7]]) as usize;
                bit_depth = cdata[8];
                color_type = cdata[9];
                interlace = cdata[12];
                got_ihdr = true;
            }
            b"PLTE" => {
                let n = (clen / 3).min(256);
                for i in 0..n {
                    pal_box.pal[i] = (cdata[i * 3], cdata[i * 3 + 1], cdata[i * 3 + 2]);
                }
                has_plte = true;
            }
            b"tRNS" => {
                if color_type == 3 {
                    let n = clen.min(256);
                    pal_box.alpha[..n].copy_from_slice(&cdata[..n]);
                }
            }
            b"IDAT" => {
                idat_total = idat_total.saturating_add(clen);
            }
            b"IEND" => break,
            _ => {}
        }
        pos = cdata_end + 4;
    }

    if !got_ihdr || w == 0 || h == 0 || idat_total == 0 {
        return Err("missing PNG IHDR or IDAT");
    }
    if w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || w * h > MAX_IMAGE_PIXELS {
        return Err("PNG exceeds memory budget");
    }
    if interlace != 0 {
        return Err("interlaced PNG not supported");
    }

    let channels: usize = match color_type {
        0 => 1,
        2 => 3,
        3 => {
            if !has_plte {
                return Err("indexed PNG missing PLTE");
            }
            1
        }
        4 => 2,
        6 => 4,
        _ => return Err("unsupported PNG color type"),
    };
    if !matches!(bit_depth, 1 | 2 | 4 | 8 | 16)
        || (color_type != 0 && color_type != 3 && bit_depth < 8)
        || (color_type == 3 && bit_depth == 16)
    {
        return Err("unsupported PNG bit depth");
    }

    let bits_per_pixel = channels * (bit_depth as usize);
    let bpp_filter = ((bits_per_pixel + 7) / 8).max(1);
    let row_bytes = (w * bits_per_pixel + 7) / 8;
    let raw_needed = h.saturating_mul(row_bytes + 1);

    let mut idat_buf = PsramBuf::alloc_psram(idat_total).ok_or("out of PSRAM")?;
    let mut write_off = 0usize;
    pos = 8;
    while pos + 12 <= bytes.len() {
        let clen = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        let ctype = &bytes[pos + 4..pos + 8];
        let cdata_start = pos + 8;
        let cdata_end = cdata_start + clen;
        if ctype == b"IDAT" {
            idat_buf.as_mut_slice()[write_off..write_off + clen]
                .copy_from_slice(&bytes[cdata_start..cdata_end]);
            write_off += clen;
        } else if ctype == b"IEND" {
            break;
        }
        pos = cdata_end + 4;
    }

    let mut raw_scan = PsramBuf::alloc_psram(raw_needed).ok_or("out of PSRAM")?;
    let produced = inflate_zlib_into(idat_buf.as_slice(), raw_scan.as_mut_slice())?;
    drop(idat_buf);
    if produced < raw_needed {
        return Err("short PNG inflate output");
    }

    {
        let buf = raw_scan.as_mut_slice();
        for y in 0..h {
            let src_start = y * (row_bytes + 1);
            let filter = buf[src_start];
            let dst_start = y * row_bytes;
            for i in 0..row_bytes {
                let x_byte = buf[src_start + 1 + i];
                let a = if i >= bpp_filter {
                    buf[dst_start + i - bpp_filter]
                } else {
                    0
                };
                let b = if y > 0 {
                    buf[(y - 1) * row_bytes + i]
                } else {
                    0
                };
                let c = if y > 0 && i >= bpp_filter {
                    buf[(y - 1) * row_bytes + i - bpp_filter]
                } else {
                    0
                };
                let recon = match filter {
                    0 => x_byte,
                    1 => x_byte.wrapping_add(a),
                    2 => x_byte.wrapping_add(b),
                    3 => x_byte.wrapping_add(((a as u16 + b as u16) >> 1) as u8),
                    4 => x_byte.wrapping_add(paeth(a, b, c)),
                    _ => return Err("unknown PNG filter"),
                };
                buf[dst_start + i] = recon;
            }
        }
    }

    let mut out = PsramBuf::alloc_psram(w * h * 3).ok_or("out of PSRAM")?;
    let scan = raw_scan.as_slice();
    let dst = out.as_mut_slice();

    for y in 0..h {
        let srow = &scan[y * row_bytes..(y + 1) * row_bytes];
        let drow_off = y * w * 3;
        for x in 0..w {
            let (r, g, b, a) = match (color_type, bit_depth) {
                (2, 8) => {
                    let o = x * 3;
                    (srow[o], srow[o + 1], srow[o + 2], 255u8)
                }
                (2, 16) => {
                    let o = x * 6;
                    (srow[o], srow[o + 2], srow[o + 4], 255u8)
                }
                (6, 8) => {
                    let o = x * 4;
                    (srow[o], srow[o + 1], srow[o + 2], srow[o + 3])
                }
                (6, 16) => {
                    let o = x * 8;
                    (srow[o], srow[o + 2], srow[o + 4], srow[o + 6])
                }
                (3, 8) => {
                    let idx = srow[x] as usize;
                    let (pr, pg, pb) = pal_box.pal[idx];
                    (pr, pg, pb, pal_box.alpha[idx])
                }
                (3, 4) | (3, 2) | (3, 1) => {
                    let bpp = bit_depth as usize;
                    let per_byte = 8 / bpp;
                    let shift = (per_byte - 1 - (x % per_byte)) * bpp;
                    let mask = (1u8 << bpp) - 1;
                    let idx = ((srow[x / per_byte] >> shift) & mask) as usize;
                    let (pr, pg, pb) = pal_box.pal[idx];
                    (pr, pg, pb, pal_box.alpha[idx])
                }
                (0, 8) => {
                    let v = srow[x];
                    (v, v, v, 255u8)
                }
                (0, 16) => {
                    let v = srow[x * 2];
                    (v, v, v, 255u8)
                }
                (0, 4) | (0, 2) | (0, 1) => {
                    let bpp = bit_depth as usize;
                    let per_byte = 8 / bpp;
                    let shift = (per_byte - 1 - (x % per_byte)) * bpp;
                    let maxv = (1u32 << bpp) - 1;
                    let raw_v = ((srow[x / per_byte] >> shift) as u32) & maxv;
                    let v = ((raw_v * 255) / maxv) as u8;
                    (v, v, v, 255u8)
                }
                (4, 8) => {
                    let o = x * 2;
                    let v = srow[o];
                    (v, v, v, srow[o + 1])
                }
                (4, 16) => {
                    let o = x * 4;
                    let v = srow[o];
                    (v, v, v, srow[o + 2])
                }
                _ => (0, 0, 0, 255),
            };

            let (fr, fg, fb) = if a < 255 {
                let au = a as u32;
                let ia = 255 - au;
                (
                    ((r as u32 * au + bg8[0] as u32 * ia) / 255) as u8,
                    ((g as u32 * au + bg8[1] as u32 * ia) / 255) as u8,
                    ((b as u32 * au + bg8[2] as u32 * ia) / 255) as u8,
                )
            } else {
                (r, g, b)
            };

            let doff = drow_off + x * 3;
            dst[doff] = fr;
            dst[doff + 1] = fg;
            dst[doff + 2] = fb;
        }
    }

    Ok((w, h, out))
}
