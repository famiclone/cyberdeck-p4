//! RP2040 lab cartridge for the Cyberdeck rear expansion bay.
//!
//! Bay wiring: GP0 = UART0 TX -> P4 GPIO 48, GP1 = UART0 RX <- P4 GPIO 47,
//! GP2 = presence (driven LOW), 3V3 + GND from the bay.
//! Measurement: GP26/ADC0 scope probe, GP27/ADC1 DC voltage, GP28/ADC2 test node
//! with reference resistors 1k (GP10), 10k (GP11), 100k (GP12) from each GPIO to GP28.
//! The device under test (resistor / diode anode / continuity) goes between GP28 and GND.
//!
//! Protocol (see `src/modbay.rs` on the Cyberdeck): ASCII command lines in, framed replies out:
//! `A5 5A | status | len u16 LE | payload | crc16 LE` (CRC-16/CCITT-FALSE over status+len+payload).
#![no_std]
#![no_main]

use core::fmt::Write as _;
use embedded_hal::digital::OutputPin;
use panic_halt as _;
use rp2040_hal as hal;

use hal::{
    clocks::Clock,
    fugit::RateExtU32,
    gpio::{FunctionUart, Pins},
    pac,
    uart::{DataBits, StopBits, UartConfig, UartPeripheral},
};

#[link_section = ".boot2"]
#[used]
pub static BOOT2_FIRMWARE: [u8; 256] = rp2040_boot2::BOOT_LOADER_W25Q080;

const XTAL_HZ: u32 = 12_000_000;
const BAUD: u32 = 921_600;
const MODULE_NAME: &str = "scope";
const MODULE_VER: u32 = 1;

/// Cyberdeck app + icon installed onto the SD card when the cartridge is plugged in.
static APP_ELF: &[u8] = include_bytes!("../../sdcard/apps/scope.elf");
static APP_ICO: &[u8] = include_bytes!("../../apps/scope/scope.ico");

const MAX_CHUNK: usize = 1024;
const MAX_SAMPLES: usize = 480;

// ---- raw registers ----
const IO_BANK0: u32 = 0x4001_4000;
const PADS_BANK0: u32 = 0x4001_C000;
const SIO_OUT_SET: u32 = 0xD000_0014;
const SIO_OUT_CLR: u32 = 0xD000_0018;
const SIO_OE_SET: u32 = 0xD000_0024;
const SIO_OE_CLR: u32 = 0xD000_0028;
const ADC_CS: u32 = 0x4004_C000;
const ADC_RESULT: u32 = 0x4004_C004;
const ADC_FCS: u32 = 0x4004_C008;
const ADC_FIFO: u32 = 0x4004_C00C;
const ADC_DIV: u32 = 0x4004_C010;

const CS_EN: u32 = 1 << 0;
const CS_START_ONCE: u32 = 1 << 2;
const CS_START_MANY: u32 = 1 << 3;
const CS_READY: u32 = 1 << 8;
const FCS_EN: u32 = 1 << 0;
const FCS_EMPTY: u32 = 1 << 8;
const FCS_UNDER: u32 = 1 << 10;
const FCS_OVER: u32 = 1 << 11;

const ADC_CLK_HZ: u64 = 48_000_000;
const ADC_SCOPE: u32 = 0; // GP26
const ADC_VOLT: u32 = 1; // GP27
const ADC_TEST: u32 = 2; // GP28

const REF_PINS: [(u32, u32); 3] = [(10, 1_000), (11, 10_000), (12, 100_000)];

#[inline(always)]
unsafe fn wr(addr: u32, v: u32) {
    core::ptr::write_volatile(addr as *mut u32, v)
}

#[inline(always)]
unsafe fn rd(addr: u32) -> u32 {
    core::ptr::read_volatile(addr as *const u32)
}

fn crc16_ccitt(data: &[u8], mut crc: u16) -> u16 {
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Analog pads (GP26..28): input buffer off, output disabled, no pulls; FUNCSEL = NULL.
fn setup_analog_pins() {
    for gpio in 26..=28u32 {
        unsafe {
            wr(PADS_BANK0 + 4 + 4 * gpio, 1 << 7);
            wr(IO_BANK0 + 8 * gpio + 4, 31);
        }
    }
}

/// Reference-resistor pins: SIO function, 4 mA drive, no pulls, start hi-Z.
fn setup_ref_pins() {
    for &(gpio, _) in &REF_PINS {
        unsafe {
            wr(PADS_BANK0 + 4 + 4 * gpio, (1 << 6) | (1 << 4));
            wr(IO_BANK0 + 8 * gpio + 4, 5);
            wr(SIO_OE_CLR, 1 << gpio);
            wr(SIO_OUT_CLR, 1 << gpio);
        }
    }
}

fn release_ref_pins() {
    let mask = REF_PINS.iter().fold(0u32, |m, &(g, _)| m | (1 << g));
    unsafe {
        wr(SIO_OE_CLR, mask);
        wr(SIO_OUT_CLR, mask);
    }
}

fn drive_ref_pin(gpio: u32) {
    release_ref_pins();
    unsafe {
        wr(SIO_OUT_SET, 1 << gpio);
        wr(SIO_OE_SET, 1 << gpio);
    }
}

fn adc_read_once(ch: u32) -> u16 {
    unsafe {
        wr(ADC_CS, CS_EN | (ch << 12));
        while rd(ADC_CS) & CS_READY == 0 {}
        wr(ADC_CS, CS_EN | (ch << 12) | CS_START_ONCE);
        cortex_m::asm::delay(16);
        while rd(ADC_CS) & CS_READY == 0 {}
        (rd(ADC_RESULT) & 0x0FFF) as u16
    }
}

fn adc_avg(ch: u32, n: u32) -> u32 {
    let _ = adc_read_once(ch); // settle after mux switch
    let mut sum = 0u32;
    for _ in 0..n {
        sum += adc_read_once(ch) as u32;
    }
    sum / n
}

fn fifo_drain() {
    unsafe {
        while rd(ADC_FCS) & FCS_EMPTY == 0 {
            let _ = rd(ADC_FIFO);
        }
        wr(ADC_FCS, FCS_UNDER | FCS_OVER);
    }
}

/// Free-running capture of `buf.len()` samples on ADC0 at ~`rate` Hz. Returns the actual rate.
fn capture(rate: u32, buf: &mut [u16]) -> u32 {
    let rate = rate.clamp(100, 500_000) as u64;
    let div_x256 = ((ADC_CLK_HZ * 256) / rate).max(96 * 256) - 256;
    let actual = ((ADC_CLK_HZ * 256) / (div_x256 + 256)) as u32;
    unsafe {
        wr(ADC_CS, CS_EN | (ADC_SCOPE << 12));
        while rd(ADC_CS) & CS_READY == 0 {}
        wr(ADC_FCS, 0);
        fifo_drain();
        wr(ADC_DIV, (div_x256 as u32) & 0x00FF_FFFF);
        wr(ADC_FCS, FCS_EN | (1 << 24));
        wr(ADC_CS, CS_EN | (ADC_SCOPE << 12) | CS_START_MANY);
        for s in buf.iter_mut() {
            while (rd(ADC_FCS) >> 16) & 0xF == 0 {}
            *s = (rd(ADC_FIFO) & 0x0FFF) as u16;
        }
        wr(ADC_CS, CS_EN | (ADC_SCOPE << 12));
        while rd(ADC_CS) & CS_READY == 0 {}
        wr(ADC_FCS, 0);
        fifo_drain();
        wr(ADC_DIV, 0);
    }
    actual
}

/// Resistance on the test node using reference resistor `r_ref` driven from `gpio`.
/// Returns (ohms, raw) with ohms = -1 when the node reads open.
fn measure_r(gpio: u32, r_ref: u32, delay: &mut cortex_m::delay::Delay) -> (i32, u32) {
    drive_ref_pin(gpio);
    delay.delay_ms(if r_ref >= 100_000 { 4 } else { 1 });
    let raw = adc_avg(ADC_TEST, 32);
    release_ref_pins();
    if raw >= 4060 {
        return (-1, raw);
    }
    let ohms = (r_ref as u64 * raw as u64) / (4095 - raw) as u64;
    (ohms.min(i32::MAX as u64) as i32, raw)
}

fn dmm(mode: u8, delay: &mut cortex_m::delay::Delay) -> i32 {
    match mode {
        b'V' => (adc_avg(ADC_VOLT, 64) * 3300 / 4095) as i32,
        b'R' => {
            // Auto-range: pick the reference that puts the node closest to mid-scale.
            let mut best: Option<(i32, u32)> = None;
            for &(gpio, r_ref) in &REF_PINS {
                let (ohms, raw) = measure_r(gpio, r_ref, delay);
                if ohms < 0 {
                    continue;
                }
                let dist = (raw as i32 - 2048).unsigned_abs();
                if best.map_or(true, |(_, d)| dist < d) {
                    best = Some((ohms, dist));
                }
            }
            best.map_or(-1, |(o, _)| o)
        }
        b'D' => {
            drive_ref_pin(REF_PINS[0].0);
            delay.delay_ms(1);
            let raw = adc_avg(ADC_TEST, 32);
            release_ref_pins();
            if raw >= 4000 {
                -1
            } else {
                (raw * 3300 / 4095) as i32
            }
        }
        b'C' => measure_r(REF_PINS[0].0, REF_PINS[0].1, delay).0,
        _ => i32::MIN,
    }
}

/// Fixed-size text writer for small ASCII replies.
struct TextBuf {
    buf: [u8; 128],
    len: usize,
}

impl core::fmt::Write for TextBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let b = s.as_bytes();
        let n = b.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&b[..n]);
        self.len += n;
        Ok(())
    }
}

fn parse_args<const N: usize>(rest: &str) -> Option<[u32; N]> {
    let mut out = [0u32; N];
    let mut it = rest.split_ascii_whitespace();
    for slot in out.iter_mut() {
        *slot = it.next()?.parse().ok()?;
    }
    Some(out)
}

#[rp2040_hal::entry]
fn main() -> ! {
    let mut pac = pac::Peripherals::take().unwrap();
    let core = pac::CorePeripherals::take().unwrap();
    let mut watchdog = hal::Watchdog::new(pac.WATCHDOG);
    let clocks = hal::clocks::init_clocks_and_plls(
        XTAL_HZ,
        pac.XOSC,
        pac.CLOCKS,
        pac.PLL_SYS,
        pac.PLL_USB,
        &mut pac.RESETS,
        &mut watchdog,
    )
    .ok()
    .unwrap();
    let sio = hal::Sio::new(pac.SIO);
    let pins = Pins::new(pac.IO_BANK0, pac.PADS_BANK0, sio.gpio_bank0, &mut pac.RESETS);
    let mut delay = cortex_m::delay::Delay::new(core.SYST, clocks.system_clock.freq().to_Hz());

    // Presence: tell the Cyberdeck a module is plugged in.
    let mut present = pins.gpio2.into_push_pull_output();
    let _ = present.set_low();

    let uart_pins = (
        pins.gpio0.into_function::<FunctionUart>(),
        pins.gpio1.into_function::<FunctionUart>(),
    );
    let uart = UartPeripheral::new(pac.UART0, uart_pins, &mut pac.RESETS)
        .enable(
            UartConfig::new(BAUD.Hz(), DataBits::Eight, None, StopBits::One),
            clocks.peripheral_clock.freq(),
        )
        .unwrap();

    let _adc = hal::Adc::new(pac.ADC, &mut pac.RESETS);
    setup_analog_pins();
    setup_ref_pins();

    let elf_crc = crc32(APP_ELF);
    let mut ident = TextBuf {
        buf: [0; 128],
        len: 0,
    };
    let _ = write!(
        ident,
        "name={};ver={};elf={};crc={:08x};ico={}",
        MODULE_NAME,
        MODULE_VER,
        APP_ELF.len(),
        elf_crc,
        APP_ICO.len()
    );

    let send = |status: u8, payload: &[u8]| {
        let len = payload.len().min(u16::MAX as usize) as u16;
        let hdr = [status, (len & 0xFF) as u8, (len >> 8) as u8];
        let crc = crc16_ccitt(payload, crc16_ccitt(&hdr, 0xFFFF));
        uart.write_full_blocking(&[0xA5, 0x5A]);
        uart.write_full_blocking(&hdr);
        uart.write_full_blocking(payload);
        uart.write_full_blocking(&crc.to_le_bytes());
    };

    let mut line = [0u8; 96];
    let mut line_len = 0usize;
    let mut cap = [0u16; MAX_SAMPLES * 2];
    let mut out = [0u8; 6 + MAX_SAMPLES * 2];

    loop {
        let mut b = [0u8; 1];
        if uart.read_full_blocking(&mut b).is_err() {
            line_len = 0;
            continue;
        }
        match b[0] {
            b'\r' => continue,
            b'\n' => {}
            c => {
                if line_len < line.len() {
                    line[line_len] = c;
                    line_len += 1;
                } else {
                    line_len = 0;
                }
                continue;
            }
        }
        let cmd = core::str::from_utf8(&line[..line_len]).unwrap_or("").trim();
        line_len = 0;
        let (op, rest) = cmd.split_once(' ').unwrap_or((cmd, ""));
        match op {
            "ID" => send(0, &ident.buf[..ident.len]),
            "RE" | "RI" => {
                let data = if op == "RE" { APP_ELF } else { APP_ICO };
                match parse_args::<2>(rest) {
                    Some([off, len])
                        if (len as usize) <= MAX_CHUNK
                            && (off as usize).saturating_add(len as usize) <= data.len() =>
                    {
                        send(0, &data[off as usize..(off + len) as usize]);
                    }
                    _ => send(1, &[]),
                }
            }
            "SC" => match parse_args::<4>(rest) {
                Some([rate, n, trig, level]) => {
                    let n = (n as usize).clamp(16, MAX_SAMPLES);
                    let level = level.min(4095) as u16;
                    // Capture 2n so a trigger point can be found with n/8 pre-trigger.
                    let actual = capture(rate, &mut cap[..n * 2]);
                    let pre = n / 8;
                    let mut start = 0usize;
                    let mut trig_idx = 0xFFFFu16;
                    if trig == 1 || trig == 2 {
                        for i in (pre + 1)..(n + pre) {
                            let (p, c) = (cap[i - 1], cap[i]);
                            let hit = if trig == 1 {
                                p < level && c >= level
                            } else {
                                p > level && c <= level
                            };
                            if hit {
                                start = i - pre;
                                trig_idx = pre as u16;
                                break;
                            }
                        }
                    }
                    out[0..4].copy_from_slice(&actual.to_le_bytes());
                    out[4..6].copy_from_slice(&trig_idx.to_le_bytes());
                    for (k, &s) in cap[start..start + n].iter().enumerate() {
                        out[6 + 2 * k..8 + 2 * k].copy_from_slice(&s.to_le_bytes());
                    }
                    send(0, &out[..6 + 2 * n]);
                }
                None => send(1, &[]),
            },
            "DM" => {
                let mode = rest.trim().bytes().next().unwrap_or(b'V').to_ascii_uppercase();
                let val = dmm(mode, &mut delay);
                if val == i32::MIN {
                    send(1, &[]);
                } else {
                    let mut t = TextBuf {
                        buf: [0; 128],
                        len: 0,
                    };
                    let _ = write!(t, "m={};val={}", mode as char, val);
                    send(0, &t.buf[..t.len]);
                }
            }
            _ => send(1, &[]),
        }
    }
}
