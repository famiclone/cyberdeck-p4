#![no_std]

use core::ffi::c_void;

pub const ELF_APP_MAGIC: u32 = 0x4344_4531; // "CDE1"
pub const ABI_VERSION: u32 = 8;

pub const PROC_KIND_ELF: u8 = 1;
pub const PROC_KIND_TERM: u8 = 2;
pub const PROC_KIND_AUDIO: u8 = 3;
pub const PROC_KIND_RTOS: u8 = 4;

pub const PROC_FLAG_KILLABLE: u8 = 1 << 0;
pub const PROC_FLAG_SELF: u8 = 1 << 1;

pub const PROC_STATE_RUN: u8 = 0;
pub const PROC_STATE_RDY: u8 = 1;
pub const PROC_STATE_BLK: u8 = 2;
pub const PROC_STATE_SUS: u8 = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct AbiSysOverview {
    pub uptime_s: u32,
    pub cpu0_pct: u8,
    pub cpu1_pct: u8,
    pub total_tabs: u8,
    pub total_rtos_tasks: u8,
    pub sram_total_kb: u32,
    pub sram_free_kb: u32,
    pub sram_min_free_kb: u32,
    pub sram_largest_kb: u32,
    pub psram_total_kb: u32,
    pub psram_free_kb: u32,
    pub psram_min_free_kb: u32,
    pub psram_largest_kb: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiProcEntry {
    pub pid: u32,
    pub mem_kb: u32,
    pub cpu_permille: u16,
    pub kind: u8,
    pub flags: u8,
    pub core_id: i8,
    pub state: u8,
    pub priority: u8,
    pub tab_num: u8,
    pub name: [u8; 24],
}

impl Default for AbiProcEntry {
    fn default() -> Self {
        Self {
            pid: 0,
            mem_kb: 0,
            cpu_permille: 0,
            kind: 0,
            flags: 0,
            core_id: -1,
            state: 0,
            priority: 0,
            tab_num: 0,
            name: [0u8; 24],
        }
    }
}

pub const APP_ACT_NONE: u32 = 0;
pub const APP_ACT_CLOSE: u32 = 1;

pub const APP_FLAG_FAST_TOUCH: u32 = 1 << 0;
pub const APP_FLAG_NEEDS_TICK: u32 = 1 << 1;
pub const APP_FLAG_SINGLETON: u32 = 1 << 2;
pub const APP_FLAG_REALTIME: u32 = 1 << 3;

pub const MEM_CAP_DEFAULT: u32 = 0;
pub const MEM_CAP_INTERNAL: u32 = 1;
pub const MEM_CAP_PSRAM: u32 = 2;
pub const MEM_CAP_FAST_OR_PSRAM: u32 = 3;

pub const BLIT_320X200_PROG_480X280: u32 = 0;
pub const BLIT_320X200_TURBO_480X280: u32 = 1;
pub const BLIT_320X200_WIDE_480X200: u32 = 2;
pub const BLIT_320X200_1TO1: u32 = 3;

pub type AbiMusicRenderCb = unsafe extern "C" fn(*mut i16, u32, *mut c_void) -> bool;
pub type AbiThreadEntryFn = unsafe extern "C" fn(*mut c_void);

pub const FS_OPEN_READ: u32 = 0;
pub const FS_OPEN_WRITE_CREATE: u32 = 1;
pub const FS_OPEN_APPEND_CREATE: u32 = 2;

pub const FS_SEEK_SET: u32 = 0;
pub const FS_SEEK_CUR: u32 = 1;
pub const FS_SEEK_END: u32 = 2;

pub const STRIP_TEXT_TRANSPARENT_BG: u32 = 0xFFFF_FFFF;

pub const MENU_ROLE_NORMAL: u8 = 0;
pub const MENU_ROLE_MUTED: u8 = 1;
pub const MENU_ROLE_SUCCESS: u8 = 2;
pub const MENU_ROLE_WARNING: u8 = 3;
pub const MENU_ROLE_ERROR: u8 = 4;
pub const MENU_ROLE_INFO: u8 = 5;

pub const MENU_FLAG_DISABLED: u8 = 1 << 0;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiMenuItem {
    pub id: u16,
    pub role: u8,
    pub flags: u8,
    pub label_ptr: *const u8,
    pub label_len: u16,
    pub hint_ptr: *const u8,
    pub hint_len: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct AbiThemeColors {
    pub bg: u32,
    pub fg: u32,
    pub mid: u32,
    pub success: u32,
    pub error: u32,
    pub warning: u32,
    pub info: u32,
    pub surface: u32,
    pub accent: u32,
    pub border: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct HostUiConfig {
    pub lcd_width: u16,
    pub lcd_height: u16,
    pub bar_height: u16,
    pub workspace_y: u16,
    pub workspace_h: u16,
    pub font_size: u8,
    pub font_h: u8,
    pub term_cols: u16,
    pub term_rows: u16,
    pub term_row_h: u16,
    pub term_char_w: u16,
    pub theme: AbiThemeColors,
}

pub const HTTP_FLAG_FOLLOW_REDIRECTS: u32 = 1 << 0;
pub const HTTP_FLAG_INSECURE: u32 = 1 << 1;

pub const HTTP_METHOD_GET: u8 = 0;
pub const HTTP_METHOD_HEAD: u8 = 1;
pub const HTTP_METHOD_POST: u8 = 2;
pub const HTTP_METHOD_PUT: u8 = 3;
pub const HTTP_METHOD_DELETE: u8 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiHttpRequest {
    pub method: u8,
    pub max_redirects: u8,
    pub _pad: [u8; 2],
    pub flags: u32,
    pub timeout_ms: u32,
    pub max_body_bytes: usize,
    pub url_ptr: *const u8,
    pub url_len: usize,
    /// Optional `\n`-separated `"Key: Value"` request headers.
    pub headers_ptr: *const u8,
    pub headers_len: usize,
    pub body_ptr: *const u8,
    pub body_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiHttpResponse {
    pub status: u16,
    pub _pad: u16,
    pub err_code: i32,
    pub final_url_ptr: *mut u8,
    pub final_url_len: usize,
    /// `\n`-separated `"Key: Value"` response headers.
    pub headers_ptr: *mut u8,
    pub headers_len: usize,
    pub body_ptr: *mut u8,
    pub body_len: usize,
}

#[repr(C)]
pub struct HostApi {
    pub abi_version: u32,
    pub mem_alloc: unsafe extern "C" fn(size: usize, align: usize, caps: u32) -> *mut u8,
    pub mem_free: unsafe extern "C" fn(ptr: *mut u8, size: usize, align: usize),
    pub log: unsafe extern "C" fn(ptr: *const u8, len: usize),
    pub time_us: unsafe extern "C" fn() -> i64,
    pub sleep_ms: unsafe extern "C" fn(ms: u32),
    pub get_ui_config: unsafe extern "C" fn(host_ctx: *mut c_void, out: *mut HostUiConfig),
    pub display_set_spi_mhz: unsafe extern "C" fn(host_ctx: *mut c_void, mhz: u32) -> u32,
    pub display_fill_rect: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        rgb888: u32,
    ) -> i32,
    pub display_begin_strip:
        unsafe extern "C" fn(host_ctx: *mut c_void, w: u16, h: u16, bg_rgb888: u32) -> *mut u8,
    pub display_commit_strip:
        unsafe extern "C" fn(host_ctx: *mut c_void, x: u16, y: u16, w: u16, h: u16) -> i32,
    pub display_blit_rgb: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        data: *const u8,
        byte_len: usize,
    ) -> i32,
    pub display_draw_styled_row: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        text_ptr: *const u8,
        text_len: usize,
        fg_rgb888: u32,
        bg_rgb888: u32,
    ) -> i32,
    pub fs_ensure_sd: unsafe extern "C" fn() -> i32,
    pub fs_stat: unsafe extern "C" fn(
        path_ptr: *const u8,
        path_len: usize,
        out_size: *mut u64,
        out_is_dir: *mut u8,
    ) -> i32,
    pub fs_mkdir_all: unsafe extern "C" fn(path_ptr: *const u8, path_len: usize) -> i32,
    pub fs_open: unsafe extern "C" fn(path_ptr: *const u8, path_len: usize, mode: u32) -> i32,
    pub fs_read: unsafe extern "C" fn(fd: i32, buf: *mut u8, len: usize) -> isize,
    pub fs_write: unsafe extern "C" fn(fd: i32, buf: *const u8, len: usize) -> isize,
    pub fs_seek: unsafe extern "C" fn(fd: i32, offset: i64, whence: u32) -> i64,
    pub fs_close: unsafe extern "C" fn(fd: i32) -> i32,
    pub launch_command: unsafe extern "C" fn(cmd_ptr: *const u8, cmd_len: usize) -> i32,
    pub mem_realloc: unsafe extern "C" fn(ptr: *mut u8, new_size: usize, caps: u32) -> *mut u8,
    pub mem_free_size: unsafe extern "C" fn(caps: u32) -> usize,
    pub display_blit_indexed_320x200: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        mode: u32,
        x: u16,
        y: u16,
        fb_ptr: *const u8,
        fb_len: usize,
        pal_rgb666_ptr: *const [u8; 3],
        strip_hashes_ptr: *mut u32,
        strip_hashes_len: usize,
        frame_parity: u8,
    ) -> i32,
    pub audio_mixer_start: unsafe extern "C" fn() -> i32,
    pub audio_mixer_stop: unsafe extern "C" fn(),
    pub audio_sfx_submit:
        unsafe extern "C" fn(pcm8: *const u8, len: u32, rate_hz: u32, vol_l: u8, vol_r: u8),
    pub audio_set_music_cb: unsafe extern "C" fn(cb: Option<AbiMusicRenderCb>, ctx: *mut c_void),
    pub thread_spawn: unsafe extern "C" fn(
        entry: AbiThreadEntryFn,
        arg: *mut c_void,
        stack_size: u32,
        core_id: i32,
    ) -> *mut c_void,
    pub thread_join: unsafe extern "C" fn(handle: *mut c_void) -> i32,
    pub sem_create: unsafe extern "C" fn() -> *mut c_void,
    pub sem_take: unsafe extern "C" fn(sem: *mut c_void, timeout_ms: u32) -> i32,
    pub sem_give: unsafe extern "C" fn(sem: *mut c_void),
    pub sem_destroy: unsafe extern "C" fn(sem: *mut c_void),
    pub display_begin_wallpaper_strip: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        fallback_bg_rgb888: u32,
    ) -> *mut u8,
    pub sys_query: unsafe extern "C" fn(
        out_overview: *mut AbiSysOverview,
        out_procs: *mut AbiProcEntry,
        max_procs: usize,
    ) -> usize,
    pub sys_kill: unsafe extern "C" fn(pid: u32) -> i32,
    pub display_draw_strip_text: unsafe extern "C" fn(
        host_ctx: *mut c_void,
        strip_w: u16,
        strip_h: u16,
        x: i16,
        y: i16,
        max_w: u16,
        text_ptr: *const u8,
        text_len: usize,
        fg_rgb888: u32,
        bg_rgb888: u32,
    ) -> i32,
    pub menu_open: unsafe extern "C" fn(
        title_ptr: *const u8,
        title_len: usize,
        items_ptr: *const AbiMenuItem,
        items_len: usize,
        initial_sel: u16,
    ) -> i32,
    pub http_request: unsafe extern "C" fn(req: *const AbiHttpRequest, out: *mut AbiHttpResponse) -> i32,
    pub http_free: unsafe extern "C" fn(resp: *mut AbiHttpResponse),
    /// ABI v8: rear expansion bay. Returns 1 if a module is identified (name copied to `name_out`).
    pub modbay_status: unsafe extern "C" fn(name_out: *mut u8, name_cap: usize) -> i32,
    /// ABI v8: 1 if the app may run (not module-bound, or its module is connected), else 0.
    pub modbay_app_available: unsafe extern "C" fn(path_ptr: *const u8, path_len: usize) -> i32,
    /// ABI v8: sends one command line to the module; returns payload length or negative error.
    pub modbay_cmd: unsafe extern "C" fn(
        cmd_ptr: *const u8,
        cmd_len: usize,
        out_ptr: *mut u8,
        out_cap: usize,
        timeout_ms: u32,
    ) -> i32,
}

#[repr(C)]
pub struct ElfAppVTable {
    pub magic: u32,
    pub abi_version: u32,
    pub create: unsafe extern "C" fn(
        api: *const HostApi,
        host_ctx: *mut c_void,
        arg_ptr: *const u8,
        arg_len: usize,
    ) -> *mut c_void,
    pub destroy: unsafe extern "C" fn(app: *mut c_void),
    pub tab_title:
        unsafe extern "C" fn(app: *const c_void, out_ptr: *mut u8, out_cap: usize) -> usize,
    pub flags: unsafe extern "C" fn(app: *const c_void) -> u32,
    pub render_full: unsafe extern "C" fn(app: *mut c_void, host_ctx: *mut c_void) -> u32,
    pub on_tick: unsafe extern "C" fn(app: *mut c_void, host_ctx: *mut c_void) -> u32,
    pub on_touch: unsafe extern "C" fn(
        app: *mut c_void,
        host_ctx: *mut c_void,
        pressed: u8,
        just_pressed: u8,
        px: i32,
        py: i32,
    ) -> u32,
    pub on_key: unsafe extern "C" fn(
        app: *mut c_void,
        host_ctx: *mut c_void,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> u32,
    pub on_menu_select:
        unsafe extern "C" fn(app: *mut c_void, host_ctx: *mut c_void, selected_id: i32) -> u32,
}

pub type ElfEntryFn = unsafe extern "C" fn() -> *const ElfAppVTable;

#[inline]
pub const fn pack_rgb888(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
pub const fn unpack_rgb888(c: u32) -> (u8, u8, u8) {
    (((c >> 16) & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, (c & 0xFF) as u8)
}
