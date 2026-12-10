mod config;
mod elf_loader;
mod font_engine;
mod http_client;
mod icons;
mod lazybox;
mod modbay;
mod wallpaper;

use anyhow::Result;
use core::ffi::c_void;
use cyberdeck_abi::{
    MENU_ROLE_ERROR, MENU_ROLE_INFO, MENU_ROLE_MUTED, MENU_ROLE_SUCCESS, MENU_ROLE_WARNING,
};
use embedded_graphics::{
    pixelcolor::{Rgb666, RgbColor},
    prelude::*,
    primitives::{PrimitiveStyleBuilder, Rectangle},
};
use esp_idf_sys as sys;
use font_engine::SystemFont;
use std::{
    ptr,
    sync::atomic::{AtomicBool, AtomicI32, Ordering},
    thread,
    time::Duration,
};

// Розпіновка правого ряду Waveshare ESP32-P4-Pico
const PIN_SCLK: i32 = 20;
const PIN_MOSI: i32 = 21;
const PIN_DC: i32 = 22;
const PIN_CS: i32 = 23;
const PIN_RST: i32 = 26;
const PIN_BL: i32 = 27;

// Резистивний тачскрін XPT2046 (окрема шина SPI)
const PIN_TCK: i32 = 33;
const PIN_TCS: i32 = 46;
const PIN_TDI: i32 = 24;
const PIN_TDO: i32 = 25;
const PIN_PEN: i32 = 2;

// Моніторинг батареї через дільник 1:2 (2x 100 кОм) на ADC1
const PIN_BAT_ADC: i32 = 16;

// Задні тактові кнопки за замовчуванням (активний LOW на GND із внутрішнім PULLUP):
// GPIO 3 (L4) та GPIO 4 (R4) — вільні піни лівого ряду гребінки ESP32-P4-Pico під GPIO 2
const REAR_BTN_DEBOUNCE_US: i64 = 15_000;

#[derive(Clone, Copy, Default)]
struct RearBtnSlot {
    configured_pin: i8,
    raw_pressed: bool,
    stable_pressed: bool,
    last_edge_us: i64,
    latched_binding: Option<config::KeyBinding>,
}

struct RearButtons {
    slots: [RearBtnSlot; 2],
}

impl RearButtons {
    fn new(cfg: &config::UserConfig) -> Self {
        let mut rb = Self {
            slots: [RearBtnSlot::default(); 2],
        };
        rb.reconfigure(cfg);
        rb
    }

    fn reconfigure(&mut self, cfg: &config::UserConfig) {
        let targets = [(cfg.l4_pin, cfg.l4), (cfg.r4_pin, cfg.r4)];
        let now_us = unsafe { sys::esp_timer_get_time() };
        for (idx, (slot, (pin, binding))) in
            self.slots.iter_mut().zip(targets.into_iter()).enumerate()
        {
            let dup = idx == 1 && pin == cfg.l4_pin;
            let valid = !dup && binding.is_some() && config::is_safe_rear_btn_pin(pin as i32);
            let target_pin = if valid { pin } else { -1 };
            if slot.configured_pin != target_pin {
                if config::is_safe_rear_btn_pin(slot.configured_pin as i32) {
                    unsafe {
                        let _ = sys::gpio_reset_pin(slot.configured_pin as _);
                    }
                }
                slot.configured_pin = target_pin;
                slot.raw_pressed = false;
                slot.stable_pressed = false;
                slot.last_edge_us = now_us;
                slot.latched_binding = None;

                if target_pin >= 0 {
                    unsafe {
                        let mut in_conf: sys::gpio_config_t = std::mem::zeroed();
                        in_conf.pin_bit_mask = 1u64 << (target_pin as u32);
                        in_conf.mode = sys::gpio_mode_t_GPIO_MODE_INPUT;
                        in_conf.pull_up_en = sys::gpio_pullup_t_GPIO_PULLUP_ENABLE;
                        in_conf.pull_down_en = sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE;
                        in_conf.intr_type = sys::gpio_int_type_t_GPIO_INTR_DISABLE;
                        let _ = sys::gpio_config(&in_conf);
                    }
                }
            }
        }
    }

    fn poll(&mut self, cfg: &config::UserConfig, out_evt: &mut UsbKbdEvent) -> bool {
        let bindings = [cfg.l4, cfg.r4];
        let now_us = unsafe { sys::esp_timer_get_time() };

        for i in 0..2 {
            let slot = &mut self.slots[i];
            if slot.configured_pin < 0 {
                continue;
            }
            let Some(active_bind) = bindings[i] else {
                continue;
            };
            let is_low = unsafe { sys::gpio_get_level(slot.configured_pin as _) == 0 };
            if is_low != slot.raw_pressed {
                slot.raw_pressed = is_low;
                slot.last_edge_us = now_us;
            }
            if slot.raw_pressed != slot.stable_pressed
                && (now_us - slot.last_edge_us) >= REAR_BTN_DEBOUNCE_US
            {
                slot.stable_pressed = slot.raw_pressed;
                if slot.stable_pressed {
                    slot.latched_binding = Some(active_bind);
                    *out_evt = UsbKbdEvent {
                        event_type: 3, // Key Down
                        ascii: active_bind.ascii,
                        keycode: active_bind.keycode,
                        modifiers: active_bind.modifiers,
                    };
                    return true;
                } else if let Some(prev) = slot.latched_binding.take() {
                    *out_evt = UsbKbdEvent {
                        event_type: 4, // Key Up
                        ascii: prev.ascii,
                        keycode: prev.keycode,
                        modifiers: prev.modifiers,
                    };
                    return true;
                }
            }
        }
        false
    }
}

pub(crate) const LCD_WIDTH: u16 = 480;
pub(crate) const LCD_HEIGHT: u16 = 320;
pub(crate) const BAR_HEIGHT: u16 = 18;
pub(crate) const WORKSPACE_Y: u16 = BAR_HEIGHT;
pub(crate) const WORKSPACE_H: u16 = LCD_HEIGHT - BAR_HEIGHT * 2; // 284 px
pub(crate) const BOTTOM_BAR_Y: u16 = LCD_HEIGHT - BAR_HEIGHT; // 302
pub(crate) const CHUNK_PIXELS: usize = (LCD_WIDTH as usize) * 24; // Буфер DMA до 24 рядків (34.56 КБ)
const CHUNK_BYTES: usize = CHUNK_PIXELS * 3;
const MAX_SPI_TX_BYTES: usize = (LCD_WIDTH as usize) * 20 * 3; // 28800 B (< 32767 B HW limit, кратне 64 і 3)

pub(crate) struct Ili9488 {
    spi: sys::spi_device_handle_t,
    pub(crate) dma_buf: *mut u8,
    spi_mhz: u32,
}

impl Ili9488 {
    fn new() -> Result<Self> {
        unsafe {
            for pin in [PIN_DC, PIN_RST, PIN_TCS] {
                sys::esp!(sys::gpio_reset_pin(pin as _))?;
                sys::esp!(sys::gpio_set_direction(
                    pin as _,
                    sys::gpio_mode_t_GPIO_MODE_OUTPUT,
                ))?;
            }
            sys::esp!(sys::gpio_set_level(PIN_TCS as _, 1))?;

            let mut buscfg: sys::spi_bus_config_t = std::mem::zeroed();
            buscfg.__bindgen_anon_1.mosi_io_num = PIN_MOSI;
            buscfg.__bindgen_anon_2.miso_io_num = -1; // SDO дисплея не підключаємо
            buscfg.sclk_io_num = PIN_SCLK;
            buscfg.__bindgen_anon_3.quadwp_io_num = -1;
            buscfg.__bindgen_anon_4.quadhd_io_num = -1;
            buscfg.data4_io_num = -1;
            buscfg.data5_io_num = -1;
            buscfg.data6_io_num = -1;
            buscfg.data7_io_num = -1;
            buscfg.max_transfer_sz = MAX_SPI_TX_BYTES as i32;

            sys::esp!(sys::spi_bus_initialize(
                sys::spi_host_device_t_SPI3_HOST,
                &buscfg,
                sys::spi_common_dma_t_SPI_DMA_CH_AUTO as _,
            ))?;

            let mut devcfg: sys::spi_device_interface_config_t = std::mem::zeroed();
            devcfg.clock_speed_hz = 20_000_000; // 20 МГц для старту на дротах
            devcfg.mode = 0;
            devcfg.spics_io_num = PIN_CS;
            devcfg.queue_size = 7;

            let mut spi: sys::spi_device_handle_t = ptr::null_mut();
            sys::esp!(sys::spi_bus_add_device(
                sys::spi_host_device_t_SPI3_HOST,
                &devcfg,
                &mut spi,
            ))?;

            let dma_buf = sys::heap_caps_malloc(CHUNK_BYTES, sys::MALLOC_CAP_DMA as _) as *mut u8;
            anyhow::ensure!(!dma_buf.is_null(), "Не вдалося виділити DMA буфер");

            let mut disp = Self {
                spi,
                dma_buf,
                spi_mhz: 20,
            };
            disp.init_panel()?;
            Ok(disp)
        }
    }

    pub(crate) fn set_spi_mhz(&mut self, target_mhz: u32) -> u32 {
        let clamped_mhz = target_mhz.min(60);
        if self.spi_mhz == clamped_mhz {
            return self.spi_mhz;
        }
        let hz = match clamped_mhz {
            60 => 60_000_000,
            48 => 48_000_000,
            40 => 40_000_000,
            30 => 30_000_000,
            _ => 20_000_000,
        };
        unsafe {
            let _ = sys::spi_bus_remove_device(self.spi);
            for &(try_mhz, try_hz) in &[(clamped_mhz, hz), (40, 40_000_000), (20, 20_000_000)] {
                let mut devcfg: sys::spi_device_interface_config_t = std::mem::zeroed();
                devcfg.clock_speed_hz = try_hz;
                devcfg.mode = 0;
                devcfg.spics_io_num = PIN_CS;
                devcfg.queue_size = 7;
                if try_hz > 20_000_000 {
                    devcfg.clock_source = sys::soc_periph_spi_clk_src_t_SPI_CLK_SRC_SPLL;
                    devcfg.flags = sys::SPI_DEVICE_NO_DUMMY;
                }
                let mut new_spi: sys::spi_device_handle_t = ptr::null_mut();
                if sys::spi_bus_add_device(sys::spi_host_device_t_SPI3_HOST, &devcfg, &mut new_spi)
                    == sys::ESP_OK
                    && !new_spi.is_null()
                {
                    self.spi = new_spi;
                    self.spi_mhz = try_mhz;
                    return try_mhz;
                }
            }
        }
        self.spi_mhz
    }

    fn send_cmd(&mut self, cmd: u8) -> std::result::Result<(), sys::EspError> {
        unsafe {
            sys::esp!(sys::gpio_set_level(PIN_DC as _, 0))?;
            let mut t: sys::spi_transaction_t = std::mem::zeroed();
            t.length = 8;
            t.__bindgen_anon_1.tx_buffer = &cmd as *const u8 as *const c_void;
            sys::esp!(sys::spi_device_polling_transmit(self.spi, &mut t))
        }
    }

    pub(crate) fn send_data(&mut self, data: &[u8]) -> std::result::Result<(), sys::EspError> {
        if data.is_empty() {
            return Ok(());
        }
        unsafe {
            sys::esp!(sys::gpio_set_level(PIN_DC as _, 1))?;
            for chunk in data.chunks(MAX_SPI_TX_BYTES) {
                let mut t: sys::spi_transaction_t = std::mem::zeroed();
                t.length = chunk.len() * 8;
                t.__bindgen_anon_1.tx_buffer = chunk.as_ptr() as *const c_void;
                sys::esp!(sys::spi_device_polling_transmit(self.spi, &mut t))?;
            }
            Ok(())
        }
    }

    fn init_panel(&mut self) -> std::result::Result<(), sys::EspError> {
        unsafe {
            sys::esp!(sys::gpio_set_level(PIN_RST as _, 0))?;
            thread::sleep(Duration::from_millis(100));
            sys::esp!(sys::gpio_set_level(PIN_RST as _, 1))?;
            thread::sleep(Duration::from_millis(150));
        }

        self.send_cmd(0x01)?; // Software Reset
        thread::sleep(Duration::from_millis(150));

        // Positive & Negative Gamma Control
        self.send_cmd(0xE0)?;
        self.send_data(&[
            0x00, 0x03, 0x09, 0x08, 0x16, 0x0A, 0x3F, 0x78, 0x4C, 0x09, 0x0A, 0x08, 0x16, 0x1A,
            0x0F,
        ])?;
        self.send_cmd(0xE1)?;
        self.send_data(&[
            0x00, 0x16, 0x19, 0x03, 0x0F, 0x05, 0x32, 0x45, 0x46, 0x04, 0x0E, 0x0D, 0x35, 0x37,
            0x0F,
        ])?;

        // Power Control 1 & 2, VCOM Control
        self.send_cmd(0xC0)?;
        self.send_data(&[0x17, 0x15])?;
        self.send_cmd(0xC1)?;
        self.send_data(&[0x41])?;
        self.send_cmd(0xC5)?;
        self.send_data(&[0x00, 0x12, 0x80])?;

        // Landscape 480x320, BGR (якщо дзеркально — спробуй 0xE8 або 0x48)
        self.send_cmd(0x36)?;
        self.send_data(&[0x28])?;

        // ILI9488 по SPI вимагає 18-bit RGB666 (0x66)
        self.send_cmd(0x3A)?;
        self.send_data(&[0x66])?;

        // Interface Mode, Frame Rate (~60Hz), 2-dot Display Inversion, Display Function, Pump Ratio
        self.send_cmd(0xB0)?;
        self.send_data(&[0x00])?;
        self.send_cmd(0xB1)?;
        self.send_data(&[0xA0])?;
        self.send_cmd(0xB4)?;
        self.send_data(&[0x02])?;
        self.send_cmd(0xB6)?;
        self.send_data(&[0x02, 0x02, 0x3B])?;
        self.send_cmd(0xB7)?;
        self.send_data(&[0xC6])?;
        self.send_cmd(0xF7)?;
        self.send_data(&[0xA9, 0x51, 0x2C, 0x82])?;

        self.send_cmd(0x11)?; // Sleep Out
        thread::sleep(Duration::from_millis(120));

        self.send_cmd(0x29)?; // Display ON
        thread::sleep(Duration::from_millis(50));
        Ok(())
    }

    pub(crate) fn set_window(&mut self, x0: u16, y0: u16, x1: u16, y1: u16) -> std::result::Result<(), sys::EspError> {
        self.send_cmd(0x2A)?;
        self.send_data(&[(x0 >> 8) as u8, x0 as u8, (x1 >> 8) as u8, x1 as u8])?;
        self.send_cmd(0x2B)?;
        self.send_data(&[(y0 >> 8) as u8, y0 as u8, (y1 >> 8) as u8, y1 as u8])?;
        self.send_cmd(0x2C)
    }

    #[inline]
    pub(crate) fn pack_rgb666(c: Rgb666) -> [u8; 3] {
        [c.r() << 2, c.g() << 2, c.b() << 2]
    }

    /// Atomic horizontal strip render into RAM + single DMA transfer (zero flicker)
    fn draw_canvas_strip<F>(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        bg: Rgb666,
        draw_fn: F,
    ) -> Result<()>
    where
        F: FnOnce(&mut RowCanvas<'_>),
    {
        self.draw_canvas_strip_bg(x, y, width, height, bg, false, draw_fn)
    }

    fn draw_canvas_strip_bg<F>(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        bg: Rgb666,
        use_term_wallpaper: bool,
        draw_fn: F,
    ) -> Result<()>
    where
        F: FnOnce(&mut RowCanvas<'_>),
    {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let total_px = (width as usize) * (height as usize);
        anyhow::ensure!(total_px <= CHUNK_PIXELS, "Strip exceeds DMA chunk");
        let byte_len = total_px * 3;
        let bg_rgb = Self::pack_rgb666(bg);

        unsafe {
            let slice = std::slice::from_raw_parts_mut(self.dma_buf, byte_len);
            if !(use_term_wallpaper && wallpaper::copy_strip(slice, x, y, width, height, true)) {
                for px in slice.chunks_exact_mut(3) {
                    px.copy_from_slice(&bg_rgb);
                }
            }
            let mut canvas = RowCanvas {
                buf: slice,
                width,
                height,
            };
            draw_fn(&mut canvas);

            self.set_window(x, y, x + width - 1, y + height - 1)?;
            let tx_slice = std::slice::from_raw_parts(self.dma_buf, byte_len);
            self.send_data(tx_slice)?;
        }
        Ok(())
    }

    fn blit_term_wallpaper_full(&mut self, fallback_bg: Rgb666) -> Result<()> {
        if !wallpaper::has_wallpaper() {
            self.fill_solid(
                &Rectangle::new(
                    Point::new(0, WORKSPACE_Y as i32),
                    Size::new(LCD_WIDTH as u32, WORKSPACE_H as u32),
                ),
                fallback_bg,
            )?;
            return Ok(());
        }
        let chunk_rows: u16 = 20; // 480 * 20 * 3 = 28,800 B <= MAX_SPI_TX_BYTES
        let mut ry: u16 = 0;
        while ry < WORKSPACE_H {
            let h = (WORKSPACE_H - ry).min(chunk_rows);
            self.draw_canvas_strip_bg(0, WORKSPACE_Y + ry, LCD_WIDTH, h, fallback_bg, true, |_| {})?;
            ry += h;
        }
        Ok(())
    }

    /// Atomic single-row text update with active SystemFont (.ttf/.otf or ProFont)
    #[allow(clippy::too_many_arguments)]
    fn draw_text_row(
        &mut self,
        x: u16,
        y: u16,
        width: u16,
        height: u16,
        font: &SystemFont,
        text: &str,
        fg: Rgb666,
        bg: Rgb666,
        use_term_wallpaper: bool,
    ) -> Result<()> {
        self.draw_canvas_strip_bg(x, y, width, height, bg, use_term_wallpaper, |canvas| {
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                0,
                0,
                canvas.width,
                text,
                fg,
                None,
            );
        })
    }

    #[inline]
    #[optimize(speed)]
    fn hash_strip(bytes: &[u8]) -> u32 {
        let mut h: u32 = 0x811C_9DC5;
        for c in bytes.chunks_exact(4) {
            let w = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            h = (h ^ w).wrapping_mul(0x0100_0193);
        }
        if h == 0 { 1 } else { h }
    }

    /// Ping-pong async DMA blit of `320x200` (`1:1`) with dirty-strip skipping
    #[optimize(speed)]
    pub(crate) fn blit_indexed_1to1_320x200(
        &mut self,
        x0: u16,
        y0: u16,
        fb: &[u8],
        pal: &[[u8; 3]; 256],
        strip_hashes: &mut [u32],
    ) -> Result<()> {
        const W: usize = 320;
        const H: usize = 200;
        const STRIP_ROWS: usize = 10;
        const STRIP_BYTES: usize = W * STRIP_ROWS * 3;
        if fb.len() < W * H {
            return Ok(());
        }

        unsafe {
            let bufs = [self.dma_buf, self.dma_buf.add(CHUNK_BYTES / 2)];
            let mut trans: [sys::spi_transaction_t; 2] = [std::mem::zeroed(); 2];
            let mut in_flight = false;
            let mut next_expected_strip = usize::MAX;
            let mut slot = 0usize;
            let mut tx_err: Option<sys::EspError> = None;

            for strip in 0..(H / STRIP_ROWS) {
                let src_start = strip * STRIP_ROWS * W;
                let src = &fb[src_start..src_start + STRIP_ROWS * W];
                let h = Self::hash_strip(src);
                if strip < strip_hashes.len() && strip_hashes[strip] == h {
                    continue;
                }
                if strip < strip_hashes.len() {
                    strip_hashes[strip] = h;
                }

                let dst = std::slice::from_raw_parts_mut(bufs[slot], STRIP_BYTES);
                for (px_dst, &idx) in dst.chunks_exact_mut(3).zip(src.iter()) {
                    px_dst.copy_from_slice(&pal[idx as usize]);
                }

                if in_flight {
                    let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                    if let Err(e) =
                        sys::esp!(sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX))
                    {
                        tx_err = Some(e);
                        in_flight = false;
                        break;
                    }
                    in_flight = false;
                }

                if strip != next_expected_strip {
                    let sy0 = y0 + (strip * STRIP_ROWS) as u16;
                    if let Err(e) = self.set_window(x0, sy0, x0 + (W as u16) - 1, y0 + (H as u16) - 1) {
                        tx_err = Some(e);
                        break;
                    }
                    if let Err(e) = sys::esp!(sys::gpio_set_level(PIN_DC as _, 1)) {
                        tx_err = Some(e);
                        break;
                    }
                }
                next_expected_strip = strip + 1;

                trans[slot] = std::mem::zeroed();
                trans[slot].length = STRIP_BYTES * 8;
                trans[slot].__bindgen_anon_1.tx_buffer = bufs[slot] as *const c_void;
                match sys::esp!(sys::spi_device_queue_trans(self.spi, &mut trans[slot], u32::MAX)) {
                    Ok(()) => {
                        in_flight = true;
                        slot ^= 1;
                    }
                    Err(e) => {
                        tx_err = Some(e);
                        break;
                    }
                }
            }

            if in_flight {
                let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                let _ = sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX);
            }
            if let Some(e) = tx_err {
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// Full-width `480x200` (`1.5x` X, `1:1` Y) async DMA blit with dirty-strip skipping
    #[optimize(speed)]
    pub(crate) fn blit_indexed_wide_480x200(
        &mut self,
        x0: u16,
        y0: u16,
        fb: &[u8],
        pal: &[[u8; 3]; 256],
        strip_hashes: &mut [u32],
    ) -> Result<()> {
        const SRC_W: usize = 320;
        const SRC_H: usize = 200;
        const DST_W: usize = 480;
        const STRIP_ROWS: usize = 10; // 480 * 10 * 3 = 14400 B <= 17280 B
        const STRIP_BYTES: usize = DST_W * STRIP_ROWS * 3;
        if fb.len() < SRC_W * SRC_H {
            return Ok(());
        }

        unsafe {
            let bufs = [self.dma_buf, self.dma_buf.add(CHUNK_BYTES / 2)];
            let mut trans: [sys::spi_transaction_t; 2] = [std::mem::zeroed(); 2];
            let mut in_flight = false;
            let mut next_expected_strip = usize::MAX;
            let mut slot = 0usize;
            let mut tx_err: Option<sys::EspError> = None;

            for strip in 0..(SRC_H / STRIP_ROWS) {
                let src_start = strip * STRIP_ROWS * SRC_W;
                let src_slice = &fb[src_start..src_start + STRIP_ROWS * SRC_W];
                let h = Self::hash_strip(src_slice);
                if strip < strip_hashes.len() && strip_hashes[strip] == h {
                    continue;
                }
                if strip < strip_hashes.len() {
                    strip_hashes[strip] = h;
                }

                let dst = std::slice::from_raw_parts_mut(bufs[slot], STRIP_BYTES);
                for r in 0..STRIP_ROWS {
                    let src_row = &src_slice[r * SRC_W..(r + 1) * SRC_W];
                    let dst_row = &mut dst[r * DST_W * 3..(r + 1) * DST_W * 3];
                    for pair in 0..(SRC_W / 2) {
                        let c0 = pal[src_row[pair * 2] as usize];
                        let c1 = pal[src_row[pair * 2 + 1] as usize];
                        let o = pair * 9;
                        dst_row[o] = c0[0];
                        dst_row[o + 1] = c0[1];
                        dst_row[o + 2] = c0[2];
                        dst_row[o + 3] = ((c0[0] >> 1) + (c1[0] >> 1)) & 0xFC;
                        dst_row[o + 4] = ((c0[1] >> 1) + (c1[1] >> 1)) & 0xFC;
                        dst_row[o + 5] = ((c0[2] >> 1) + (c1[2] >> 1)) & 0xFC;
                        dst_row[o + 6] = c1[0];
                        dst_row[o + 7] = c1[1];
                        dst_row[o + 8] = c1[2];
                    }
                }

                if in_flight {
                    let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                    if let Err(e) =
                        sys::esp!(sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX))
                    {
                        tx_err = Some(e);
                        in_flight = false;
                        break;
                    }
                    in_flight = false;
                }

                if strip != next_expected_strip {
                    let sy0 = y0 + (strip * STRIP_ROWS) as u16;
                    if let Err(e) =
                        self.set_window(x0, sy0, x0 + (DST_W as u16) - 1, y0 + (SRC_H as u16) - 1)
                    {
                        tx_err = Some(e);
                        break;
                    }
                    if let Err(e) = sys::esp!(sys::gpio_set_level(PIN_DC as _, 1)) {
                        tx_err = Some(e);
                        break;
                    }
                }
                next_expected_strip = strip + 1;

                trans[slot] = std::mem::zeroed();
                trans[slot].length = STRIP_BYTES * 8;
                trans[slot].__bindgen_anon_1.tx_buffer = bufs[slot] as *const c_void;
                match sys::esp!(sys::spi_device_queue_trans(self.spi, &mut trans[slot], u32::MAX)) {
                    Ok(()) => {
                        in_flight = true;
                        slot ^= 1;
                    }
                    Err(e) => {
                        tx_err = Some(e);
                        break;
                    }
                }
            }

            if in_flight {
                let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                let _ = sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX);
            }
            if let Some(e) = tx_err {
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// Turbo `480x280` fullscreen blit: 4-row alternating bands + dirty-hash convergence (2x FPS!)
    #[optimize(speed)]
    pub(crate) fn blit_indexed_turbo_480x280(
        &mut self,
        x0: u16,
        y0: u16,
        fb: &[u8],
        pal: &[[u8; 3]; 256],
        strip_hashes: &mut [u32],
        parity: u8,
    ) -> Result<()> {
        const SRC_W: usize = 320;
        const SRC_H: usize = 200;
        const DST_W: usize = 480;
        const DST_H: usize = 280;
        const BAND_ROWS: usize = 4; // 70 bands total (35 per frame), 5760 B each
        const BAND_BYTES: usize = DST_W * BAND_ROWS * 3;
        if fb.len() < SRC_W * SRC_H {
            return Ok(());
        }

        unsafe {
            let bufs = [self.dma_buf, self.dma_buf.add(CHUNK_BYTES / 2)];
            let mut trans: [sys::spi_transaction_t; 2] = [std::mem::zeroed(); 2];
            let mut in_flight = false;
            let mut slot = 0usize;
            let mut tx_err: Option<sys::EspError> = None;

            let start_band = (parity & 1) as usize;
            let num_bands = DST_H / BAND_ROWS; // 70

            for band in 0..num_bands {
                // Keep top 5 bands (dy = 0..20, HUD text area) progressive; interlace 3D scene bands 5..70
                if band >= 5 && (band & 1) != start_band {
                    continue;
                }
                let base_dy = band * BAND_ROWS;
                let sy_first = (base_dy * 5) / 7;
                let sy_last = (((base_dy + BAND_ROWS - 1) * 5) / 7).min(SRC_H - 1);
                let h = Self::hash_strip(&fb[sy_first * SRC_W..(sy_last + 1) * SRC_W]);

                if band < strip_hashes.len() && strip_hashes[band] == h {
                    continue;
                }
                if band < strip_hashes.len() {
                    strip_hashes[band] = h;
                }

                // Pack next band on CPU WHILE previous band is transmitting via SPI DMA
                let dst = std::slice::from_raw_parts_mut(bufs[slot], BAND_BYTES);
                for r in 0..BAND_ROWS {
                    let sy = ((base_dy + r) * 5) / 7;
                    let src_row = &fb[sy * SRC_W..(sy + 1) * SRC_W];
                    let dst_row = &mut dst[r * DST_W * 3..(r + 1) * DST_W * 3];
                    for pair in 0..(SRC_W / 2) {
                        let c0 = pal[src_row[pair * 2] as usize];
                        let c1 = pal[src_row[pair * 2 + 1] as usize];
                        let o = pair * 9;
                        dst_row[o] = c0[0];
                        dst_row[o + 1] = c0[1];
                        dst_row[o + 2] = c0[2];
                        dst_row[o + 3] = ((c0[0] >> 1) + (c1[0] >> 1)) & 0xFC;
                        dst_row[o + 4] = ((c0[1] >> 1) + (c1[1] >> 1)) & 0xFC;
                        dst_row[o + 5] = ((c0[2] >> 1) + (c1[2] >> 1)) & 0xFC;
                        dst_row[o + 6] = c1[0];
                        dst_row[o + 7] = c1[1];
                        dst_row[o + 8] = c1[2];
                    }
                }

                // Wait for previous band DMA before toggling PIN_DC in set_window
                if in_flight {
                    let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                    if let Err(e) =
                        sys::esp!(sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX))
                    {
                        tx_err = Some(e);
                        in_flight = false;
                        break;
                    }
                    in_flight = false;
                }

                let by0 = y0 + (base_dy as u16);
                let by1 = by0 + (BAND_ROWS as u16) - 1;
                if let Err(e) = self.set_window(x0, by0, x0 + (DST_W as u16) - 1, by1) {
                    tx_err = Some(e);
                    break;
                }
                if let Err(e) = sys::esp!(sys::gpio_set_level(PIN_DC as _, 1)) {
                    tx_err = Some(e);
                    break;
                }

                trans[slot] = std::mem::zeroed();
                trans[slot].length = BAND_BYTES * 8;
                trans[slot].__bindgen_anon_1.tx_buffer = bufs[slot] as *const c_void;
                match sys::esp!(sys::spi_device_queue_trans(self.spi, &mut trans[slot], u32::MAX)) {
                    Ok(()) => {
                        in_flight = true;
                        slot ^= 1;
                    }
                    Err(e) => {
                        tx_err = Some(e);
                        break;
                    }
                }
            }

            if in_flight {
                let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                let _ = sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX);
            }
            if let Some(e) = tx_err {
                return Err(e.into());
            }
        }
        Ok(())
    }

    /// Progressive `480x280` async DMA blit with dirty-strip skipping
    #[optimize(speed)]
    pub(crate) fn blit_indexed_scaled_480x280(
        &mut self,
        x0: u16,
        y0: u16,
        fb: &[u8],
        pal: &[[u8; 3]; 256],
        strip_hashes: &mut [u32],
    ) -> Result<()> {
        const SRC_W: usize = 320;
        const SRC_H: usize = 200;
        const DST_W: usize = 480;
        const DST_H: usize = 280;
        const STRIP_ROWS: usize = 10;
        const STRIP_BYTES: usize = DST_W * STRIP_ROWS * 3;
        if fb.len() < SRC_W * SRC_H {
            return Ok(());
        }

        unsafe {
            let bufs = [self.dma_buf, self.dma_buf.add(CHUNK_BYTES / 2)];
            let mut trans: [sys::spi_transaction_t; 2] = [std::mem::zeroed(); 2];
            let mut in_flight = false;
            let mut next_expected_strip = usize::MAX;
            let mut slot = 0usize;
            let mut tx_err: Option<sys::EspError> = None;

            for strip in 0..(DST_H / STRIP_ROWS) {
                let base_dy = strip * STRIP_ROWS;
                let sy0_idx = (base_dy * 5) / 7;
                let sy1_idx = (((base_dy + STRIP_ROWS - 1) * 5) / 7).min(SRC_H - 1);
                let h = Self::hash_strip(&fb[sy0_idx * SRC_W..(sy1_idx + 1) * SRC_W]);
                if strip < strip_hashes.len() && strip_hashes[strip] == h {
                    continue;
                }
                if strip < strip_hashes.len() {
                    strip_hashes[strip] = h;
                }

                let dst = std::slice::from_raw_parts_mut(bufs[slot], STRIP_BYTES);
                for r in 0..STRIP_ROWS {
                    let sy = ((base_dy + r) * 5) / 7;
                    let src_row = &fb[sy * SRC_W..(sy + 1) * SRC_W];
                    let dst_row = &mut dst[r * DST_W * 3..(r + 1) * DST_W * 3];

                    for pair in 0..(SRC_W / 2) {
                        let c0 = pal[src_row[pair * 2] as usize];
                        let c1 = pal[src_row[pair * 2 + 1] as usize];
                        let o = pair * 9;
                        dst_row[o] = c0[0];
                        dst_row[o + 1] = c0[1];
                        dst_row[o + 2] = c0[2];
                        dst_row[o + 3] = ((c0[0] >> 1) + (c1[0] >> 1)) & 0xFC;
                        dst_row[o + 4] = ((c0[1] >> 1) + (c1[1] >> 1)) & 0xFC;
                        dst_row[o + 5] = ((c0[2] >> 1) + (c1[2] >> 1)) & 0xFC;
                        dst_row[o + 6] = c1[0];
                        dst_row[o + 7] = c1[1];
                        dst_row[o + 8] = c1[2];
                    }
                }

                if in_flight {
                    let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                    if let Err(e) =
                        sys::esp!(sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX))
                    {
                        tx_err = Some(e);
                        in_flight = false;
                        break;
                    }
                    in_flight = false;
                }

                if strip != next_expected_strip {
                    let dy0 = y0 + (base_dy as u16);
                    if let Err(e) =
                        self.set_window(x0, dy0, x0 + (DST_W as u16) - 1, y0 + (DST_H as u16) - 1)
                    {
                        tx_err = Some(e);
                        break;
                    }
                    if let Err(e) = sys::esp!(sys::gpio_set_level(PIN_DC as _, 1)) {
                        tx_err = Some(e);
                        break;
                    }
                }
                next_expected_strip = strip + 1;

                trans[slot] = std::mem::zeroed();
                trans[slot].length = STRIP_BYTES * 8;
                trans[slot].__bindgen_anon_1.tx_buffer = bufs[slot] as *const c_void;
                match sys::esp!(sys::spi_device_queue_trans(
                    self.spi,
                    &mut trans[slot],
                    u32::MAX
                )) {
                    Ok(()) => {
                        in_flight = true;
                        slot ^= 1;
                    }
                    Err(e) => {
                        tx_err = Some(e);
                        break;
                    }
                }
            }

            if in_flight {
                let mut ret: *mut sys::spi_transaction_t = ptr::null_mut();
                let _ = sys::spi_device_get_trans_result(self.spi, &mut ret, u32::MAX);
            }
            if let Some(e) = tx_err {
                return Err(e.into());
            }
        }
        Ok(())
    }
}

struct RowCanvas<'a> {
    buf: &'a mut [u8],
    width: u16,
    height: u16,
}

impl OriginDimensions for RowCanvas<'_> {
    fn size(&self) -> Size {
        Size::new(self.width as u32, self.height as u32)
    }
}

impl DrawTarget for RowCanvas<'_> {
    type Color = Rgb666;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> std::result::Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let w = self.width as i32;
        let h = self.height as i32;
        for Pixel(pt, color) in pixels {
            if pt.x >= 0 && pt.x < w && pt.y >= 0 && pt.y < h {
                let idx = ((pt.y as usize) * (w as usize) + (pt.x as usize)) * 3;
                self.buf[idx..idx + 3].copy_from_slice(&Ili9488::pack_rgb666(color));
            }
        }
        Ok(())
    }
}

impl OriginDimensions for Ili9488 {
    fn size(&self) -> Size {
        Size::new(LCD_WIDTH as u32, LCD_HEIGHT as u32)
    }
}

impl DrawTarget for Ili9488 {
    type Color = Rgb666;
    type Error = sys::EspError;

    fn draw_iter<I>(&mut self, pixels: I) -> std::result::Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(pt, color) in pixels {
            if pt.x >= 0 && pt.x < LCD_WIDTH as i32 && pt.y >= 0 && pt.y < LCD_HEIGHT as i32 {
                let (x, y) = (pt.x as u16, pt.y as u16);
                self.set_window(x, y, x, y)?;
                self.send_data(&Self::pack_rgb666(color))?;
            }
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> std::result::Result<(), Self::Error> {
        let clipped = area.intersection(&self.bounding_box());
        if clipped.is_zero_sized() {
            return Ok(());
        }
        let x0 = clipped.top_left.x as u16;
        let y0 = clipped.top_left.y as u16;
        let x1 = x0 + clipped.size.width as u16 - 1;
        let y1 = y0 + clipped.size.height as u16 - 1;

        self.set_window(x0, y0, x1, y1)?;
        let rgb = Self::pack_rgb666(color);
        let total_px = (clipped.size.width * clipped.size.height) as usize;
        let fill_px = total_px.min(CHUNK_PIXELS);

        unsafe {
            let buf = std::slice::from_raw_parts_mut(self.dma_buf, fill_px * 3);
            for px in buf.chunks_exact_mut(3) {
                px.copy_from_slice(&rgb);
            }
            let mut rem = total_px;
            while rem > 0 {
                let n = rem.min(CHUNK_PIXELS);
                let slice = std::slice::from_raw_parts(self.dma_buf, n * 3);
                self.send_data(slice)?;
                rem -= n;
            }
        }
        Ok(())
    }

    fn fill_contiguous<I>(&mut self, area: &Rectangle, colors: I) -> std::result::Result<(), Self::Error>
    where
        I: IntoIterator<Item = Self::Color>,
    {
        let clipped = area.intersection(&self.bounding_box());
        if clipped.is_zero_sized() {
            return Ok(());
        }
        if &clipped == area {
            let x0 = area.top_left.x as u16;
            let y0 = area.top_left.y as u16;
            let x1 = x0 + area.size.width as u16 - 1;
            let y1 = y0 + area.size.height as u16 - 1;
            self.set_window(x0, y0, x1, y1)?;

            unsafe {
                let buf = std::slice::from_raw_parts_mut(self.dma_buf, CHUNK_BYTES);
                let mut idx = 0;
                for c in colors.into_iter().take((area.size.width * area.size.height) as usize) {
                    let rgb = Self::pack_rgb666(c);
                    buf[idx..idx + 3].copy_from_slice(&rgb);
                    idx += 3;
                    if idx == CHUNK_BYTES {
                        self.send_data(&buf[..idx])?;
                        idx = 0;
                    }
                }
                if idx > 0 {
                    self.send_data(&buf[..idx])?;
                }
            }
            Ok(())
        } else {
            self.draw_iter(
                area.points()
                    .zip(colors)
                    .filter(|(pos, _)| clipped.contains(*pos))
                    .map(|(pos, c)| Pixel(pos, c)),
            )
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UsbKbdEvent {
    event_type: u8,
    ascii: u8,
    keycode: u8,
    modifiers: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct WroomApEntryRaw {
    ssid: [u8; 33],
    rssi: i8,
}

impl Default for WroomApEntryRaw {
    fn default() -> Self {
        Self {
            ssid: [0u8; 33],
            rssi: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct WroomBtEntryRaw {
    pub bda: [u8; 6],
    pub bda_str: [u8; 18],
    pub name: [u8; 65],
    pub rssi: i8,
    pub is_audio: u8,
}

impl Default for WroomBtEntryRaw {
    fn default() -> Self {
        Self {
            bda: [0u8; 6],
            bda_str: [0u8; 18],
            name: [0u8; 65],
            rssi: 0,
            is_audio: 0,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BtScanItem {
    pub bda: [u8; 6],
    pub bda_str: String,
    pub name: String,
    pub rssi: i8,
    pub is_audio: bool,
}

extern "C" {
    fn usb_kbd_init() -> i32;
    fn usb_kbd_poll(out_event: *mut UsbKbdEvent) -> bool;
    fn wroom_radio_start() -> i32;
    fn wroom_radio_get_status(out_buf: *mut core::ffi::c_char, buf_len: i32);
    fn wroom_radio_get_ip(out_buf: *mut core::ffi::c_char, buf_len: i32);
    fn wroom_radio_scan(out_buf: *mut core::ffi::c_char, buf_len: i32) -> i32;
    fn wroom_radio_scan_aps(out_aps: *mut WroomApEntryRaw, max_aps: i32) -> i32;
    fn wroom_radio_connect_wait(
        ssid: *const core::ffi::c_char,
        password: *const core::ffi::c_char,
        timeout_ms: i32,
    ) -> i32;
    fn wroom_radio_take_saved_creds(
        out_ssid: *mut core::ffi::c_char,
        ssid_len: i32,
        out_pass: *mut core::ffi::c_char,
        pass_len: i32,
    ) -> bool;
    fn sdcard_mount(out_info: *mut core::ffi::c_char, buf_len: i32) -> i32;
    pub(crate) fn sdcard_unmount() -> i32;
    pub(crate) fn sdcard_is_mounted() -> bool;
    fn sdcard_web_take_dirty() -> bool;
    pub(crate) fn audio_play_file(
        full_path: *const core::ffi::c_char,
        out_msg: *mut core::ffi::c_char,
        msg_len: i32,
    ) -> i32;
    pub(crate) fn audio_play_beep() -> i32;
    pub(crate) fn audio_stop();
    pub(crate) fn audio_is_playing() -> bool;
    pub(crate) fn audio_set_volume(vol_0_to_100: i32) -> i32;
    pub(crate) fn audio_get_volume() -> i32;
    pub(crate) fn wroom_bt_ensure_init() -> i32;
    pub(crate) fn wroom_bt_is_connected() -> bool;
    fn wroom_bt_get_status(out_buf: *mut core::ffi::c_char, buf_len: i32);
    fn wroom_bt_scan_devices(
        out_devs: *mut WroomBtEntryRaw,
        max_devs: i32,
        duration_1_28s: i32,
    ) -> i32;
    fn wroom_bt_connect_bda_wait(
        bda: *const u8,
        hint_name: *const core::ffi::c_char,
        timeout_ms: i32,
    ) -> i32;
    fn wroom_bt_disconnect_wait(timeout_ms: i32) -> i32;
    fn wroom_bt_take_saved_device(
        out_bda: *mut core::ffi::c_char,
        bda_len: i32,
        out_name: *mut core::ffi::c_char,
        name_len: i32,
    ) -> bool;
    fn regi2c_ctrl_write_reg_mask(
        block: u8,
        host_id: u8,
        reg_add: u8,
        msb: u8,
        lsb: u8,
        data: u8,
    );
}

pub(crate) fn c_buf_to_string(buf: &[u8]) -> String {
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..nul]).into_owned()
}

pub(crate) fn get_wroom_status() -> String {
    let mut buf = [0u8; 64];
    unsafe {
        wroom_radio_get_status(buf.as_mut_ptr() as *mut core::ffi::c_char, buf.len() as i32);
    }
    c_buf_to_string(&buf)
}

pub(crate) fn get_wroom_ip() -> String {
    let mut buf = [0u8; 24];
    unsafe {
        wroom_radio_get_ip(buf.as_mut_ptr() as *mut core::ffi::c_char, buf.len() as i32);
    }
    c_buf_to_string(&buf)
}

pub(crate) fn mount_sd_info() -> (i32, String) {
    let mut buf = [0u8; 80];
    let rc = unsafe { sdcard_mount(buf.as_mut_ptr() as *mut core::ffi::c_char, buf.len() as i32) };
    (rc, c_buf_to_string(&buf))
}

pub(crate) fn run_wroom_scan() -> String {
    let mut buf = [0u8; 384];
    unsafe {
        wroom_radio_scan(buf.as_mut_ptr() as *mut core::ffi::c_char, buf.len() as i32);
    }
    c_buf_to_string(&buf)
}

pub(crate) fn scan_wroom_aps() -> Result<Vec<(String, i8)>, String> {
    let mut raw = [WroomApEntryRaw::default(); 32];
    let rc = unsafe { wroom_radio_scan_aps(raw.as_mut_ptr(), raw.len() as i32) };
    if rc < 0 {
        return Err(format!("Scan failed ({} / rc={})", get_wroom_status(), rc));
    }
    let count = (rc as usize).min(raw.len());
    let mut out = Vec::with_capacity(count);
    for entry in &raw[..count] {
        let ssid = c_buf_to_string(&entry.ssid);
        if !ssid.is_empty() {
            out.push((ssid, entry.rssi));
        }
    }
    Ok(out)
}

pub(crate) fn connect_wroom_wait(ssid: &str, pass: &str, timeout_ms: i32) -> Result<i32, &'static str> {
    let cs = std::ffi::CString::new(ssid).map_err(|_| "invalid ssid")?;
    let cp = std::ffi::CString::new(pass).map_err(|_| "invalid password")?;
    let rc = unsafe { wroom_radio_connect_wait(cs.as_ptr(), cp.as_ptr(), timeout_ms) };
    Ok(rc)
}

pub(crate) fn flush_pending_wifi_save() -> bool {
    let mut ssid_buf = [0u8; 36];
    let mut pass_buf = [0u8; 68];
    let has = unsafe {
        wroom_radio_take_saved_creds(
            ssid_buf.as_mut_ptr() as *mut core::ffi::c_char,
            ssid_buf.len() as i32,
            pass_buf.as_mut_ptr() as *mut core::ffi::c_char,
            pass_buf.len() as i32,
        )
    };
    if !has {
        return false;
    }
    let ssid = c_buf_to_string(&ssid_buf);
    let pass = c_buf_to_string(&pass_buf);
    config::save_wifi_network(&ssid, &pass)
}

static LAST_BT_SCAN: std::sync::Mutex<Vec<BtScanItem>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn get_bt_status() -> String {
    let mut buf = [0u8; 96];
    unsafe {
        wroom_bt_get_status(buf.as_mut_ptr() as *mut core::ffi::c_char, buf.len() as i32);
    }
    c_buf_to_string(&buf)
}

pub(crate) fn get_cached_bt_scan() -> Vec<BtScanItem> {
    LAST_BT_SCAN
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub(crate) fn scan_wroom_bt(duration_1_28s: i32) -> Result<Vec<BtScanItem>, String> {
    let mut raw = [WroomBtEntryRaw::default(); 16];
    let rc = unsafe { wroom_bt_scan_devices(raw.as_mut_ptr(), raw.len() as i32, duration_1_28s) };
    if rc < 0 {
        return Err(format!("BT scan failed (rc={} / {})", rc, get_wroom_status()));
    }
    let count = (rc as usize).min(raw.len());
    let mut out = Vec::with_capacity(count);
    for entry in &raw[..count] {
        let bda_str = c_buf_to_string(&entry.bda_str);
        let name = c_buf_to_string(&entry.name);
        out.push(BtScanItem {
            bda: entry.bda,
            bda_str: if bda_str.is_empty() {
                config::format_bda_mac(&entry.bda)
            } else {
                bda_str
            },
            name,
            rssi: entry.rssi,
            is_audio: entry.is_audio != 0,
        });
    }
    if let Ok(mut g) = LAST_BT_SCAN.lock() {
        *g = out.clone();
    }
    Ok(out)
}

pub(crate) fn connect_bt_wait(bda: &[u8; 6], hint_name: &str, timeout_ms: i32) -> Result<i32, &'static str> {
    let cname = std::ffi::CString::new(hint_name).map_err(|_| "invalid bt name")?;
    let rc = unsafe { wroom_bt_connect_bda_wait(bda.as_ptr(), cname.as_ptr(), timeout_ms) };
    Ok(rc)
}

pub(crate) fn disconnect_bt_wait(timeout_ms: i32) -> i32 {
    unsafe { wroom_bt_disconnect_wait(timeout_ms) }
}

pub(crate) fn flush_pending_bt_save() -> bool {
    let mut bda_buf = [0u8; 24];
    let mut name_buf = [0u8; 68];
    let has = unsafe {
        wroom_bt_take_saved_device(
            bda_buf.as_mut_ptr() as *mut core::ffi::c_char,
            bda_buf.len() as i32,
            name_buf.as_mut_ptr() as *mut core::ffi::c_char,
            name_buf.len() as i32,
        )
    };
    if !has {
        return false;
    }
    let bda = c_buf_to_string(&bda_buf);
    let name = c_buf_to_string(&name_buf);
    config::save_bt_device(&bda, &name)
}

#[derive(Clone, Copy, Default)]
struct TouchSample {
    pressed: bool,
    px: i32,
    py: i32,
}

struct Xpt2046;

impl Xpt2046 {
    fn new() -> Result<Self> {
        unsafe {
            let mut out_conf: sys::gpio_config_t = std::mem::zeroed();
            out_conf.pin_bit_mask = (1u64 << PIN_TCK) | (1u64 << PIN_TCS) | (1u64 << PIN_TDI);
            out_conf.mode = sys::gpio_mode_t_GPIO_MODE_OUTPUT;
            out_conf.pull_up_en = sys::gpio_pullup_t_GPIO_PULLUP_DISABLE;
            out_conf.pull_down_en = sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE;
            out_conf.intr_type = sys::gpio_int_type_t_GPIO_INTR_DISABLE;
            sys::esp!(sys::gpio_config(&out_conf))?;

            sys::esp!(sys::gpio_set_level(PIN_TCS as _, 1))?;
            sys::esp!(sys::gpio_set_level(PIN_TCK as _, 0))?;
            sys::esp!(sys::gpio_set_level(PIN_TDI as _, 0))?;

            let mut tdo_conf: sys::gpio_config_t = std::mem::zeroed();
            tdo_conf.pin_bit_mask = 1u64 << PIN_TDO;
            tdo_conf.mode = sys::gpio_mode_t_GPIO_MODE_INPUT;
            tdo_conf.pull_up_en = sys::gpio_pullup_t_GPIO_PULLUP_DISABLE;
            tdo_conf.pull_down_en = sys::gpio_pulldown_t_GPIO_PULLDOWN_ENABLE;
            tdo_conf.intr_type = sys::gpio_int_type_t_GPIO_INTR_DISABLE;
            sys::esp!(sys::gpio_config(&tdo_conf))?;

            let mut pen_conf: sys::gpio_config_t = std::mem::zeroed();
            pen_conf.pin_bit_mask = 1u64 << PIN_PEN;
            pen_conf.mode = sys::gpio_mode_t_GPIO_MODE_INPUT;
            pen_conf.pull_up_en = sys::gpio_pullup_t_GPIO_PULLUP_ENABLE;
            pen_conf.pull_down_en = sys::gpio_pulldown_t_GPIO_PULLDOWN_DISABLE;
            pen_conf.intr_type = sys::gpio_int_type_t_GPIO_INTR_DISABLE;
            sys::esp!(sys::gpio_config(&pen_conf))?;
        }

        let dev = Self;
        // Пробна транзакція з PD=00 для активації PENIRQ в XPT2046
        let _ = dev.read_channel(0x90);
        Ok(dev)
    }

    #[inline]
    fn delay_us(us: i64) {
        unsafe {
            let start = sys::esp_timer_get_time();
            while sys::esp_timer_get_time() - start < us {}
        }
    }

    fn read_channel(&self, cmd: u8) -> u16 {
        unsafe {
            sys::gpio_set_level(PIN_TCS as _, 0);
            Self::delay_us(2);

            for bit in (0..8).rev() {
                sys::gpio_set_level(PIN_TDI as _, ((cmd >> bit) & 1) as u32);
                Self::delay_us(2);
                sys::gpio_set_level(PIN_TCK as _, 1);
                Self::delay_us(2);
                sys::gpio_set_level(PIN_TCK as _, 0);
            }

            sys::gpio_set_level(PIN_TDI as _, 0);
            Self::delay_us(3);

            let mut raw: u16 = 0;
            for _ in 0..16 {
                Self::delay_us(2);
                sys::gpio_set_level(PIN_TCK as _, 1);
                let b = (sys::gpio_get_level(PIN_TDO as _) as u16) & 1;
                raw = (raw << 1) | b;
                Self::delay_us(2);
                sys::gpio_set_level(PIN_TCK as _, 0);
            }

            Self::delay_us(1);
            sys::gpio_set_level(PIN_TCS as _, 1);
            (raw >> 3) & 0x0FFF
        }
    }

    fn map_range(val: i32, in_min: i32, in_max: i32, out_min: i32, out_max: i32) -> i32 {
        let clamped = val.clamp(in_min.min(in_max), in_min.max(in_max));
        out_min + (clamped - in_min) * (out_max - out_min) / (in_max - in_min)
    }

    fn poll(&self) -> TouchSample {
        let z1 = self.read_channel(0xB1);
        let z2 = self.read_channel(0xC1);

        // Відсікаємо шум при розімкнутих плівках (z1 біля 0, z2 біля 4095)
        let valid_pressure = z1 > 70 && z2 < 4020;
        if !valid_pressure {
            let _ = self.read_channel(0x90); // Повертаємо PD=00 (PENIRQ активний)
            return TouchSample::default();
        }

        let mut xs = [0u16; 5];
        let mut ys = [0u16; 5];
        for i in 0..5 {
            xs[i] = self.read_channel(0xD1);
            ys[i] = self.read_channel(if i == 4 { 0x90 } else { 0x91 });
        }
        xs.sort_unstable();
        ys.sort_unstable();

        let raw_x = xs[2];
        let raw_y = ys[2];

        // Типова орієнтація 4.0" ILI9488 у Landscape (MADCTL=0x28)
        let px = Self::map_range(raw_y as i32, 3850, 240, 0, (LCD_WIDTH - 1) as i32);
        let py = Self::map_range(raw_x as i32, 3850, 240, 0, (LCD_HEIGHT - 1) as i32);

        TouchSample {
            pressed: true,
            px,
            py,
        }
    }
}

const BL_MIN_PCT: i32 = 10;
const BL_MAX_PCT: i32 = 100;
const BL_DIM_PCT: i32 = 20;
const BL_IDLE_TIMEOUT_US: i64 = 120_000_000; // 2 minutes without key presses

static LAST_BAT_MV: AtomicI32 = AtomicI32::new(0);
static LAST_PIN_MV: AtomicI32 = AtomicI32::new(0);
static LAST_BAT_RAW: AtomicI32 = AtomicI32::new(0);
static LAST_BAT_INIT_CODE: AtomicI32 = AtomicI32::new(0);
static BAT_FULL_MV: AtomicI32 = AtomicI32::new(4107);
static CUR_FONT_SIZE: AtomicI32 = AtomicI32::new(12);
static CURSOR_VISIBLE: AtomicBool = AtomicBool::new(true);
static USER_BRIGHTNESS: AtomicI32 = AtomicI32::new(100);
static CUR_BRIGHTNESS: AtomicI32 = AtomicI32::new(100);
static BL_DIMMED: AtomicBool = AtomicBool::new(false);

fn backlight_pct_to_duty(pct: i32) -> u32 {
    let p = pct.clamp(BL_MIN_PCT, BL_MAX_PCT) as u32;
    if p >= 100 {
        1024 // Full HIGH on 10-bit LEDC
    } else {
        ((p * 1024) / 100).max(1)
    }
}

fn backlight_init(initial_pct: i32) {
    let clamped = initial_pct.clamp(BL_MIN_PCT, BL_MAX_PCT);
    USER_BRIGHTNESS.store(clamped, Ordering::Relaxed);
    CUR_BRIGHTNESS.store(clamped, Ordering::Relaxed);
    BL_DIMMED.store(false, Ordering::Relaxed);
    let duty = backlight_pct_to_duty(clamped);
    unsafe {
        let _ = sys::gpio_reset_pin(PIN_BL as _);

        let mut tcfg: sys::ledc_timer_config_t = std::mem::zeroed();
        tcfg.speed_mode = sys::ledc_mode_t_LEDC_LOW_SPEED_MODE;
        tcfg.duty_resolution = sys::ledc_timer_bit_t_LEDC_TIMER_10_BIT;
        tcfg.timer_num = sys::ledc_timer_t_LEDC_TIMER_0;
        tcfg.freq_hz = 5000;
        let _ = sys::ledc_timer_config(&tcfg);

        let mut ccfg: sys::ledc_channel_config_t = std::mem::zeroed();
        ccfg.gpio_num = PIN_BL;
        ccfg.speed_mode = sys::ledc_mode_t_LEDC_LOW_SPEED_MODE;
        ccfg.channel = sys::ledc_channel_t_LEDC_CHANNEL_0;
        ccfg.intr_type = sys::ledc_intr_type_t_LEDC_INTR_DISABLE;
        ccfg.timer_sel = sys::ledc_timer_t_LEDC_TIMER_0;
        ccfg.duty = duty;
        ccfg.hpoint = 0;
        let _ = sys::ledc_channel_config(&ccfg);

        let _ = sys::gpio_set_drive_capability(
            PIN_BL as _,
            sys::gpio_drive_cap_t_GPIO_DRIVE_CAP_3,
        );
    }
}

fn apply_backlight_pwm(pct: i32) -> i32 {
    let clamped = pct.clamp(BL_MIN_PCT, BL_MAX_PCT);
    CUR_BRIGHTNESS.store(clamped, Ordering::Relaxed);
    let duty = backlight_pct_to_duty(clamped);
    unsafe {
        let _ = sys::ledc_set_duty(
            sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
            sys::ledc_channel_t_LEDC_CHANNEL_0,
            duty,
        );
        let _ = sys::ledc_update_duty(
            sys::ledc_mode_t_LEDC_LOW_SPEED_MODE,
            sys::ledc_channel_t_LEDC_CHANNEL_0,
        );
    }
    clamped
}

pub(crate) fn set_backlight(pct: i32) -> i32 {
    let clamped = pct.clamp(BL_MIN_PCT, BL_MAX_PCT);
    USER_BRIGHTNESS.store(clamped, Ordering::Relaxed);
    BL_DIMMED.store(false, Ordering::Relaxed);
    apply_backlight_pwm(clamped)
}

pub(crate) fn get_backlight() -> i32 {
    CUR_BRIGHTNESS.load(Ordering::Relaxed)
}

fn step_backlight_hotkey(increase: bool) -> i32 {
    let cur = USER_BRIGHTNESS
        .load(Ordering::Relaxed)
        .clamp(BL_MIN_PCT, BL_MAX_PCT);
    let next = if increase {
        if cur >= 100 {
            100
        } else {
            (((cur / 20) + 1) * 20).clamp(20, 100)
        }
    } else if cur <= 20 {
        cur
    } else {
        (((cur - 1) / 20) * 20).max(20)
    };
    set_backlight(next)
}

fn dim_backlight_idle() {
    if !BL_DIMMED.swap(true, Ordering::Relaxed) {
        let user_bl = USER_BRIGHTNESS.load(Ordering::Relaxed);
        if user_bl > BL_DIM_PCT {
            apply_backlight_pwm(BL_DIM_PCT);
        }
    }
}

fn wake_backlight() {
    if BL_DIMMED.swap(false, Ordering::Relaxed) {
        let user_bl = USER_BRIGHTNESS.load(Ordering::Relaxed);
        apply_backlight_pwm(user_bl);
    }
}

#[inline]
unsafe fn mmio_or_u32(addr: usize, mask: u32) {
    let p = addr as *mut u32;
    let v = ptr::read_volatile(p);
    ptr::write_volatile(p, v | mask);
}

#[inline]
unsafe fn mmio_and_not_u32(addr: usize, mask: u32) {
    let p = addr as *mut u32;
    let v = ptr::read_volatile(p);
    ptr::write_volatile(p, v & !mask);
}

#[inline]
unsafe fn sar1_set_init_code(code: u32) {
    let msb = ((code >> 8) & 0x0F) as u8;
    let lsb = (code & 0xFF) as u8;
    regi2c_ctrl_write_reg_mask(0x69, 0, 1, 3, 0, msb); // I2C_SAR_ADC_SAR1_INIT_CODE_MSB
    regi2c_ctrl_write_reg_mask(0x69, 0, 0, 7, 0, lsb); // I2C_SAR_ADC_SAR1_INIT_CODE_LSB
}

unsafe fn sar1_oneshot_cal_sample() -> Option<u32> {
    const RTCADC_MEAS1_CTRL2_REG: usize = 0x5012_700C;
    const MEAS1_DONE_SAR: u32 = 1 << 16;
    const MEAS1_START_SAR: u32 = 1 << 17;
    const MEAS1_START_FORCE: u32 = 1 << 18;
    const SAR1_EN_PAD_FORCE: u32 = 1 << 31;

    let ctrl = RTCADC_MEAS1_CTRL2_REG as *mut u32;
    // Keep external pads disabled (SAR1_EN_PAD = 0) while sampling internal GND
    let base = SAR1_EN_PAD_FORCE | MEAS1_START_FORCE;
    ptr::write_volatile(ctrl, base);
    ptr::write_volatile(ctrl, base | MEAS1_START_SAR);

    for _ in 0..4000 {
        let v = ptr::read_volatile(ctrl);
        if (v & MEAS1_DONE_SAR) != 0 {
            return Some(v & 0x0FFF);
        }
    }
    None
}

/// Workaround for ESP-IDF v5.4.0 on ESP32-P4 (`bootloader_random_disable` TODO IDF-6497):
/// 1. Stops runaway digital ADC timer & clears `I2C_SAR_ADC_ENT_VDD_GRP1` internal VDD short.
/// 2. Enables `LPPERI` `LP_ADC` clocks and `ADC_SAR1_DREF`.
/// 3. Runs hardware zero-offset self-calibration against internal `ENCAL_GND`.
unsafe fn p4_adc1_fix_and_self_cal() -> u32 {
    const ADC_CTRL_REG_REG: usize = 0x500D_E000;
    const ADC_CTRL2_REG: usize = 0x500D_E004;
    const PMU_RF_PWC_REG: usize = 0x5011_515C;
    const LPPERI_CLK_EN_REG: usize = 0x5012_0000;
    const LPPERI_ADC_CTRL_REG: usize = 0x5012_002C;
    const RTCADC_MEAS1_MUX_REG: usize = 0x5012_7010;
    const RTCADC_ATTEN1_REG: usize = 0x5012_7014;
    const RTCADC_FORCE_WPD_SAR_REG: usize = 0x5012_703C;

    // 1. Stop digital ADC continuous timer left running by bootloader RNG
    mmio_and_not_u32(ADC_CTRL2_REG, 1 << 24); // ADC_TIMER_EN = 0
    mmio_and_not_u32(ADC_CTRL_REG_REG, 1 << 0); // ADC_START_FORCE = 0
    Xpt2046::delay_us(25);

    // 2. Ensure REGI2C, LP_ADC clock, and SAR1 power are enabled, and select RTC/LP oneshot mux
    mmio_or_u32(PMU_RF_PWC_REG, 1 << 27); // PMU_XPD_PERIF_I2C = 1
    mmio_or_u32(LPPERI_CLK_EN_REG, 1 << 23); // LPPERI_CK_EN_LP_ADC = 1
    mmio_or_u32(LPPERI_ADC_CTRL_REG, 1 << 7); // LPPERI_SAR1_CLK_FORCE_ON = 1
    mmio_or_u32(RTCADC_FORCE_WPD_SAR_REG, 0x3); // RTCADC_FORCE_XPD_SAR1 = 3 (force PU)
    mmio_and_not_u32(RTCADC_MEAS1_MUX_REG, 1 << 31); // RTCADC_SAR1_DIG_FORCE = 0

    // 3. Disconnect internal VDD test bus & reference, set DREF = 1
    regi2c_ctrl_write_reg_mask(0x69, 0, 9, 4, 4, 0); // I2C_SAR_ADC_ENT_VDD_GRP1 = 0
    regi2c_ctrl_write_reg_mask(0x69, 0, 9, 3, 0, 0); // I2C_SAR_ADC_DTEST_VDD_GRP1 = 0
    regi2c_ctrl_write_reg_mask(0x69, 0, 7, 4, 4, 0); // ADC_SAR1_ENCAL_REF_ADDR = 0
    regi2c_ctrl_write_reg_mask(0x69, 0, 2, 6, 4, 1); // ADC_SAR1_DREF_ADDR = 1

    // 4. Self-calibrate SAR1 zero offset at atten=3 (ADC_ATTEN_DB_12) using internal GND
    let atten_ptr = RTCADC_ATTEN1_REG as *mut u32;
    let atten_val = ptr::read_volatile(atten_ptr);
    ptr::write_volatile(atten_ptr, (atten_val & !0x3) | 0x3);

    regi2c_ctrl_write_reg_mask(0x69, 0, 7, 5, 5, 1); // ADC_SAR1_ENCAL_GND_ADDR = 1
    Xpt2046::delay_us(10);

    let mut codes = [0u32; 6];
    let mut valid_runs = 0usize;
    for slot in &mut codes {
        let mut lo = 0u32;
        let mut hi = 4096u32;
        let mut ok = true;
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            sar1_set_init_code(mid);
            let Some(raw) = sar1_oneshot_cal_sample() else {
                ok = false;
                break;
            };
            if raw == 0 {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        if ok {
            *slot = hi.min(4095);
            valid_runs += 1;
        }
    }

    regi2c_ctrl_write_reg_mask(0x69, 0, 7, 5, 5, 0); // ADC_SAR1_ENCAL_GND_ADDR = 0

    let final_code = if valid_runs == codes.len() {
        codes.sort_unstable();
        let sum_mid: u32 = codes[1..5].iter().sum();
        let avg = (sum_mid + 2) / 4;
        if (200..=3900).contains(&avg) {
            avg
        } else {
            2166
        }
    } else {
        2166
    };

    sar1_set_init_code(final_code);
    LAST_BAT_INIT_CODE.store(final_code as i32, Ordering::Relaxed);
    final_code
}

struct BatteryAdc {
    unit: sys::adc_oneshot_unit_handle_t,
    chan: sys::adc_channel_t,
}

impl BatteryAdc {
    fn new() -> Option<Self> {
        unsafe {
            // Discharge stray capacitance on floating GPIO16 before switching to ADC
            let _ = sys::gpio_reset_pin(PIN_BAT_ADC as _);
            let _ = sys::gpio_set_direction(PIN_BAT_ADC as _, sys::gpio_mode_t_GPIO_MODE_INPUT);
            let _ = sys::gpio_set_pull_mode(
                PIN_BAT_ADC as _,
                sys::gpio_pull_mode_t_GPIO_PULLDOWN_ONLY,
            );
            thread::sleep(Duration::from_millis(2));
            let _ =
                sys::gpio_set_pull_mode(PIN_BAT_ADC as _, sys::gpio_pull_mode_t_GPIO_FLOATING);

            let mut unit_id: sys::adc_unit_t = 0;
            let mut chan: sys::adc_channel_t = 0;
            if sys::adc_oneshot_io_to_channel(PIN_BAT_ADC, &mut unit_id, &mut chan) != sys::ESP_OK {
                return None;
            }

            let mut init_cfg: sys::adc_oneshot_unit_init_cfg_t = std::mem::zeroed();
            init_cfg.unit_id = unit_id;
            let mut unit: sys::adc_oneshot_unit_handle_t = ptr::null_mut();
            if sys::adc_oneshot_new_unit(&init_cfg, &mut unit) != sys::ESP_OK {
                return None;
            }

            let chan_cfg = sys::adc_oneshot_chan_cfg_t {
                atten: sys::adc_atten_t_ADC_ATTEN_DB_12,
                bitwidth: sys::adc_bitwidth_t_ADC_BITWIDTH_DEFAULT,
            };
            if sys::adc_oneshot_config_channel(unit, chan, &chan_cfg) != sys::ESP_OK {
                let _ = sys::adc_oneshot_del_unit(unit);
                return None;
            }

            let _ = p4_adc1_fix_and_self_cal();

            // Dummy read to pre-charge SAR sampling capacitor from GPIO16
            let mut dummy: core::ffi::c_int = 0;
            let _ = sys::adc_oneshot_read(unit, chan, &mut dummy);

            Some(Self { unit, chan })
        }
    }

    /// Returns `Some(0..=100)` when Li-Po divider voltage is valid (`>= 2.5V`), else `None` (USB power).
    fn sample_percent(&self) -> Option<u8> {
        let mut sum: i32 = 0;
        let mut count: i32 = 0;
        unsafe {
            // Pre-sample once so S&H capacitor settles on 100k/100k divider
            let mut throwaway: core::ffi::c_int = 0;
            let _ = sys::adc_oneshot_read(self.unit, self.chan, &mut throwaway);

            for _ in 0..4 {
                let mut raw: core::ffi::c_int = 0;
                if sys::adc_oneshot_read(self.unit, self.chan, &mut raw) == sys::ESP_OK {
                    sum += raw as i32;
                    count += 1;
                }
            }
        }
        if count == 0 {
            LAST_BAT_RAW.store(0, Ordering::Relaxed);
            LAST_PIN_MV.store(0, Ordering::Relaxed);
            LAST_BAT_MV.store(0, Ordering::Relaxed);
            return None;
        }
        let avg_raw = sum / count;
        let full_mv = BAT_FULL_MV.load(Ordering::Relaxed).clamp(2000, 5000);
        let pin_mv = avg_raw * full_mv / 4095;
        let vbat_mv = pin_mv * 2;
        LAST_BAT_RAW.store(avg_raw, Ordering::Relaxed);
        LAST_PIN_MV.store(pin_mv, Ordering::Relaxed);
        if vbat_mv < 2500 {
            LAST_BAT_MV.store(0, Ordering::Relaxed);
            None
        } else {
            LAST_BAT_MV.store(vbat_mv, Ordering::Relaxed);
            let pct = ((vbat_mv - 3000) * 100 / 1200).clamp(0, 100) as u8;
            Some(pct)
        }
    }
}

pub(crate) fn read_battery_text() -> String {
    let mv = LAST_BAT_MV.load(Ordering::Relaxed);
    let pin_mv = LAST_PIN_MV.load(Ordering::Relaxed);
    let raw = LAST_BAT_RAW.load(Ordering::Relaxed);
    let cal = LAST_BAT_INIT_CODE.load(Ordering::Relaxed);
    if mv < 2500 {
        format!(
            "Power: USB (no Li-Po on GPIO16) [pin {}.{:02}V, raw {}, cal {}]",
            pin_mv / 1000,
            (pin_mv % 1000) / 10,
            raw,
            cal
        )
    } else {
        let pct = ((mv - 3000) * 100 / 1200).clamp(0, 100);
        format!(
            "Battery: {}% ({}.{:02} V) [pin {}.{:02}V, raw {}, cal {}]",
            pct,
            mv / 1000,
            (mv % 1000) / 10,
            pin_mv / 1000,
            (pin_mv % 1000) / 10,
            raw,
            cal
        )
    }
}

pub(crate) fn calibrate_battery_pin_mv(measured_pin_mv: i32) -> String {
    let raw = LAST_BAT_RAW.load(Ordering::Relaxed);
    if !(100..=4090).contains(&raw) || !(500..=3000).contains(&measured_pin_mv) {
        return format!(
            "Calibration failed: raw={} (need 100..4090), pin_mv={} (need 500..3000)",
            raw, measured_pin_mv
        );
    }
    let new_full_mv = (measured_pin_mv * 4095 / raw).clamp(2000, 5000);
    BAT_FULL_MV.store(new_full_mv, Ordering::Relaxed);
    let vbat_mv = measured_pin_mv * 2;
    LAST_PIN_MV.store(measured_pin_mv, Ordering::Relaxed);
    LAST_BAT_MV.store(vbat_mv, Ordering::Relaxed);
    let saved = match config::save_bat_full_mv(new_full_mv) {
        Ok(()) => String::from("saved to /user/config.ini"),
        Err(e) => format!("not saved ({}), RAM only", e),
    };
    format!(
        "Calibrated: bat_full_mv = {} ({}) -> {}.{:02} V",
        new_full_mv,
        saved,
        vbat_mv / 1000,
        (vbat_mv % 1000) / 10
    )
}

pub(crate) fn read_battery_short() -> String {
    let mv = LAST_BAT_MV.load(Ordering::Relaxed);
    if mv < 2500 {
        String::from("USB")
    } else {
        let pct = ((mv - 3000) * 100 / 1200).clamp(0, 100);
        format!("{}% ({}.{:02}V)", pct, mv / 1000, (mv % 1000) / 10)
    }
}

pub(crate) fn current_font_size() -> i32 {
    CUR_FONT_SIZE.load(Ordering::Relaxed)
}

struct TermPager {
    title: String,
    raw_content: String,
    is_markdown: bool,
    cached_cols: usize,
    wrapped: Vec<String>,
    page: usize,
}

impl TermPager {
    fn new(title: String, raw_content: String) -> Self {
        let is_markdown = title.to_ascii_lowercase().ends_with(".md");
        Self {
            title,
            raw_content,
            is_markdown,
            cached_cols: 0,
            wrapped: Vec::new(),
            page: 0, // Always open on Page 1 (index 0)
        }
    }

    fn ensure_wrapped(&mut self, max_cols: usize) {
        if self.cached_cols == max_cols && !self.wrapped.is_empty() {
            return;
        }
        self.cached_cols = max_cols;
        self.wrapped.clear();

        let mut in_code_fence = false;
        for raw_line in self.raw_content.split('\n') {
            let clean = raw_line.trim_end_matches('\r').replace('\t', "    ");
            let styled = if self.is_markdown && !clean.contains('\x1b') {
                style_markdown_pager_line(&clean, &mut in_code_fence)
            } else {
                clean
            };
            wrap_ansi_line(&styled, max_cols, &mut self.wrapped);
        }
        if self.wrapped.is_empty() {
            self.wrapped.push(String::new());
        }
    }

    fn page_count(&self, max_rows: usize) -> usize {
        let content_rows = max_rows.saturating_sub(1).max(1);
        ((self.wrapped.len().max(1) + content_rows - 1) / content_rows).max(1)
    }
}

fn style_markdown_pager_line(line: &str, in_code_fence: &mut bool) -> String {
    let trimmed = line.trim_start();
    if trimmed.starts_with("```") {
        *in_code_fence = !*in_code_fence;
        return format!("\x1b[90m{}\x1b[0m", line);
    }
    if *in_code_fence {
        return format!("\x1b[32m{}\x1b[0m", line);
    }
    if trimmed.starts_with('#') {
        return format!("\x1b[36m{}\x1b[0m", line);
    }
    if !line.contains('`') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + 16);
    let mut in_tick = false;
    for ch in line.chars() {
        if ch == '`' {
            if !in_tick {
                out.push_str("\x1b[33m`");
                in_tick = true;
            } else {
                out.push_str("`\x1b[0m");
                in_tick = false;
            }
        } else {
            out.push(ch);
        }
    }
    if in_tick {
        out.push_str("\x1b[0m");
    }
    out
}

struct TermTab {
    pid: u32,
    title: String,
    shell: lazybox::LazyBox,
    buffer: String,
    pager: Option<TermPager>,
}

impl TermTab {
    fn new(title: &str) -> Self {
        let (shell, buffer) = lazybox::LazyBox::new("");
        Self {
            pid: elf_loader::alloc_proc_pid(),
            title: title.to_string(),
            shell,
            buffer,
            pager: None,
        }
    }
}

enum AppTab {
    Term(TermTab),
    Elf(elf_loader::ElfApp),
}

impl AppTab {
    fn pid(&self) -> u32 {
        match self {
            Self::Term(t) => t.pid,
            Self::Elf(e) => e.pid(),
        }
    }

    fn mem_kb(&self) -> u32 {
        match self {
            Self::Term(t) => {
                let pager_bytes = t
                    .pager
                    .as_ref()
                    .map(|p| p.raw_content.capacity() + p.wrapped.len() * 48)
                    .unwrap_or(0);
                ((t.buffer.capacity() + pager_bytes + 4096) / 1024).max(4) as u32
            }
            Self::Elf(e) => e.memory_kb(),
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Term(t) => {
                if let Some(ref p) = t.pager {
                    format!("cat:{}", p.title)
                } else {
                    t.title.clone()
                }
            }
            Self::Elf(e) => e.tab_title(),
        }
    }
}

fn sync_sys_tabs(tabs: &[AppTab], active_idx: usize) {
    let mut snaps = Vec::with_capacity(tabs.len());
    for (i, t) in tabs.iter().enumerate() {
        snaps.push(elf_loader::HostTabSnapshot {
            pid: t.pid(),
            tab_num: (i + 1) as u8,
            is_elf: matches!(t, AppTab::Elf(_)),
            is_active: i == active_idx,
            mem_kb: t.mem_kb(),
            title: t.title(),
        });
    }
    elf_loader::update_tab_snapshots(snaps);
}

fn render_top_tabs(
    display: &mut Ili9488,
    tabs: &[AppTab],
    active_idx: usize,
    cfg: &config::UserConfig,
) -> Result<()> {
    sync_sys_tabs(tabs, active_idx);
    let theme = &cfg.theme;
    let font = cfg.system_font();
    let fh = font.cell_h() as i32;
    let n = tabs.len().max(1);
    display.draw_canvas_strip(0, 0, LCD_WIDTH, BAR_HEIGHT, theme.surface, |canvas| {
        for (i, tab) in tabs.iter().enumerate() {
            let x0 = ((i * LCD_WIDTH as usize) / n) as i32;
            let x1 = (((i + 1) * LCD_WIDTH as usize) / n) as i32;
            let w = (x1 - x0).max(1) as u32;
            let is_active = i == active_idx;

            let (bg, fg, border) = if is_active {
                (theme.accent, theme.fg, theme.info)
            } else {
                (theme.surface, theme.mid, theme.border)
            };

            let _ = Rectangle::new(Point::new(x0, 0), Size::new(w, BAR_HEIGHT as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(bg).build())
                .draw(canvas);

            if is_active {
                let _ = Rectangle::new(Point::new(x0, 0), Size::new(w, 1))
                    .into_styled(PrimitiveStyleBuilder::new().fill_color(border).build())
                    .draw(canvas);
            }
            let _ = Rectangle::new(Point::new(x0, (BAR_HEIGHT - 1) as i32), Size::new(w, 1))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(border).build())
                .draw(canvas);

            if i + 1 < n {
                let _ = Rectangle::new(Point::new(x1 - 1, 0), Size::new(1, BAR_HEIGHT as u32))
                    .into_styled(
                        PrimitiveStyleBuilder::new()
                            .fill_color(theme.border)
                            .build(),
                    )
                    .draw(canvas);
            }

            let t = tab.title();
            let raw_label = if n == 1 {
                t
            } else {
                format!("{}: {}", i + 1, t)
            };
            let max_px = (w.saturating_sub(10)).min(u16::MAX as u32) as u16;
            let ty = ((BAR_HEIGHT as i32 - fh) / 2).max(0);
            if max_px > 4 {
                font.draw_in_rgb_buf(
                    canvas.buf,
                    canvas.width,
                    canvas.height,
                    x0 + 5,
                    ty,
                    max_px,
                    &raw_label,
                    fg,
                    None,
                );
            }
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StatusTrayState {
    bat_bucket: Option<u8>,
    show_percent: bool,
    wifi_connected: bool,
    bt_connected: bool,
}

fn render_bottom_bar(
    display: &mut Ili9488,
    state: StatusTrayState,
    theme: &config::ThemeColors,
) -> Result<()> {
    display.draw_canvas_strip(
        0,
        BOTTOM_BAR_Y,
        LCD_WIDTH,
        BAR_HEIGHT,
        theme.surface,
        |canvas| {
            let _ = Rectangle::new(Point::new(0, 0), Size::new(LCD_WIDTH as u32, 1))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(theme.border)
                        .build(),
                )
                .draw(canvas);

            let mut cur_x = (LCD_WIDTH as i32) - 6;

            // Battery icon (20x11) — semantic status color by charge level
            let bat_col = match state.bat_bucket {
                Some(b) if b <= 15 => theme.error,
                Some(b) if b <= 30 => theme.warning,
                Some(_) => theme.success,
                None => theme.fg,
            };
            cur_x -= 20;
            icons::draw_battery_icon(
                canvas,
                cur_x,
                4,
                state.bat_bucket,
                bat_col,
                theme.surface,
                state.show_percent,
            );

            // Wi-Fi icon (15x12) — only when connected
            if state.wifi_connected {
                cur_x -= 8 + 15;
                icons::draw_wifi_icon(canvas, cur_x, 3, theme.info);
            }

            // Bluetooth icon (11x13) — only when connected
            if state.bt_connected {
                cur_x -= 8 + 11;
                icons::draw_bt_icon(canvas, cur_x, 3, theme.info);
            }
        },
    )
}

pub(crate) fn terminal_grid_for_font(font: &SystemFont) -> (usize, usize, u16) {
    let char_w = (font.cell_w() as usize).max(4);
    let row_h = font.cell_h().clamp(8, 24);
    let usable_w = (LCD_WIDTH - 8) as usize;
    let usable_h = (WORKSPACE_H - 4) as usize;
    let max_cols = (usable_w / char_w).max(16);
    let max_rows = (usable_h / row_h as usize).max(6);
    (max_cols, max_rows, row_h)
}

fn reset_terminal_workspace(
    display: &mut Ili9488,
    prev_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
) -> Result<()> {
    let font = cfg.system_font();
    let (_, max_rows, _) = terminal_grid_for_font(&font);
    display.blit_term_wallpaper_full(cfg.theme.bg)?;
    prev_rows.clear();
    prev_rows.resize_with(max_rows, || String::from("\x01"));
    Ok(())
}

fn ansi_palette(code: u8, theme: &config::ThemeColors) -> Option<Rgb666> {
    match code {
        30 | 40 => Some(theme.bg),
        31 | 41 => Some(theme.error),
        32 | 42 => Some(theme.success),
        33 | 43 => Some(theme.warning),
        34 | 44 => Some(theme.accent),
        35 | 45 => {
            // Keyword / Visual-mode magenta harmonized from `error` + `info`
            let r = ((theme.error.r() as u16 * 3 + theme.info.r() as u16 * 2) / 5).min(63) as u8;
            let g = ((theme.error.g() as u16 + theme.info.g() as u16) / 2).min(63) as u8;
            let b = theme.info.b().max(theme.error.b());
            Some(Rgb666::new(r, g, b))
        }
        36 | 46 => Some(theme.info),
        37 | 47 => Some(theme.fg),
        90 => Some(theme.mid),
        100 => Some(theme.surface),
        _ => None,
    }
}

fn wrap_ansi_line(raw_line: &str, max_cols: usize, out: &mut Vec<String>) {
    if raw_line.is_empty() {
        out.push(String::new());
        return;
    }
    if !raw_line.contains('\x1b') {
        let chars: Vec<char> = raw_line.chars().collect();
        for chunk in chars.chunks(max_cols) {
            out.push(chunk.iter().collect());
        }
        return;
    }

    let mut cur_row = String::new();
    let mut vis_cols = 0usize;
    let mut active_fg: u8 = 0;
    let mut active_bg: u8 = 0;
    let mut chars = raw_line.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            cur_row.push('\x1b');
            cur_row.push(chars.next().unwrap());
            let mut seq_params = String::new();
            for c in chars.by_ref() {
                cur_row.push(c);
                if c == 'm' {
                    break;
                }
                seq_params.push(c);
            }
            for part in seq_params.split(';') {
                if let Ok(code) = part.parse::<u8>() {
                    match code {
                        0 => {
                            active_fg = 0;
                            active_bg = 0;
                        }
                        39 => active_fg = 0,
                        49 => active_bg = 0,
                        30..=37 | 90 => active_fg = code,
                        40..=47 | 100 => active_bg = code,
                        _ => {}
                    }
                }
            }
            continue;
        }

        if vis_cols >= max_cols {
            out.push(std::mem::take(&mut cur_row));
            vis_cols = 0;
            if active_fg != 0 || active_bg != 0 {
                if active_fg != 0 && active_bg != 0 {
                    cur_row.push_str(&format!("\x1b[{};{}m", active_fg, active_bg));
                } else if active_fg != 0 {
                    cur_row.push_str(&format!("\x1b[{}m", active_fg));
                } else {
                    cur_row.push_str(&format!("\x1b[{}m", active_bg));
                }
            }
        }
        cur_row.push(ch);
        vis_cols += 1;
    }

    out.push(cur_row);
}

/// Number of visible (non-ANSI) characters in a styled row.
fn ansi_visible_len(row: &str) -> usize {
    let mut n = 0usize;
    let mut chars = row.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            n += 1;
        }
    }
    n
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_styled_row(
    display: &mut Ili9488,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    font: &SystemFont,
    line: &str,
    default_fg: Rgb666,
    default_bg: Rgb666,
    theme: &config::ThemeColors,
    use_term_wallpaper: bool,
) -> Result<()> {
    draw_styled_row_ex(
        display,
        x,
        y,
        width,
        height,
        font,
        line,
        default_fg,
        default_bg,
        theme,
        use_term_wallpaper,
        None,
    )
}

/// Same as `draw_styled_row`, optionally drawing a 2px vertical cursor bar at `cursor_px`
/// (pixel offset from the row's left edge).
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_styled_row_ex(
    display: &mut Ili9488,
    x: u16,
    y: u16,
    width: u16,
    height: u16,
    font: &SystemFont,
    line: &str,
    default_fg: Rgb666,
    default_bg: Rgb666,
    theme: &config::ThemeColors,
    use_term_wallpaper: bool,
    cursor_px: Option<i32>,
) -> Result<()> {
    if cursor_px.is_none() && !line.contains('\x1b') {
        return display.draw_text_row(
            x,
            y,
            width,
            height,
            font,
            line,
            default_fg,
            default_bg,
            use_term_wallpaper,
        );
    }

    let char_w = font.cell_w() as i32;
    display.draw_canvas_strip_bg(x, y, width, height, default_bg, use_term_wallpaper, |canvas| {
        let mut cur_fg = default_fg;
        let mut cur_bg = default_bg;
        let mut px_x = 0i32;
        let mut rest = line;

        let draw_seg = |canvas: &mut RowCanvas<'_>,
                        seg: &str,
                        px_x: &mut i32,
                        cur_fg: Rgb666,
                        cur_bg: Rgb666| {
            let n = seg.chars().count() as i32;
            if n <= 0 {
                return;
            }
            let seg_w = n * char_w;
            let bg_opt = if cur_bg != default_bg {
                Some(cur_bg)
            } else {
                None
            };
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                *px_x,
                0,
                canvas.width.saturating_sub((*px_x).max(0) as u16),
                seg,
                cur_fg,
                bg_opt,
            );
            *px_x += seg_w;
        };

        while !rest.is_empty() {
            if let Some(esc_pos) = rest.find('\x1b') {
                if esc_pos > 0 {
                    draw_seg(canvas, &rest[..esc_pos], &mut px_x, cur_fg, cur_bg);
                }
                let after_esc = &rest[esc_pos + 1..];
                if let Some(stripped) = after_esc.strip_prefix('[') {
                    if let Some(m_pos) = stripped.find('m') {
                        let params = &stripped[..m_pos];
                        for part in params.split(';') {
                            if let Ok(code) = part.parse::<u8>() {
                                match code {
                                    0 => {
                                        cur_fg = default_fg;
                                        cur_bg = default_bg;
                                    }
                                    39 => cur_fg = default_fg,
                                    49 => cur_bg = default_bg,
                                    30..=37 | 90 => {
                                        if let Some(c) = ansi_palette(code, theme) {
                                            cur_fg = c;
                                        }
                                    }
                                    40..=47 | 100 => {
                                        if let Some(c) = ansi_palette(code, theme) {
                                            cur_bg = c;
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        rest = &stripped[m_pos + 1..];
                        continue;
                    }
                }
                rest = after_esc;
            } else {
                draw_seg(canvas, rest, &mut px_x, cur_fg, cur_bg);
                break;
            }
        }
        if let Some(cx) = cursor_px {
            let _ = Rectangle::new(
                Point::new((cx - 1).max(0), 1),
                Size::new(2, (height as u32).saturating_sub(2)),
            )
            .into_styled(PrimitiveStyleBuilder::new().fill_color(default_fg).build())
            .draw(canvas);
        }
    })
}

/// Highlights command names (`\x1b[36m`) at the start of each `;` or `|` stage in a
/// shell prompt line while leaving arguments/flags in the default foreground color.
fn highlight_shell_prompt_line(raw_line: &str) -> Option<String> {
    let rest = raw_line.strip_prefix("\x1b[90m")?;
    let sep = rest.find(">\x1b[0m ")?;
    let split_at = "\x1b[90m".len() + sep + ">\x1b[0m ".len();
    let (prompt, cmd) = raw_line.split_at(split_at);
    if cmd.is_empty() {
        return None;
    }

    let mut out = String::with_capacity(raw_line.len() + 16);
    out.push_str(prompt);

    let mut expect_cmd = true;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut chars = cmd.char_indices().peekable();

    while let Some((idx, ch)) = chars.next() {
        if expect_cmd {
            if ch.is_ascii_whitespace() {
                out.push(ch);
                continue;
            }
            if ch == '|' || ch == ';' {
                out.push(ch);
                continue;
            }
            // Collect the command token up to whitespace or unquoted `|` / `;`
            let start = idx;
            let mut end = idx + ch.len_utf8();
            if ch == '\'' {
                in_single = true;
            } else if ch == '"' {
                in_double = true;
            } else if ch == '\\' {
                escaped = true;
            }
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if escaped {
                    escaped = false;
                } else if in_single {
                    if next_ch == '\'' {
                        in_single = false;
                    }
                } else if in_double {
                    if next_ch == '"' {
                        in_double = false;
                    } else if next_ch == '\\' {
                        escaped = true;
                    }
                } else if next_ch.is_ascii_whitespace() || next_ch == '|' || next_ch == ';' {
                    break;
                } else if next_ch == '\'' {
                    in_single = true;
                } else if next_ch == '"' {
                    in_double = true;
                } else if next_ch == '\\' {
                    escaped = true;
                }
                end = next_idx + next_ch.len_utf8();
                chars.next();
            }
            let name = &cmd[start..end];
            if !name.is_empty() && lazybox::is_known_command(name) {
                out.push_str("\x1b[36m");
                out.push_str(name);
                out.push_str("\x1b[0m");
            } else {
                out.push_str(name);
            }
            expect_cmd = false;
        } else {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if in_single {
                if ch == '\'' {
                    in_single = false;
                }
            } else if in_double {
                if ch == '"' {
                    in_double = false;
                } else if ch == '\\' {
                    escaped = true;
                }
            } else if ch == '\'' {
                in_single = true;
            } else if ch == '"' {
                in_double = true;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '|' || ch == ';' {
                expect_cmd = true;
            }
        }
    }

    Some(out)
}

fn render_terminal(
    display: &mut Ili9488,
    prev_rows: &mut Vec<String>,
    text: &str,
    cursor_off: Option<usize>,
    cfg: &config::UserConfig,
) -> Result<()> {
    let font = cfg.system_font();
    let (max_cols, max_rows, row_h) = terminal_grid_for_font(&font);
    if prev_rows.len() != max_rows {
        reset_terminal_workspace(display, prev_rows, cfg)?;
    }

    let mut wrapped_lines: Vec<String> = Vec::new();
    let n_lines = text.split('\n').count();
    // (absolute wrapped row, visible column) of the text cursor (end of typed text).
    let mut cursor_pos = (0usize, 0usize);
    for (li, raw_line) in text.split('\n').enumerate() {
        let is_last = li + 1 == n_lines;
        let mut line_buf =
            highlight_shell_prompt_line(raw_line).unwrap_or_else(|| raw_line.to_string());
        if is_last {
            let first_row = wrapped_lines.len();
            // Split the prompt line into prompt prefix and typed input (if it is a prompt line).
            let mut prompt_vis = 0usize;
            let mut input_part: Option<&str> = None;
            if let Some(rest) = raw_line.strip_prefix("\x1b[90m") {
                if let Some(sep) = rest.find(">\x1b[0m ") {
                    prompt_vis = rest[..sep].chars().count() + 2; // path + ">" + " "
                    input_part = Some(&rest[sep + ">\x1b[0m ".len()..]);
                }
            }
            // Cursor position comes from the text WITHOUT the ghost suggestion.
            let at_end = match (input_part, cursor_off) {
                (Some(inp), Some(off)) => off >= inp.len(),
                _ => true,
            };
            let total_vis = match (input_part, cursor_off) {
                (Some(inp), Some(off)) if off < inp.len() => {
                    let mut o = off;
                    while o > 0 && !inp.is_char_boundary(o) {
                        o -= 1;
                    }
                    prompt_vis + inp[..o].chars().count()
                }
                _ => ansi_visible_len(&line_buf),
            };
            cursor_pos = (first_row + total_vis / max_cols, total_vis % max_cols);
            // Ghost-text suggestion only when the cursor is at the end of the input.
            if at_end {
                if let Some(inp) = input_part {
                    if let Some(suffix) = lazybox::inline_suggestion_suffix(inp) {
                        line_buf.push_str("\x1b[90m");
                        line_buf.push_str(&suffix);
                        line_buf.push_str("\x1b[0m");
                    }
                }
            }
        }
        wrap_ansi_line(&line_buf, max_cols, &mut wrapped_lines);
    }
    while wrapped_lines.len() <= cursor_pos.0 {
        wrapped_lines.push(String::new());
    }

    let start = wrapped_lines.len().saturating_sub(max_rows);
    let visible = &wrapped_lines[start..];
    let y_base = WORKSPACE_Y + 2;
    let row_w = LCD_WIDTH - 8;
    let cursor_on = CURSOR_VISIBLE.load(Ordering::Relaxed);
    let char_w = font.cell_w() as i32;

    for row in 0..max_rows {
        let line = visible.get(row).map(|s| s.as_str()).unwrap_or("");
        let cursor_px = if cursor_on && cursor_pos.0 >= start && cursor_pos.0 - start == row {
            Some(cursor_pos.1 as i32 * char_w)
        } else {
            None
        };
        let changed = match cursor_px {
            Some(px) => {
                // Cursor state is part of the row cache key (\u{1} never appears in text).
                let key = format!("{}\u{1}{}", line, px);
                if prev_rows[row] != key {
                    prev_rows[row] = key;
                    true
                } else {
                    false
                }
            }
            None => {
                if prev_rows[row] != line {
                    prev_rows[row].clear();
                    prev_rows[row].push_str(line);
                    true
                } else {
                    false
                }
            }
        };
        if changed {
            draw_styled_row_ex(
                display,
                4,
                y_base + (row as u16) * row_h,
                row_w,
                row_h,
                &font,
                line,
                cfg.theme.fg,
                cfg.theme.bg,
                &cfg.theme,
                true,
                cursor_px,
            )?;
        }
    }
    Ok(())
}

fn render_pager(
    display: &mut Ili9488,
    prev_rows: &mut Vec<String>,
    pager: &mut TermPager,
    cfg: &config::UserConfig,
) -> Result<()> {
    let font = cfg.system_font();
    let (max_cols, max_rows, row_h) = terminal_grid_for_font(&font);
    if prev_rows.len() != max_rows {
        reset_terminal_workspace(display, prev_rows, cfg)?;
    }

    pager.ensure_wrapped(max_cols);
    let content_rows = max_rows.saturating_sub(1).max(1);
    let total_pages = pager.page_count(max_rows);
    if pager.page >= total_pages {
        pager.page = total_pages - 1;
    }

    let start = pager.page * content_rows;
    let y_base = WORKSPACE_Y + 2;
    let row_w = LCD_WIDTH - 8;

    for row in 0..content_rows {
        let line = pager
            .wrapped
            .get(start + row)
            .map(|s| s.as_str())
            .unwrap_or("");
        if prev_rows[row] != line {
            prev_rows[row].clear();
            prev_rows[row].push_str(line);
            draw_styled_row(
                display,
                4,
                y_base + (row as u16) * row_h,
                row_w,
                row_h,
                &font,
                line,
                cfg.theme.fg,
                cfg.theme.bg,
                &cfg.theme,
                true,
            )?;
        }
    }

    if max_rows >= 1 {
        let status_idx = max_rows - 1;
        let badge = format!(" {}/{} ", pager.page + 1, total_pages);
        let hint = " <-/b:Prev n/->:Next q:Quit ";
        let badge_len = badge.chars().count();
        let hint_len = hint.chars().count();
        let mid_avail = max_cols.saturating_sub(badge_len + hint_len);
        let mid_raw = format!(" {}", pager.title);
        let mut mid: String = mid_raw.chars().take(mid_avail).collect();
        let cur_mid_len = mid.chars().count();
        for _ in cur_mid_len..mid_avail {
            mid.push(' ');
        }
        let hint_clipped: String = hint
            .chars()
            .take(max_cols.saturating_sub(badge_len + mid.chars().count()))
            .collect();
        let bar_line = format!(
            "\x1b[30;46m{}\x1b[37;100m{}{}\x1b[0m",
            badge, mid, hint_clipped
        );

        if prev_rows[status_idx] != bar_line {
            prev_rows[status_idx] = bar_line.clone();
            draw_styled_row(
                display,
                4,
                y_base + (status_idx as u16) * row_h,
                row_w,
                row_h,
                &font,
                &bar_line,
                cfg.theme.fg,
                cfg.theme.bg,
                &cfg.theme,
                true,
            )?;
        }
    }
    Ok(())
}

fn render_term_tab(
    display: &mut Ili9488,
    prev_rows: &mut Vec<String>,
    tab: &mut TermTab,
    cfg: &config::UserConfig,
) -> Result<()> {
    if let Some(ref mut pager) = tab.pager {
        render_pager(display, prev_rows, pager, cfg)
    } else {
        render_terminal(display, prev_rows, &tab.buffer, Some(tab.shell.cursor_off), cfg)
    }
}

const MAX_TABS: usize = 5;

struct MenuGeom {
    mx: i32,
    my: i32,
    mw: u16,
    hdr_h: u16,
    item_h: u16,
    ftr_h: u16,
    vis_items: usize,
}

fn compute_menu_geom(menu: &elf_loader::HostContextMenu, font: &SystemFont) -> MenuGeom {
    let cw = font.cell_w() as i32;
    let fh = font.cell_h() as i32;
    let hdr_h = (fh + 8).clamp(18, 26) as u16;
    let item_h = (fh + 6).clamp(18, 24) as u16;
    let ftr_h = (fh + 6).clamp(16, 22) as u16;

    let max_body_h = (WORKSPACE_H as i32) - (hdr_h as i32) - (ftr_h as i32) - 12;
    let max_vis = (max_body_h / (item_h as i32)).max(3) as usize;
    let vis_items = menu.items.len().min(max_vis).max(1);

    let mut max_chars = menu.title.chars().count() + 10;
    for it in &menu.items {
        let mut row_chars = 4 + it.label.chars().count();
        if !it.hint.is_empty() {
            row_chars += 2 + it.hint.chars().count();
        }
        if row_chars > max_chars {
            max_chars = row_chars;
        }
    }
    let footer_chars = 26usize;
    if footer_chars > max_chars {
        max_chars = footer_chars;
    }

    // Max 400px width guarantees `400 * 26 = 10,400 px <= CHUNK_PIXELS (11,520)`
    let mw = ((max_chars as i32) * cw + 24).clamp(220, 400) as u16;
    let total_h = (hdr_h as i32) + (vis_items as i32) * (item_h as i32) + (ftr_h as i32);
    let mx = ((LCD_WIDTH as i32) - (mw as i32)) / 2;
    let my = (WORKSPACE_Y as i32) + (((WORKSPACE_H as i32) - total_h) / 2).max(2);

    MenuGeom {
        mx,
        my,
        mw,
        hdr_h,
        item_h,
        ftr_h,
        vis_items,
    }
}

fn ensure_menu_scroll(menu: &mut elf_loader::HostContextMenu, vis_items: usize) {
    if menu.items.is_empty() {
        menu.selected = 0;
        menu.scroll_top = 0;
        return;
    }
    if menu.selected >= menu.items.len() {
        menu.selected = menu.items.len() - 1;
    }
    if menu.selected < menu.scroll_top {
        menu.scroll_top = menu.selected;
    } else if menu.selected >= menu.scroll_top + vis_items {
        menu.scroll_top = menu.selected + 1 - vis_items;
    }
    let max_scroll = menu.items.len().saturating_sub(vis_items);
    if menu.scroll_top > max_scroll {
        menu.scroll_top = max_scroll;
    }
}

fn menu_role_color(role: u8, disabled: bool, theme: &config::ThemeColors) -> Rgb666 {
    if disabled || role == MENU_ROLE_MUTED {
        theme.mid
    } else {
        match role {
            MENU_ROLE_SUCCESS => theme.success,
            MENU_ROLE_WARNING => theme.warning,
            MENU_ROLE_ERROR => theme.error,
            MENU_ROLE_INFO => theme.info,
            _ => theme.fg,
        }
    }
}

fn render_context_menu(
    display: &mut Ili9488,
    menu: &mut elf_loader::HostContextMenu,
    cfg: &config::UserConfig,
) -> Result<()> {
    let font = cfg.system_font();
    let theme = &cfg.theme;
    let g = compute_menu_geom(menu, &font);
    ensure_menu_scroll(menu, g.vis_items);
    let cw = font.cell_w() as i32;
    let fh = font.cell_h() as i32;
    let mw_i = g.mw as i32;

    // 1. Header strip
    display.draw_canvas_strip(
        g.mx as u16,
        g.my as u16,
        g.mw,
        g.hdr_h,
        theme.surface,
        |canvas| {
            // Top 2px accent bar + left/right border + bottom divider
            let _ = Rectangle::new(Point::new(0, 0), Size::new(g.mw as u32, 2))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.info).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(0, 0), Size::new(1, g.hdr_h as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(mw_i - 1, 0), Size::new(1, g.hdr_h as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);
            let _ = Rectangle::new(
                Point::new(0, (g.hdr_h - 1) as i32),
                Size::new(g.mw as u32, 1),
            )
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);

            let ty = ((g.hdr_h as i32 - fh) / 2).max(2);
            let right_tag = if menu.items.len() > g.vis_items {
                format!("{}/{}", menu.selected + 1, menu.items.len())
            } else {
                String::from("[Esc]")
            };
            let right_px = (right_tag.chars().count() as i32) * cw;
            let rx = (mw_i - 8 - right_px).max(80);
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                10,
                ty,
                (rx - 14).max(20) as u16,
                &menu.title,
                theme.info,
                None,
            );
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                rx,
                ty,
                (mw_i - rx - 6).max(8) as u16,
                &right_tag,
                theme.mid,
                None,
            );
        },
    )?;

    // 2. Visible item strips
    for slot in 0..g.vis_items {
        let idx = menu.scroll_top + slot;
        let Some(item) = menu.items.get(idx) else {
            break;
        };
        let is_sel = idx == menu.selected;
        let row_y = (g.my + g.hdr_h as i32 + (slot as i32) * (g.item_h as i32)) as u16;
        let row_bg = if is_sel { theme.accent } else { theme.surface };
        let role_col = menu_role_color(item.role, item.disabled, theme);
        let label_col = if is_sel && !item.disabled && item.role == 0 {
            theme.fg
        } else {
            role_col
        };
        let num_col = if is_sel && !item.disabled {
            theme.fg
        } else {
            theme.mid
        };

        display.draw_canvas_strip(g.mx as u16, row_y, g.mw, g.item_h, row_bg, |canvas| {
            let _ = Rectangle::new(Point::new(0, 0), Size::new(1, g.item_h as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);
            let _ = Rectangle::new(Point::new(mw_i - 1, 0), Size::new(1, g.item_h as u32))
                .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
                .draw(canvas);

            if is_sel {
                let marker_col = if item.disabled { theme.mid } else { role_col };
                let _ = Rectangle::new(
                    Point::new(2, 2),
                    Size::new(3, (g.item_h as u32).saturating_sub(4)),
                )
                .into_styled(PrimitiveStyleBuilder::new().fill_color(marker_col).build())
                .draw(canvas);
            }

            let ty = ((g.item_h as i32 - fh) / 2).max(1);
            let num_prefix = if idx < 9 {
                format!("{}.", idx + 1)
            } else {
                String::from("  ")
            };
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                10,
                ty,
                (cw * 3) as u16,
                &num_prefix,
                num_col,
                None,
            );

            let label_x = 10 + cw * 3;
            let hint_str = if item.disabled && item.hint.is_empty() {
                "---"
            } else {
                item.hint.as_str()
            };
            let hint_px = if hint_str.is_empty() {
                0
            } else {
                (hint_str.chars().count() as i32) * cw + 8
            };
            let avail_label_w = (mw_i - label_x - 8 - hint_px).max(20) as u16;
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                label_x,
                ty,
                avail_label_w,
                &item.label,
                label_col,
                None,
            );

            if !hint_str.is_empty() {
                let hx = mw_i - 8 - (hint_str.chars().count() as i32) * cw;
                font.draw_in_rgb_buf(
                    canvas.buf,
                    canvas.width,
                    canvas.height,
                    hx,
                    ty,
                    (mw_i - hx - 4).max(8) as u16,
                    hint_str,
                    theme.mid,
                    None,
                );
            }
        })?;
    }

    // 3. Footer strip
    let ftr_y = (g.my + g.hdr_h as i32 + (g.vis_items as i32) * (g.item_h as i32)) as u16;
    display.draw_canvas_strip(g.mx as u16, ftr_y, g.mw, g.ftr_h, theme.surface, |canvas| {
        let _ = Rectangle::new(Point::new(0, 0), Size::new(g.mw as u32, 1))
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);
        let _ = Rectangle::new(Point::new(0, 0), Size::new(1, g.ftr_h as u32))
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);
        let _ = Rectangle::new(Point::new(mw_i - 1, 0), Size::new(1, g.ftr_h as u32))
            .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
            .draw(canvas);
        let _ = Rectangle::new(
            Point::new(0, (g.ftr_h - 1) as i32),
            Size::new(g.mw as u32, 1),
        )
        .into_styled(PrimitiveStyleBuilder::new().fill_color(theme.border).build())
        .draw(canvas);

        let ftr_txt = if menu.items.len() > g.vis_items {
            "Up/Dn:Scroll  Enter:OK  Esc:Back"
        } else {
            "Up/Dn:Select  Enter:OK  Esc:Back"
        };
        let ty = ((g.ftr_h as i32 - fh) / 2).max(1);
        let t_px = (ftr_txt.chars().count() as i32) * cw;
        let tx = ((mw_i - t_px) / 2).max(8);
        font.draw_in_rgb_buf(
            canvas.buf,
            canvas.width,
            canvas.height,
            tx,
            ty,
            (mw_i - 12).max(20) as u16,
            ftr_txt,
            theme.mid,
            None,
        );
    })?;

    Ok(())
}

fn activate_pending_menu_if_any(
    display: &mut Ili9488,
    tab: &mut AppTab,
    cfg: &config::UserConfig,
) -> Result<bool> {
    if let AppTab::Elf(e) = tab {
        if let Some(mut m) = elf_loader::take_pending_menu() {
            display.set_spi_mhz(20);
            e.on_unfocus();
            render_context_menu(display, &mut m, cfg)?;
            e.menu = Some(m);
            return Ok(true);
        }
    } else {
        let _ = elf_loader::take_pending_menu();
    }
    Ok(false)
}

fn finish_context_menu_selection(
    display: &mut Ili9488,
    tabs: &mut Vec<AppTab>,
    active_tab: &mut usize,
    prev_term_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
    choice: Option<u16>,
) -> Result<()> {
    let should_close = if let AppTab::Elf(e) = &mut tabs[*active_tab] {
        e.menu = None;
        e.on_menu_select(display, cfg, choice)
    } else {
        false
    };

    if should_close {
        close_active_tab(display, tabs, active_tab, prev_term_rows, cfg)?;
        return Ok(());
    }

    if elf_loader::has_pending_launch() {
        process_pending_elf_launch(display, tabs, active_tab, prev_term_rows, cfg)?;
    } else {
        // If `on_menu_select` immediately opened a sub-menu, render it over the clean workspace
        let sub_menu = elf_loader::take_pending_menu();
        redraw_active_workspace(display, &mut tabs[*active_tab], prev_term_rows, cfg)?;
        if let Some(mut sm) = sub_menu {
            if let AppTab::Elf(e) = &mut tabs[*active_tab] {
                display.set_spi_mhz(20);
                e.on_unfocus();
                render_context_menu(display, &mut sm, cfg)?;
                e.menu = Some(sm);
            }
        }
        process_pending_elf_launch(display, tabs, active_tab, prev_term_rows, cfg)?;
    }
    Ok(())
}

fn redraw_active_workspace(
    display: &mut Ili9488,
    tab: &mut AppTab,
    prev_term_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
) -> Result<()> {
    if !matches!(tab, AppTab::Elf(e) if e.is_realtime()) {
        display.set_spi_mhz(20);
    }
    match tab {
        AppTab::Term(t) => {
            let _ = elf_loader::take_pending_menu();
            reset_terminal_workspace(display, prev_term_rows, cfg)?;
            render_term_tab(display, prev_term_rows, t, cfg)?;
        }
        AppTab::Elf(e) => {
            prev_term_rows.clear();
            e.menu = None;
            let _ = elf_loader::take_pending_menu();
            e.render_full(display, cfg);
            if let Some(mut m) = elf_loader::take_pending_menu() {
                display.set_spi_mhz(20);
                e.on_unfocus();
                render_context_menu(display, &mut m, cfg)?;
                e.menu = Some(m);
            }
        }
    }
    Ok(())
}

fn close_active_tab(
    display: &mut Ili9488,
    tabs: &mut Vec<AppTab>,
    active_tab: &mut usize,
    prev_term_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
) -> Result<()> {
    if let AppTab::Elf(e) = &tabs[*active_tab] {
        let _ = config::reload_aliases();
        if e.elf_path().ends_with("paint.elf") {
            let _ = wallpaper::reload(cfg, true);
        }
    }
    if tabs.len() > 1 {
        tabs.remove(*active_tab);
        if *active_tab >= tabs.len() {
            *active_tab = tabs.len() - 1;
        }
        if !matches!(&tabs[*active_tab], AppTab::Elf(e) if e.is_realtime()) {
            display.set_spi_mhz(20);
        }
        render_top_tabs(display, tabs, *active_tab, cfg)?;
        redraw_active_workspace(display, &mut tabs[*active_tab], prev_term_rows, cfg)?;
    } else {
        display.set_spi_mhz(20);
        match &mut tabs[0] {
            AppTab::Term(t) => {
                t.pager = None;
                t.shell.clear_screen(&mut t.buffer);
            }
            AppTab::Elf(_) => {
                tabs[0] = AppTab::Term(TermTab::new("term"));
            }
        }
        render_top_tabs(display, tabs, 0, cfg)?;
        redraw_active_workspace(display, &mut tabs[0], prev_term_rows, cfg)?;
    }
    Ok(())
}

fn normalize_jelly_cart_arg(raw_arg: &str) -> &str {
    let t = raw_arg.trim();
    if t.is_empty() {
        return "/sdcard/user/test.jelly";
    }
    if let Some(rest) = t.strip_prefix("run ") {
        let p = rest.trim();
        if p.is_empty() {
            "/sdcard/user/test.jelly"
        } else {
            p
        }
    } else if t.eq_ignore_ascii_case("run") {
        "/sdcard/user/test.jelly"
    } else {
        t
    }
}

fn same_elf_instance(existing_elf: &str, existing_arg: &str, target_elf: &str, target_arg: &str) -> bool {
    if existing_elf != target_elf {
        return false;
    }
    let a = existing_arg.trim();
    let b = target_arg.trim();
    if a == b {
        return true;
    }
    if existing_elf.ends_with("/jelly.elf") {
        return normalize_jelly_cart_arg(a) == normalize_jelly_cart_arg(b);
    }
    false
}

fn open_or_focus_elf(
    elf_path: &str,
    arg: &str,
    display: &mut Ili9488,
    tabs: &mut Vec<AppTab>,
    active_tab: &mut usize,
    prev_term_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
) -> Result<Result<(), String>> {
    let resolved = match elf_loader::resolve_elf_path(elf_path) {
        Ok(p) => p,
        Err(e) => return Ok(Err(e.to_string())),
    };

    if let Some(existing_idx) = tabs.iter().position(|t| {
        matches!(
            t,
            AppTab::Elf(e)
                if (e.is_singleton() && e.elf_path() == resolved)
                    || same_elf_instance(e.elf_path(), e.launch_arg(), &resolved, arg)
        )
    }) {
        if existing_idx != *active_tab {
            if let AppTab::Elf(out_e) = &mut tabs[*active_tab] {
                let _ = out_e.on_touch(display, cfg, false, false, 0, 0);
                out_e.on_unfocus();
            }
            *active_tab = existing_idx;
            render_top_tabs(display, tabs, *active_tab, cfg)?;
            redraw_active_workspace(display, &mut tabs[*active_tab], prev_term_rows, cfg)?;
        } else if let AppTab::Term(t) = &tabs[*active_tab] {
            render_terminal(display, prev_term_rows, &t.buffer, Some(t.shell.cursor_off), cfg)?;
        }
        return Ok(Ok(()));
    }

    if tabs.len() >= MAX_TABS {
        if let AppTab::Term(t) = &tabs[*active_tab] {
            render_terminal(display, prev_term_rows, &t.buffer, Some(t.shell.cursor_off), cfg)?;
        }
        return Ok(Ok(()));
    }

    if let AppTab::Elf(out_e) = &mut tabs[*active_tab] {
        let _ = out_e.on_touch(display, cfg, false, false, 0, 0);
        out_e.on_unfocus();
    }

    match elf_loader::ElfApp::launch(&resolved, arg, display, cfg) {
        Ok(app) => {
            tabs.push(AppTab::Elf(app));
            *active_tab = tabs.len() - 1;
            render_top_tabs(display, tabs, *active_tab, cfg)?;
            redraw_active_workspace(display, &mut tabs[*active_tab], prev_term_rows, cfg)?;
            Ok(Ok(()))
        }
        Err(err) => Ok(Err(err.to_string())),
    }
}

fn process_pending_elf_launch(
    display: &mut Ili9488,
    tabs: &mut Vec<AppTab>,
    active_tab: &mut usize,
    prev_term_rows: &mut Vec<String>,
    cfg: &config::UserConfig,
) -> Result<()> {
    if let Some(kill_pid) = elf_loader::take_pending_kill_pid() {
        if let Some(kill_idx) = tabs.iter().position(|t| t.pid() == kill_pid) {
            if kill_idx == *active_tab {
                close_active_tab(display, tabs, active_tab, prev_term_rows, cfg)?;
            } else {
                tabs.remove(kill_idx);
                if kill_idx < *active_tab {
                    *active_tab -= 1;
                }
                render_top_tabs(display, tabs, *active_tab, cfg)?;
                redraw_active_workspace(display, &mut tabs[*active_tab], prev_term_rows, cfg)?;
            }
        }
    }

    let Some(raw_cmd) = elf_loader::take_pending_launch() else {
        return Ok(());
    };
    if let Ok(lazybox::ShellEffect::OpenElf { elf_path, arg }) =
        lazybox::resolve_launch_command(&raw_cmd)
    {
        let _ = open_or_focus_elf(
            &elf_path,
            &arg,
            display,
            tabs,
            active_tab,
            prev_term_rows,
            cfg,
        )?;
    }
    Ok(())
}

// ---- Session save / restore (Alt+S, boot prompt) ----

const SESSION_PATH: &str = "/sdcard/user/session.ini";

enum SessionTab {
    Term { title: String, cwd: String },
    Elf { path: String, arg: String },
}

fn session_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '|' => o.push_str("\\p"),
            '\n' => o.push_str("\\n"),
            '\r' => {}
            _ => o.push(c),
        }
    }
    o
}

fn session_unesc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('p') => o.push('|'),
                Some('n') => o.push('\n'),
                Some(x) => o.push(x),
                None => {}
            }
        } else {
            o.push(c);
        }
    }
    o
}

/// Writes open tabs + active index to `/sdcard/user/session.ini`. Returns saved tab count.
fn save_session(tabs: &[AppTab], active: usize) -> std::result::Result<usize, String> {
    if unsafe { !sdcard_is_mounted() } {
        return Err(String::from("SD not mounted"));
    }
    let mut out = String::from("# Cyberdeck session (saved with Alt+S)\n");
    out.push_str(&format!("active = {}\n", active));
    for t in tabs.iter().take(MAX_TABS) {
        match t {
            AppTab::Term(tt) => out.push_str(&format!(
                "tab = term|{}|{}\n",
                session_esc(&tt.title),
                session_esc(&tt.shell.cwd)
            )),
            AppTab::Elf(e) => out.push_str(&format!(
                "tab = elf|{}|{}\n",
                session_esc(e.elf_path()),
                session_esc(e.launch_arg())
            )),
        }
    }
    let _ = std::fs::create_dir_all(config::USER_DIR);
    std::fs::write(SESSION_PATH, out).map_err(|e| e.to_string())?;
    Ok(tabs.len().min(MAX_TABS))
}

/// Parses `/sdcard/user/session.ini`; `None` if missing, unreadable or without valid tabs.
fn load_session() -> Option<(usize, Vec<SessionTab>)> {
    if unsafe { !sdcard_is_mounted() } {
        return None;
    }
    let raw = std::fs::read_to_string(SESSION_PATH).ok()?;
    let mut active = 0usize;
    let mut entries = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some((k, val)) = t.split_once('=') else {
            continue;
        };
        let val = val.trim();
        match k.trim() {
            "active" => active = val.parse().unwrap_or(0),
            "tab" if entries.len() < MAX_TABS => {
                let parts: Vec<&str> = val.splitn(3, '|').collect();
                let field = |i: usize| parts.get(i).map(|s| session_unesc(s)).unwrap_or_default();
                match parts.first().copied() {
                    Some("term") => entries.push(SessionTab::Term {
                        title: field(1),
                        cwd: field(2),
                    }),
                    Some("elf") if parts.len() >= 2 && !parts[1].is_empty() => {
                        entries.push(SessionTab::Elf {
                            path: field(1),
                            arg: field(2),
                        })
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if entries.is_empty() {
        None
    } else {
        let last = entries.len() - 1;
        Some((active.min(last), entries))
    }
}

fn session_tab_desc(t: &SessionTab) -> String {
    match t {
        SessionTab::Term { cwd, .. } => {
            let short = cwd
                .strip_prefix("/sdcard")
                .filter(|s| !s.is_empty())
                .unwrap_or("/");
            format!("term ({})", short)
        }
        SessionTab::Elf { path, arg } => {
            let name = path.rsplit('/').next().unwrap_or(path);
            if arg.is_empty() {
                name.to_string()
            } else {
                format!("{} {}", name, arg)
            }
        }
    }
}

/// Draws the boot restore prompt; returns `(buttons_y, buttons_h)` for touch hit-testing.
fn render_session_prompt(
    display: &mut Ili9488,
    cfg: &config::UserConfig,
    entries: &[SessionTab],
) -> Result<(u16, u16)> {
    display.blit_term_wallpaper_full(cfg.theme.bg)?;
    let font = cfg.system_font();
    let (max_cols, _, row_h) = terminal_grid_for_font(&font);
    let theme = &cfg.theme;

    let mut lines: Vec<(String, Rgb666)> = vec![
        (String::from("Restore previous session?"), theme.info),
        (String::new(), theme.fg),
    ];
    for (i, e) in entries.iter().enumerate() {
        let s: String = format!("  {}. {}", i + 1, session_tab_desc(e))
            .chars()
            .take(max_cols)
            .collect();
        lines.push((s, theme.fg));
    }
    lines.push((String::new(), theme.fg));

    let y0 = WORKSPACE_Y + 8;
    for (i, (s, c)) in lines.iter().enumerate() {
        display.draw_text_row(
            8,
            y0 + (i as u16) * row_h,
            LCD_WIDTH - 16,
            row_h,
            &font,
            s,
            *c,
            theme.bg,
            true,
        )?;
    }

    let btn_y = y0 + (lines.len() as u16) * row_h;
    let btn_h = row_h + 10;
    let cw = font.cell_w() as i32;
    let ch = font.cell_h() as i32;
    let half = (LCD_WIDTH as i32) / 2;
    display.draw_canvas_strip_bg(0, btn_y, LCD_WIDTH, btn_h, theme.bg, true, |canvas| {
        let buttons = [
            (16, "Restore [Enter]", theme.accent, theme.fg),
            (half + 8, "New session [Esc]", theme.surface, theme.fg),
        ];
        for (bx, label, fill, fg) in buttons {
            let bw = half - 24;
            let _ = Rectangle::new(Point::new(bx, 0), Size::new(bw as u32, btn_h as u32))
                .into_styled(
                    PrimitiveStyleBuilder::new()
                        .fill_color(fill)
                        .stroke_color(theme.border)
                        .stroke_width(1)
                        .build(),
                )
                .draw(canvas);
            let tw = label.chars().count() as i32 * cw;
            let tx = bx + ((bw - tw) / 2).max(2);
            let ty = ((btn_h as i32 - ch) / 2).max(0);
            font.draw_in_rgb_buf(
                canvas.buf,
                canvas.width,
                canvas.height,
                tx,
                ty,
                (bw - 4) as u16,
                label,
                fg,
                None,
            );
        }
    })?;

    display.draw_text_row(
        8,
        btn_y + btn_h + 6,
        LCD_WIDTH - 16,
        row_h,
        &font,
        "Enter / R / Y: restore    Esc / N: new session",
        theme.mid,
        theme.bg,
        true,
    )?;
    Ok((btn_y, btn_h))
}

/// Blocks until the user chooses: `true` = restore, `false` = new session.
fn ask_restore_session(
    display: &mut Ili9488,
    touch: &Xpt2046,
    rear_btns: &mut RearButtons,
    cfg: &config::UserConfig,
    entries: &[SessionTab],
) -> Result<bool> {
    let (by, bh) = render_session_prompt(display, cfg, entries)?;
    let mut evt = UsbKbdEvent::default();
    loop {
        while unsafe { usb_kbd_poll(&mut evt) } || rear_btns.poll(cfg, &mut evt) {
            if evt.event_type != 3 {
                continue;
            }
            match evt.keycode {
                0x28 | 0x58 | 0x15 | 0x1C => return Ok(true), // Enter, KP-Enter, R, Y
                0x29 | 0x11 => return Ok(false),              // Esc, N
                _ => {}
            }
            match evt.ascii {
                b'\n' | b'r' | b'R' | b'y' | b'Y' => return Ok(true),
                0x1B | b'n' | b'N' => return Ok(false),
                _ => {}
            }
        }
        let ts = touch.poll();
        if ts.pressed && ts.py >= by as i32 && ts.py < (by + bh) as i32 {
            let restore = ts.px < (LCD_WIDTH as i32) / 2;
            // Wait for release so the tap does not leak into the main loop
            while touch.poll().pressed {
                thread::sleep(Duration::from_millis(15));
            }
            return Ok(restore);
        }
        thread::sleep(Duration::from_millis(15));
    }
}

/// Recreates saved tabs; ELFs that fail to launch are skipped. Never returns an empty list.
fn restore_session(
    display: &mut Ili9488,
    cfg: &config::UserConfig,
    entries: &[SessionTab],
    saved_active: usize,
) -> (Vec<AppTab>, usize) {
    let mut tabs: Vec<AppTab> = Vec::new();
    let mut active = 0usize;
    let mut focused_elf: Option<usize> = None;

    for (i, e) in entries.iter().enumerate() {
        if i == saved_active {
            active = tabs.len();
        }
        match e {
            SessionTab::Term { title, cwd } => {
                let mut t = TermTab::new(if title.is_empty() { "term" } else { title });
                if !cwd.is_empty() && std::path::Path::new(cwd).is_dir() {
                    t.shell.cwd = cwd.clone();
                    t.shell.clear_screen(&mut t.buffer);
                }
                tabs.push(AppTab::Term(t));
            }
            SessionTab::Elf { path, arg } => {
                if let Some(idx) = focused_elf.take() {
                    if let AppTab::Elf(prev) = &mut tabs[idx] {
                        let _ = prev.on_touch(display, cfg, false, false, 0, 0);
                        prev.on_unfocus();
                    }
                }
                match elf_loader::ElfApp::launch(path, arg, display, cfg) {
                    Ok(app) => {
                        tabs.push(AppTab::Elf(app));
                        focused_elf = Some(tabs.len() - 1);
                    }
                    Err(err) => println!("session: failed to restore {}: {}", path, err),
                }
            }
        }
    }

    if tabs.is_empty() {
        tabs.push(AppTab::Term(TermTab::new("term")));
    }
    let active = active.min(tabs.len() - 1);
    if let Some(idx) = focused_elf {
        if idx != active {
            if let AppTab::Elf(prev) = &mut tabs[idx] {
                let _ = prev.on_touch(display, cfg, false, false, 0, 0);
                prev.on_unfocus();
            }
        }
    }
    (tabs, active)
}

/// Temporary status message in the left part of the bottom bar.
fn show_bar_message(display: &mut Ili9488, cfg: &config::UserConfig, msg: &str, ok: bool) -> Result<()> {
    let font = cfg.system_font();
    let ch = font.cell_h() as i32;
    let y = ((BAR_HEIGHT as i32 - 1 - ch) / 2).max(0);
    let color = if ok { cfg.theme.success } else { cfg.theme.error };
    display.draw_canvas_strip(0, BOTTOM_BAR_Y + 1, 320, BAR_HEIGHT - 1, cfg.theme.surface, |c| {
        font.draw_in_rgb_buf(c.buf, c.width, c.height, 6, y, 0, msg, color, None);
    })
}

fn main() -> Result<()> {
    sys::link_patches();

    let mut display = Ili9488::new()?;
    backlight_init(100);
    let touch = Xpt2046::new()?;
    let bat_adc = BatteryAdc::new();

    let rc = unsafe { usb_kbd_init() };
    anyhow::ensure!(rc == 0, "usb_kbd_init failed: {}", rc);

    let wrc = unsafe { wroom_radio_start() };
    if wrc != 0 {
        println!("wroom_radio_start failed: {}", wrc);
    }

    let _ = mount_sd_info();
    modbay::init();
    let (mut cfg, _) = config::UserConfig::ensure_and_load();
    let mut rear_btns = RearButtons::new(&cfg);
    let _ = wallpaper::reload(&cfg, true);
    CUR_FONT_SIZE.store(cfg.font_size as i32, Ordering::Relaxed);
    BAT_FULL_MV.store(cfg.bat_full_mv, Ordering::Relaxed);
    let _ = set_backlight(cfg.brightness);
    unsafe {
        let _ = audio_set_volume(cfg.volume);
    }

    display.clear(cfg.theme.bg)?;

    let (mut tabs, mut active_tab): (Vec<AppTab>, usize) = match load_session() {
        Some((saved_active, entries)) => {
            let restore = ask_restore_session(&mut display, &touch, &mut rear_btns, &cfg, &entries)?;
            display.clear(cfg.theme.bg)?;
            if restore {
                restore_session(&mut display, &cfg, &entries, saved_active)
            } else {
                let _ = std::fs::remove_file(SESSION_PATH);
                (vec![AppTab::Term(TermTab::new("term"))], 0)
            }
        }
        None => (vec![AppTab::Term(TermTab::new("term"))], 0),
    };
    let mut prev_term_rows: Vec<String> = Vec::new();

    let sample_tray = |adc: &Option<BatteryAdc>, show_percent: bool| -> StatusTrayState {
        let bat_bucket = adc
            .as_ref()
            .and_then(|a| a.sample_percent())
            .map(|p| if show_percent { p } else { (p / 5) * 5 });
        let wifi_connected = !get_wroom_ip().is_empty();
        let bt_connected = unsafe { wroom_bt_is_connected() };
        StatusTrayState {
            bat_bucket,
            show_percent,
            wifi_connected,
            bt_connected,
        }
    };

    let mut tray_state = sample_tray(&bat_adc, cfg.bat_percent);
    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
    redraw_active_workspace(&mut display, &mut tabs[active_tab], &mut prev_term_rows, &cfg)?;
    render_bottom_bar(&mut display, tray_state, &cfg.theme)?;

    let mut was_touching = false;
    let mut poll_tick: u8 = 0;
    let mut evt = UsbKbdEvent::default();
    let mut alt_shift_slash_armed = false;
    let mut last_key_us = unsafe { sys::esp_timer_get_time() };
    let mut last_blink_us = last_key_us;
    let mut bar_msg_until: i64 = 0;

    loop {
        // Rear expansion bay: plug/unplug detection + module app auto-install
        let bay_event = {
            let mut on_status = |m: &str| {
                let _ = show_bar_message(&mut display, &cfg, m, true);
            };
            modbay::poll(&mut on_status)
        };
        if let Some(ev) = bay_event {
            let (msg, ok) = match ev {
                modbay::ModEvent::Connected { name, installed } => (
                    if installed {
                        format!("Module '{}' connected, app installed", name)
                    } else {
                        format!("Module '{}' connected", name)
                    },
                    true,
                ),
                modbay::ModEvent::Disconnected { name } => {
                    (format!("Module '{}' disconnected", name), false)
                }
                modbay::ModEvent::Error(e) => (format!("Module: {}", e), false),
            };
            show_bar_message(&mut display, &cfg, &msg, ok)?;
            bar_msg_until = unsafe { sys::esp_timer_get_time() } + 2_500_000;
        }
        if bar_msg_until != 0 && unsafe { sys::esp_timer_get_time() } >= bar_msg_until {
            bar_msg_until = 0;
            render_bottom_bar(&mut display, tray_state, &cfg.theme)?;
        }
        // Blinking terminal cursor (500 ms); only the cursor row is redrawn via row cache.
        if let AppTab::Term(t) = &tabs[active_tab] {
            if t.pager.is_none() {
                let now = unsafe { sys::esp_timer_get_time() };
                if now - last_blink_us >= 500_000 {
                    last_blink_us = now;
                    let v = CURSOR_VISIBLE.load(Ordering::Relaxed);
                    CURSOR_VISIBLE.store(!v, Ordering::Relaxed);
                    render_terminal(&mut display, &mut prev_term_rows, &t.buffer, Some(t.shell.cursor_off), &cfg)?;
                }
            }
        }
        poll_tick = poll_tick.wrapping_add(1);
        let has_open_menu = matches!(&tabs[active_tab], AppTab::Elf(e) if e.menu.is_some());
        let is_fast_touch =
            has_open_menu || matches!(&tabs[active_tab], AppTab::Elf(e) if e.is_fast_touch());
        let is_realtime =
            !has_open_menu && matches!(&tabs[active_tab], AppTab::Elf(e) if e.is_realtime());

        let tray_div = if is_realtime { 128 } else { 40 };
        if poll_tick % tray_div == 0 {
            if unsafe { sys::esp_timer_get_time() } - last_key_us >= BL_IDLE_TIMEOUT_US {
                dim_backlight_idle();
            }
            let _ = flush_pending_wifi_save();
            let _ = flush_pending_bt_save();
            if !is_realtime && unsafe { sdcard_web_take_dirty() } {
                cfg = config::UserConfig::ensure_and_load().0;
                let f_spec = config::font_setting();
                let _ = font_engine::reload_system_font(&f_spec, cfg.font_size, true);
                rear_btns.reconfigure(&cfg);
                let _ = wallpaper::reload(&cfg, true);
                CUR_FONT_SIZE.store(cfg.font_size as i32, Ordering::Relaxed);
                BAT_FULL_MV.store(cfg.bat_full_mv, Ordering::Relaxed);
                let _ = set_backlight(cfg.brightness);
                unsafe {
                    let _ = audio_set_volume(cfg.volume);
                }
                render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                redraw_active_workspace(
                    &mut display,
                    &mut tabs[active_tab],
                    &mut prev_term_rows,
                    &cfg,
                )?;
                tray_state = sample_tray(&bat_adc, cfg.bat_percent);
                render_bottom_bar(&mut display, tray_state, &cfg.theme)?;
            }
            let next_tray = sample_tray(&bat_adc, cfg.bat_percent);
            if next_tray != tray_state {
                tray_state = next_tray;
                render_bottom_bar(&mut display, tray_state, &cfg.theme)?;
            }
        }

        if is_fast_touch
            || (is_realtime && poll_tick % 8 == 0)
            || (!is_realtime && poll_tick % 3 == 0)
        {
            let ts = touch.poll();
            let just_pressed = ts.pressed && !was_touching;

            if just_pressed && ts.py < (BAR_HEIGHT as i32) && tabs.len() > 1 {
                let n = tabs.len();
                let target = ((ts.px.max(0) as usize) * n / (LCD_WIDTH as usize)).min(n - 1);
                if target != active_tab {
                    if let AppTab::Elf(e) = &mut tabs[active_tab] {
                        e.menu = None;
                        let _ = e.on_touch(&mut display, &cfg, false, false, 0, 0);
                        e.on_unfocus();
                    }
                    active_tab = target;
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                    redraw_active_workspace(
                        &mut display,
                        &mut tabs[active_tab],
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                }
            } else if matches!(&tabs[active_tab], AppTab::Elf(e) if e.menu.is_some()) {
                if just_pressed
                    && ts.py >= (BAR_HEIGHT as i32)
                    && ts.py < (BOTTOM_BAR_Y as i32)
                {
                    let mut finish_choice: Option<Option<u16>> = None;
                    let mut rerender_menu = false;
                    if let AppTab::Elf(e) = &mut tabs[active_tab] {
                        if let Some(ref mut menu) = e.menu {
                            let font = cfg.system_font();
                            let g = compute_menu_geom(menu, &font);
                            let total_h = (g.hdr_h as i32)
                                + (g.vis_items as i32) * (g.item_h as i32)
                                + (g.ftr_h as i32);
                            if ts.px < g.mx
                                || ts.px >= g.mx + (g.mw as i32)
                                || ts.py < g.my
                                || ts.py >= g.my + total_h
                            {
                                // Tap outside context menu -> cancel
                                finish_choice = Some(None);
                            } else {
                                let items_y0 = g.my + g.hdr_h as i32;
                                let items_y1 = items_y0 + (g.vis_items as i32) * (g.item_h as i32);
                                if ts.py >= items_y0 && ts.py < items_y1 {
                                    let slot = ((ts.py - items_y0) / (g.item_h as i32)) as usize;
                                    let idx = menu.scroll_top + slot;
                                    if let Some(it) = menu.items.get(idx) {
                                        menu.selected = idx;
                                        if !it.disabled {
                                            finish_choice = Some(Some(it.id));
                                        } else {
                                            rerender_menu = true;
                                        }
                                    }
                                } else if ts.py < items_y0 && ts.px >= g.mx + (g.mw as i32) - 52 {
                                    finish_choice = Some(None);
                                }
                            }
                        }
                    }
                    if let Some(choice) = finish_choice {
                        finish_context_menu_selection(
                            &mut display,
                            &mut tabs,
                            &mut active_tab,
                            &mut prev_term_rows,
                            &cfg,
                            choice,
                        )?;
                    } else if rerender_menu {
                        if let AppTab::Elf(e) = &mut tabs[active_tab] {
                            if let Some(ref mut menu) = e.menu {
                                render_context_menu(&mut display, menu, &cfg)?;
                            }
                        }
                    }
                }
            } else if let AppTab::Elf(e) = &mut tabs[active_tab] {
                if e.on_touch(&mut display, &cfg, ts.pressed, just_pressed, ts.px, ts.py) {
                    close_active_tab(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                } else {
                    activate_pending_menu_if_any(&mut display, &mut tabs[active_tab], &cfg)?;
                    process_pending_elf_launch(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                }
            } else if just_pressed
                && ts.py >= (BAR_HEIGHT as i32)
                && ts.py < (BOTTOM_BAR_Y as i32)
            {
                let mut closed_pager = false;
                if let AppTab::Term(tab) = &mut tabs[active_tab] {
                    if let Some(ref mut pager) = tab.pager {
                        let font = cfg.system_font();
                        let (max_cols, max_rows, _) = terminal_grid_for_font(&font);
                        pager.ensure_wrapped(max_cols);
                        let total = pager.page_count(max_rows);
                        if ts.py >= (BOTTOM_BAR_Y as i32 - 20) && ts.px >= 380 {
                            tab.pager = None;
                            closed_pager = true;
                        } else if ts.px < (LCD_WIDTH as i32) / 2 {
                            pager.page = pager.page.saturating_sub(1);
                        } else if pager.page + 1 < total {
                            pager.page += 1;
                        }
                    }
                }
                if closed_pager {
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                }
                if let AppTab::Term(tab) = &mut tabs[active_tab] {
                    render_term_tab(&mut display, &mut prev_term_rows, tab, &cfg)?;
                }
            }
            was_touching = ts.pressed;
        }

        while unsafe { usb_kbd_poll(&mut evt) } || rear_btns.poll(&cfg, &mut evt) {
            if evt.event_type != 3 && evt.event_type != 4 {
                alt_shift_slash_armed = false;
                continue;
            }

            // Temporary chord: Alt+Shift tap (without pressing any other key) emits '/'
            if evt.keycode >= 0xE0 {
                let ctrl = (evt.modifiers & 0x11) != 0;
                let shift = (evt.modifiers & 0x22) != 0;
                let alt_or_super = (evt.modifiers & 0xCC) != 0;
                if ctrl {
                    alt_shift_slash_armed = false;
                } else if evt.event_type == 3 && alt_or_super && shift {
                    alt_shift_slash_armed = true;
                } else if evt.event_type == 4 && alt_shift_slash_armed && (!alt_or_super || !shift) {
                    alt_shift_slash_armed = false;
                    evt.event_type = 3;
                    evt.keycode = 0x38;
                    evt.ascii = b'/';
                    evt.modifiers = 0;
                }
            } else if evt.event_type == 3 {
                alt_shift_slash_armed = false;
            }

            if evt.event_type == 3 {
                last_key_us = unsafe { sys::esp_timer_get_time() };
                last_blink_us = last_key_us;
                CURSOR_VISIBLE.store(true, Ordering::Relaxed);
                wake_backlight();

                let ctrl = (evt.modifiers & 0x11) != 0;
                let alt_or_super = (evt.modifiers & 0xCC) != 0;
                let shift = (evt.modifiers & 0x22) != 0;

                // WM shortcuts:
                // Alt+Enter -> new term tab
                // Alt+X (or Alt+Shift+Q) -> close active tab & running app
                // Alt+W/E/R/T/Y (or Alt+1..5 / F1..F5) -> switch to tab 1..5
                if alt_or_super && evt.keycode == 0x28 {
                    if tabs.len() < MAX_TABS {
                        if let AppTab::Elf(e) = &mut tabs[active_tab] {
                            e.menu = None;
                            let _ = e.on_touch(&mut display, &cfg, false, false, 0, 0);
                            e.on_unfocus();
                        }
                        tabs.push(AppTab::Term(TermTab::new("term")));
                        active_tab = tabs.len() - 1;
                        display.set_spi_mhz(20);
                        render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                        redraw_active_workspace(
                            &mut display,
                            &mut tabs[active_tab],
                            &mut prev_term_rows,
                            &cfg,
                        )?;
                    }
                    continue;
                }

                if alt_or_super
                    && ((!shift && !ctrl && evt.keycode == 0x1B)
                        || (shift && evt.keycode == 0x14))
                {
                    close_active_tab(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                    continue;
                }

                // $mod + S -> save session (tabs + running apps) to /sdcard/user/session.ini
                if alt_or_super && !shift && !ctrl && evt.keycode == 0x16 {
                    let (msg, ok) = match save_session(&tabs, active_tab) {
                        Ok(n) => (format!("Session saved ({} tabs)", n), true),
                        Err(e) => (format!("Session save failed: {}", e), false),
                    };
                    show_bar_message(&mut display, &cfg, &msg, ok)?;
                    bar_msg_until = unsafe { sys::esp_timer_get_time() } + 1_800_000;
                    continue;
                }

                // $mod + '-' / $mod + '=' -> 20% step grid (100-80-60-40-20) with floor/ceil rounding
                if alt_or_super && (evt.keycode == 0x2D || evt.keycode == 0x2E) {
                    cfg.brightness = step_backlight_hotkey(evt.keycode == 0x2E);
                    continue;
                }

                let switch_to = if alt_or_super && !shift && !ctrl {
                    match evt.keycode {
                        0x1A => Some(0), // Alt+W -> tab 1
                        0x08 => Some(1), // Alt+E -> tab 2
                        0x15 => Some(2), // Alt+R -> tab 3
                        0x17 => Some(3), // Alt+T -> tab 4
                        0x1C => Some(4), // Alt+Y -> tab 5 (last)
                        0x1E..=0x22 => Some((evt.keycode - 0x1E) as usize),
                        _ => None,
                    }
                } else if (0x3A..=0x3E).contains(&evt.keycode) {
                    Some((evt.keycode - 0x3A) as usize)
                } else {
                    None
                };

                if let Some(idx) = switch_to {
                    if idx < tabs.len() && idx != active_tab {
                        if let AppTab::Elf(e) = &mut tabs[active_tab] {
                            e.menu = None;
                            let _ = e.on_touch(&mut display, &cfg, false, false, 0, 0);
                            e.on_unfocus();
                        }
                        active_tab = idx;
                        if !matches!(&tabs[active_tab], AppTab::Elf(e) if e.is_realtime()) {
                            display.set_spi_mhz(20);
                        }
                        render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                        redraw_active_workspace(
                            &mut display,
                            &mut tabs[active_tab],
                            &mut prev_term_rows,
                            &cfg,
                        )?;
                    }
                    continue;
                }
            }

            if matches!(&tabs[active_tab], AppTab::Elf(e) if e.menu.is_some()) {
                if evt.event_type == 3 && evt.keycode < 0xE0 {
                    let mut finish_choice: Option<Option<u16>> = None;
                    let mut rerender_menu = false;
                    if let AppTab::Elf(e) = &mut tabs[active_tab] {
                        if let Some(ref mut menu) = e.menu {
                            let n_items = menu.items.len().max(1);
                            if evt.keycode == 0x29 || evt.ascii == 0x1B || evt.ascii == b'q' || evt.ascii == b'Q' {
                                finish_choice = Some(None);
                            } else if evt.keycode == 0x52
                                || evt.ascii == b'k'
                                || evt.ascii == b'K'
                                || evt.ascii == b'w'
                                || evt.ascii == b'W'
                            {
                                menu.selected = (menu.selected + n_items - 1) % n_items;
                                rerender_menu = true;
                            } else if evt.keycode == 0x51
                                || evt.ascii == b'j'
                                || evt.ascii == b'J'
                                || evt.ascii == b's'
                                || evt.ascii == b'S'
                            {
                                menu.selected = (menu.selected + 1) % n_items;
                                rerender_menu = true;
                            } else if (b'1'..=b'9').contains(&evt.ascii) {
                                let idx = (evt.ascii - b'1') as usize;
                                if let Some(it) = menu.items.get(idx) {
                                    menu.selected = idx;
                                    if !it.disabled {
                                        finish_choice = Some(Some(it.id));
                                    } else {
                                        rerender_menu = true;
                                    }
                                }
                            } else if evt.keycode == 0x28
                                || evt.ascii == b'\n'
                                || evt.ascii == b'\r'
                                || evt.ascii == b' '
                            {
                                if let Some(it) = menu.items.get(menu.selected) {
                                    if !it.disabled {
                                        finish_choice = Some(Some(it.id));
                                    }
                                }
                            }
                        }
                    }
                    if let Some(choice) = finish_choice {
                        finish_context_menu_selection(
                            &mut display,
                            &mut tabs,
                            &mut active_tab,
                            &mut prev_term_rows,
                            &cfg,
                            choice,
                        )?;
                    } else if rerender_menu {
                        if let AppTab::Elf(e) = &mut tabs[active_tab] {
                            if let Some(ref mut menu) = e.menu {
                                render_context_menu(&mut display, menu, &cfg)?;
                            }
                        }
                    }
                }
                continue;
            }

            if let AppTab::Elf(e) = &mut tabs[active_tab] {
                let prev_title = e.tab_title();
                let should_close = e.on_key(
                    &mut display,
                    &cfg,
                    evt.event_type,
                    evt.keycode,
                    evt.ascii,
                    evt.modifiers,
                );
                if should_close {
                    close_active_tab(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                } else {
                    if e.tab_title() != prev_title {
                        render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                    }
                    activate_pending_menu_if_any(&mut display, &mut tabs[active_tab], &cfg)?;
                    process_pending_elf_launch(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                }
                continue;
            }

            if evt.event_type != 3 || evt.keycode >= 0xE0 {
                continue;
            }

            let mut handled_by_pager = false;
            let mut closed_pager = false;
            if let AppTab::Term(tab) = &mut tabs[active_tab] {
                if let Some(ref mut pager) = tab.pager {
                    handled_by_pager = true;
                    let font = cfg.system_font();
                    let (max_cols, max_rows, _) = terminal_grid_for_font(&font);
                    pager.ensure_wrapped(max_cols);
                    let total = pager.page_count(max_rows);
                    let ctrl = (evt.modifiers & 0x11) != 0;

                    if evt.ascii == b'q'
                        || evt.ascii == b'Q'
                        || evt.ascii == 0x1B
                        || evt.keycode == 0x29
                        || (ctrl && evt.keycode == 0x06)
                    {
                        tab.pager = None;
                        closed_pager = true;
                    } else if evt.ascii == b'b'
                        || evt.ascii == b'B'
                        || evt.keycode == 0x50
                        || evt.keycode == 0x52
                        || evt.keycode == 0x4B
                        || evt.ascii == 0x08
                        || evt.ascii == 0x7F
                    {
                        pager.page = pager.page.saturating_sub(1);
                    } else if evt.ascii == b'n'
                        || evt.ascii == b'N'
                        || evt.keycode == 0x4F
                        || evt.keycode == 0x51
                        || evt.keycode == 0x4E
                        || evt.ascii == b' '
                        || evt.ascii == b'\n'
                        || evt.ascii == b'\r'
                    {
                        if pager.page + 1 < total {
                            pager.page += 1;
                        }
                    } else if evt.keycode == 0x4A || evt.ascii == b'1' || evt.ascii == b'g' {
                        pager.page = 0;
                    } else if evt.keycode == 0x4D || evt.ascii == b'G' {
                        pager.page = total.saturating_sub(1);
                    }
                }
            }

            if handled_by_pager {
                if closed_pager {
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                }
                if let AppTab::Term(tab) = &mut tabs[active_tab] {
                    render_term_tab(&mut display, &mut prev_term_rows, tab, &cfg)?;
                }
                continue;
            }

            let mut effect = lazybox::ShellEffect::None;
            if let AppTab::Term(tab) = &mut tabs[active_tab] {
                if evt.keycode == 0x52 {
                    tab.shell.history_up(&mut tab.buffer);
                } else if evt.keycode == 0x51 {
                    tab.shell.history_down(&mut tab.buffer);
                } else if evt.keycode == 0x50 {
                    tab.shell.cursor_left(&tab.buffer);
                } else if evt.keycode == 0x4F {
                    tab.shell.cursor_right(&tab.buffer);
                } else if evt.keycode == 0x4A || ((evt.modifiers & 0x11) != 0 && evt.keycode == 0x04) {
                    tab.shell.cursor_home();
                } else if evt.keycode == 0x4D || ((evt.modifiers & 0x11) != 0 && evt.keycode == 0x08) {
                    tab.shell.cursor_end(&tab.buffer);
                } else if evt.keycode == 0x4C {
                    tab.shell.delete_char(&mut tab.buffer);
                } else {
                    match evt.ascii {
                        b'\t' => {
                            tab.shell.autocomplete(&mut tab.buffer);
                        }
                        0x08 | 0x7F => {
                            tab.shell.backspace(&mut tab.buffer);
                        }
                        0x1B => {
                            tab.shell.clear_input(&mut tab.buffer);
                        }
                        b'\n' => {
                            if tab.shell.cursor_at_end(&tab.buffer) {
                                if let Some(suffix) = lazybox::inline_suggestion_suffix(
                                    tab.shell.current_input(&tab.buffer),
                                ) {
                                    tab.buffer.push_str(&suffix);
                                }
                            }
                            let cfg_snapshot = cfg;
                            effect = tab.shell.execute_line(&mut tab.buffer, |progress_buf| {
                                let _ = render_terminal(
                                    &mut display,
                                    &mut prev_term_rows,
                                    progress_buf,
                                    None,
                                    &cfg_snapshot,
                                );
                            });
                            last_key_us = unsafe { sys::esp_timer_get_time() };
                        }
                        c if (0x20..=0x7E).contains(&c) => {
                            tab.shell.insert_char(&mut tab.buffer, c as char);
                        }
                        _ => {}
                    }
                }
            }

            match effect {
                lazybox::ShellEffect::None => {
                    if let AppTab::Term(t) = &tabs[active_tab] {
                        render_terminal(&mut display, &mut prev_term_rows, &t.buffer, Some(t.shell.cursor_off), &cfg)?;
                    }
                }
                lazybox::ShellEffect::ReloadConfig => {
                    cfg = config::UserConfig::ensure_and_load().0;
                    let f_spec = config::font_setting();
                    let _ = font_engine::reload_system_font(&f_spec, cfg.font_size, true);
                    rear_btns.reconfigure(&cfg);
                    let _ = wallpaper::reload(&cfg, false);
                    CUR_FONT_SIZE.store(cfg.font_size as i32, Ordering::Relaxed);
                    BAT_FULL_MV.store(cfg.bat_full_mv, Ordering::Relaxed);
                    let _ = set_backlight(cfg.brightness);
                    unsafe {
                        let _ = audio_set_volume(cfg.volume);
                    }
                    tray_state = sample_tray(&bat_adc, cfg.bat_percent);
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                    redraw_active_workspace(
                        &mut display,
                        &mut tabs[active_tab],
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                    render_bottom_bar(&mut display, tray_state, &cfg.theme)?;
                }
                lazybox::ShellEffect::NewTab(title) => {
                    if tabs.len() < MAX_TABS {
                        tabs.push(AppTab::Term(TermTab::new(&title)));
                        active_tab = tabs.len() - 1;
                        render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                        redraw_active_workspace(
                            &mut display,
                            &mut tabs[active_tab],
                            &mut prev_term_rows,
                            &cfg,
                        )?;
                    } else if let AppTab::Term(t) = &tabs[active_tab] {
                        render_terminal(&mut display, &mut prev_term_rows, &t.buffer, Some(t.shell.cursor_off), &cfg)?;
                    }
                }
                lazybox::ShellEffect::OpenElf { elf_path, arg } => {
                    if let Err(err) = open_or_focus_elf(
                        &elf_path,
                        &arg,
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )? {
                        if let AppTab::Term(t) = &mut tabs[active_tab] {
                            let msg = format!("elf: {}", err);
                            t.shell.print_host_error(&mut t.buffer, &msg);
                            render_terminal(&mut display, &mut prev_term_rows, &t.buffer, Some(t.shell.cursor_off), &cfg)?;
                        }
                    }
                }
                lazybox::ShellEffect::OpenPager { title, content } => {
                    if let AppTab::Term(t) = &mut tabs[active_tab] {
                        t.pager = Some(TermPager::new(title, content));
                    }
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                    if let AppTab::Term(t) = &mut tabs[active_tab] {
                        render_term_tab(&mut display, &mut prev_term_rows, t, &cfg)?;
                    }
                }
                lazybox::ShellEffect::CloseTab => {
                    close_active_tab(
                        &mut display,
                        &mut tabs,
                        &mut active_tab,
                        &mut prev_term_rows,
                        &cfg,
                    )?;
                }
            }
        }

        let menu_blocking = matches!(&tabs[active_tab], AppTab::Elf(e) if e.menu.is_some());
        if !menu_blocking && matches!(&tabs[active_tab], AppTab::Elf(e) if e.needs_tick()) {
            if !is_realtime {
                sync_sys_tabs(&tabs, active_tab);
            }
            let prev_title = tabs[active_tab].title();
            let should_close = if let AppTab::Elf(e) = &mut tabs[active_tab] {
                e.on_tick(&mut display, &cfg)
            } else {
                false
            };
            if should_close {
                close_active_tab(
                    &mut display,
                    &mut tabs,
                    &mut active_tab,
                    &mut prev_term_rows,
                    &cfg,
                )?;
            } else {
                if tabs[active_tab].title() != prev_title {
                    render_top_tabs(&mut display, &tabs, active_tab, &cfg)?;
                }
                activate_pending_menu_if_any(&mut display, &mut tabs[active_tab], &cfg)?;
                process_pending_elf_launch(
                    &mut display,
                    &mut tabs,
                    &mut active_tab,
                    &mut prev_term_rows,
                    &cfg,
                )?;
            }
        }
        if !matches!(&tabs[active_tab], AppTab::Elf(e) if e.is_realtime() && e.menu.is_none()) {
            thread::sleep(Duration::from_millis(if is_fast_touch { 6 } else { 12 }));
        }
    }
}
