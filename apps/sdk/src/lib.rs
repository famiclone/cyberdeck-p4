#![no_std]

pub extern crate alloc;

pub use cyberdeck_abi as abi;

use abi::{
    pack_rgb888, unpack_rgb888, AbiMenuItem, AbiProcEntry, AbiSysOverview, AbiThemeColors,
    ElfAppVTable, HostApi, HostUiConfig, ABI_VERSION, APP_ACT_CLOSE, APP_ACT_NONE, ELF_APP_MAGIC,
    FS_OPEN_APPEND_CREATE, FS_OPEN_READ, FS_OPEN_WRITE_CREATE, FS_SEEK_SET, MEM_CAP_PSRAM,
    MENU_FLAG_DISABLED, MENU_ROLE_ERROR, MENU_ROLE_INFO, MENU_ROLE_MUTED, MENU_ROLE_NORMAL,
    MENU_ROLE_SUCCESS, MENU_ROLE_WARNING, STRIP_TEXT_TRANSPARENT_BG,
};
use alloc::{boxed::Box, string::String, vec, vec::Vec};
use core::{
    alloc::{GlobalAlloc, Layout},
    ffi::c_void,
    fmt::Write as _,
    marker::PhantomData,
    ptr,
    sync::atomic::{AtomicPtr, Ordering},
};

static HOST_API_PTR: AtomicPtr<HostApi> = AtomicPtr::new(ptr::null_mut());

#[inline]
pub unsafe fn init_host_api(api: *const HostApi) {
    HOST_API_PTR.store(api as *mut HostApi, Ordering::Release);
}

#[inline]
pub fn host_api() -> &'static HostApi {
    let p = HOST_API_PTR.load(Ordering::Acquire);
    if p.is_null() {
        loop {
            core::hint::spin_loop();
        }
    }
    unsafe { &*p }
}

struct HostAllocator;

unsafe impl GlobalAlloc for HostAllocator {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = HOST_API_PTR.load(Ordering::Acquire);
        if p.is_null() {
            return ptr::null_mut();
        }
        ((*p).mem_alloc)(layout.size(), layout.align(), MEM_CAP_PSRAM)
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let p = HOST_API_PTR.load(Ordering::Acquire);
        if !p.is_null() && !ptr.is_null() {
            ((*p).mem_free)(ptr, layout.size(), layout.align());
        }
    }
}

#[global_allocator]
static GLOBAL_ALLOC: HostAllocator = HostAllocator;

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    struct StackBuf {
        buf: [u8; 192],
        len: usize,
    }
    impl core::fmt::Write for StackBuf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let bytes = s.as_bytes();
            let rem = self.buf.len().saturating_sub(self.len);
            let n = bytes.len().min(rem);
            self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
            self.len += n;
            Ok(())
        }
    }

    let p = HOST_API_PTR.load(Ordering::Acquire);
    if !p.is_null() {
        let mut sb = StackBuf {
            buf: [0u8; 192],
            len: 0,
        };
        let _ = write!(&mut sb, "[ELF PANIC] {}", info);
        unsafe {
            ((*p).log)(sb.buf.as_ptr(), sb.len);
        }
    }
    loop {
        core::hint::spin_loop();
    }
}

pub fn log_str(msg: &str) {
    let api = host_api();
    unsafe {
        (api.log)(msg.as_ptr(), msg.len());
    }
}

pub fn launch_command(cmd: &str) -> bool {
    let api = host_api();
    if api.abi_version < 2 {
        return false;
    }
    unsafe { (api.launch_command)(cmd.as_ptr(), cmd.len()) == 0 }
}

#[inline]
pub fn time_us() -> i64 {
    unsafe { (host_api().time_us)() }
}

#[inline]
pub fn sleep_ms(ms: u32) {
    unsafe { (host_api().sleep_ms)(ms) }
}

pub mod mem {
    use super::*;

    #[inline]
    pub unsafe fn alloc_caps(size: usize, align: usize, caps: u32) -> *mut u8 {
        (host_api().mem_alloc)(size, align, caps)
    }

    #[inline]
    pub unsafe fn realloc_caps(ptr: *mut u8, new_size: usize, caps: u32) -> *mut u8 {
        (host_api().mem_realloc)(ptr, new_size, caps)
    }

    #[inline]
    pub unsafe fn free_raw(ptr: *mut u8) {
        (host_api().mem_free)(ptr, 0, 4)
    }

    #[inline]
    pub fn free_size(caps: u32) -> usize {
        unsafe { (host_api().mem_free_size)(caps) }
    }
}

pub mod audio {
    use super::*;
    use abi::AbiMusicRenderCb;

    #[inline]
    pub fn mixer_start() -> i32 {
        unsafe { (host_api().audio_mixer_start)() }
    }

    #[inline]
    pub fn mixer_stop() {
        unsafe { (host_api().audio_mixer_stop)() }
    }

    #[inline]
    pub unsafe fn sfx_submit(pcm8: *const u8, len: u32, rate_hz: u32, vol_l: u8, vol_r: u8) {
        (host_api().audio_sfx_submit)(pcm8, len, rate_hz, vol_l, vol_r)
    }

    #[inline]
    pub unsafe fn set_music_cb(cb: Option<AbiMusicRenderCb>, ctx: *mut c_void) {
        (host_api().audio_set_music_cb)(cb, ctx)
    }
}

pub mod sync {
    use super::*;
    use alloc::sync::Arc;
    use core::{
        cell::UnsafeCell,
        ops::{Deref, DerefMut},
        sync::atomic::AtomicBool,
    };

    pub struct SpinMutex<T> {
        locked: AtomicBool,
        data: UnsafeCell<T>,
    }

    unsafe impl<T: Send> Send for SpinMutex<T> {}
    unsafe impl<T: Send> Sync for SpinMutex<T> {}

    pub struct SpinMutexGuard<'a, T> {
        mutex: &'a SpinMutex<T>,
    }

    impl<T> Deref for SpinMutexGuard<'_, T> {
        type Target = T;
        #[inline]
        fn deref(&self) -> &T {
            unsafe { &*self.mutex.data.get() }
        }
    }

    impl<T> DerefMut for SpinMutexGuard<'_, T> {
        #[inline]
        fn deref_mut(&mut self) -> &mut T {
            unsafe { &mut *self.mutex.data.get() }
        }
    }

    impl<T> Drop for SpinMutexGuard<'_, T> {
        #[inline]
        fn drop(&mut self) {
            self.mutex.locked.store(false, Ordering::Release);
        }
    }

    impl<T> SpinMutex<T> {
        pub const fn new(val: T) -> Self {
            Self {
                locked: AtomicBool::new(false),
                data: UnsafeCell::new(val),
            }
        }

        #[inline]
        pub fn try_lock(&self) -> Result<SpinMutexGuard<'_, T>, ()> {
            if self
                .locked
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                Ok(SpinMutexGuard { mutex: self })
            } else {
                Err(())
            }
        }

        #[inline]
        pub fn lock(&self) -> Result<SpinMutexGuard<'_, T>, ()> {
            let mut spins = 0u32;
            loop {
                if let Ok(g) = self.try_lock() {
                    return Ok(g);
                }
                spins = spins.wrapping_add(1);
                if spins < 256 {
                    core::hint::spin_loop();
                } else {
                    sleep_ms(1);
                }
            }
        }
    }

    pub struct WorkerThread {
        handle: *mut c_void,
    }

    unsafe impl Send for WorkerThread {}

    impl WorkerThread {
        pub fn spawn_pinned<F>(stack_size: u32, core_id: i32, f: F) -> Self
        where
            F: FnOnce() + Send + 'static,
        {
            unsafe extern "C" fn trampoline<F: FnOnce() + Send + 'static>(arg: *mut c_void) {
                if !arg.is_null() {
                    let boxed = Box::from_raw(arg as *mut F);
                    (*boxed)();
                }
            }

            let raw_arg = Box::into_raw(Box::new(f)) as *mut c_void;
            let handle =
                unsafe { (host_api().thread_spawn)(trampoline::<F>, raw_arg, stack_size, core_id) };
            if handle.is_null() {
                unsafe {
                    drop(Box::from_raw(raw_arg as *mut F));
                }
            }
            Self { handle }
        }

        pub fn join(mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = (host_api().thread_join)(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }

    impl Drop for WorkerThread {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = (host_api().thread_join)(self.handle);
                }
                self.handle = ptr::null_mut();
            }
        }
    }

    struct SlotInner<T> {
        state: SpinMutex<(Option<T>, bool)>,
        space_sem: *mut c_void,
        item_sem: *mut c_void,
    }

    unsafe impl<T: Send> Send for SlotInner<T> {}
    unsafe impl<T: Send> Sync for SlotInner<T> {}

    impl<T> Drop for SlotInner<T> {
        fn drop(&mut self) {
            unsafe {
                if !self.space_sem.is_null() {
                    (host_api().sem_destroy)(self.space_sem);
                }
                if !self.item_sem.is_null() {
                    (host_api().sem_destroy)(self.item_sem);
                }
            }
        }
    }

    pub struct SlotSender<T> {
        inner: Arc<SlotInner<T>>,
    }

    pub struct SlotReceiver<T> {
        inner: Arc<SlotInner<T>>,
    }

    impl<T> Drop for SlotSender<T> {
        fn drop(&mut self) {
            if let Ok(mut g) = self.inner.state.lock() {
                g.1 = true;
            }
            unsafe {
                (host_api().sem_give)(self.inner.item_sem);
            }
        }
    }

    impl<T> Drop for SlotReceiver<T> {
        fn drop(&mut self) {
            if let Ok(mut g) = self.inner.state.lock() {
                g.1 = true;
            }
            unsafe {
                (host_api().sem_give)(self.inner.space_sem);
            }
        }
    }

    pub fn slot_channel<T: Send>() -> (SlotSender<T>, SlotReceiver<T>) {
        let (space_sem, item_sem) = unsafe {
            let sp = (host_api().sem_create)();
            let it = (host_api().sem_create)();
            (host_api().sem_give)(sp);
            (sp, it)
        };
        let inner = Arc::new(SlotInner {
            state: SpinMutex::new((None, false)),
            space_sem,
            item_sem,
        });
        (
            SlotSender {
                inner: Arc::clone(&inner),
            },
            SlotReceiver { inner },
        )
    }

    impl<T: Send> SlotSender<T> {
        pub fn send(&self, val: T) -> Result<(), ()> {
            let mut pending = Some(val);
            loop {
                if let Ok(mut g) = self.inner.state.lock() {
                    if g.1 {
                        return Err(());
                    }
                    if g.0.is_none() {
                        g.0 = pending.take();
                        drop(g);
                        unsafe {
                            (host_api().sem_give)(self.inner.item_sem);
                        }
                        return Ok(());
                    }
                }
                unsafe {
                    let _ = (host_api().sem_take)(self.inner.space_sem, 50);
                }
            }
        }
    }

    impl<T: Send> SlotReceiver<T> {
        pub fn recv(&self) -> Result<T, ()> {
            loop {
                if let Ok(mut g) = self.inner.state.lock() {
                    if let Some(v) = g.0.take() {
                        drop(g);
                        unsafe {
                            (host_api().sem_give)(self.inner.space_sem);
                        }
                        return Ok(v);
                    }
                    if g.1 {
                        return Err(());
                    }
                }
                unsafe {
                    let _ = (host_api().sem_take)(self.inner.item_sem, 50);
                }
            }
        }

        pub fn try_recv(&self) -> Result<T, ()> {
            if let Ok(mut g) = self.inner.state.lock() {
                if let Some(v) = g.0.take() {
                    drop(g);
                    unsafe {
                        (host_api().sem_give)(self.inner.space_sem);
                    }
                    return Ok(v);
                }
            }
            Err(())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppAction {
    None,
    Close,
}

impl AppAction {
    #[inline]
    pub const fn to_raw(self) -> u32 {
        match self {
            Self::None => APP_ACT_NONE,
            Self::Close => APP_ACT_CLOSE,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuRole {
    Normal,
    Muted,
    Success,
    Warning,
    Error,
    Info,
}

impl MenuRole {
    #[inline]
    pub const fn to_raw(self) -> u8 {
        match self {
            Self::Normal => MENU_ROLE_NORMAL,
            Self::Muted => MENU_ROLE_MUTED,
            Self::Success => MENU_ROLE_SUCCESS,
            Self::Warning => MENU_ROLE_WARNING,
            Self::Error => MENU_ROLE_ERROR,
            Self::Info => MENU_ROLE_INFO,
        }
    }
}

#[derive(Clone, Copy)]
pub struct MenuItem<'a> {
    pub id: u16,
    pub label: &'a str,
    pub hint: &'a str,
    pub role: MenuRole,
    pub disabled: bool,
}

impl<'a> MenuItem<'a> {
    #[inline]
    pub const fn new(id: u16, label: &'a str) -> Self {
        Self {
            id,
            label,
            hint: "",
            role: MenuRole::Normal,
            disabled: false,
        }
    }

    #[inline]
    pub const fn hint(mut self, h: &'a str) -> Self {
        self.hint = h;
        self
    }

    #[inline]
    pub const fn role(mut self, r: MenuRole) -> Self {
        self.role = r;
        self
    }

    #[inline]
    pub const fn disabled(mut self) -> Self {
        self.disabled = true;
        self.role = MenuRole::Muted;
        self
    }
}

pub struct HostContext<'a> {
    api: &'static HostApi,
    raw_ctx: *mut c_void,
    _marker: PhantomData<&'a mut ()>,
}

impl<'a> HostContext<'a> {
    #[inline]
    pub unsafe fn from_raw(api: &'static HostApi, raw_ctx: *mut c_void) -> Self {
        Self {
            api,
            raw_ctx,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn ui_config(&self) -> HostUiConfig {
        let mut cfg = HostUiConfig {
            lcd_width: 480,
            lcd_height: 320,
            bar_height: 18,
            workspace_y: 18,
            workspace_h: 284,
            font_size: 12,
            font_h: 14,
            term_cols: 67,
            term_rows: 20,
            term_row_h: 14,
            term_char_w: 7,
            theme: AbiThemeColors {
                bg: 0x070A10,
                fg: 0xE0E8F0,
                mid: 0x6B7694,
                success: 0x00F59B,
                error: 0xFF3358,
                warning: 0xFFB800,
                info: 0x29ADFF,
                surface: 0x111722,
                accent: 0x285577,
                border: 0x232D42,
            },
        };
        unsafe {
            (self.api.get_ui_config)(self.raw_ctx, &mut cfg);
        }
        cfg
    }

    pub fn open_menu(&self, title: &str, items: &[MenuItem<'_>], initial_sel: usize) -> bool {
        if self.api.abi_version < 6 || items.is_empty() {
            return false;
        }
        let mut raw_items = [AbiMenuItem {
            id: 0,
            role: 0,
            flags: 0,
            label_ptr: ptr::null(),
            label_len: 0,
            hint_ptr: ptr::null(),
            hint_len: 0,
        }; 16];
        let n = items.len().min(raw_items.len());
        for i in 0..n {
            let it = &items[i];
            raw_items[i] = AbiMenuItem {
                id: it.id,
                role: it.role.to_raw(),
                flags: if it.disabled { MENU_FLAG_DISABLED } else { 0 },
                label_ptr: it.label.as_ptr(),
                label_len: it.label.len().min(u16::MAX as usize) as u16,
                hint_ptr: it.hint.as_ptr(),
                hint_len: it.hint.len().min(u16::MAX as usize) as u16,
            };
        }
        let sel = initial_sel.min(n.saturating_sub(1)) as u16;
        unsafe {
            (self.api.menu_open)(title.as_ptr(), title.len(), raw_items.as_ptr(), n, sel) == 0
        }
    }

    #[inline]
    pub fn set_spi_mhz(&mut self, mhz: u32) -> u32 {
        unsafe { (self.api.display_set_spi_mhz)(self.raw_ctx, mhz) }
    }

    #[inline]
    pub fn fill_rect(&mut self, x: u16, y: u16, w: u16, h: u16, rgb888: u32) {
        if w == 0 || h == 0 {
            return;
        }
        unsafe {
            let _ = (self.api.display_fill_rect)(self.raw_ctx, x, y, w, h, rgb888);
        }
    }

    #[inline]
    pub fn blit_indexed_320x200(
        &mut self,
        mode: u32,
        x: u16,
        y: u16,
        fb: &[u8],
        pal: &[[u8; 3]; 256],
        strip_hashes: &mut [u32],
        frame_parity: u8,
    ) -> i32 {
        if self.api.abi_version < 3 {
            return -1;
        }
        unsafe {
            (self.api.display_blit_indexed_320x200)(
                self.raw_ctx,
                mode,
                x,
                y,
                fb.as_ptr(),
                fb.len(),
                pal.as_ptr(),
                strip_hashes.as_mut_ptr(),
                strip_hashes.len(),
                frame_parity,
            )
        }
    }

    #[inline]
    pub fn draw_styled_row(
        &mut self,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        text: &str,
        fg_rgb888: u32,
        bg_rgb888: u32,
    ) {
        unsafe {
            let _ = (self.api.display_draw_styled_row)(
                self.raw_ctx,
                x,
                y,
                w,
                h,
                text.as_ptr(),
                text.len(),
                fg_rgb888,
                bg_rgb888,
            );
        }
    }

    #[inline]
    pub fn sys_query(&self, out_procs: &mut [AbiProcEntry]) -> (AbiSysOverview, usize) {
        let mut ov = AbiSysOverview::default();
        if self.api.abi_version < 5 {
            return (ov, 0);
        }
        let n = unsafe {
            (self.api.sys_query)(
                &mut ov as *mut AbiSysOverview,
                out_procs.as_mut_ptr(),
                out_procs.len(),
            )
        };
        (ov, n.min(out_procs.len()))
    }

    #[inline]
    pub fn sys_kill(&self, pid: u32) -> i32 {
        if self.api.abi_version < 5 {
            return -1;
        }
        unsafe { (self.api.sys_kill)(pid) }
    }
}

#[cfg(feature = "graphics")]
pub mod gfx {
    use super::*;
    use embedded_graphics::{pixelcolor::Rgb666, prelude::*};

    #[derive(Clone, Copy)]
    pub struct ThemeRgb666 {
        pub bg: Rgb666,
        pub fg: Rgb666,
        pub mid: Rgb666,
        pub success: Rgb666,
        pub error: Rgb666,
        pub warning: Rgb666,
        pub info: Rgb666,
        pub surface: Rgb666,
        pub accent: Rgb666,
        pub border: Rgb666,
    }

    #[inline]
    pub const fn u32_to_rgb666(c: u32) -> Rgb666 {
        let (r, g, b) = unpack_rgb888(c);
        Rgb666::new(r >> 2, g >> 2, b >> 2)
    }

    #[inline]
    pub fn rgb666_to_u32(c: Rgb666) -> u32 {
        pack_rgb888(c.r() << 2, c.g() << 2, c.b() << 2)
    }

    impl From<AbiThemeColors> for ThemeRgb666 {
        fn from(t: AbiThemeColors) -> Self {
            Self {
                bg: u32_to_rgb666(t.bg),
                fg: u32_to_rgb666(t.fg),
                mid: u32_to_rgb666(t.mid),
                success: u32_to_rgb666(t.success),
                error: u32_to_rgb666(t.error),
                warning: u32_to_rgb666(t.warning),
                info: u32_to_rgb666(t.info),
                surface: u32_to_rgb666(t.surface),
                accent: u32_to_rgb666(t.accent),
                border: u32_to_rgb666(t.border),
            }
        }
    }

    pub struct StripCanvas<'a> {
        buf_ptr: *mut u8,
        buf_len: usize,
        width: u16,
        height: u16,
        font_w: u16,
        font_h: u16,
        api: &'static HostApi,
        raw_ctx: *mut c_void,
        _marker: PhantomData<&'a mut [u8]>,
    }

    impl StripCanvas<'_> {
        #[inline]
        pub fn font_w(&self) -> u16 {
            self.font_w
        }

        #[inline]
        pub fn font_h(&self) -> u16 {
            self.font_h
        }

        #[inline]
        pub fn draw_text(&mut self, x: i32, y: i32, text: &str, fg: Rgb666) -> i32 {
            self.draw_text_clipped(x, y, 0, text, fg, None)
        }

        #[inline]
        pub fn draw_text_clipped(
            &mut self,
            x: i32,
            y: i32,
            max_w: u16,
            text: &str,
            fg: Rgb666,
            bg: Option<Rgb666>,
        ) -> i32 {
            if text.is_empty() || self.api.abi_version < 6 {
                return 0;
            }
            let bg_raw = match bg {
                Some(c) => rgb666_to_u32(c),
                None => STRIP_TEXT_TRANSPARENT_BG,
            };
            let cx = x.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            let cy = y.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            unsafe {
                (self.api.display_draw_strip_text)(
                    self.raw_ctx,
                    self.width,
                    self.height,
                    cx,
                    cy,
                    max_w,
                    text.as_ptr(),
                    text.len(),
                    rgb666_to_u32(fg),
                    bg_raw,
                )
            }
        }

        /// Centers `text` horizontally and vertically inside rectangle `(bx, by, bw, bh)`
        /// and clips strictly to `bw - 2` pixels so text never spills outside buttons/boxes.
        pub fn draw_text_in_box(
            &mut self,
            bx: i32,
            by: i32,
            bw: i32,
            bh: i32,
            text: &str,
            fg: Rgb666,
        ) {
            if bw <= 2 || bh <= 0 || text.is_empty() {
                return;
            }
            let max_w = (bw - 2) as u16;
            let text_px = (text.chars().count() as i32) * (self.font_w as i32);
            let tx = if text_px < bw - 2 {
                bx + (bw - text_px) / 2
            } else {
                bx + 1
            };
            let ty = by + (bh - self.font_h as i32) / 2;
            let _ = self.draw_text_clipped(tx, ty, max_w, text, fg, None);
        }
    }

    impl OriginDimensions for StripCanvas<'_> {
        fn size(&self) -> Size {
            Size::new(self.width as u32, self.height as u32)
        }
    }

    impl DrawTarget for StripCanvas<'_> {
        type Color = Rgb666;
        type Error = core::convert::Infallible;

        fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
        where
            I: IntoIterator<Item = Pixel<Self::Color>>,
        {
            let w = self.width as i32;
            let h = self.height as i32;
            let buf = unsafe { core::slice::from_raw_parts_mut(self.buf_ptr, self.buf_len) };
            for Pixel(pt, color) in pixels {
                if pt.x >= 0 && pt.x < w && pt.y >= 0 && pt.y < h {
                    let idx = ((pt.y as usize) * (w as usize) + (pt.x as usize)) * 3;
                    buf[idx] = color.r() << 2;
                    buf[idx + 1] = color.g() << 2;
                    buf[idx + 2] = color.b() << 2;
                }
            }
            Ok(())
        }
    }

    impl HostContext<'_> {
        pub fn fill_solid_rgb666(&mut self, x: i32, y: i32, w: u32, h: u32, color: Rgb666) {
            let x0 = x.max(0);
            let y0 = y.max(0);
            let x1 = (x + w as i32).min(480);
            let y1 = (y + h as i32).min(320);
            if x1 <= x0 || y1 <= y0 {
                return;
            }
            self.fill_rect(
                x0 as u16,
                y0 as u16,
                (x1 - x0) as u16,
                (y1 - y0) as u16,
                rgb666_to_u32(color),
            );
        }

        pub fn draw_canvas_strip<F>(
            &mut self,
            x: u16,
            y: u16,
            width: u16,
            height: u16,
            bg: Rgb666,
            draw_fn: F,
        ) where
            F: FnOnce(&mut StripCanvas<'_>),
        {
            if width == 0 || height == 0 {
                return;
            }
            let ui = self.ui_config();
            let font_w = ui.term_char_w.max(5);
            let font_h = (ui.font_h as u16).max(8);
            let byte_len = (width as usize) * (height as usize) * 3;
            unsafe {
                let ptr = (self.api.display_begin_strip)(
                    self.raw_ctx,
                    width,
                    height,
                    rgb666_to_u32(bg),
                );
                if ptr.is_null() {
                    return;
                }
                let mut canvas = StripCanvas {
                    buf_ptr: ptr,
                    buf_len: byte_len,
                    width,
                    height,
                    font_w,
                    font_h,
                    api: self.api,
                    raw_ctx: self.raw_ctx,
                    _marker: PhantomData,
                };
                draw_fn(&mut canvas);
                let _ = (self.api.display_commit_strip)(self.raw_ctx, x, y, width, height);
            }
        }

        pub fn draw_wallpaper_strip<F>(
            &mut self,
            x: u16,
            y: u16,
            width: u16,
            height: u16,
            fallback_bg: Rgb666,
            draw_fn: F,
        ) where
            F: FnOnce(&mut StripCanvas<'_>),
        {
            if width == 0 || height == 0 {
                return;
            }
            let ui = self.ui_config();
            let font_w = ui.term_char_w.max(5);
            let font_h = (ui.font_h as u16).max(8);
            let byte_len = (width as usize) * (height as usize) * 3;
            let bg_u32 = rgb666_to_u32(fallback_bg);
            unsafe {
                let ptr = if self.api.abi_version >= 4 {
                    (self.api.display_begin_wallpaper_strip)(
                        self.raw_ctx,
                        x,
                        y,
                        width,
                        height,
                        bg_u32,
                    )
                } else {
                    (self.api.display_begin_strip)(self.raw_ctx, width, height, bg_u32)
                };
                if ptr.is_null() {
                    return;
                }
                let mut canvas = StripCanvas {
                    buf_ptr: ptr,
                    buf_len: byte_len,
                    width,
                    height,
                    font_w,
                    font_h,
                    api: self.api,
                    raw_ctx: self.raw_ctx,
                    _marker: PhantomData,
                };
                draw_fn(&mut canvas);
                let _ = (self.api.display_commit_strip)(self.raw_ctx, x, y, width, height);
            }
        }
    }
}

pub mod path {
    #[inline]
    pub fn file_name(p: &str) -> &str {
        let trimmed = p.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(idx) => &trimmed[idx + 1..],
            None => trimmed,
        }
    }

    #[inline]
    pub fn extension(p: &str) -> &str {
        let name = file_name(p);
        match name.rfind('.') {
            Some(idx) if idx > 0 && idx + 1 < name.len() => &name[idx + 1..],
            _ => "",
        }
    }

    #[inline]
    pub fn parent(p: &str) -> Option<&str> {
        let trimmed = p.trim_end_matches('/');
        let idx = trimmed.rfind('/')?;
        if idx == 0 {
            Some("/")
        } else {
            Some(&trimmed[..idx])
        }
    }
}

pub mod config {
    use alloc::{format, string::String};

    pub const CONFIG_DIR: &str = "/sdcard/user/.config";

    #[inline]
    pub fn app_config_path(app_name: &str) -> String {
        format!("{}/{}.ini", CONFIG_DIR, app_name)
    }

    #[inline]
    pub fn ensure_config_dir() -> Result<(), i32> {
        super::fs::ensure_sd();
        super::fs::create_dir_all(CONFIG_DIR)
    }
}

pub mod fs {
    use super::*;

    #[inline]
    pub fn ensure_sd() -> bool {
        unsafe { (host_api().fs_ensure_sd)() == 0 }
    }

    #[inline]
    pub fn exists(path: &str) -> bool {
        let mut sz = 0u64;
        let mut is_dir = 0u8;
        unsafe { (host_api().fs_stat)(path.as_ptr(), path.len(), &mut sz, &mut is_dir) == 0 }
    }

    #[inline]
    pub fn create_dir_all(path: &str) -> Result<(), i32> {
        let rc = unsafe { (host_api().fs_mkdir_all)(path.as_ptr(), path.len()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(rc)
        }
    }

    pub struct File {
        fd: i32,
    }

    impl File {
        pub fn open(path: &str) -> Result<Self, i32> {
            let fd = unsafe { (host_api().fs_open)(path.as_ptr(), path.len(), FS_OPEN_READ) };
            if fd >= 0 {
                Ok(Self { fd })
            } else {
                Err(fd)
            }
        }

        pub fn open_append(path: &str) -> Result<Self, i32> {
            let fd =
                unsafe { (host_api().fs_open)(path.as_ptr(), path.len(), FS_OPEN_APPEND_CREATE) };
            if fd >= 0 {
                Ok(Self { fd })
            } else {
                Err(fd)
            }
        }

        pub fn create(path: &str) -> Result<Self, i32> {
            let fd =
                unsafe { (host_api().fs_open)(path.as_ptr(), path.len(), FS_OPEN_WRITE_CREATE) };
            if fd >= 0 {
                Ok(Self { fd })
            } else {
                Err(fd)
            }
        }

        pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
            let n = unsafe { (host_api().fs_read)(self.fd, buf.as_mut_ptr(), buf.len()) };
            if n >= 0 {
                Ok(n as usize)
            } else {
                Err(n as i32)
            }
        }

        pub fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<(), i32> {
            while !buf.is_empty() {
                let n = self.read(buf)?;
                if n == 0 {
                    return Err(-2);
                }
                buf = &mut buf[n..];
            }
            Ok(())
        }

        pub fn write_all(&mut self, mut buf: &[u8]) -> Result<(), i32> {
            while !buf.is_empty() {
                let n =
                    unsafe { (host_api().fs_write)(self.fd, buf.as_ptr(), buf.len()) };
                if n <= 0 {
                    return Err(if n < 0 { n as i32 } else { -3 });
                }
                buf = &buf[n as usize..];
            }
            Ok(())
        }

        pub fn seek_start(&mut self, offset: u64) -> Result<u64, i32> {
            let pos = unsafe { (host_api().fs_seek)(self.fd, offset as i64, FS_SEEK_SET) };
            if pos >= 0 {
                Ok(pos as u64)
            } else {
                Err(pos as i32)
            }
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            if self.fd >= 0 {
                unsafe {
                    let _ = (host_api().fs_close)(self.fd);
                }
            }
        }
    }

    pub fn read(path: &str) -> Result<Vec<u8>, i32> {
        let mut sz = 0u64;
        let mut is_dir = 0u8;
        let rc = unsafe { (host_api().fs_stat)(path.as_ptr(), path.len(), &mut sz, &mut is_dir) };
        if rc != 0 || is_dir != 0 {
            return Err(-1);
        }
        let mut f = File::open(path)?;
        let cap = (sz as usize).min(4 * 1024 * 1024);
        let mut out = vec![0u8; cap];
        let mut filled = 0usize;
        while filled < out.len() {
            let n = f.read(&mut out[filled..])?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        out.truncate(filled);
        Ok(out)
    }

    pub fn write(path: &str, data: &[u8]) -> Result<(), i32> {
        let mut f = File::create(path)?;
        f.write_all(data)
    }
}

pub trait CyberdeckApp: Sized {
    fn new(ctx: &mut HostContext<'_>, arg: &str) -> Self;
    fn tab_title(&self) -> String;
    fn flags(&self) -> u32 {
        0
    }
    fn render_full(&mut self, ctx: &mut HostContext<'_>);
    fn on_tick(&mut self, _ctx: &mut HostContext<'_>) -> AppAction {
        AppAction::None
    }
    fn on_touch(
        &mut self,
        _ctx: &mut HostContext<'_>,
        _pressed: bool,
        _just_pressed: bool,
        _px: i32,
        _py: i32,
    ) -> AppAction {
        AppAction::None
    }
    fn on_key(
        &mut self,
        _ctx: &mut HostContext<'_>,
        _event_type: u8,
        _keycode: u8,
        _ascii: u8,
        _modifiers: u8,
    ) -> AppAction {
        AppAction::None
    }
    fn on_menu_select(&mut self, _ctx: &mut HostContext<'_>, _selected_id: Option<u16>) -> AppAction {
        AppAction::None
    }
}

pub unsafe fn __app_create<A: CyberdeckApp>(
    api: *const HostApi,
    host_ctx: *mut c_void,
    arg_ptr: *const u8,
    arg_len: usize,
) -> *mut c_void {
    if api.is_null() {
        return ptr::null_mut();
    }
    init_host_api(api);
    let arg = if arg_ptr.is_null() || arg_len == 0 {
        ""
    } else {
        core::str::from_utf8(core::slice::from_raw_parts(arg_ptr, arg_len)).unwrap_or("")
    };
    let mut ctx = HostContext::from_raw(&*api, host_ctx);
    let boxed = Box::new(A::new(&mut ctx, arg));
    Box::into_raw(boxed) as *mut c_void
}

pub unsafe fn __app_destroy<A: CyberdeckApp>(app: *mut c_void) {
    if !app.is_null() {
        drop(Box::from_raw(app as *mut A));
    }
}

pub unsafe fn __app_tab_title<A: CyberdeckApp>(
    app: *const c_void,
    out_ptr: *mut u8,
    out_cap: usize,
) -> usize {
    if app.is_null() || out_ptr.is_null() || out_cap == 0 {
        return 0;
    }
    let a = &*(app as *const A);
    let title = a.tab_title();
    let bytes = title.as_bytes();
    let n = bytes.len().min(out_cap);
    ptr::copy_nonoverlapping(bytes.as_ptr(), out_ptr, n);
    n
}

pub unsafe fn __app_flags<A: CyberdeckApp>(app: *const c_void) -> u32 {
    if app.is_null() {
        return 0;
    }
    (&*(app as *const A)).flags()
}

pub unsafe fn __app_render_full<A: CyberdeckApp>(app: *mut c_void, host_ctx: *mut c_void) -> u32 {
    if !app.is_null() {
        let mut ctx = HostContext::from_raw(host_api(), host_ctx);
        (&mut *(app as *mut A)).render_full(&mut ctx);
    }
    APP_ACT_NONE
}

pub unsafe fn __app_on_tick<A: CyberdeckApp>(app: *mut c_void, host_ctx: *mut c_void) -> u32 {
    if app.is_null() {
        return APP_ACT_NONE;
    }
    let mut ctx = HostContext::from_raw(host_api(), host_ctx);
    (&mut *(app as *mut A)).on_tick(&mut ctx).to_raw()
}

pub unsafe fn __app_on_touch<A: CyberdeckApp>(
    app: *mut c_void,
    host_ctx: *mut c_void,
    pressed: u8,
    just_pressed: u8,
    px: i32,
    py: i32,
) -> u32 {
    if app.is_null() {
        return APP_ACT_NONE;
    }
    let mut ctx = HostContext::from_raw(host_api(), host_ctx);
    (&mut *(app as *mut A))
        .on_touch(&mut ctx, pressed != 0, just_pressed != 0, px, py)
        .to_raw()
}

pub unsafe fn __app_on_key<A: CyberdeckApp>(
    app: *mut c_void,
    host_ctx: *mut c_void,
    event_type: u8,
    keycode: u8,
    ascii: u8,
    modifiers: u8,
) -> u32 {
    if app.is_null() {
        return APP_ACT_NONE;
    }
    let mut ctx = HostContext::from_raw(host_api(), host_ctx);
    (&mut *(app as *mut A))
        .on_key(&mut ctx, event_type, keycode, ascii, modifiers)
        .to_raw()
}

pub unsafe fn __app_on_menu_select<A: CyberdeckApp>(
    app: *mut c_void,
    host_ctx: *mut c_void,
    selected_id: i32,
) -> u32 {
    if app.is_null() {
        return APP_ACT_NONE;
    }
    let mut ctx = HostContext::from_raw(host_api(), host_ctx);
    let sel = if selected_id >= 0 && selected_id <= u16::MAX as i32 {
        Some(selected_id as u16)
    } else {
        None
    };
    (&mut *(app as *mut A)).on_menu_select(&mut ctx, sel).to_raw()
}

pub mod net {
    use super::*;
    use crate::abi::{
        AbiHttpRequest, AbiHttpResponse, HTTP_FLAG_FOLLOW_REDIRECTS, HTTP_FLAG_INSECURE,
        HTTP_METHOD_DELETE, HTTP_METHOD_GET, HTTP_METHOD_HEAD, HTTP_METHOD_POST, HTTP_METHOD_PUT,
    };

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum HttpMethod {
        Get,
        Head,
        Post,
        Put,
        Delete,
    }

    impl HttpMethod {
        fn as_u8(self) -> u8 {
            match self {
                Self::Get => HTTP_METHOD_GET,
                Self::Head => HTTP_METHOD_HEAD,
                Self::Post => HTTP_METHOD_POST,
                Self::Put => HTTP_METHOD_PUT,
                Self::Delete => HTTP_METHOD_DELETE,
            }
        }
    }

    pub struct HttpRequest<'a> {
        pub url: &'a str,
        pub method: HttpMethod,
        pub headers: &'a [(&'a str, &'a str)],
        pub body: &'a [u8],
        pub follow_redirects: bool,
        pub max_redirects: u8,
        pub timeout_ms: u32,
        pub max_body_bytes: usize,
        pub insecure: bool,
    }

    impl<'a> HttpRequest<'a> {
        pub fn get(url: &'a str) -> Self {
            Self {
                url,
                method: HttpMethod::Get,
                headers: &[],
                body: &[],
                follow_redirects: true,
                max_redirects: 5,
                timeout_ms: 8000,
                max_body_bytes: 1024 * 1024,
                insecure: false,
            }
        }
    }

    pub struct HttpResponse {
        pub status: u16,
        pub final_url: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    impl HttpResponse {
        pub fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        }

        pub fn content_type(&self) -> Option<&str> {
            self.header("content-type")
        }
    }

    pub fn request(req: &HttpRequest<'_>) -> Result<HttpResponse, i32> {
        let mut hdr_blob = String::new();
        for &(k, v) in req.headers {
            hdr_blob.push_str(k);
            hdr_blob.push_str(": ");
            hdr_blob.push_str(v);
            hdr_blob.push('\n');
        }
        let mut flags = 0u32;
        if req.follow_redirects {
            flags |= HTTP_FLAG_FOLLOW_REDIRECTS;
        }
        if req.insecure {
            flags |= HTTP_FLAG_INSECURE;
        }

        let abi_req = AbiHttpRequest {
            method: req.method.as_u8(),
            max_redirects: req.max_redirects,
            _pad: [0; 2],
            flags,
            timeout_ms: req.timeout_ms,
            max_body_bytes: req.max_body_bytes,
            url_ptr: req.url.as_ptr(),
            url_len: req.url.len(),
            headers_ptr: if hdr_blob.is_empty() {
                core::ptr::null()
            } else {
                hdr_blob.as_ptr()
            },
            headers_len: hdr_blob.len(),
            body_ptr: if req.body.is_empty() {
                core::ptr::null()
            } else {
                req.body.as_ptr()
            },
            body_len: req.body.len(),
        };

        let mut raw_resp: AbiHttpResponse = unsafe { core::mem::zeroed() };
        let rc = unsafe { (host_api().http_request)(&abi_req, &mut raw_resp) };
        if rc != 0 {
            unsafe { (host_api().http_free)(&mut raw_resp) };
            return Err(rc);
        }

        let final_url = if !raw_resp.final_url_ptr.is_null() && raw_resp.final_url_len > 0 {
            let s = unsafe {
                core::slice::from_raw_parts(raw_resp.final_url_ptr, raw_resp.final_url_len)
            };
            String::from_utf8_lossy(s).into_owned()
        } else {
            String::from(req.url)
        };

        let mut headers = Vec::new();
        if !raw_resp.headers_ptr.is_null() && raw_resp.headers_len > 0 {
            let h_bytes =
                unsafe { core::slice::from_raw_parts(raw_resp.headers_ptr, raw_resp.headers_len) };
            let h_str = String::from_utf8_lossy(h_bytes);
            for line in h_str.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((String::from(k.trim()), String::from(v.trim())));
                }
            }
        }

        let body = if !raw_resp.body_ptr.is_null() && raw_resp.body_len > 0 {
            unsafe { core::slice::from_raw_parts(raw_resp.body_ptr, raw_resp.body_len) }.to_vec()
        } else {
            Vec::new()
        };

        let status = raw_resp.status;
        unsafe { (host_api().http_free)(&mut raw_resp) };

        Ok(HttpResponse {
            status,
            final_url,
            headers,
            body,
        })
    }

    pub fn get(url: &str) -> Result<HttpResponse, i32> {
        request(&HttpRequest::get(url))
    }
}

/// Rear expansion bay modules (ABI v8+). All calls degrade gracefully on older firmware.
pub mod modbay {
    use super::*;

    pub const ERR_NOT_CONNECTED: i32 = -1;
    pub const ERR_TIMEOUT: i32 = -2;
    pub const ERR_CRC: i32 = -3;
    pub const ERR_DEVICE: i32 = -4;
    pub const ERR_OVERFLOW: i32 = -5;
    pub const ERR_UNSUPPORTED: i32 = -100;

    #[inline]
    fn supported() -> bool {
        host_api().abi_version >= 8
    }

    pub fn is_connected() -> bool {
        supported() && unsafe { (host_api().modbay_status)(core::ptr::null_mut(), 0) == 1 }
    }

    pub fn module_name() -> Option<String> {
        if !supported() {
            return None;
        }
        let mut buf = [0u8; 32];
        let rc = unsafe { (host_api().modbay_status)(buf.as_mut_ptr(), buf.len()) };
        if rc != 1 {
            return None;
        }
        let n = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        Some(String::from(core::str::from_utf8(&buf[..n]).unwrap_or("")))
    }

    /// `false` only for module-bound apps whose module is not connected.
    pub fn app_available(elf_path: &str) -> bool {
        !supported()
            || unsafe { (host_api().modbay_app_available)(elf_path.as_ptr(), elf_path.len()) != 0 }
    }

    /// Sends one command line; returns the payload length written into `out`.
    pub fn cmd(cmd: &str, out: &mut [u8], timeout_ms: u32) -> Result<usize, i32> {
        if !supported() {
            return Err(ERR_UNSUPPORTED);
        }
        let rc = unsafe {
            (host_api().modbay_cmd)(cmd.as_ptr(), cmd.len(), out.as_mut_ptr(), out.len(), timeout_ms)
        };
        if rc >= 0 {
            Ok(rc as usize)
        } else {
            Err(rc)
        }
    }
}

pub const fn build_vtable<A: CyberdeckApp>() -> ElfAppVTable {
    unsafe extern "C" fn create<A: CyberdeckApp>(
        api: *const HostApi,
        host_ctx: *mut c_void,
        arg_ptr: *const u8,
        arg_len: usize,
    ) -> *mut c_void {
        __app_create::<A>(api, host_ctx, arg_ptr, arg_len)
    }
    unsafe extern "C" fn destroy<A: CyberdeckApp>(app: *mut c_void) {
        __app_destroy::<A>(app)
    }
    unsafe extern "C" fn tab_title<A: CyberdeckApp>(
        app: *const c_void,
        out_ptr: *mut u8,
        out_cap: usize,
    ) -> usize {
        __app_tab_title::<A>(app, out_ptr, out_cap)
    }
    unsafe extern "C" fn flags<A: CyberdeckApp>(app: *const c_void) -> u32 {
        __app_flags::<A>(app)
    }
    unsafe extern "C" fn render_full<A: CyberdeckApp>(
        app: *mut c_void,
        host_ctx: *mut c_void,
    ) -> u32 {
        __app_render_full::<A>(app, host_ctx)
    }
    unsafe extern "C" fn on_tick<A: CyberdeckApp>(app: *mut c_void, host_ctx: *mut c_void) -> u32 {
        __app_on_tick::<A>(app, host_ctx)
    }
    unsafe extern "C" fn on_touch<A: CyberdeckApp>(
        app: *mut c_void,
        host_ctx: *mut c_void,
        pressed: u8,
        just_pressed: u8,
        px: i32,
        py: i32,
    ) -> u32 {
        __app_on_touch::<A>(app, host_ctx, pressed, just_pressed, px, py)
    }
    unsafe extern "C" fn on_key<A: CyberdeckApp>(
        app: *mut c_void,
        host_ctx: *mut c_void,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> u32 {
        __app_on_key::<A>(app, host_ctx, event_type, keycode, ascii, modifiers)
    }
    unsafe extern "C" fn on_menu_select<A: CyberdeckApp>(
        app: *mut c_void,
        host_ctx: *mut c_void,
        selected_id: i32,
    ) -> u32 {
        __app_on_menu_select::<A>(app, host_ctx, selected_id)
    }

    ElfAppVTable {
        magic: ELF_APP_MAGIC,
        abi_version: ABI_VERSION,
        create: create::<A>,
        destroy: destroy::<A>,
        tab_title: tab_title::<A>,
        flags: flags::<A>,
        render_full: render_full::<A>,
        on_tick: on_tick::<A>,
        on_touch: on_touch::<A>,
        on_key: on_key::<A>,
        on_menu_select: on_menu_select::<A>,
    }
}

#[macro_export]
macro_rules! export_app {
    ($app_ty:ty) => {
        static __CYBERDECK_VTABLE: $crate::abi::ElfAppVTable =
            $crate::build_vtable::<$app_ty>();

        #[no_mangle]
        pub unsafe extern "C" fn _cyberdeck_app_entry() -> *const $crate::abi::ElfAppVTable {
            &__CYBERDECK_VTABLE as *const $crate::abi::ElfAppVTable
        }
    };
}
