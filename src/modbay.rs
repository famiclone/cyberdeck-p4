//! Rear modular bay (1x7 header) driver for "cartridge" modules such as the RP2040 lab.
//!
//! Wiring (docs.md 2.7): pin 5 `GPIO 47` = P4 TX -> module RX, pin 6 `GPIO 48` = P4 RX <- module TX,
//! pin 7 `GPIO 32` = presence (pulled up on P4, driven LOW by a powered module).
//!
//! Protocol: host sends one ASCII line per command (`CMD args\n`). The module answers with a frame:
//! `A5 5A | status u8 | len u16 LE | payload[len] | crc16 LE` (CRC-16/CCITT-FALSE over status+len+payload).
//! Commands: `ID`, `RE <off> <len>` (ELF bytes), `RI <off> <len>` (icon bytes),
//! `SC <rate_hz> <n> <trig> <level>` (scope capture), `DM <V|R|D|C>` (multimeter).

use esp_idf_sys as sys;
use std::{
    fs,
    io::Write,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
};

const UART_NUM: sys::uart_port_t = sys::uart_port_t_UART_NUM_2;
const PIN_TX: i32 = 47;
const PIN_RX: i32 = 48;
const PIN_PRESENT: i32 = 32;
const BAUD: i32 = 921_600;
const APPS_DIR: &str = "/sdcard/apps";
const ICONS_DIR: &str = "/sdcard/user/icons";
const CHUNK: usize = 1024;
const POLL_INTERVAL_US: i64 = 150_000;
const BOOT_SETTLE_US: i64 = 400_000;
const ID_RETRY_US: i64 = 2_000_000;

pub const ERR_NOT_CONNECTED: i32 = -1;
pub const ERR_TIMEOUT: i32 = -2;
pub const ERR_CRC: i32 = -3;
pub const ERR_DEVICE: i32 = -4;
pub const ERR_OVERFLOW: i32 = -5;
pub const ERR_ARG: i32 = -6;

static UART_READY: AtomicBool = AtomicBool::new(false);
static PRESENT: AtomicBool = AtomicBool::new(false);
static CONNECTED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct BayState {
    module_name: String,
    present_since_us: i64,
    last_poll_us: i64,
    next_id_try_us: i64,
    stable_low: u8,
    stable_high: u8,
}

/// Event reported to the main loop for user feedback.
pub enum ModEvent {
    Connected { name: String, installed: bool },
    Disconnected { name: String },
    Error(String),
}

struct ModInfo {
    name: String,
    elf_size: usize,
    elf_crc: u32,
    ico_size: usize,
}

fn state() -> &'static Mutex<BayState> {
    static S: OnceLock<Mutex<BayState>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(BayState::default()))
}

/// Serializes UART transactions (main loop installer vs. ELF apps / their worker threads).
fn uart_lock() -> &'static Mutex<()> {
    static L: OnceLock<Mutex<()>> = OnceLock::new();
    L.get_or_init(|| Mutex::new(()))
}

fn now_us() -> i64 {
    unsafe { sys::esp_timer_get_time() }
}

fn ms_to_ticks(ms: u32) -> u32 {
    ((ms as u64 * sys::CONFIG_FREERTOS_HZ as u64) / 1000).max(1) as u32
}

pub fn crc16_ccitt(data: &[u8], mut crc: u16) -> u16 {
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

pub fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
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

/// Configures the presence pin and the UART. Safe to call once at boot.
pub fn init() {
    unsafe {
        let _ = sys::gpio_reset_pin(PIN_PRESENT as _);
        let _ = sys::gpio_set_direction(PIN_PRESENT as _, sys::gpio_mode_t_GPIO_MODE_INPUT);
        let _ = sys::gpio_set_pull_mode(PIN_PRESENT as _, sys::gpio_pull_mode_t_GPIO_PULLUP_ONLY);

        let mut cfg: sys::uart_config_t = core::mem::zeroed();
        cfg.baud_rate = BAUD;
        cfg.data_bits = sys::uart_word_length_t_UART_DATA_8_BITS;
        cfg.parity = sys::uart_parity_t_UART_PARITY_DISABLE;
        cfg.stop_bits = sys::uart_stop_bits_t_UART_STOP_BITS_1;
        cfg.flow_ctrl = sys::uart_hw_flowcontrol_t_UART_HW_FLOWCTRL_DISABLE;
        cfg.__bindgen_anon_1.source_clk = sys::soc_periph_uart_clk_src_legacy_t_UART_SCLK_DEFAULT;

        if sys::uart_driver_install(UART_NUM, 8192, 0, 0, core::ptr::null_mut(), 0) != sys::ESP_OK {
            println!("modbay: uart_driver_install failed");
            return;
        }
        if sys::uart_param_config(UART_NUM, &cfg) != sys::ESP_OK
            || sys::uart_set_pin(
                UART_NUM,
                PIN_TX,
                PIN_RX,
                sys::UART_PIN_NO_CHANGE,
                sys::UART_PIN_NO_CHANGE,
            ) != sys::ESP_OK
        {
            println!("modbay: uart config failed");
            return;
        }
    }
    UART_READY.store(true, Ordering::Release);
}

fn pin_present() -> bool {
    unsafe { sys::gpio_get_level(PIN_PRESENT as _) == 0 }
}

pub fn is_connected() -> bool {
    CONNECTED.load(Ordering::Acquire)
}

pub fn module_name() -> Option<String> {
    if !is_connected() {
        return None;
    }
    state().lock().ok().map(|s| s.module_name.clone())
}

fn read_exact_timeout(buf: &mut [u8], deadline_us: i64) -> bool {
    let mut got = 0usize;
    while got < buf.len() {
        let remain_ms = ((deadline_us - now_us()) / 1000).max(0) as u32;
        if remain_ms == 0 {
            return false;
        }
        let n = unsafe {
            sys::uart_read_bytes(
                UART_NUM,
                buf[got..].as_mut_ptr() as *mut core::ffi::c_void,
                (buf.len() - got) as u32,
                ms_to_ticks(remain_ms.min(50)),
            )
        };
        if n > 0 {
            got += n as usize;
        } else if n < 0 {
            return false;
        }
    }
    true
}

/// Raw transaction (no connection check). Returns payload length or a negative `ERR_*`.
fn transact(cmd: &str, out: &mut [u8], timeout_ms: u32) -> i32 {
    if !UART_READY.load(Ordering::Acquire) {
        return ERR_NOT_CONNECTED;
    }
    let Ok(_guard) = uart_lock().lock() else {
        return ERR_DEVICE;
    };
    let mut line = cmd.trim().to_string();
    if line.is_empty() || line.len() > 120 || line.contains('\n') {
        return ERR_ARG;
    }
    line.push('\n');
    unsafe {
        let _ = sys::uart_flush_input(UART_NUM);
        sys::uart_write_bytes(UART_NUM, line.as_ptr() as *const core::ffi::c_void, line.len());
    }

    let deadline = now_us() + (timeout_ms.max(20) as i64) * 1000;
    // Sync on A5 5A
    let mut prev = 0u8;
    loop {
        let mut b = [0u8; 1];
        if !read_exact_timeout(&mut b, deadline) {
            return ERR_TIMEOUT;
        }
        if prev == 0xA5 && b[0] == 0x5A {
            break;
        }
        prev = b[0];
    }
    let mut hdr = [0u8; 3];
    if !read_exact_timeout(&mut hdr, deadline) {
        return ERR_TIMEOUT;
    }
    let status = hdr[0];
    let len = u16::from_le_bytes([hdr[1], hdr[2]]) as usize;
    let mut crc = crc16_ccitt(&hdr, 0xFFFF);

    // Read payload; bytes beyond `out` capacity are consumed and discarded.
    let keep = len.min(out.len());
    if !read_exact_timeout(&mut out[..keep], deadline) {
        return ERR_TIMEOUT;
    }
    crc = crc16_ccitt(&out[..keep], crc);
    let mut skipped = len - keep;
    let mut scratch = [0u8; 64];
    while skipped > 0 {
        let n = skipped.min(scratch.len());
        if !read_exact_timeout(&mut scratch[..n], deadline) {
            return ERR_TIMEOUT;
        }
        crc = crc16_ccitt(&scratch[..n], crc);
        skipped -= n;
    }
    let mut tail = [0u8; 2];
    if !read_exact_timeout(&mut tail, deadline) {
        return ERR_TIMEOUT;
    }
    if u16::from_le_bytes(tail) != crc {
        return ERR_CRC;
    }
    if status != 0 {
        return ERR_DEVICE;
    }
    if keep < len {
        return ERR_OVERFLOW;
    }
    len as i32
}

/// Public command entry point used by ELF apps (via ABI). Requires an identified module.
pub fn command(cmd: &str, out: &mut [u8], timeout_ms: u32) -> i32 {
    if !is_connected() || !pin_present() {
        return ERR_NOT_CONNECTED;
    }
    transact(cmd, out, timeout_ms)
}

fn transact_retry(cmd: &str, out: &mut [u8], timeout_ms: u32, tries: u32) -> i32 {
    let mut rc = ERR_TIMEOUT;
    for _ in 0..tries {
        rc = transact(cmd, out, timeout_ms);
        if rc >= 0 || rc == ERR_ARG || rc == ERR_OVERFLOW {
            break;
        }
    }
    rc
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 16
        && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && n != "desktop"
}

fn query_ident() -> Result<ModInfo, String> {
    let mut buf = [0u8; 256];
    let rc = transact_retry("ID", &mut buf, 300, 3);
    if rc < 0 {
        return Err(format!("no answer from module ({})", rc));
    }
    let text = String::from_utf8_lossy(&buf[..rc as usize]).into_owned();
    let mut info = ModInfo {
        name: String::new(),
        elf_size: 0,
        elf_crc: 0,
        ico_size: 0,
    };
    for kv in text.split(';') {
        let Some((k, v)) = kv.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "name" => info.name = v.to_ascii_lowercase(),
            "elf" => info.elf_size = v.parse().unwrap_or(0),
            "crc" => info.elf_crc = u32::from_str_radix(v, 16).unwrap_or(0),
            "ico" => info.ico_size = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    if !valid_name(&info.name) {
        return Err(format!("invalid module name '{}'", info.name));
    }
    Ok(info)
}

fn marker_path(name: &str) -> String {
    format!("{}/{}.mod", APPS_DIR, name)
}

fn read_marker(path: &str) -> Option<(String, u32)> {
    let raw = fs::read_to_string(path).ok()?;
    let mut module = String::new();
    let mut crc = 0u32;
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "module" => module = v.trim().to_string(),
                "crc" => crc = u32::from_str_radix(v.trim(), 16).unwrap_or(0),
                _ => {}
            }
        }
    }
    if module.is_empty() {
        None
    } else {
        Some((module, crc))
    }
}

/// Downloads `size` bytes with `RE`/`RI` chunks into `dst`, returning the CRC32 of the data.
fn download(kind: &str, size: usize, dst: &mut dyn Write) -> Result<u32, String> {
    let mut buf = vec![0u8; CHUNK];
    let mut off = 0usize;
    let mut crc = 0u32;
    while off < size {
        let len = (size - off).min(CHUNK);
        let cmd = format!("{} {} {}", kind, off, len);
        let rc = transact_retry(&cmd, &mut buf[..len], 600, 4);
        if rc != len as i32 {
            return Err(format!("{} chunk @{} failed ({})", kind, off, rc));
        }
        crc = crc32_update(crc, &buf[..len]);
        dst.write_all(&buf[..len]).map_err(|e| e.to_string())?;
        off += len;
    }
    Ok(crc)
}

fn ensure_alias(name: &str) {
    let aliases = crate::config::get_aliases();
    if aliases.contains_key(name) {
        return;
    }
    let mut raw = fs::read_to_string(crate::config::ALIASES_PATH).unwrap_or_default();
    if !raw.is_empty() && !raw.ends_with('\n') {
        raw.push('\n');
    }
    raw.push_str(&format!("{} = /apps/{}.elf\n", name, name));
    if fs::write(crate::config::ALIASES_PATH, raw).is_ok() {
        let _ = crate::config::reload_aliases();
    }
}

/// Copies the module's app into `/sdcard/apps` if missing or outdated. Returns `true` if written.
fn install(info: &ModInfo) -> Result<bool, String> {
    if unsafe { !crate::sdcard_is_mounted() } {
        return Err(String::from("SD card not mounted"));
    }
    let _ = fs::create_dir_all(APPS_DIR);
    let elf_path = format!("{}/{}.elf", APPS_DIR, info.name);
    let marker = marker_path(&info.name);
    let up_to_date = read_marker(&marker).is_some_and(|(m, c)| m == info.name && c == info.elf_crc)
        && fs::metadata(&elf_path).is_ok_and(|m| m.len() as usize == info.elf_size);

    let mut written = false;
    if !up_to_date {
        if info.elf_size == 0 || info.elf_size > 4 * 1024 * 1024 {
            return Err(format!("bad ELF size {}", info.elf_size));
        }
        let tmp = format!("{}/{}.tmp", APPS_DIR, info.name);
        let crc = {
            let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
            let crc = download("RE", info.elf_size, &mut f);
            let _ = f.flush();
            crc
        };
        let crc = match crc {
            Ok(c) => c,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if crc != info.elf_crc {
            let _ = fs::remove_file(&tmp);
            return Err(format!("ELF CRC mismatch {:08x} != {:08x}", crc, info.elf_crc));
        }
        let _ = fs::remove_file(&elf_path);
        fs::rename(&tmp, &elf_path).map_err(|e| e.to_string())?;
        fs::write(
            &marker,
            format!("module={}\ncrc={:08x}\n", info.name, info.elf_crc),
        )
        .map_err(|e| e.to_string())?;
        written = true;
    }

    let ico_path = format!("{}/{}.ico", ICONS_DIR, info.name);
    if info.ico_size > 0 && info.ico_size <= 16 * 1024 && fs::metadata(&ico_path).is_err() {
        let mut data: Vec<u8> = Vec::with_capacity(info.ico_size);
        if download("RI", info.ico_size, &mut data).is_ok() {
            let _ = fs::create_dir_all(ICONS_DIR);
            let _ = fs::write(&ico_path, &data);
        }
    }
    ensure_alias(&info.name);
    crate::lazybox::invalidate_command_cache();
    Ok(written)
}

fn set_disconnected(st: &mut BayState) -> Option<ModEvent> {
    PRESENT.store(false, Ordering::Release);
    if CONNECTED.swap(false, Ordering::AcqRel) {
        let name = core::mem::take(&mut st.module_name);
        crate::lazybox::invalidate_command_cache();
        return Some(ModEvent::Disconnected { name });
    }
    st.module_name.clear();
    None
}

/// Call periodically from the main loop. Detects plug/unplug, identifies the module and
/// installs its app. `on_status` is invoked before long operations (e.g. "installing...").
pub fn poll(on_status: &mut dyn FnMut(&str)) -> Option<ModEvent> {
    if !UART_READY.load(Ordering::Acquire) {
        return None;
    }
    let now = now_us();
    let Ok(mut st) = state().lock() else {
        return None;
    };
    if now - st.last_poll_us < POLL_INTERVAL_US {
        return None;
    }
    st.last_poll_us = now;

    // Debounce presence (3 consecutive samples)
    if pin_present() {
        st.stable_high = 0;
        st.stable_low = st.stable_low.saturating_add(1);
    } else {
        st.stable_low = 0;
        st.stable_high = st.stable_high.saturating_add(1);
    }

    if st.stable_high >= 2 {
        return set_disconnected(&mut st);
    }
    if st.stable_low < 3 {
        return None;
    }
    if !PRESENT.swap(true, Ordering::AcqRel) {
        st.present_since_us = now;
        st.next_id_try_us = now + BOOT_SETTLE_US;
        return None;
    }
    if CONNECTED.load(Ordering::Acquire) || now < st.next_id_try_us {
        return None;
    }

    st.next_id_try_us = now + ID_RETRY_US;
    drop(st);
    let info = match query_ident() {
        Ok(i) => i,
        Err(e) => return Some(ModEvent::Error(e)),
    };
    on_status(&format!("Module '{}': checking app...", info.name));
    let result = install(&info);
    let Ok(mut st) = state().lock() else {
        return None;
    };
    match result {
        Ok(installed) => {
            st.module_name = info.name.clone();
            CONNECTED.store(true, Ordering::Release);
            Some(ModEvent::Connected {
                name: info.name,
                installed,
            })
        }
        Err(e) => Some(ModEvent::Error(format!("install '{}' failed: {}", info.name, e))),
    }
}

/// Normalizes `/sdcard/apps/x.elf`, `/apps/x.elf` or `apps/x.elf` to the absolute marker path.
fn marker_for_elf(elf_path: &str) -> Option<String> {
    let p = elf_path.trim();
    let lower = p.to_ascii_lowercase();
    let stem_path = lower.strip_suffix(".elf")?;
    let abs = if stem_path.starts_with("/sdcard/") {
        stem_path.to_string()
    } else {
        format!("/sdcard/{}", stem_path.trim_start_matches('/'))
    };
    Some(format!("{}.mod", abs))
}

/// `false` only for module-bound apps whose module is not currently connected.
pub fn app_available(elf_path: &str) -> bool {
    let Some(marker) = marker_for_elf(elf_path) else {
        return true;
    };
    let Some((module, _)) = read_marker(&marker) else {
        return true;
    };
    module_name().is_some_and(|n| n == module)
}

/// Human-readable launch error for module-bound apps, or `None` if the app may start.
pub fn launch_block_reason(elf_path: &str) -> Option<String> {
    if app_available(elf_path) {
        None
    } else {
        Some(String::from("module not connected (rear expansion bay)"))
    }
}
