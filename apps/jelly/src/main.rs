#![no_std]
#![no_main]

extern crate alloc;

pub mod builtins;
pub mod cart;
pub mod gfx;
pub mod lua;
pub mod sfx;

use alloc::{
    boxed::Box,
    format,
    string::{String, ToString},
    vec,
    vec::Vec,
};
use cart::{Cartridge, DEFAULT_TEST_JELLY};
use cyberdeck_sdk::{
    abi::{
        APP_FLAG_FAST_TOUCH, APP_FLAG_NEEDS_TICK, APP_FLAG_REALTIME, BLIT_320X200_1TO1,
        BLIT_320X200_PROG_480X280, BLIT_320X200_TURBO_480X280,
    },
    export_app, fs, launch_command, path, sleep_ms, time_us, AppAction, CyberdeckApp, HostContext,
    MenuItem, MenuRole,
};
use gfx::{Gfx, ResMode, PHYS_H, PHYS_W};
use lua::{CartData, Env, InputState, RuntimeStats, Vm};
use sfx::SfxEngine;

const LCD_WIDTH: u16 = 480;
const WORKSPACE_Y: u16 = 18;
const WORKSPACE_H: u16 = 284;
const DEFAULT_CART_PATH: &str = "/sdcard/user/test.jelly";

const MENU_ID_RESUME: u16 = 1;
const MENU_ID_VIM: u16 = 2;
const MENU_ID_PAINT: u16 = 3;
const MENU_ID_MAP: u16 = 4;
const MENU_ID_SFX: u16 = 5;
const MENU_ID_SCALE: u16 = 6;
const MENU_ID_RESTART: u16 = 7;
const MENU_ID_EXIT: u16 = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Run,
    RuntimeError,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlitScale {
    Prog480x280,
    Turbo480x280,
    Native320x200,
}

impl BlitScale {
    fn next(self) -> Self {
        match self {
            Self::Prog480x280 => Self::Turbo480x280,
            Self::Turbo480x280 => Self::Native320x200,
            Self::Native320x200 => Self::Prog480x280,
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::Prog480x280 => "480x280 HQ",
            Self::Turbo480x280 => "480x280 Turbo",
            Self::Native320x200 => "320x200 1:1",
        }
    }
}

pub struct JellyApp {
    cart_path: String,
    cart: Cartridge,
    loaded_hash: u64,
    first_render: bool,
    resuming_from_menu: bool,
    paused: bool,

    mode: AppMode,
    blit_scale: BlitScale,

    // Lua runtime
    vm: Option<Vm>,
    use_60fps: bool,
    gfx: Box<Gfx>,
    sfx: Box<SfxEngine>,
    input: Box<InputState>,
    stats: RuntimeStats,
    cartdata: Box<CartData>,
    held_hid: Box<[bool]>,
    error_msg: String,

    // Frame pacing & DMA state
    next_frame_us: i64,
    fps_window_start_us: i64,
    fps_frames_in_window: u32,
    strip_hashes: Vec<u32>,
    frame_parity: u8,
    needs_border_clear: bool,
}

impl JellyApp {
    #[inline(never)]
    fn from_cli(ctx: &mut HostContext<'_>, raw_arg: &str) -> Self {
        let _ = ctx.set_spi_mhz(60);
        let requested_path = parse_cli_cart_path(raw_arg);
        let cart_path = resolve_and_seed_cart_path(requested_path.as_deref());

        let (cart, loaded_hash) = match fs::read(&cart_path) {
            Ok(bytes) => {
                let h = fnv1a_64(&bytes);
                let txt = String::from_utf8_lossy(&bytes);
                (Cartridge::parse(&txt), h)
            }
            Err(_) => (Cartridge::from_demo(), fnv1a_64(DEFAULT_TEST_JELLY.as_bytes())),
        };

        let now = time_us();
        let mut sfx = Box::new(SfxEngine::new());
        sfx.rebuild_from_cart(&cart);

        let mut app = Self {
            cart_path,
            cart,
            loaded_hash,
            first_render: true,
            resuming_from_menu: false,
            paused: false,
            mode: AppMode::Run,
            blit_scale: BlitScale::Prog480x280,
            vm: None,
            use_60fps: true,
            gfx: Box::new(Gfx::new()),
            sfx,
            input: Box::new(InputState::new()),
            stats: RuntimeStats {
                start_us: now,
                actual_fps: 60,
                target_fps: 60,
                last_cpu_ratio: 0.0,
            },
            cartdata: Box::new(CartData::new()),
            held_hid: vec![false; 256].into_boxed_slice(),
            error_msg: String::new(),
            next_frame_us: now,
            fps_window_start_us: now,
            fps_frames_in_window: 0,
            strip_hashes: vec![0u32; 70],
            frame_parity: 0,
            needs_border_clear: true,
        };

        app.start_cart_run();
        app
    }

    #[inline(never)]
    fn reload_from_disk_and_run(&mut self) {
        if let Ok(bytes) = fs::read(&self.cart_path) {
            self.loaded_hash = fnv1a_64(&bytes);
            let txt = String::from_utf8_lossy(&bytes);
            self.cart = Cartridge::parse(&txt);
        }
        self.start_cart_run();
    }

    /// Checks if `.jelly` file on SD card changed while another tab (`vim` / `paint`) was active.
    #[inline(never)]
    fn check_disk_modified_and_reload(&mut self) -> bool {
        let Ok(bytes) = fs::read(&self.cart_path) else {
            return false;
        };
        let new_hash = fnv1a_64(&bytes);
        if new_hash == self.loaded_hash {
            return false;
        }
        self.loaded_hash = new_hash;
        let txt = String::from_utf8_lossy(&bytes);
        self.cart = Cartridge::parse(&txt);
        self.start_cart_run();
        true
    }

    #[inline(never)]
    fn start_cart_run(&mut self) {
        self.cartdata.reset();
        self.sfx.rebuild_from_cart(&self.cart);
        self.gfx.reset_runtime_state();
        self.input.clear_all();
        self.held_hid.fill(false);
        self.paused = false;
        self.error_msg.clear();

        let now = time_us();
        self.stats.start_us = now;
        self.stats.last_cpu_ratio = 0.0;

        let mut vm = Vm::new();
        vm.rng_seed((now as u32) ^ 0x9E37_79B9);

        let code_copy = self.cart.code.clone();
        let init_res = {
            let mut env = Env {
                cart: &mut self.cart,
                gfx: &mut self.gfx,
                sfx: &mut self.sfx,
                input: &self.input,
                stats: &self.stats,
                cartdata: &mut self.cartdata,
            };
            vm.compile_and_exec(&code_copy, &mut env)
                .and_then(|()| vm.call_hook("_init", &mut env).map(|_| ()))
        };

        match init_res {
            Ok(()) => {
                let has_u60 = vm.has_global_fn("_update60");
                let has_u30 = vm.has_global_fn("_update");
                self.use_60fps = has_u60 || !has_u30;
                let tfps = if self.use_60fps { 60 } else { 30 };
                self.stats.target_fps = tfps;
                self.stats.actual_fps = tfps;
                self.vm = Some(vm);
                self.mode = AppMode::Run;
                let t2 = time_us();
                self.next_frame_us = t2;
                self.fps_window_start_us = t2;
                self.fps_frames_in_window = 0;
                self.strip_hashes.fill(0);
            }
            Err(err) => {
                self.enter_runtime_error(err);
            }
        }
    }

    fn open_pause_menu(&mut self, ctx: &HostContext<'_>) {
        self.cartdata.flush();
        self.sfx.stop_all();
        self.held_hid.fill(false);
        self.input.clear_all();
        self.paused = true;

        let title = format!("JELLY // {}", path::file_name(&self.cart_path));
        let scale_hint = self.blit_scale.short_label();
        if self.mode == AppMode::Run {
            let items = [
                MenuItem::new(MENU_ID_RESUME, "Resume").hint("Esc").role(MenuRole::Success),
                MenuItem::new(MENU_ID_VIM, "Edit Code").hint("Vim").role(MenuRole::Info),
                MenuItem::new(MENU_ID_PAINT, "Edit GFX").hint("Paint").role(MenuRole::Info),
                MenuItem::new(MENU_ID_MAP, "Edit Map").hint("Soon").disabled(),
                MenuItem::new(MENU_ID_SFX, "Edit SFX").hint("Soon").disabled(),
                MenuItem::new(MENU_ID_SCALE, "Video Scale").hint(scale_hint),
                MenuItem::new(MENU_ID_RESTART, "Restart").role(MenuRole::Warning),
                MenuItem::new(MENU_ID_EXIT, "Exit").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        } else {
            let items = [
                MenuItem::new(MENU_ID_VIM, "Edit Code").hint("Vim").role(MenuRole::Info),
                MenuItem::new(MENU_ID_PAINT, "Edit GFX").hint("Paint").role(MenuRole::Info),
                MenuItem::new(MENU_ID_RESTART, "Reload & Restart").role(MenuRole::Warning),
                MenuItem::new(MENU_ID_EXIT, "Exit").role(MenuRole::Error),
            ];
            let _ = ctx.open_menu(&title, &items, 0);
        }
    }

    fn enter_runtime_error(&mut self, err: String) {
        self.cartdata.flush();
        self.sfx.stop_all();
        self.vm = None;
        self.paused = false;
        self.error_msg = err;
        self.mode = AppMode::RuntimeError;
        self.gfx.reset_pal();
        self.strip_hashes.fill(0);
    }

    fn sample_raw_btn_mask(&self) -> u8 {
        let mut m = 0u8;
        if self.held_hid[0x50] || self.held_hid[0x04] {
            m |= 1 << 0;
        }
        if self.held_hid[0x4F] || self.held_hid[0x07] {
            m |= 1 << 1;
        }
        if self.held_hid[0x52] || self.held_hid[0x1A] {
            m |= 1 << 2;
        }
        if self.held_hid[0x51] || self.held_hid[0x16] {
            m |= 1 << 3;
        }
        if self.held_hid[0x1D] || self.held_hid[0x06] || self.held_hid[0x0D] || self.held_hid[0x2C]
        {
            m |= 1 << 4;
        }
        if self.held_hid[0x1B] || self.held_hid[0x19] || self.held_hid[0x0E] || self.held_hid[0x28]
        {
            m |= 1 << 5;
        }
        m
    }

    fn map_lcd_to_320x200(&self, px: i32, py: i32) -> (i32, i32) {
        match self.blit_scale {
            BlitScale::Prog480x280 | BlitScale::Turbo480x280 => {
                let vy0 = (WORKSPACE_Y + (WORKSPACE_H - 280) / 2) as i32;
                let lx = (px * (PHYS_W as i32)) / (LCD_WIDTH as i32);
                let ly = ((py - vy0) * (PHYS_H as i32)) / 280;
                (lx.clamp(0, PHYS_W as i32 - 1), ly.clamp(0, PHYS_H as i32 - 1))
            }
            BlitScale::Native320x200 => {
                let vx0 = ((LCD_WIDTH - (PHYS_W as u16)) / 2) as i32;
                let vy0 = (WORKSPACE_Y + (WORKSPACE_H - (PHYS_H as u16)) / 2) as i32;
                (
                    (px - vx0).clamp(0, PHYS_W as i32 - 1),
                    (py - vy0).clamp(0, PHYS_H as i32 - 1),
                )
            }
        }
    }

    fn map_lcd_to_virtual(&self, px: i32, py: i32) -> (i32, i32) {
        let (x320, y200) = self.map_lcd_to_320x200(px, py);
        match self.gfx.res_mode {
            ResMode::Wide160x100 => (x320 / 2, y200 / 2),
            ResMode::HiRes320x200 => (x320, y200),
            ResMode::Pico128x128 => {
                let vx = (((x320 - 64) * 2) / 3).clamp(0, 127);
                let vy = (((y200 - 4) * 2) / 3).clamp(0, 127);
                (vx, vy)
            }
        }
    }

    fn blit_fb320(&mut self, ctx: &mut HostContext<'_>) {
        if self.needs_border_clear {
            let bg = ctx.ui_config().theme.bg;
            ctx.fill_rect(0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H, bg);
            self.needs_border_clear = false;
            self.strip_hashes.fill(0);
        }
        if self.gfx.pal_dirty {
            self.strip_hashes.fill(0);
            self.gfx.pal_dirty = false;
        }
        self.frame_parity ^= 1;
        let (mode, x0, y0) = match self.blit_scale {
            BlitScale::Prog480x280 => (
                BLIT_320X200_PROG_480X280,
                0,
                WORKSPACE_Y + (WORKSPACE_H - 280) / 2,
            ),
            BlitScale::Turbo480x280 => (
                BLIT_320X200_TURBO_480X280,
                0,
                WORKSPACE_Y + (WORKSPACE_H - 280) / 2,
            ),
            BlitScale::Native320x200 => (
                BLIT_320X200_1TO1,
                (LCD_WIDTH - (PHYS_W as u16)) / 2,
                WORKSPACE_Y + (WORKSPACE_H - (PHYS_H as u16)) / 2,
            ),
        };
        let _ = ctx.blit_indexed_320x200(
            mode,
            x0,
            y0,
            &self.gfx.fb320,
            &self.gfx.dma_pal,
            &mut self.strip_hashes,
            self.frame_parity,
        );
    }

    #[inline(never)]
    fn tick_run(&mut self, ctx: &mut HostContext<'_>) {
        if self.paused {
            sleep_ms(16);
            return;
        }

        let interval_us: i64 = if self.use_60fps { 16_667 } else { 33_333 };
        let now = time_us();
        if now < self.next_frame_us {
            let rem_us = self.next_frame_us - now;
            if rem_us > 2_200 {
                sleep_ms(((rem_us - 1_200) / 1_000) as u32);
            }
            return;
        }

        if now - self.next_frame_us > interval_us * 2 {
            self.next_frame_us = now + interval_us;
        } else {
            self.next_frame_us += interval_us;
        }

        let raw_btns = self.sample_raw_btn_mask();
        self.input.step_frame(raw_btns);

        let step_t0 = time_us();
        let step_res = if let Some(mut vm) = self.vm.take() {
            let res = {
                let mut env = Env {
                    cart: &mut self.cart,
                    gfx: &mut self.gfx,
                    sfx: &mut self.sfx,
                    input: &self.input,
                    stats: &self.stats,
                    cartdata: &mut self.cartdata,
                };
                let upd = if self.use_60fps {
                    vm.call_hook("_update60", &mut env)
                } else {
                    vm.call_hook("_update", &mut env)
                };
                upd.and_then(|_| vm.call_hook("_draw", &mut env))
            };
            self.vm = Some(vm);
            res
        } else {
            Ok(false)
        };

        self.input.end_frame();

        match step_res {
            Ok(_) => {
                let lua_us = (time_us() - step_t0).max(1);
                self.stats.last_cpu_ratio = (lua_us as f32) / (interval_us as f32);

                self.gfx.present_to_320x200();
                self.blit_fb320(ctx);

                self.fps_frames_in_window += 1;
                let t_end = time_us();
                let win_us = t_end - self.fps_window_start_us;
                if win_us >= 500_000 {
                    let fps = ((self.fps_frames_in_window as i64) * 1_000_000 + win_us / 2)
                        / win_us.max(1);
                    self.stats.actual_fps = (fps as u32).min(self.stats.target_fps);
                    self.fps_window_start_us = t_end;
                    self.fps_frames_in_window = 0;
                    if self.cartdata.dirty {
                        self.cartdata.flush();
                    }
                }
            }
            Err(err) => {
                self.enter_runtime_error(err);
                self.draw_runtime_error_screen(ctx);
            }
        }
    }

    #[inline(never)]
    fn draw_runtime_error_screen(&self, ctx: &mut HostContext<'_>) {
        let _ = ctx.set_spi_mhz(20);
        let ui = ctx.ui_config();
        ctx.fill_rect(0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H, ui.theme.bg);

        let cols = (ui.term_cols as usize).max(20);
        let rows = (ui.term_rows as usize).max(6);
        let row_h = ui.term_row_h.max(10);
        let y_base = WORKSPACE_Y + 2;
        let row_w = LCD_WIDTH - 8;

        let hdr = format!(
            "\x1b[30;41m JELLY ERROR \x1b[37;100m {} \x1b[0m",
            path::file_name(&self.cart_path)
        );
        ctx.draw_styled_row(4, y_base, row_w, row_h, &hdr, ui.theme.fg, ui.theme.bg);

        let mut cur_row = 2usize;
        for raw_line in self.error_msg.lines() {
            let chars: Vec<char> = raw_line.chars().collect();
            for chunk in chars.chunks(cols.saturating_sub(2).max(16)) {
                if cur_row + 2 >= rows {
                    break;
                }
                let s: String = chunk.iter().collect();
                let styled = format!("\x1b[31m {}\x1b[0m", s);
                ctx.draw_styled_row(
                    4,
                    y_base + (cur_row as u16) * row_h,
                    row_w,
                    row_h,
                    &styled,
                    ui.theme.fg,
                    ui.theme.bg,
                );
                cur_row += 1;
            }
        }

        let footer_row = rows.saturating_sub(1);
        let ftr = "\x1b[36m [Enter/E] Edit in Vim   [R] Reload   [Esc] Menu\x1b[0m";
        ctx.draw_styled_row(
            4,
            y_base + (footer_row as u16) * row_h,
            row_w,
            row_h,
            ftr,
            ui.theme.fg,
            ui.theme.surface,
        );
    }
}

impl CyberdeckApp for JellyApp {
    fn new(ctx: &mut HostContext<'_>, arg: &str) -> Self {
        Self::from_cli(ctx, arg)
    }

    fn tab_title(&self) -> String {
        let fname = path::file_name(&self.cart_path);
        if self.paused {
            format!("jelly:{} [||]", fname)
        } else {
            format!("jelly:{}", fname)
        }
    }

    fn flags(&self) -> u32 {
        match self.mode {
            AppMode::Run if !self.paused => {
                APP_FLAG_NEEDS_TICK | APP_FLAG_REALTIME | APP_FLAG_FAST_TOUCH
            }
            _ => APP_FLAG_NEEDS_TICK | APP_FLAG_FAST_TOUCH,
        }
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.needs_border_clear = true;
        self.strip_hashes.fill(0);

        if self.first_render {
            self.first_render = false;
            let _ = ctx.set_spi_mhz(60);
            match self.mode {
                AppMode::Run => self.tick_run(ctx),
                AppMode::RuntimeError => self.draw_runtime_error_screen(ctx),
            }
            return;
        }

        if self.resuming_from_menu {
            self.resuming_from_menu = false;
            match self.mode {
                AppMode::Run => {
                    let _ = ctx.set_spi_mhz(60);
                    self.gfx.present_to_320x200();
                    self.blit_fb320(ctx);
                    self.next_frame_us = time_us();
                }
                AppMode::RuntimeError => self.draw_runtime_error_screen(ctx),
            }
            return;
        }

        // Returning to Jelly tab from another tab (`vim`, `paint`, terminal):
        // - If `.jelly` file changed on SD card -> auto-restart immediately at 60 FPS!
        // - Otherwise -> render last frame and open the System Context Menu!
        let changed = self.check_disk_modified_and_reload();
        match self.mode {
            AppMode::Run => {
                let _ = ctx.set_spi_mhz(60);
                if changed {
                    self.tick_run(ctx);
                } else {
                    self.gfx.present_to_320x200();
                    self.blit_fb320(ctx);
                    self.open_pause_menu(ctx);
                }
            }
            AppMode::RuntimeError => {
                self.draw_runtime_error_screen(ctx);
            }
        }
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        match self.mode {
            AppMode::Run => self.tick_run(ctx),
            AppMode::RuntimeError => sleep_ms(16),
        }
        AppAction::None
    }

    fn on_touch(
        &mut self,
        ctx: &mut HostContext<'_>,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        if py < (WORKSPACE_Y as i32) || py >= ((WORKSPACE_Y + WORKSPACE_H) as i32) {
            self.input.touch_pressed = false;
            return AppAction::None;
        }

        match self.mode {
            AppMode::Run => {
                self.input.touch_pressed = pressed;
                if just_pressed {
                    self.input.touch_just_pressed = true;
                }
                if pressed {
                    let (vx, vy) = self.map_lcd_to_virtual(px, py);
                    self.input.touch_vx = vx;
                    self.input.touch_vy = vy;
                }
                AppAction::None
            }
            AppMode::RuntimeError => {
                if just_pressed {
                    self.open_pause_menu(ctx);
                }
                AppAction::None
            }
        }
    }

    fn on_key(
        &mut self,
        ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        modifiers: u8,
    ) -> AppAction {
        let kc = keycode as usize;
        if event_type == 4 {
            self.held_hid[kc] = false;
            if (ascii as usize) < self.input.keys_down.len() && ascii != 0 {
                self.input.keys_down[ascii.to_ascii_lowercase() as usize] = false;
            }
            match keycode {
                0x50 => self.input.nav_down[0] = false,
                0x4F => self.input.nav_down[1] = false,
                0x52 => self.input.nav_down[2] = false,
                0x51 => self.input.nav_down[3] = false,
                0x2B => self.input.nav_down[7] = false,
                _ => {}
            }
            self.input.nav_down[4] = (modifiers & 0x22) != 0;
            self.input.nav_down[5] = (modifiers & 0x11) != 0;
            self.input.nav_down[6] = (modifiers & 0x44) != 0;
            return AppAction::None;
        }
        if event_type != 3 {
            return AppAction::None;
        }

        match self.mode {
            AppMode::Run => {
                let ctrl = (modifiers & 0x11) != 0;
                if keycode == 0x29 || ascii == 0x1B {
                    self.open_pause_menu(ctx);
                    return AppAction::None;
                }
                if ctrl && (ascii == 18 || ascii.eq_ignore_ascii_case(&b'r')) {
                    self.reload_from_disk_and_run();
                    return AppAction::None;
                }

                self.held_hid[kc] = true;
                if (ascii as usize) < self.input.keys_down.len() && ascii != 0 {
                    let li = ascii.to_ascii_lowercase() as usize;
                    self.input.keys_down[li] = true;
                    self.input.keys_pressed[li] = true;
                }
                match keycode {
                    0x50 => {
                        self.input.nav_down[0] = true;
                        self.input.nav_pressed[0] = true;
                    }
                    0x4F => {
                        self.input.nav_down[1] = true;
                        self.input.nav_pressed[1] = true;
                    }
                    0x52 => {
                        self.input.nav_down[2] = true;
                        self.input.nav_pressed[2] = true;
                    }
                    0x51 => {
                        self.input.nav_down[3] = true;
                        self.input.nav_pressed[3] = true;
                    }
                    0x2B => {
                        self.input.nav_down[7] = true;
                        self.input.nav_pressed[7] = true;
                    }
                    _ => {}
                }
                self.input.nav_down[4] = (modifiers & 0x22) != 0;
                self.input.nav_down[5] = (modifiers & 0x11) != 0;
                self.input.nav_down[6] = (modifiers & 0x44) != 0;
                AppAction::None
            }
            AppMode::RuntimeError => {
                if keycode == 0x29 || ascii == 0x1B {
                    self.open_pause_menu(ctx);
                } else if keycode == 0x28 || matches!(ascii.to_ascii_lowercase(), b'\n' | b'\r' | b'e')
                {
                    let cmd = format!("vim {}", self.cart_path);
                    let _ = launch_command(&cmd);
                } else if ascii.eq_ignore_ascii_case(&b'g') {
                    let cmd = format!("paint {}", self.cart_path);
                    let _ = launch_command(&cmd);
                } else if ascii.eq_ignore_ascii_case(&b'r') {
                    self.reload_from_disk_and_run();
                    if self.mode == AppMode::Run {
                        let _ = ctx.set_spi_mhz(60);
                    } else {
                        self.draw_runtime_error_screen(ctx);
                    }
                } else if ascii.eq_ignore_ascii_case(&b'q') {
                    return AppAction::Close;
                }
                AppAction::None
            }
        }
    }

    fn on_menu_select(&mut self, ctx: &mut HostContext<'_>, selected_id: Option<u16>) -> AppAction {
        match selected_id {
            None | Some(MENU_ID_RESUME) => {
                self.paused = false;
                self.resuming_from_menu = true;
                self.held_hid.fill(false);
                self.input.clear_all();
                AppAction::None
            }
            Some(MENU_ID_VIM) => {
                self.cartdata.flush();
                self.sfx.stop_all();
                let cmd = format!("vim {}", self.cart_path);
                let _ = launch_command(&cmd);
                AppAction::None
            }
            Some(MENU_ID_PAINT) => {
                self.cartdata.flush();
                self.sfx.stop_all();
                let cmd = format!("paint {}", self.cart_path);
                let _ = launch_command(&cmd);
                AppAction::None
            }
            Some(MENU_ID_SCALE) => {
                self.blit_scale = self.blit_scale.next();
                self.needs_border_clear = true;
                self.resuming_from_menu = true;
                self.open_pause_menu(ctx);
                AppAction::None
            }
            Some(MENU_ID_RESTART) => {
                self.reload_from_disk_and_run();
                self.resuming_from_menu = true;
                AppAction::None
            }
            Some(MENU_ID_EXIT) => {
                self.cartdata.flush();
                self.sfx.stop_all();
                AppAction::Close
            }
            _ => AppAction::None,
        }
    }
}

export_app!(JellyApp);

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn parse_cli_cart_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.is_empty() {
        return None;
    }
    let first_low = parts[0].to_ascii_lowercase();
    if matches!(first_low.as_str(), "run" | "-r" | "--run" | "play" | "open") {
        if parts.len() > 1 {
            Some(parts[1..].join(" "))
        } else {
            None
        }
    } else {
        Some(trimmed.to_string())
    }
}

fn resolve_and_seed_cart_path(requested: Option<&str>) -> String {
    fs::ensure_sd();
    let _ = fs::create_dir_all("/sdcard/user");
    if !fs::exists(DEFAULT_CART_PATH) {
        let _ = fs::write(DEFAULT_CART_PATH, DEFAULT_TEST_JELLY.as_bytes());
    }

    let Some(raw) = requested else {
        return String::from(DEFAULT_CART_PATH);
    };
    let t = raw.trim().trim_matches(['"', '\'']);
    if t.is_empty() {
        return String::from(DEFAULT_CART_PATH);
    }

    let mut base = if t.starts_with("/sdcard/") {
        t.to_string()
    } else if t.starts_with('/') {
        format!("/sdcard{}", t)
    } else {
        format!("/sdcard/user/{}", t)
    };

    if fs::exists(&base) {
        return base;
    }

    if path::extension(&base).is_empty() {
        let with_ext = format!("{}.jelly", base);
        if fs::exists(&with_ext) {
            return with_ext;
        }
    }

    if let Some(rest) = base.strip_prefix("/sdcard/") {
        if !rest.contains('/') {
            let in_user = format!("/sdcard/user/{}", rest);
            if fs::exists(&in_user) {
                return in_user;
            }
            if path::extension(&in_user).is_empty() {
                let in_user_ext = format!("{}.jelly", in_user);
                if fs::exists(&in_user_ext) {
                    return in_user_ext;
                }
            }
            base = if path::extension(&in_user).is_empty() {
                format!("{}.jelly", in_user)
            } else {
                in_user
            };
            return base;
        }
    }

    if path::extension(&base).is_empty() {
        base.push_str(".jelly");
    }
    base
}
