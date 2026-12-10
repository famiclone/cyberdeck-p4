use crate::{
    config::{ThemeColors, UserConfig},
    draw_styled_row, mount_sd_info, sdcard_is_mounted, terminal_grid_for_font, Ili9488, BAR_HEIGHT,
    CHUNK_PIXELS, LCD_HEIGHT, LCD_WIDTH, WORKSPACE_H, WORKSPACE_Y,
};
use anyhow::{anyhow, bail, ensure, Result};
use core::ffi::c_void;
use cyberdeck_abi::{
    pack_rgb888, unpack_rgb888, AbiHttpRequest, AbiHttpResponse, AbiMenuItem, AbiMusicRenderCb,
    AbiProcEntry, AbiSysOverview, AbiThemeColors, AbiThreadEntryFn, ElfAppVTable, ElfEntryFn,
    HostApi, HostUiConfig, ABI_VERSION, APP_ACT_CLOSE, APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK,
    APP_FLAG_REALTIME, APP_FLAG_SINGLETON, BLIT_320X200_1TO1, BLIT_320X200_TURBO_480X280,
    BLIT_320X200_WIDE_480X200, ELF_APP_MAGIC, FS_OPEN_APPEND_CREATE, FS_OPEN_READ,
    FS_OPEN_WRITE_CREATE, FS_SEEK_CUR, FS_SEEK_END, FS_SEEK_SET, HTTP_FLAG_FOLLOW_REDIRECTS,
    HTTP_FLAG_INSECURE, MEM_CAP_FAST_OR_PSRAM, MEM_CAP_INTERNAL, MEM_CAP_PSRAM,
    MENU_FLAG_DISABLED, PROC_FLAG_KILLABLE, PROC_FLAG_SELF, PROC_KIND_AUDIO, PROC_KIND_ELF,
    PROC_KIND_RTOS, PROC_KIND_TERM, PROC_STATE_BLK, PROC_STATE_RUN, STRIP_TEXT_TRANSPARENT_BG,
};
use embedded_graphics::{pixelcolor::Rgb666, prelude::*, primitives::Rectangle};
use esp_idf_sys as sys;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicIsize, AtomicU32, AtomicUsize, Ordering},
        Arc, Condvar, Mutex, OnceLock, Weak,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub(crate) const APPS_DIR: &str = "/sdcard/apps";
pub(crate) const PID_AUDIO_STREAM: u32 = 50;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RawRtosTask {
    task_num: u32,
    stack_free_bytes: u32,
    cpu_permille: u16,
    core_id: i8,
    state: u8,
    priority: u8,
    name: [u8; 20],
}

extern "C" {
    fn elf_sync_exec_mem(addr: *mut c_void, size: usize) -> i32;
    fn audio_sfx_mixer_start() -> i32;
    fn audio_sfx_mixer_stop();
    fn audio_sfx_submit(pcm8: *const u8, len: u32, rate_hz: u32, vol_l: u8, vol_r: u8);
    fn audio_sfx_set_music_cb(cb: Option<AbiMusicRenderCb>, ctx: *mut c_void);
    fn sys_collect_rtos_stats(
        out_tasks: *mut RawRtosTask,
        max_tasks: i32,
        out_cpu0_pct: *mut u8,
        out_cpu1_pct: *mut u8,
    ) -> i32;
}

static NEXT_PROC_PID: AtomicU32 = AtomicU32::new(100);
static CURRENT_ELF_PID: AtomicU32 = AtomicU32::new(0);
static WORKER_OWNER_PID: AtomicU32 = AtomicU32::new(0);
static PENDING_KILL_PID: AtomicU32 = AtomicU32::new(0);

pub(crate) fn alloc_proc_pid() -> u32 {
    NEXT_PROC_PID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn take_pending_kill_pid() -> Option<u32> {
    let v = PENDING_KILL_PID.swap(0, Ordering::Relaxed);
    if v != 0 {
        Some(v)
    } else {
        None
    }
}

const PID_SLOTS: usize = 16;
static PID_SLOT_IDS: [AtomicU32; PID_SLOTS] = [const { AtomicU32::new(0) }; PID_SLOTS];
static PID_SLOT_BYTES: [AtomicIsize; PID_SLOTS] = [const { AtomicIsize::new(0) }; PID_SLOTS];

fn add_pid_mem(pid: u32, delta: isize) {
    if pid == 0 || delta == 0 {
        return;
    }
    for i in 0..PID_SLOTS {
        if PID_SLOT_IDS[i].load(Ordering::Relaxed) == pid {
            PID_SLOT_BYTES[i].fetch_add(delta, Ordering::Relaxed);
            return;
        }
    }
    if delta > 0 {
        for i in 0..PID_SLOTS {
            if PID_SLOT_IDS[i]
                .compare_exchange(0, pid, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                PID_SLOT_BYTES[i].store(delta, Ordering::Relaxed);
                return;
            }
        }
    }
}

fn get_pid_heap_bytes(pid: u32) -> usize {
    if pid == 0 {
        return 0;
    }
    for i in 0..PID_SLOTS {
        if PID_SLOT_IDS[i].load(Ordering::Relaxed) == pid {
            return PID_SLOT_BYTES[i].load(Ordering::Relaxed).max(0) as usize;
        }
    }
    0
}

fn clear_pid_mem(pid: u32) {
    if pid == 0 {
        return;
    }
    for i in 0..PID_SLOTS {
        if PID_SLOT_IDS[i].load(Ordering::Relaxed) == pid {
            PID_SLOT_BYTES[i].store(0, Ordering::Relaxed);
            PID_SLOT_IDS[i].store(0, Ordering::Relaxed);
        }
    }
}

struct PidScopeGuard {
    prev: u32,
}

impl PidScopeGuard {
    #[inline]
    fn enter(pid: u32) -> Self {
        let prev = CURRENT_ELF_PID.swap(pid, Ordering::Relaxed);
        Self { prev }
    }
}

impl Drop for PidScopeGuard {
    #[inline]
    fn drop(&mut self) {
        CURRENT_ELF_PID.store(self.prev, Ordering::Relaxed);
    }
}

#[derive(Clone)]
pub(crate) struct HostTabSnapshot {
    pub pid: u32,
    pub tab_num: u8,
    pub is_elf: bool,
    pub is_active: bool,
    pub mem_kb: u32,
    pub title: String,
}

fn tab_snapshots_store() -> &'static Mutex<Vec<HostTabSnapshot>> {
    static TABS: OnceLock<Mutex<Vec<HostTabSnapshot>>> = OnceLock::new();
    TABS.get_or_init(|| Mutex::new(Vec::new()))
}

pub(crate) fn update_tab_snapshots(snaps: Vec<HostTabSnapshot>) {
    if let Ok(mut g) = tab_snapshots_store().lock() {
        *g = snaps;
    }
}

struct HostCallCtx<'a> {
    display: &'a mut Ili9488,
    cfg: &'a UserConfig,
}

#[inline]
fn rgb666_to_u32(c: Rgb666) -> u32 {
    pack_rgb888(c.r() << 2, c.g() << 2, c.b() << 2)
}

#[inline]
fn u32_to_rgb666(c: u32) -> Rgb666 {
    let (r, g, b) = unpack_rgb888(c);
    Rgb666::new(r >> 2, g >> 2, b >> 2)
}

#[derive(Clone)]
pub(crate) struct HostMenuItem {
    pub id: u16,
    pub role: u8,
    pub disabled: bool,
    pub label: String,
    pub hint: String,
}

#[derive(Clone)]
pub(crate) struct HostContextMenu {
    pub title: String,
    pub items: Vec<HostMenuItem>,
    pub selected: usize,
    pub scroll_top: usize,
}

fn pending_menu_slot() -> &'static Mutex<Option<HostContextMenu>> {
    static MENU_SLOT: OnceLock<Mutex<Option<HostContextMenu>>> = OnceLock::new();
    MENU_SLOT.get_or_init(|| Mutex::new(None))
}

pub(crate) fn take_pending_menu() -> Option<HostContextMenu> {
    pending_menu_slot().lock().ok()?.take()
}

fn pack_abi_theme(t: &ThemeColors) -> AbiThemeColors {
    AbiThemeColors {
        bg: rgb666_to_u32(t.bg),
        fg: rgb666_to_u32(t.fg),
        mid: rgb666_to_u32(t.mid),
        success: rgb666_to_u32(t.success),
        error: rgb666_to_u32(t.error),
        warning: rgb666_to_u32(t.warning),
        info: rgb666_to_u32(t.info),
        surface: rgb666_to_u32(t.surface),
        accent: rgb666_to_u32(t.accent),
        border: rgb666_to_u32(t.border),
    }
}

const MAX_ELF_FILES: usize = 16;

fn file_table() -> &'static Mutex<[Option<File>; MAX_ELF_FILES]> {
    static TABLE: OnceLock<Mutex<[Option<File>; MAX_ELF_FILES]>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(std::array::from_fn(|_| None)))
}

unsafe fn str_from_raw<'a>(ptr: *const u8, len: usize) -> Option<&'a str> {
    if ptr.is_null() || len > 1024 {
        return None;
    }
    core::str::from_utf8(core::slice::from_raw_parts(ptr, len)).ok()
}

unsafe fn alloc_with_caps(size: usize, align: usize, esp_caps: u32) -> *mut u8 {
    let sz = size.max(1);
    let al = align.max(4);
    if al <= 4 {
        sys::heap_caps_malloc(sz, esp_caps) as *mut u8
    } else {
        let aligned_sz = (sz + al - 1) & !(al - 1);
        sys::heap_caps_aligned_alloc(al, aligned_sz, esp_caps) as *mut u8
    }
}

unsafe extern "C" fn host_mem_alloc(size: usize, align: usize, caps: u32) -> *mut u8 {
    let internal_caps = (sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT) as u32;
    let psram_caps = (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32;
    let ptr = match caps {
        MEM_CAP_INTERNAL => alloc_with_caps(size, align, internal_caps),
        MEM_CAP_PSRAM => {
            let p = alloc_with_caps(size, align, psram_caps);
            if !p.is_null() {
                p
            } else {
                alloc_with_caps(size, align, internal_caps)
            }
        }
        MEM_CAP_FAST_OR_PSRAM => {
            let largest_int = sys::heap_caps_get_largest_free_block(internal_caps);
            if largest_int >= size.saturating_add(96 * 1024) {
                let p = alloc_with_caps(size, align, internal_caps);
                if !p.is_null() {
                    add_pid_mem(
                        CURRENT_ELF_PID.load(Ordering::Relaxed),
                        sys::heap_caps_get_allocated_size(p as *mut c_void) as isize,
                    );
                    return p;
                }
            }
            let p = alloc_with_caps(size, align, psram_caps);
            if !p.is_null() {
                p
            } else {
                alloc_with_caps(size, align, internal_caps)
            }
        }
        _ => {
            let p = alloc_with_caps(size, align, internal_caps);
            if !p.is_null() {
                p
            } else {
                alloc_with_caps(size, align, psram_caps)
            }
        }
    };
    if !ptr.is_null() {
        add_pid_mem(
            CURRENT_ELF_PID.load(Ordering::Relaxed),
            sys::heap_caps_get_allocated_size(ptr as *mut c_void) as isize,
        );
    }
    ptr
}

unsafe extern "C" fn host_mem_realloc(ptr: *mut u8, new_size: usize, caps: u32) -> *mut u8 {
    let old_alloc = if ptr.is_null() {
        0usize
    } else {
        sys::heap_caps_get_allocated_size(ptr as *mut c_void)
    };
    let sz = new_size.max(1);
    let internal_caps = (sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT) as u32;
    let psram_caps = (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32;
    let out = match caps {
        MEM_CAP_INTERNAL => sys::heap_caps_realloc(ptr as *mut c_void, sz, internal_caps) as *mut u8,
        MEM_CAP_PSRAM | MEM_CAP_FAST_OR_PSRAM => {
            let p = sys::heap_caps_realloc(ptr as *mut c_void, sz, psram_caps) as *mut u8;
            if !p.is_null() {
                p
            } else {
                sys::heap_caps_realloc(ptr as *mut c_void, sz, internal_caps) as *mut u8
            }
        }
        _ => {
            let p = sys::heap_caps_realloc(ptr as *mut c_void, sz, internal_caps) as *mut u8;
            if !p.is_null() {
                p
            } else {
                sys::heap_caps_realloc(ptr as *mut c_void, sz, psram_caps) as *mut u8
            }
        }
    };
    if !out.is_null() {
        let new_alloc = sys::heap_caps_get_allocated_size(out as *mut c_void);
        add_pid_mem(
            CURRENT_ELF_PID.load(Ordering::Relaxed),
            (new_alloc as isize) - (old_alloc as isize),
        );
    }
    out
}

unsafe extern "C" fn host_mem_free_size(caps: u32) -> usize {
    match caps {
        MEM_CAP_INTERNAL => sys::heap_caps_get_free_size(sys::MALLOC_CAP_INTERNAL as _),
        MEM_CAP_PSRAM | MEM_CAP_FAST_OR_PSRAM => {
            sys::heap_caps_get_free_size(sys::MALLOC_CAP_SPIRAM as _)
        }
        _ => sys::heap_caps_get_free_size(sys::MALLOC_CAP_8BIT as _),
    }
}

unsafe extern "C" fn host_mem_free(ptr: *mut u8, _size: usize, _align: usize) {
    if !ptr.is_null() {
        let alloc_sz = sys::heap_caps_get_allocated_size(ptr as *mut c_void);
        add_pid_mem(
            CURRENT_ELF_PID.load(Ordering::Relaxed),
            -(alloc_sz as isize),
        );
        sys::heap_caps_free(ptr as *mut c_void);
    }
}

unsafe extern "C" fn host_log(ptr: *const u8, len: usize) {
    if !ptr.is_null() && len > 0 {
        let msg = String::from_utf8_lossy(core::slice::from_raw_parts(ptr, len.min(512)));
        println!("[elf] {}", msg);
    }
}

unsafe extern "C" fn host_time_us() -> i64 {
    sys::esp_timer_get_time()
}

unsafe extern "C" fn host_sleep_ms(ms: u32) {
    thread::sleep(Duration::from_millis(ms as u64));
}

unsafe extern "C" fn host_get_ui_config(raw_ctx: *mut c_void, out: *mut HostUiConfig) {
    if raw_ctx.is_null() || out.is_null() {
        return;
    }
    let ctx = &*(raw_ctx as *const HostCallCtx<'_>);
    let font = ctx.cfg.system_font();
    let (max_cols, max_rows, row_h) = terminal_grid_for_font(&font);
    let char_w = font.cell_w();
    *out = HostUiConfig {
        lcd_width: LCD_WIDTH,
        lcd_height: LCD_HEIGHT,
        bar_height: BAR_HEIGHT,
        workspace_y: WORKSPACE_Y,
        workspace_h: WORKSPACE_H,
        font_size: ctx.cfg.font_size,
        font_h: (row_h.min(255)) as u8,
        term_cols: max_cols as u16,
        term_rows: max_rows as u16,
        term_row_h: row_h,
        term_char_w: char_w,
        theme: pack_abi_theme(&ctx.cfg.theme),
    };
}

unsafe extern "C" fn host_display_set_spi_mhz(raw_ctx: *mut c_void, mhz: u32) -> u32 {
    if raw_ctx.is_null() {
        return 20;
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    ctx.display.set_spi_mhz(mhz)
}

unsafe extern "C" fn host_display_fill_rect(
    raw_ctx: *mut c_void,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    rgb888: u32,
) -> i32 {
    if raw_ctx.is_null() || w == 0 || h == 0 {
        return 0;
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let area = Rectangle::new(
        Point::new(x as i32, y as i32),
        Size::new(w as u32, h as u32),
    );
    if ctx.display.fill_solid(&area, u32_to_rgb666(rgb888)).is_ok() {
        0
    } else {
        -1
    }
}

unsafe extern "C" fn host_display_begin_strip(
    raw_ctx: *mut c_void,
    w: u16,
    h: u16,
    bg_rgb888: u32,
) -> *mut u8 {
    if raw_ctx.is_null() || w == 0 || h == 0 {
        return ptr::null_mut();
    }
    let total_px = (w as usize) * (h as usize);
    if total_px > CHUNK_PIXELS {
        return ptr::null_mut();
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let bg_rgb = Ili9488::pack_rgb666(u32_to_rgb666(bg_rgb888));
    let slice = core::slice::from_raw_parts_mut(ctx.display.dma_buf, total_px * 3);
    for px in slice.chunks_exact_mut(3) {
        px.copy_from_slice(&bg_rgb);
    }
    ctx.display.dma_buf
}

unsafe extern "C" fn host_display_begin_wallpaper_strip(
    raw_ctx: *mut c_void,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    fallback_bg_rgb888: u32,
) -> *mut u8 {
    if raw_ctx.is_null() || w == 0 || h == 0 {
        return ptr::null_mut();
    }
    let total_px = (w as usize) * (h as usize);
    if total_px > CHUNK_PIXELS {
        return ptr::null_mut();
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let slice = core::slice::from_raw_parts_mut(ctx.display.dma_buf, total_px * 3);
    if !crate::wallpaper::copy_strip(slice, x, y, w, h, false) {
        let bg_rgb = Ili9488::pack_rgb666(u32_to_rgb666(fallback_bg_rgb888));
        for px in slice.chunks_exact_mut(3) {
            px.copy_from_slice(&bg_rgb);
        }
    }
    ctx.display.dma_buf
}

unsafe extern "C" fn host_display_commit_strip(
    raw_ctx: *mut c_void,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
) -> i32 {
    if raw_ctx.is_null() || w == 0 || h == 0 {
        return 0;
    }
    let total_px = (w as usize) * (h as usize);
    if total_px > CHUNK_PIXELS
        || (x as u32 + w as u32) > LCD_WIDTH as u32
        || (y as u32 + h as u32) > LCD_HEIGHT as u32
    {
        return -1;
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    if ctx.display.set_window(x, y, x + w - 1, y + h - 1).is_err() {
        return -2;
    }
    let tx_slice = core::slice::from_raw_parts(ctx.display.dma_buf, total_px * 3);
    if ctx.display.send_data(tx_slice).is_ok() {
        0
    } else {
        -3
    }
}

unsafe extern "C" fn host_display_blit_rgb(
    raw_ctx: *mut c_void,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    data: *const u8,
    byte_len: usize,
) -> i32 {
    if raw_ctx.is_null() || data.is_null() || w == 0 || h == 0 {
        return -1;
    }
    let needed = (w as usize) * (h as usize) * 3;
    if byte_len < needed
        || (x as u32 + w as u32) > LCD_WIDTH as u32
        || (y as u32 + h as u32) > LCD_HEIGHT as u32
    {
        return -2;
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let src = core::slice::from_raw_parts(data, needed);
    let max_rows_per_chunk = (CHUNK_PIXELS / (w as usize)).max(1);
    let mut row = 0usize;
    while row < h as usize {
        let rows = (h as usize - row).min(max_rows_per_chunk);
        let chunk_bytes = rows * (w as usize) * 3;
        let off = row * (w as usize) * 3;
        let dst = core::slice::from_raw_parts_mut(ctx.display.dma_buf, chunk_bytes);
        for (d, &s) in dst.iter_mut().zip(&src[off..off + chunk_bytes]) {
            *d = s & 0xFC;
        }
        let cy = y + row as u16;
        if ctx
            .display
            .set_window(x, cy, x + w - 1, cy + rows as u16 - 1)
            .is_err()
        {
            return -3;
        }
        let tx = core::slice::from_raw_parts(ctx.display.dma_buf, chunk_bytes);
        if ctx.display.send_data(tx).is_err() {
            return -4;
        }
        row += rows;
    }
    0
}

unsafe extern "C" fn host_display_draw_styled_row(
    raw_ctx: *mut c_void,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    text_ptr: *const u8,
    text_len: usize,
    fg_rgb888: u32,
    bg_rgb888: u32,
) -> i32 {
    if raw_ctx.is_null() {
        return -1;
    }
    let line = if text_ptr.is_null() || text_len == 0 {
        ""
    } else {
        match core::str::from_utf8(core::slice::from_raw_parts(text_ptr, text_len.min(2048))) {
            Ok(s) => s,
            Err(_) => return -2,
        }
    };
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let font = ctx.cfg.system_font();
    if draw_styled_row(
        ctx.display,
        x,
        y,
        w,
        h,
        &font,
        line,
        u32_to_rgb666(fg_rgb888),
        u32_to_rgb666(bg_rgb888),
        &ctx.cfg.theme,
        false,
    )
    .is_ok()
    {
        0
    } else {
        -3
    }
}

unsafe extern "C" fn host_display_draw_strip_text(
    raw_ctx: *mut c_void,
    strip_w: u16,
    strip_h: u16,
    x: i16,
    y: i16,
    max_w: u16,
    text_ptr: *const u8,
    text_len: usize,
    fg_rgb888: u32,
    bg_rgb888: u32,
) -> i32 {
    if raw_ctx.is_null() || strip_w == 0 || strip_h == 0 || text_ptr.is_null() || text_len == 0 {
        return 0;
    }
    let total_px = (strip_w as usize) * (strip_h as usize);
    if total_px > CHUNK_PIXELS {
        return -1;
    }
    let Ok(text) = core::str::from_utf8(core::slice::from_raw_parts(text_ptr, text_len.min(512)))
    else {
        return -2;
    };
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let font = ctx.cfg.system_font();
    let buf = core::slice::from_raw_parts_mut(ctx.display.dma_buf, total_px * 3);
    let bg_opt = if bg_rgb888 == STRIP_TEXT_TRANSPARENT_BG {
        None
    } else {
        Some(u32_to_rgb666(bg_rgb888))
    };
    font.draw_in_rgb_buf(
        buf,
        strip_w,
        strip_h,
        x as i32,
        y as i32,
        max_w,
        text,
        u32_to_rgb666(fg_rgb888),
        bg_opt,
    )
}

unsafe extern "C" fn host_menu_open(
    title_ptr: *const u8,
    title_len: usize,
    items_ptr: *const AbiMenuItem,
    items_len: usize,
    initial_sel: u16,
) -> i32 {
    if items_ptr.is_null() || items_len == 0 {
        return -1;
    }
    let title = if title_ptr.is_null() || title_len == 0 {
        String::from("MENU")
    } else {
        String::from_utf8_lossy(core::slice::from_raw_parts(title_ptr, title_len.min(64)))
            .into_owned()
    };
    let count = items_len.min(16);
    let raw_items = core::slice::from_raw_parts(items_ptr, count);
    let mut items = Vec::with_capacity(count);
    for it in raw_items {
        let label = if it.label_ptr.is_null() || it.label_len == 0 {
            String::new()
        } else {
            String::from_utf8_lossy(core::slice::from_raw_parts(
                it.label_ptr,
                (it.label_len as usize).min(64),
            ))
            .into_owned()
        };
        let hint = if it.hint_ptr.is_null() || it.hint_len == 0 {
            String::new()
        } else {
            String::from_utf8_lossy(core::slice::from_raw_parts(
                it.hint_ptr,
                (it.hint_len as usize).min(24),
            ))
            .into_owned()
        };
        items.push(HostMenuItem {
            id: it.id,
            role: it.role,
            disabled: (it.flags & MENU_FLAG_DISABLED) != 0,
            label,
            hint,
        });
    }
    let selected = (initial_sel as usize).min(items.len().saturating_sub(1));
    if let Ok(mut g) = pending_menu_slot().lock() {
        *g = Some(HostContextMenu {
            title,
            items,
            selected,
            scroll_top: 0,
        });
        0
    } else {
        -2
    }
}

unsafe extern "C" fn host_fs_ensure_sd() -> i32 {
    if sdcard_is_mounted() {
        return 0;
    }
    let (rc, _) = mount_sd_info();
    rc
}

unsafe extern "C" fn host_fs_stat(
    path_ptr: *const u8,
    path_len: usize,
    out_size: *mut u64,
    out_is_dir: *mut u8,
) -> i32 {
    let Some(path) = str_from_raw(path_ptr, path_len) else {
        return -1;
    };
    let Ok(meta) = fs::metadata(path) else {
        return -2;
    };
    if !out_size.is_null() {
        *out_size = meta.len();
    }
    if !out_is_dir.is_null() {
        *out_is_dir = u8::from(meta.is_dir());
    }
    0
}

unsafe extern "C" fn host_fs_mkdir_all(path_ptr: *const u8, path_len: usize) -> i32 {
    let Some(path) = str_from_raw(path_ptr, path_len) else {
        return -1;
    };
    if fs::create_dir_all(path).is_ok() {
        0
    } else {
        -2
    }
}

unsafe extern "C" fn host_fs_open(path_ptr: *const u8, path_len: usize, mode: u32) -> i32 {
    let Some(path) = str_from_raw(path_ptr, path_len) else {
        return -1;
    };
    let file_res = match mode {
        FS_OPEN_READ => File::open(path),
        FS_OPEN_WRITE_CREATE => File::create(path),
        FS_OPEN_APPEND_CREATE => OpenOptions::new().create(true).append(true).open(path),
        _ => return -2,
    };
    let Ok(file) = file_res else {
        return -3;
    };
    let Ok(mut table) = file_table().lock() else {
        return -4;
    };
    for (idx, slot) in table.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(file);
            return idx as i32;
        }
    }
    -5
}

unsafe extern "C" fn host_fs_read(fd: i32, buf: *mut u8, len: usize) -> isize {
    if fd < 0 || (fd as usize) >= MAX_ELF_FILES || buf.is_null() {
        return -1;
    }
    let slice = core::slice::from_raw_parts_mut(buf, len);
    let Ok(mut table) = file_table().lock() else {
        return -2;
    };
    let Some(file) = table[fd as usize].as_mut() else {
        return -3;
    };
    match file.read(slice) {
        Ok(n) => n as isize,
        Err(_) => -4,
    }
}

unsafe extern "C" fn host_fs_write(fd: i32, buf: *const u8, len: usize) -> isize {
    if fd < 0 || (fd as usize) >= MAX_ELF_FILES || buf.is_null() {
        return -1;
    }
    let slice = core::slice::from_raw_parts(buf, len);
    let Ok(mut table) = file_table().lock() else {
        return -2;
    };
    let Some(file) = table[fd as usize].as_mut() else {
        return -3;
    };
    match file.write(slice) {
        Ok(n) => n as isize,
        Err(_) => -4,
    }
}

unsafe extern "C" fn host_fs_seek(fd: i32, offset: i64, whence: u32) -> i64 {
    if fd < 0 || (fd as usize) >= MAX_ELF_FILES {
        return -1;
    }
    let pos = match whence {
        FS_SEEK_SET => {
            if offset < 0 {
                return -2;
            }
            SeekFrom::Start(offset as u64)
        }
        FS_SEEK_CUR => SeekFrom::Current(offset),
        FS_SEEK_END => SeekFrom::End(offset),
        _ => return -2,
    };
    let Ok(mut table) = file_table().lock() else {
        return -3;
    };
    let Some(file) = table[fd as usize].as_mut() else {
        return -4;
    };
    match file.seek(pos) {
        Ok(new_pos) => new_pos as i64,
        Err(_) => -5,
    }
}

unsafe extern "C" fn host_fs_close(fd: i32) -> i32 {
    if fd < 0 || (fd as usize) >= MAX_ELF_FILES {
        return -1;
    }
    let Ok(mut table) = file_table().lock() else {
        return -2;
    };
    if let Some(mut f) = table[fd as usize].take() {
        let _ = f.flush();
        0
    } else {
        -3
    }
}

fn pending_launch_slot() -> &'static Mutex<Option<String>> {
    static SLOT: OnceLock<Mutex<Option<String>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub(crate) fn has_pending_launch() -> bool {
    pending_launch_slot()
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false)
}

pub(crate) fn take_pending_launch() -> Option<String> {
    pending_launch_slot().lock().ok()?.take()
}

unsafe extern "C" fn host_launch_command(cmd_ptr: *const u8, cmd_len: usize) -> i32 {
    let Some(cmd) = str_from_raw(cmd_ptr, cmd_len) else {
        return -1;
    };
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return -2;
    }
    if let Ok(mut slot) = pending_launch_slot().lock() {
        *slot = Some(trimmed.to_string());
        0
    } else {
        -3
    }
}

unsafe extern "C" fn host_display_blit_indexed_320x200(
    raw_ctx: *mut c_void,
    mode: u32,
    x: u16,
    y: u16,
    fb_ptr: *const u8,
    fb_len: usize,
    pal_rgb666_ptr: *const [u8; 3],
    strip_hashes_ptr: *mut u32,
    strip_hashes_len: usize,
    frame_parity: u8,
) -> i32 {
    if raw_ctx.is_null() || fb_ptr.is_null() || pal_rgb666_ptr.is_null() || fb_len < 320 * 200 {
        return -1;
    }
    let ctx = &mut *(raw_ctx as *mut HostCallCtx<'_>);
    let fb = core::slice::from_raw_parts(fb_ptr, fb_len);
    let pal = &*(pal_rgb666_ptr as *const [[u8; 3]; 256]);
    let hashes = if strip_hashes_ptr.is_null() || strip_hashes_len == 0 {
        &mut [][..]
    } else {
        core::slice::from_raw_parts_mut(strip_hashes_ptr, strip_hashes_len)
    };
    let res = match mode {
        BLIT_320X200_TURBO_480X280 => {
            ctx.display
                .blit_indexed_turbo_480x280(x, y, fb, pal, hashes, frame_parity)
        }
        BLIT_320X200_WIDE_480X200 => ctx.display.blit_indexed_wide_480x200(x, y, fb, pal, hashes),
        BLIT_320X200_1TO1 => ctx.display.blit_indexed_1to1_320x200(x, y, fb, pal, hashes),
        _ => ctx
            .display
            .blit_indexed_scaled_480x280(x, y, fb, pal, hashes),
    };
    if res.is_ok() {
        0
    } else {
        -2
    }
}

static LAST_MUSIC_CB_ADDR: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" fn host_audio_mixer_start() -> i32 {
    audio_sfx_mixer_start()
}

unsafe extern "C" fn host_audio_mixer_stop() {
    LAST_MUSIC_CB_ADDR.store(0, Ordering::Relaxed);
    audio_sfx_mixer_stop();
}

unsafe extern "C" fn host_audio_sfx_submit(
    pcm8: *const u8,
    len: u32,
    rate_hz: u32,
    vol_l: u8,
    vol_r: u8,
) {
    audio_sfx_submit(pcm8, len, rate_hz, vol_l, vol_r);
}

unsafe extern "C" fn host_audio_set_music_cb(cb: Option<AbiMusicRenderCb>, ctx: *mut c_void) {
    LAST_MUSIC_CB_ADDR.store(cb.map(|f| f as usize).unwrap_or(0), Ordering::Relaxed);
    audio_sfx_set_music_cb(cb, ctx);
}

unsafe extern "C" fn host_thread_spawn(
    entry: AbiThreadEntryFn,
    arg: *mut c_void,
    stack_size: u32,
    core_id: i32,
) -> *mut c_void {
    let mut pcfg = sys::esp_pthread_get_default_config();
    if core_id >= 0 {
        pcfg.pin_to_core = core_id;
    }
    let stk = (stack_size as usize).max(4096);
    pcfg.stack_size = stk;
    pcfg.thread_name = b"elf_worker\0".as_ptr() as *const core::ffi::c_char;
    let _ = sys::esp_pthread_set_cfg(&pcfg);

    let owner_pid = CURRENT_ELF_PID.load(Ordering::Relaxed);
    WORKER_OWNER_PID.store(owner_pid, Ordering::Relaxed);
    let arg_addr = arg as usize;
    let spawned = thread::Builder::new()
        .name("elf_worker".into())
        .stack_size(stk)
        .spawn(move || unsafe {
            entry(arg_addr as *mut c_void);
        });

    let def_cfg = sys::esp_pthread_get_default_config();
    let _ = sys::esp_pthread_set_cfg(&def_cfg);

    match spawned {
        Ok(jh) => Box::into_raw(Box::new(jh)) as *mut c_void,
        Err(_) => ptr::null_mut(),
    }
}

unsafe extern "C" fn host_thread_join(handle: *mut c_void) -> i32 {
    if handle.is_null() {
        return -1;
    }
    let jh = Box::from_raw(handle as *mut JoinHandle<()>);
    if jh.join().is_ok() {
        0
    } else {
        -2
    }
}

struct HostBinarySem {
    flag: Mutex<bool>,
    cvar: Condvar,
}

unsafe extern "C" fn host_sem_create() -> *mut c_void {
    Box::into_raw(Box::new(HostBinarySem {
        flag: Mutex::new(false),
        cvar: Condvar::new(),
    })) as *mut c_void
}

unsafe extern "C" fn host_sem_take(sem: *mut c_void, timeout_ms: u32) -> i32 {
    if sem.is_null() {
        return -1;
    }
    let s = &*(sem as *const HostBinarySem);
    let Ok(mut g) = s.flag.lock() else {
        return -2;
    };
    if !*g && timeout_ms > 0 {
        if let Ok((ng, _)) = s
            .cvar
            .wait_timeout(g, Duration::from_millis(timeout_ms as u64))
        {
            g = ng;
        } else {
            return -2;
        }
    }
    if *g {
        *g = false;
        0
    } else {
        -3
    }
}

unsafe extern "C" fn host_sem_give(sem: *mut c_void) {
    if sem.is_null() {
        return;
    }
    let s = &*(sem as *const HostBinarySem);
    if let Ok(mut g) = s.flag.lock() {
        *g = true;
        s.cvar.notify_one();
    }
}

unsafe extern "C" fn host_sem_destroy(sem: *mut c_void) {
    if !sem.is_null() {
        drop(Box::from_raw(sem as *mut HostBinarySem));
    }
}

fn copy_name_24(src: &str) -> [u8; 24] {
    let mut out = [0u8; 24];
    let bytes = src.as_bytes();
    let n = bytes.len().min(23);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

fn c_bytes_to_str(buf: &[u8]) -> &str {
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    core::str::from_utf8(&buf[..len]).unwrap_or("task")
}

unsafe extern "C" fn host_sys_query(
    out_overview: *mut AbiSysOverview,
    out_procs: *mut AbiProcEntry,
    max_procs: usize,
) -> usize {
    let mut rtos_buf = [RawRtosTask::default(); 40];
    let mut cpu0_pct: u8 = 0;
    let mut cpu1_pct: u8 = 0;
    let rtos_cnt = sys_collect_rtos_stats(
        rtos_buf.as_mut_ptr(),
        rtos_buf.len() as i32,
        &mut cpu0_pct,
        &mut cpu1_pct,
    )
    .max(0) as usize;

    let mut main_cpu_pm: u16 = 0;
    let mut worker_cpu_pm: u16 = 0;
    for t in &rtos_buf[..rtos_cnt] {
        let nm = c_bytes_to_str(&t.name);
        if nm == "main" {
            main_cpu_pm = t.cpu_permille;
        } else if nm == "elf_worker" {
            worker_cpu_pm = worker_cpu_pm.saturating_add(t.cpu_permille);
        }
    }

    let tabs_snap = tab_snapshots_store()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default();

    if !out_overview.is_null() {
        let up_s = (sys::esp_timer_get_time().max(0) / 1_000_000) as u32;
        let int_cap = (sys::MALLOC_CAP_INTERNAL | sys::MALLOC_CAP_8BIT) as u32;
        let ps_cap = (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32;
        *out_overview = AbiSysOverview {
            uptime_s: up_s,
            cpu0_pct,
            cpu1_pct,
            total_tabs: tabs_snap.len() as u8,
            total_rtos_tasks: rtos_cnt as u8,
            sram_total_kb: (sys::heap_caps_get_total_size(int_cap) / 1024) as u32,
            sram_free_kb: (sys::heap_caps_get_free_size(int_cap) / 1024) as u32,
            sram_min_free_kb: (sys::heap_caps_get_minimum_free_size(int_cap) / 1024) as u32,
            sram_largest_kb: (sys::heap_caps_get_largest_free_block(int_cap) / 1024) as u32,
            psram_total_kb: (sys::heap_caps_get_total_size(ps_cap) / 1024) as u32,
            psram_free_kb: (sys::heap_caps_get_free_size(ps_cap) / 1024) as u32,
            psram_min_free_kb: (sys::heap_caps_get_minimum_free_size(ps_cap) / 1024) as u32,
            psram_largest_kb: (sys::heap_caps_get_largest_free_block(ps_cap) / 1024) as u32,
        };
    }

    if out_procs.is_null() || max_procs == 0 {
        return 0;
    }

    let out_slice = core::slice::from_raw_parts_mut(out_procs, max_procs);
    let mut idx = 0usize;
    let worker_owner = WORKER_OWNER_PID.load(Ordering::Relaxed);

    // 1. User Tabs (ELF Apps & Terminals) — killable!
    for tab in &tabs_snap {
        if idx >= max_procs {
            break;
        }
        let mut cpu_pm = if tab.is_active { main_cpu_pm } else { 0 };
        if tab.is_elf && worker_owner == tab.pid {
            cpu_pm = cpu_pm.saturating_add(worker_cpu_pm);
        }
        let mut flags = PROC_FLAG_KILLABLE;
        if tab.is_active {
            flags |= PROC_FLAG_SELF;
        }
        let label = format!("{}:{}", tab.tab_num, tab.title);
        out_slice[idx] = AbiProcEntry {
            pid: tab.pid,
            mem_kb: tab.mem_kb,
            cpu_permille: cpu_pm,
            kind: if tab.is_elf { PROC_KIND_ELF } else { PROC_KIND_TERM },
            flags,
            core_id: 0,
            state: if tab.is_active { PROC_STATE_RUN } else { PROC_STATE_BLK },
            priority: 1,
            tab_num: tab.tab_num,
            name: copy_name_24(&label),
        };
        idx += 1;
    }

    // 2. Background WAV/MP3 audio stream (if playing) — killable!
    if idx < max_procs && crate::audio_is_playing() {
        out_slice[idx] = AbiProcEntry {
            pid: PID_AUDIO_STREAM,
            mem_kb: 64,
            cpu_permille: 25,
            kind: PROC_KIND_AUDIO,
            flags: PROC_FLAG_KILLABLE,
            core_id: 0,
            state: PROC_STATE_RUN,
            priority: 4,
            tab_num: 0,
            name: copy_name_24("audio_player"),
        };
        idx += 1;
    }

    // 3. FreeRTOS Kernel / Driver Tasks — read-only monitoring ([SYS])
    for t in &rtos_buf[..rtos_cnt] {
        if idx >= max_procs {
            break;
        }
        let nm = c_bytes_to_str(&t.name);
        out_slice[idx] = AbiProcEntry {
            pid: 1000 + t.task_num,
            mem_kb: t.stack_free_bytes, // Free stack high-water mark in bytes
            cpu_permille: t.cpu_permille,
            kind: PROC_KIND_RTOS,
            flags: 0,
            core_id: t.core_id,
            state: t.state.min(3),
            priority: t.priority,
            tab_num: 0,
            name: copy_name_24(nm),
        };
        idx += 1;
    }

    idx
}

unsafe extern "C" fn host_sys_kill(pid: u32) -> i32 {
    if pid == PID_AUDIO_STREAM {
        crate::audio_stop();
        return 0;
    }
    if pid >= 1000 || pid == 0 {
        return -1; // Protected FreeRTOS system task
    }
    let exists = tab_snapshots_store()
        .lock()
        .map(|g| g.iter().any(|t| t.pid == pid))
        .unwrap_or(false);
    if !exists {
        return -2;
    }
    PENDING_KILL_PID.store(pid, Ordering::Relaxed);
    0
}

unsafe fn alloc_host_bytes(bytes: &[u8]) -> (*mut u8, usize) {
    if bytes.is_empty() {
        return (ptr::null_mut(), 0);
    }
    let p = host_mem_alloc(bytes.len(), 4, MEM_CAP_PSRAM);
    if p.is_null() {
        return (ptr::null_mut(), 0);
    }
    ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    (p, bytes.len())
}

unsafe extern "C" fn host_http_free(resp: *mut AbiHttpResponse) {
    if resp.is_null() {
        return;
    }
    let r = &mut *resp;
    if !r.final_url_ptr.is_null() {
        host_mem_free(r.final_url_ptr, r.final_url_len, 4);
        r.final_url_ptr = ptr::null_mut();
        r.final_url_len = 0;
    }
    if !r.headers_ptr.is_null() {
        host_mem_free(r.headers_ptr, r.headers_len, 4);
        r.headers_ptr = ptr::null_mut();
        r.headers_len = 0;
    }
    if !r.body_ptr.is_null() {
        host_mem_free(r.body_ptr, r.body_len, 4);
        r.body_ptr = ptr::null_mut();
        r.body_len = 0;
    }
}

unsafe extern "C" fn host_http_request(
    req: *const AbiHttpRequest,
    out: *mut AbiHttpResponse,
) -> i32 {
    if req.is_null() || out.is_null() {
        return -1;
    }
    *out = core::mem::zeroed();
    let r = &*req;
    if r.url_ptr.is_null() || r.url_len == 0 {
        (*out).err_code = -1;
        return -1;
    }
    let Ok(url) = core::str::from_utf8(core::slice::from_raw_parts(r.url_ptr, r.url_len)) else {
        (*out).err_code = -2;
        return -2;
    };
    let Some(method) = crate::http_client::HttpMethod::from_u8(r.method) else {
        (*out).err_code = -3;
        return -3;
    };

    let mut hdr_pairs: Vec<(&str, &str)> = Vec::new();
    if !r.headers_ptr.is_null() && r.headers_len > 0 {
        if let Ok(hdr_text) =
            core::str::from_utf8(core::slice::from_raw_parts(r.headers_ptr, r.headers_len))
        {
            for line in hdr_text.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let k = k.trim();
                    let v = v.trim();
                    if !k.is_empty() {
                        hdr_pairs.push((k, v));
                    }
                }
            }
        }
    }

    let body = if !r.body_ptr.is_null() && r.body_len > 0 {
        core::slice::from_raw_parts(r.body_ptr, r.body_len)
    } else {
        &[]
    };

    let http_req = crate::http_client::HttpRequest {
        url,
        method,
        headers: &hdr_pairs,
        body,
        follow_redirects: (r.flags & HTTP_FLAG_FOLLOW_REDIRECTS) != 0,
        max_redirects: if r.max_redirects == 0 {
            crate::http_client::DEFAULT_MAX_REDIRECTS
        } else {
            r.max_redirects
        },
        timeout_ms: if r.timeout_ms == 0 {
            crate::http_client::DEFAULT_TIMEOUT_MS
        } else {
            r.timeout_ms
        },
        max_body_bytes: if r.max_body_bytes == 0 {
            crate::http_client::DEFAULT_MAX_BODY_BYTES
        } else {
            r.max_body_bytes
        },
        insecure: (r.flags & HTTP_FLAG_INSECURE) != 0,
    };

    match crate::http_client::execute(&http_req) {
        Ok(resp) => {
            (*out).status = resp.status;
            (*out).err_code = 0;
            let (u_ptr, u_len) = alloc_host_bytes(resp.final_url.as_bytes());
            (*out).final_url_ptr = u_ptr;
            (*out).final_url_len = u_len;

            let mut hdr_buf = String::new();
            for (k, v) in &resp.headers {
                hdr_buf.push_str(k);
                hdr_buf.push_str(": ");
                hdr_buf.push_str(v);
                hdr_buf.push('\n');
            }
            let (h_ptr, h_len) = alloc_host_bytes(hdr_buf.as_bytes());
            (*out).headers_ptr = h_ptr;
            (*out).headers_len = h_len;

            let (b_ptr, b_len) = alloc_host_bytes(&resp.body);
            (*out).body_ptr = b_ptr;
            (*out).body_len = b_len;
            0
        }
        Err(_) => {
            (*out).err_code = -4;
            -4
        }
    }
}

unsafe extern "C" fn host_modbay_status(name_out: *mut u8, name_cap: usize) -> i32 {
    match crate::modbay::module_name() {
        Some(name) => {
            if !name_out.is_null() && name_cap > 0 {
                let n = name.len().min(name_cap);
                ptr::copy_nonoverlapping(name.as_ptr(), name_out, n);
                if n < name_cap {
                    *name_out.add(n) = 0;
                }
            }
            1
        }
        None => 0,
    }
}

unsafe extern "C" fn host_modbay_app_available(path_ptr: *const u8, path_len: usize) -> i32 {
    if path_ptr.is_null() || path_len == 0 {
        return 1;
    }
    let Ok(path) = core::str::from_utf8(core::slice::from_raw_parts(path_ptr, path_len)) else {
        return 1;
    };
    crate::modbay::app_available(path) as i32
}

unsafe extern "C" fn host_modbay_cmd(
    cmd_ptr: *const u8,
    cmd_len: usize,
    out_ptr: *mut u8,
    out_cap: usize,
    timeout_ms: u32,
) -> i32 {
    if cmd_ptr.is_null() || cmd_len == 0 {
        return crate::modbay::ERR_ARG;
    }
    let Ok(cmd) = core::str::from_utf8(core::slice::from_raw_parts(cmd_ptr, cmd_len)) else {
        return crate::modbay::ERR_ARG;
    };
    let out: &mut [u8] = if out_ptr.is_null() || out_cap == 0 {
        &mut []
    } else {
        core::slice::from_raw_parts_mut(out_ptr, out_cap)
    };
    crate::modbay::command(cmd, out, timeout_ms.clamp(20, 10_000))
}

static HOST_API: HostApi = HostApi {
    abi_version: ABI_VERSION,
    mem_alloc: host_mem_alloc,
    mem_free: host_mem_free,
    log: host_log,
    time_us: host_time_us,
    sleep_ms: host_sleep_ms,
    get_ui_config: host_get_ui_config,
    display_set_spi_mhz: host_display_set_spi_mhz,
    display_fill_rect: host_display_fill_rect,
    display_begin_strip: host_display_begin_strip,
    display_commit_strip: host_display_commit_strip,
    display_blit_rgb: host_display_blit_rgb,
    display_draw_styled_row: host_display_draw_styled_row,
    fs_ensure_sd: host_fs_ensure_sd,
    fs_stat: host_fs_stat,
    fs_mkdir_all: host_fs_mkdir_all,
    fs_open: host_fs_open,
    fs_read: host_fs_read,
    fs_write: host_fs_write,
    fs_seek: host_fs_seek,
    fs_close: host_fs_close,
    launch_command: host_launch_command,
    mem_realloc: host_mem_realloc,
    mem_free_size: host_mem_free_size,
    display_blit_indexed_320x200: host_display_blit_indexed_320x200,
    audio_mixer_start: host_audio_mixer_start,
    audio_mixer_stop: host_audio_mixer_stop,
    audio_sfx_submit: host_audio_sfx_submit,
    audio_set_music_cb: host_audio_set_music_cb,
    thread_spawn: host_thread_spawn,
    thread_join: host_thread_join,
    sem_create: host_sem_create,
    sem_take: host_sem_take,
    sem_give: host_sem_give,
    sem_destroy: host_sem_destroy,
    display_begin_wallpaper_strip: host_display_begin_wallpaper_strip,
    sys_query: host_sys_query,
    sys_kill: host_sys_kill,
    display_draw_strip_text: host_display_draw_strip_text,
    menu_open: host_menu_open,
    http_request: host_http_request,
    http_free: host_http_free,
    modbay_status: host_modbay_status,
    modbay_app_available: host_modbay_app_available,
    modbay_cmd: host_modbay_cmd,
};

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS32: u8 = 1;
const ELFDATA2LSB: u8 = 1;
const ET_DYN: u16 = 3;
const EM_RISCV: u16 = 243;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;

const DT_NULL: i32 = 0;
const DT_PLTRELSZ: i32 = 2;
const DT_SYMTAB: i32 = 6;
const DT_RELA: i32 = 7;
const DT_RELASZ: i32 = 8;
const DT_RELAENT: i32 = 9;
const DT_PLTREL: i32 = 20;
const DT_JMPREL: i32 = 23;

const R_RISCV_NONE: u32 = 0;
const R_RISCV_32: u32 = 1;
const R_RISCV_RELATIVE: u32 = 3;
const R_RISCV_JUMP_SLOT: u32 = 5;
const R_RISCV_GLOB_DAT: u32 = 6;

#[derive(Clone, Copy)]
struct Phdr32 {
    p_type: u32,
    p_offset: u32,
    p_vaddr: u32,
    p_filesz: u32,
    p_memsz: u32,
}

#[inline]
fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn rd_i32(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

struct LoadedElfImage {
    base_ptr: *mut u8,
    _alloc_size: usize,
    vtable: *const ElfAppVTable,
}

unsafe impl Send for LoadedElfImage {}
unsafe impl Sync for LoadedElfImage {}

impl Drop for LoadedElfImage {
    fn drop(&mut self) {
        if !self.base_ptr.is_null() {
            let cb_addr = LAST_MUSIC_CB_ADDR.load(Ordering::Relaxed);
            let start = self.base_ptr as usize;
            let end = start.saturating_add(self._alloc_size);
            if cb_addr >= start && cb_addr < end {
                LAST_MUSIC_CB_ADDR.store(0, Ordering::Relaxed);
                unsafe {
                    audio_sfx_set_music_cb(None, ptr::null_mut());
                    audio_sfx_mixer_stop();
                }
            }
            unsafe {
                sys::heap_caps_free(self.base_ptr as *mut c_void);
            }
            self.base_ptr = ptr::null_mut();
        }
    }
}

fn image_cache() -> &'static Mutex<Vec<(String, Weak<LoadedElfImage>)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, Weak<LoadedElfImage>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn apply_rela_table(
    mem: &mut [u8],
    min_vaddr: u32,
    load_bias: usize,
    rela_vaddr: u32,
    rela_sz: u32,
    symtab_vaddr: Option<u32>,
) -> Result<()> {
    if rela_sz == 0 {
        return Ok(());
    }
    ensure!(rela_sz % 12 == 0, "bad RELA size {}", rela_sz);
    let rela_off = rela_vaddr
        .checked_sub(min_vaddr)
        .ok_or_else(|| anyhow!("RELA vaddr underflow"))? as usize;
    let rela_end = rela_off
        .checked_add(rela_sz as usize)
        .ok_or_else(|| anyhow!("RELA bounds overflow"))?;
    ensure!(rela_end <= mem.len(), "RELA table out of bounds");

    let count = (rela_sz / 12) as usize;
    for i in 0..count {
        let eoff = rela_off + i * 12;
        let r_offset = rd_u32(mem, eoff);
        let r_info = rd_u32(mem, eoff + 4);
        let r_addend = rd_i32(mem, eoff + 8);
        let r_type = r_info & 0xFF;
        let r_sym = r_info >> 8;

        if r_type == R_RISCV_NONE {
            continue;
        }

        let target_off = r_offset
            .checked_sub(min_vaddr)
            .ok_or_else(|| anyhow!("reloc target underflow"))? as usize;
        ensure!(
            target_off + 4 <= mem.len(),
            "reloc target 0x{:x} out of bounds",
            r_offset
        );

        let val: u32 = match r_type {
            R_RISCV_RELATIVE => (load_bias as i64 + r_addend as i64) as u32,
            R_RISCV_32 | R_RISCV_JUMP_SLOT | R_RISCV_GLOB_DAT => {
                let sym_addr = if r_sym == 0 {
                    0usize
                } else {
                    let st_vaddr =
                        symtab_vaddr.ok_or_else(|| anyhow!("missing DT_SYMTAB for sym reloc"))?;
                    let sym_off = st_vaddr
                        .checked_sub(min_vaddr)
                        .ok_or_else(|| anyhow!("SYMTAB underflow"))?
                        as usize
                        + (r_sym as usize) * 16;
                    ensure!(sym_off + 16 <= mem.len(), "SYMTAB entry out of bounds");
                    let st_value = rd_u32(mem, sym_off + 4);
                    let st_shndx = rd_u16(mem, sym_off + 14);
                    ensure!(st_shndx != 0, "unresolved symbol #{} in ELF", r_sym);
                    load_bias.wrapping_add(st_value as usize)
                };
                (sym_addr as i64 + r_addend as i64) as u32
            }
            other => bail!("unsupported RISC-V relocation type {}", other),
        };

        mem[target_off..target_off + 4].copy_from_slice(&val.to_le_bytes());
    }
    Ok(())
}

fn load_elf_image(elf_path: &str) -> Result<Arc<LoadedElfImage>> {
    if let Ok(mut cache) = image_cache().lock() {
        cache.retain(|(_, w)| w.strong_count() > 0);
        for (p, w) in cache.iter() {
            if p == elf_path {
                if let Some(existing) = w.upgrade() {
                    return Ok(existing);
                }
            }
        }
    }

    let mut f = File::open(elf_path).map_err(|e| anyhow!("{}: {}", elf_path, e))?;
    let mut ehdr = [0u8; 52];
    f.read_exact(&mut ehdr)
        .map_err(|_| anyhow!("invalid ELF header: {}", elf_path))?;

    ensure!(ehdr[0..4] == ELF_MAGIC, "not an ELF file: {}", elf_path);
    ensure!(
        ehdr[4] == ELFCLASS32 && ehdr[5] == ELFDATA2LSB,
        "expected 32-bit little-endian ELF"
    );
    let e_type = rd_u16(&ehdr, 16);
    let e_machine = rd_u16(&ehdr, 18);
    ensure!(e_machine == EM_RISCV, "expected RISC-V ELF (got {})", e_machine);
    ensure!(
        e_type == ET_DYN,
        "expected PIE ELF (ET_DYN=3, got {})",
        e_type
    );

    let e_entry = rd_u32(&ehdr, 24);
    let e_phoff = rd_u32(&ehdr, 28) as u64;
    let e_phentsize = rd_u16(&ehdr, 42) as usize;
    let e_phnum = rd_u16(&ehdr, 44) as usize;
    ensure!(
        e_phentsize >= 32 && (1..=32).contains(&e_phnum),
        "invalid ELF program headers"
    );

    f.seek(SeekFrom::Start(e_phoff))?;
    let mut ph_raw = vec![0u8; e_phentsize * e_phnum];
    f.read_exact(&mut ph_raw)?;

    let mut phdrs = Vec::with_capacity(e_phnum);
    let mut min_vaddr = u32::MAX;
    let mut max_vaddr = 0u32;
    let mut dyn_phdr: Option<Phdr32> = None;

    for i in 0..e_phnum {
        let base = i * e_phentsize;
        let ph = Phdr32 {
            p_type: rd_u32(&ph_raw, base),
            p_offset: rd_u32(&ph_raw, base + 4),
            p_vaddr: rd_u32(&ph_raw, base + 8),
            p_filesz: rd_u32(&ph_raw, base + 16),
            p_memsz: rd_u32(&ph_raw, base + 20),
        };
        if ph.p_type == PT_LOAD && ph.p_memsz > 0 {
            ensure!(ph.p_filesz <= ph.p_memsz, "corrupt PT_LOAD segment");
            let seg_end = ph
                .p_vaddr
                .checked_add(ph.p_memsz)
                .ok_or_else(|| anyhow!("PT_LOAD vaddr overflow"))?;
            min_vaddr = min_vaddr.min(ph.p_vaddr);
            max_vaddr = max_vaddr.max(seg_end);
        } else if ph.p_type == PT_DYNAMIC {
            dyn_phdr = Some(ph);
        }
        phdrs.push(ph);
    }

    ensure!(min_vaddr < max_vaddr, "ELF has no loadable segments");
    let span = (max_vaddr - min_vaddr) as usize;
    ensure!(
        span <= 2 * 1024 * 1024,
        "ELF image too large ({} bytes)",
        span
    );
    let alloc_size = (span + 63) & !63;

    let base_ptr = unsafe {
        let p = sys::heap_caps_aligned_alloc(
            64,
            alloc_size,
            (sys::MALLOC_CAP_SPIRAM | sys::MALLOC_CAP_8BIT) as u32,
        ) as *mut u8;
        if !p.is_null() {
            p
        } else {
            sys::heap_caps_aligned_alloc(
                64,
                alloc_size,
                (sys::MALLOC_CAP_EXEC | sys::MALLOC_CAP_INTERNAL) as u32,
            ) as *mut u8
        }
    };
    ensure!(
        !base_ptr.is_null(),
        "out of PSRAM for {} ({} KB)",
        elf_path,
        alloc_size / 1024
    );

    // Guard allocation withLoadedElfImage immediately so any error frees base_ptr on drop
    let mut image_guard = LoadedElfImage {
        base_ptr,
        _alloc_size: alloc_size,
        vtable: ptr::null(),
    };

    unsafe {
        ptr::write_bytes(base_ptr, 0, alloc_size);
    }

    let mem = unsafe { core::slice::from_raw_parts_mut(base_ptr, span) };
    for ph in &phdrs {
        if ph.p_type == PT_LOAD && ph.p_filesz > 0 {
            let dst_off = (ph.p_vaddr - min_vaddr) as usize;
            let dst_end = dst_off + ph.p_filesz as usize;
            f.seek(SeekFrom::Start(ph.p_offset as u64))?;
            f.read_exact(&mut mem[dst_off..dst_end])?;
        }
    }
    drop(f);

    let load_bias = (base_ptr as usize).wrapping_sub(min_vaddr as usize);

    if let Some(dph) = dyn_phdr {
        let dyn_off = dph
            .p_vaddr
            .checked_sub(min_vaddr)
            .ok_or_else(|| anyhow!("PT_DYNAMIC outside PT_LOAD"))? as usize;
        let dyn_end = dyn_off
            .checked_add(dph.p_memsz as usize)
            .ok_or_else(|| anyhow!("PT_DYNAMIC overflow"))?;
        ensure!(dyn_end <= mem.len(), "PT_DYNAMIC out of bounds");

        let mut dt_rela: Option<u32> = None;
        let mut dt_relasz: u32 = 0;
        let mut dt_relaent: u32 = 12;
        let mut dt_jmprel: Option<u32> = None;
        let mut dt_pltrelsz: u32 = 0;
        let mut dt_pltrel: u32 = DT_RELA as u32;
        let mut dt_symtab: Option<u32> = None;

        let mut cur = dyn_off;
        while cur + 8 <= dyn_end {
            let d_tag = rd_i32(mem, cur);
            let d_val = rd_u32(mem, cur + 4);
            if d_tag == DT_NULL {
                break;
            }
            match d_tag {
                DT_RELA => dt_rela = Some(d_val),
                DT_RELASZ => dt_relasz = d_val,
                DT_RELAENT => dt_relaent = d_val,
                DT_JMPREL => dt_jmprel = Some(d_val),
                DT_PLTRELSZ => dt_pltrelsz = d_val,
                DT_PLTREL => dt_pltrel = d_val,
                DT_SYMTAB => dt_symtab = Some(d_val),
                _ => {}
            }
            cur += 8;
        }

        if let Some(rela_vaddr) = dt_rela {
            ensure!(dt_relaent == 12, "unexpected DT_RELAENT {}", dt_relaent);
            apply_rela_table(mem, min_vaddr, load_bias, rela_vaddr, dt_relasz, dt_symtab)?;
        }
        if let Some(jmprel_vaddr) = dt_jmprel {
            ensure!(
                dt_pltrel == DT_RELA as u32,
                "unsupported DT_PLTREL {}",
                dt_pltrel
            );
            apply_rela_table(
                mem,
                min_vaddr,
                load_bias,
                jmprel_vaddr,
                dt_pltrelsz,
                dt_symtab,
            )?;
        }
    }

    ensure!(
        e_entry >= min_vaddr && e_entry < max_vaddr && (e_entry & 1) == 0,
        "invalid ELF entry point 0x{:x}",
        e_entry
    );

    let sync_rc = unsafe { elf_sync_exec_mem(base_ptr as *mut c_void, alloc_size) };
    ensure!(sync_rc == 0, "esp_cache_msync failed (rc={})", sync_rc);

    let entry_addr = load_bias.wrapping_add(e_entry as usize);
    let entry_fn: ElfEntryFn = unsafe { core::mem::transmute(entry_addr) };
    let vtable = unsafe { entry_fn() };
    ensure!(!vtable.is_null(), "ELF entry returned null vtable");

    let (magic, ver) = unsafe { ((*vtable).magic, (*vtable).abi_version) };
    ensure!(
        magic == ELF_APP_MAGIC,
        "ELF magic mismatch (got 0x{:08x})",
        magic
    );
    ensure!(
        (1..=ABI_VERSION).contains(&ver),
        "ELF ABI version mismatch (app={}, host={})",
        ver,
        ABI_VERSION
    );

    image_guard.vtable = vtable;
    let arc = Arc::new(image_guard);
    if let Ok(mut cache) = image_cache().lock() {
        cache.push((elf_path.to_string(), Arc::downgrade(&arc)));
    }
    Ok(arc)
}

pub(crate) fn resolve_elf_path(name_or_path: &str) -> Result<String> {
    if unsafe { !sdcard_is_mounted() } {
        let (rc, _) = mount_sd_info();
        ensure!(rc == 0, "SD card is not mounted");
    }
    let _ = fs::create_dir_all(APPS_DIR);

    let trimmed = name_or_path.trim();
    ensure!(!trimmed.is_empty(), "empty ELF name");

    if trimmed.contains('/') || trimmed.to_ascii_lowercase().ends_with(".elf") {
        let normalized = if trimmed.starts_with("/sdcard") {
            trimmed.to_string()
        } else if trimmed.starts_with('/') {
            format!("/sdcard{}", trimmed)
        } else {
            format!("{}/{}", APPS_DIR, trimmed)
        };
        if Path::new(&normalized).is_file() {
            return Ok(normalized);
        }
        if !normalized.to_ascii_lowercase().ends_with(".elf") {
            let with_ext = format!("{}.elf", normalized);
            if Path::new(&with_ext).is_file() {
                return Ok(with_ext);
            }
        }
        if let Some((_, tail)) = normalized.rsplit_once("/apps/") {
            if !tail.is_empty() && !tail.contains('/') {
                let direct = format!("{}/{}", APPS_DIR, tail);
                if Path::new(&direct).is_file() {
                    return Ok(direct);
                }
                if !direct.to_ascii_lowercase().ends_with(".elf") {
                    let direct_ext = format!("{}.elf", direct);
                    if Path::new(&direct_ext).is_file() {
                        return Ok(direct_ext);
                    }
                }
            }
        }
        bail!(
            "{} not found (copy *.elf to /apps/ on SD card)",
            normalized
        );
    }

    let candidates = [
        format!("{}/{}.elf", APPS_DIR, trimmed),
        format!("/sdcard/bin/{}.elf", trimmed),
        format!("/sdcard/user/{}.elf", trimmed),
        format!("/sdcard/{}.elf", trimmed),
    ];
    for c in &candidates {
        if Path::new(c).is_file() {
            return Ok(c.clone());
        }
    }
    bail!(
        "{}.elf not found in /apps/ on SD card",
        trimmed
    )
}

pub(crate) fn try_find_elf_applet(cmd: &str) -> Option<String> {
    if cmd.is_empty() || unsafe { !sdcard_is_mounted() } {
        return None;
    }
    resolve_elf_path(cmd).ok()
}

pub(crate) struct ElfApp {
    pid: u32,
    elf_path: String,
    launch_arg: String,
    instance: *mut c_void,
    vtable: *const ElfAppVTable,
    _image: Arc<LoadedElfImage>,
    pub(crate) menu: Option<HostContextMenu>,
}

impl ElfApp {
    pub(crate) fn launch(
        name_or_path: &str,
        arg: &str,
        display: &mut Ili9488,
        cfg: &UserConfig,
    ) -> Result<Self> {
        let elf_path = resolve_elf_path(name_or_path)?;
        if let Some(reason) = crate::modbay::launch_block_reason(&elf_path) {
            bail!("{}: {}", elf_path, reason);
        }
        let image = load_elf_image(&elf_path)?;
        let vtable = image.vtable;
        let pid = alloc_proc_pid();

        let mut ctx = HostCallCtx { display, cfg };
        let instance = {
            let _guard = PidScopeGuard::enter(pid);
            unsafe {
                ((*vtable).create)(
                    &HOST_API as *const HostApi,
                    &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
                    arg.as_ptr(),
                    arg.len(),
                )
            }
        };
        if instance.is_null() {
            clear_pid_mem(pid);
        }
        ensure!(!instance.is_null(), "{} failed to initialize", elf_path);

        Ok(Self {
            pid,
            elf_path,
            launch_arg: arg.trim().to_string(),
            instance,
            vtable,
            _image: image,
            menu: None,
        })
    }

    #[inline]
    pub(crate) fn launch_arg(&self) -> &str {
        &self.launch_arg
    }

    pub(crate) fn on_unfocus(&self) {
        if self.elf_path.ends_with("/jelly.elf") {
            unsafe {
                LAST_MUSIC_CB_ADDR.store(0, Ordering::Relaxed);
                audio_sfx_mixer_stop();
            }
        }
    }

    #[inline]
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    #[inline]
    pub(crate) fn memory_kb(&self) -> u32 {
        let total_bytes = self
            ._image
            ._alloc_size
            .saturating_add(get_pid_heap_bytes(self.pid));
        ((total_bytes + 1023) / 1024).max(1) as u32
    }

    #[inline]
    pub(crate) fn elf_path(&self) -> &str {
        &self.elf_path
    }

    pub(crate) fn tab_title(&self) -> String {
        let mut buf = [0u8; 64];
        let n = unsafe { ((*self.vtable).tab_title)(self.instance, buf.as_mut_ptr(), buf.len()) };
        let clamped = n.min(buf.len());
        if clamped == 0 {
            String::from("elf")
        } else {
            String::from_utf8_lossy(&buf[..clamped]).into_owned()
        }
    }

    #[inline]
    fn flags(&self) -> u32 {
        unsafe { ((*self.vtable).flags)(self.instance) }
    }

    #[inline]
    pub(crate) fn is_fast_touch(&self) -> bool {
        (self.flags() & APP_FLAG_FAST_TOUCH) != 0
    }

    #[inline]
    pub(crate) fn needs_tick(&self) -> bool {
        (self.flags() & APP_FLAG_NEEDS_TICK) != 0
    }

    #[inline]
    pub(crate) fn is_singleton(&self) -> bool {
        (self.flags() & APP_FLAG_SINGLETON) != 0
    }

    #[inline]
    pub(crate) fn is_realtime(&self) -> bool {
        (self.flags() & APP_FLAG_REALTIME) != 0
    }

    pub(crate) fn render_full(&mut self, display: &mut Ili9488, cfg: &UserConfig) {
        let _guard = PidScopeGuard::enter(self.pid);
        let mut ctx = HostCallCtx { display, cfg };
        unsafe {
            let _ = ((*self.vtable).render_full)(
                self.instance,
                &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
            );
        }
    }

    pub(crate) fn on_tick(&mut self, display: &mut Ili9488, cfg: &UserConfig) -> bool {
        let _guard = PidScopeGuard::enter(self.pid);
        let mut ctx = HostCallCtx { display, cfg };
        let act = unsafe {
            ((*self.vtable).on_tick)(
                self.instance,
                &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
            )
        };
        act == APP_ACT_CLOSE
    }

    pub(crate) fn on_touch(
        &mut self,
        display: &mut Ili9488,
        cfg: &UserConfig,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> bool {
        let _guard = PidScopeGuard::enter(self.pid);
        let mut ctx = HostCallCtx { display, cfg };
        let act = unsafe {
            ((*self.vtable).on_touch)(
                self.instance,
                &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
                u8::from(pressed),
                u8::from(just_pressed),
                px,
                py,
            )
        };
        act == APP_ACT_CLOSE
    }

    pub(crate) fn on_key(
        &mut self,
        display: &mut Ili9488,
        cfg: &UserConfig,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> bool {
        let _guard = PidScopeGuard::enter(self.pid);
        let mut ctx = HostCallCtx { display, cfg };
        let act = unsafe {
            ((*self.vtable).on_key)(
                self.instance,
                &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
                event_type,
                keycode,
                ascii,
                modifiers,
            )
        };
        act == APP_ACT_CLOSE
    }

    pub(crate) fn on_menu_select(
        &mut self,
        display: &mut Ili9488,
        cfg: &UserConfig,
        selected_id: Option<u16>,
    ) -> bool {
        let abi_ver = unsafe { (*self.vtable).abi_version };
        if abi_ver < 6 {
            return false;
        }
        let _guard = PidScopeGuard::enter(self.pid);
        let mut ctx = HostCallCtx { display, cfg };
        let raw_sel = selected_id.map(|id| id as i32).unwrap_or(-1);
        let act = unsafe {
            ((*self.vtable).on_menu_select)(
                self.instance,
                &mut ctx as *mut HostCallCtx<'_> as *mut c_void,
                raw_sel,
            )
        };
        act == APP_ACT_CLOSE
    }
}

impl Drop for ElfApp {
    fn drop(&mut self) {
        if !self.instance.is_null() && !self.vtable.is_null() {
            {
                let _guard = PidScopeGuard::enter(self.pid);
                unsafe {
                    ((*self.vtable).destroy)(self.instance);
                }
            }
            self.instance = ptr::null_mut();
        }
        if WORKER_OWNER_PID.load(Ordering::Relaxed) == self.pid {
            WORKER_OWNER_PID.store(0, Ordering::Relaxed);
        }
        clear_pid_mem(self.pid);
    }
}
