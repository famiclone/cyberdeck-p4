use crate::font_engine::SystemFont;
use embedded_graphics::pixelcolor::{Rgb666, RgbColor};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    sync::{Arc, Mutex, OnceLock},
};

pub const USER_DIR: &str = "/sdcard/user";
pub const FONTS_DIR: &str = "/sdcard/user/fonts";
pub const CONFIG_PATH: &str = "/sdcard/user/config.ini";
pub const ALIASES_PATH: &str = "/sdcard/user/aliases.ini";
const ALT_ALIASES_PATH: &str = "/sdcard/users/aliases.ini";
pub const HISTORY_PATH: &str = "/sdcard/user/history.txt";
pub const WIFI_CONFIG_PATH: &str = "/sdcard/user/wifi.ini";
pub const BT_CONFIG_PATH: &str = "/sdcard/user/bt.ini";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub password: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BtSavedDevice {
    pub bda: String,
    pub name: String,
}

const REAR_BUTTONS_CONFIG_SNIPPET: &str = "\n\
# Rear Panel Tactile Buttons (active-LOW to GND, internal pull-up)\n\
# Default free header pins: GPIO 3 (L4) & GPIO 4 (R4) on left header\n\
l4_pin = 3\n\
r4_pin = 4\n\
# Keys: a..z, A..Z, 0..9, Enter, Space, Esc, Tab, Backspace, Del,\n\
# Up, Down, Left, Right, F1..F12, Shift, Ctrl, Alt, Ctrl+C, Alt+X, none\n\
l4 = a\n\
r4 = Enter\n";

const UNIFIED_THEME_FONT_SNIPPET: &str = "\n\
# System Font (.ttf / .otf in /sdcard/user/fonts/ or 'default' for built-in ProFont)\n\
font = default\n\
\n\
# Unified System Theme Colors (#RRGGBB)\n\
mid = #6B7694\n\
success = #00F59B\n\
error = #FF3358\n\
warning = #FFB800\n\
info = #29ADFF\n\
surface = #111722\n\
accent = #285577\n\
border = #232D42\n";

const DEFAULT_CONFIG_INI: &str = "\
# P4 Cyberdeck User Configuration (/sdcard/user/config.ini)
# Run 'reload' in terminal to apply changes live across all apps.

volume = 75
brightness = 100

# Show battery percentage (no % sign) over the tray battery icon: true / false
bat_percent = false

# System Font: 'default' (built-in ProFont) or any .ttf / .otf file in /user/fonts/
font = default
# Font size in pt/px (7..14, max 14pt)
font_size = 12
# TTF edge rendering: smooth (soft AA), sharp (pixel-snapped, crisp AA), mono (no AA)
font_antialiasing = smooth

# Optional background image (.bmp or .png, e.g. /user/wall.bmp)
# Terminal overlays 0.9 of 'bg' color; Desktop renders raw image.
# wallpaper = /user/paint.bmp

# Rear Panel Tactile Buttons (active-LOW to GND, internal pull-up)
# Default free header pins: GPIO 3 (L4) & GPIO 4 (R4) on left header
l4_pin = 3
r4_pin = 4
# Keys: a..z, A..Z, 0..9, Enter, Space, Esc, Tab, Backspace, Del,
# Up, Down, Left, Right, F1..F12, Shift, Ctrl, Alt, Ctrl+C, Alt+X, none
l4 = a
r4 = Enter

# Unified System & App Theme Colors (#RRGGBB)
bg = #070A10
fg = #E0E8F0
mid = #6B7694
success = #00F59B
error = #FF3358
warning = #FFB800
info = #29ADFF
surface = #111722
accent = #285577
border = #232D42
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyBinding {
    pub keycode: u8,
    pub ascii: u8,
    pub modifiers: u8,
}

#[derive(Clone, Copy)]
pub struct ThemeColors {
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

#[derive(Clone, Copy)]
pub struct UserConfig {
    pub volume: i32,
    pub brightness: i32,
    pub bat_full_mv: i32,
    pub bat_percent: bool,
    pub font_size: u8,
    pub l4_pin: i8,
    pub r4_pin: i8,
    pub l4: Option<KeyBinding>,
    pub r4: Option<KeyBinding>,
    pub theme: ThemeColors,
}

impl Default for UserConfig {
    fn default() -> Self {
        Self {
            volume: 75,
            brightness: 100,
            bat_full_mv: 4107,
            bat_percent: false,
            font_size: 12,
            l4_pin: 3,
            r4_pin: 4,
            l4: Some(KeyBinding {
                keycode: 0x04,
                ascii: b'a',
                modifiers: 0,
            }),
            r4: Some(KeyBinding {
                keycode: 0x28,
                ascii: b'\n',
                modifiers: 0,
            }),
            theme: ThemeColors {
                bg: rgb_hex(0x07, 0x0A, 0x10),
                fg: rgb_hex(0xE0, 0xE8, 0xF0),
                mid: rgb_hex(0x6B, 0x76, 0x94),
                success: rgb_hex(0x00, 0xF5, 0x9B),
                error: rgb_hex(0xFF, 0x33, 0x58),
                warning: rgb_hex(0xFF, 0xB8, 0x00),
                info: rgb_hex(0x29, 0xAD, 0xFF),
                surface: rgb_hex(0x11, 0x17, 0x22),
                accent: rgb_hex(0x28, 0x55, 0x77),
                border: rgb_hex(0x23, 0x2D, 0x42),
            },
        }
    }
}

impl UserConfig {
    #[inline]
    pub fn system_font(&self) -> Arc<SystemFont> {
        crate::font_engine::active_system_font(self.font_size)
    }

    pub fn ensure_and_load() -> (Self, bool) {
        let mut cfg = Self::default();
        let mut wp_raw = String::new();
        let mut font_raw = String::from("default");
        crate::font_engine::set_font_antialiasing(crate::font_engine::FontAntialiasing::DEFAULT);
        if unsafe { !crate::sdcard_is_mounted() } {
            let (rc, _) = crate::mount_sd_info();
            if rc != 0 {
                set_wallpaper_setting(wp_raw);
                set_font_setting(font_raw.clone());
                let _ = crate::font_engine::reload_system_font(&font_raw, cfg.font_size, false);
                return (cfg, false);
            }
        }

        let _ = fs::create_dir_all(USER_DIR);
        let _ = fs::create_dir_all(FONTS_DIR);
        if fs::metadata(CONFIG_PATH).is_err() {
            let _ = fs::write(CONFIG_PATH, DEFAULT_CONFIG_INI.as_bytes());
        }

        let Ok(mut raw) = fs::read_to_string(CONFIG_PATH) else {
            set_wallpaper_setting(wp_raw);
            set_font_setting(font_raw.clone());
            let _ = crate::font_engine::reload_system_font(&font_raw, cfg.font_size, false);
            return (cfg, false);
        };

        let mut modified_cfg = false;
        let has_rear_btn_keys = raw.lines().any(|l| {
            let t = l.trim().trim_start_matches(['#', ';']).trim();
            t.starts_with("l4 ")
                || t.starts_with("l4=")
                || t.starts_with("r4 ")
                || t.starts_with("r4=")
                || t.starts_with("l4_pin")
                || t.starts_with("r4_pin")
        });
        if !has_rear_btn_keys {
            raw.push_str(REAR_BUTTONS_CONFIG_SNIPPET);
            modified_cfg = true;
        }

        let has_unified_theme = raw.lines().any(|l| {
            let t = l.trim();
            !t.starts_with('#')
                && !t.starts_with(';')
                && (t.starts_with("success ")
                    || t.starts_with("success=")
                    || t.starts_with("suceess ")
                    || t.starts_with("suceess=")
                    || t.starts_with("font ")
                    || t.starts_with("font="))
        });
        if !has_unified_theme {
            raw.push_str(UNIFIED_THEME_FONT_SNIPPET);
            modified_cfg = true;
        }
        if modified_cfg {
            let _ = fs::write(CONFIG_PATH, raw.as_bytes());
        }

        let mut explicit_surface = false;
        let mut explicit_mid = false;
        let mut explicit_accent = false;
        let mut explicit_border = false;

        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            let Some((k, v)) = trimmed.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = strip_ini_comment(v).trim_matches(['"', '\'']);

            match key.as_str() {
                "wallpaper" | "bg_image" | "background_image" => {
                    wp_raw = val.trim().to_string();
                }
                "font" | "font_file" | "font_family" => {
                    let f = val.trim();
                    if !f.is_empty() {
                        font_raw = f.to_string();
                    }
                }
                "volume" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.volume = n.clamp(0, 100);
                    }
                }
                "brightness" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.brightness = n.clamp(10, 100);
                    }
                }
                "bat_full_mv" => {
                    if let Ok(n) = val.parse::<i32>() {
                        cfg.bat_full_mv = n.clamp(2000, 5000);
                    }
                }
                "bat_percent" | "battery_percent" => {
                    match val.trim().to_ascii_lowercase().as_str() {
                        "true" | "1" | "on" | "yes" => cfg.bat_percent = true,
                        "false" | "0" | "off" | "no" => cfg.bat_percent = false,
                        _ => {}
                    }
                }
                "font_size" => {
                    if let Ok(sz) = val.parse::<u8>() {
                        cfg.font_size = sz.clamp(7, 14);
                    }
                }
                "font_antialiasing" => {
                    if let Some(mode) = crate::font_engine::FontAntialiasing::parse(val) {
                        crate::font_engine::set_font_antialiasing(mode);
                    }
                }
                "bg" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.bg = c;
                    }
                }
                "fg" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.fg = c;
                    }
                }
                "mid" | "muted" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.mid = c;
                        explicit_mid = true;
                    }
                }
                "success" | "suceess" | "ok" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.success = c;
                    }
                }
                "error" | "err" | "danger" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.error = c;
                    }
                }
                "warning" | "warn" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.warning = c;
                    }
                }
                "info" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.info = c;
                    }
                }
                "surface" | "panel" | "panel_bg" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.surface = c;
                        explicit_surface = true;
                    }
                }
                "accent" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.accent = c;
                        explicit_accent = true;
                    }
                }
                "border" => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.border = c;
                        explicit_border = true;
                    }
                }
                // Legacy fallback aliases so existing user configs keep working seamlessly
                "bar_bg" if !explicit_surface => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.surface = c;
                    }
                }
                "bar_fg" | "tab_inactive_fg" if !explicit_mid => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.mid = c;
                    }
                }
                "tab_active_bg" if !explicit_accent => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.accent = c;
                    }
                }
                "bar_sep" | "tab_active_border" if !explicit_border => {
                    if let Some(c) = parse_hex_color(val) {
                        cfg.theme.border = c;
                    }
                }
                "l4" | "btn_l4" => {
                    cfg.l4 = parse_key_binding(val);
                }
                "r4" | "btn_r4" => {
                    cfg.r4 = parse_key_binding(val);
                }
                "l4_pin" | "l4_gpio" => {
                    if let Ok(p) = val.trim().parse::<i8>() {
                        cfg.l4_pin = p;
                    }
                }
                "r4_pin" | "r4_gpio" => {
                    if let Ok(p) = val.trim().parse::<i8>() {
                        cfg.r4_pin = p;
                    }
                }
                _ => {}
            }
        }

        if !explicit_surface {
            // Subtle lift over custom `bg` if user changed `bg` without setting `surface`
            let r = (cfg.theme.bg.r() as u16 * 3 + cfg.theme.mid.r() as u16) / 4;
            let g = (cfg.theme.bg.g() as u16 * 3 + cfg.theme.mid.g() as u16) / 4;
            let b = (cfg.theme.bg.b() as u16 * 3 + cfg.theme.mid.b() as u16) / 4;
            if cfg.theme.bg != Self::default().theme.bg {
                cfg.theme.surface = Rgb666::new(r as u8, g as u8, b as u8);
            }
        }
        if !explicit_border && cfg.theme.bg != Self::default().theme.bg {
            let r = (cfg.theme.surface.r() as u16 * 2 + cfg.theme.mid.r() as u16) / 3;
            let g = (cfg.theme.surface.g() as u16 * 2 + cfg.theme.mid.g() as u16) / 3;
            let b = (cfg.theme.surface.b() as u16 * 2 + cfg.theme.mid.b() as u16) / 3;
            cfg.theme.border = Rgb666::new(r as u8, g as u8, b as u8);
        }

        set_wallpaper_setting(wp_raw);
        set_font_setting(font_raw.clone());
        let _ = crate::font_engine::reload_system_font(&font_raw, cfg.font_size, false);
        let _ = reload_aliases();
        (cfg, true)
    }
}

/// Persists `bat_full_mv` to `/sdcard/user/config.ini` (updates existing key or appends it).
pub fn save_bat_full_mv(new_full_mv: i32) -> Result<(), String> {
    if unsafe { !crate::sdcard_is_mounted() } {
        return Err(String::from("SD card not mounted"));
    }
    let raw = fs::read_to_string(CONFIG_PATH).unwrap_or_default();
    let new_line = format!("bat_full_mv = {}", new_full_mv);
    let mut found = false;
    let mut out = String::with_capacity(raw.len() + new_line.len() + 2);
    for line in raw.lines() {
        let t = line.trim();
        let is_key = !t.starts_with('#')
            && !t.starts_with(';')
            && t.split_once('=')
                .map(|(k, _)| k.trim().eq_ignore_ascii_case("bat_full_mv"))
                .unwrap_or(false);
        if is_key {
            if !found {
                out.push_str(&new_line);
                out.push('\n');
                found = true;
            }
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !found {
        out.push_str(&new_line);
        out.push('\n');
    }
    fs::write(CONFIG_PATH, out.as_bytes()).map_err(|e| e.to_string())
}

pub fn is_safe_rear_btn_pin(pin: i32) -> bool {
    // Free non-strapping, non-SDMMC, non-Audio, non-LCD, non-WROOM GPIOs on Waveshare ESP32-P4-Pico:
    // - GPIO 3, 4, 5: 40-pin left header (right under GPIO 2 PENIRQ)
    // - GPIO 28..31: board test pads TP5..TP8
    // - GPIO 32, 47, 48: rear 1x7 modular bay (if unused)
    // - GPIO 49..52: expansion / ADC2 block
    matches!(pin, 3..=5 | 28..=32 | 47..=52)
}

pub fn parse_key_binding(raw: &str) -> Option<KeyBinding> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let low_all = t.to_ascii_lowercase();
    if matches!(
        low_all.as_str(),
        "none" | "off" | "disable" | "disabled" | "null"
    ) {
        return None;
    }

    // Literal "+" key
    if t == "+" {
        return Some(KeyBinding {
            keycode: 0x2E,
            ascii: b'+',
            modifiers: 0x02,
        });
    }

    let mut mods: u8 = 0;
    let mut base_token = t;
    while let Some((prefix, rest)) = base_token.split_once('+') {
        let p_low = prefix.trim().to_ascii_lowercase();
        let m = match p_low.as_str() {
            "ctrl" | "control" | "c" if !rest.trim().is_empty() => 0x01,
            "shift" | "s" if !rest.trim().is_empty() => 0x02,
            "alt" | "opt" | "mod" if !rest.trim().is_empty() => 0x04,
            "super" | "gui" | "meta" | "win" if !rest.trim().is_empty() => 0x08,
            _ => break,
        };
        mods |= m;
        base_token = rest.trim();
    }

    let b_low = base_token.to_ascii_lowercase();
    // Named keys
    let named: Option<(u8, u8, u8)> = match b_low.as_str() {
        "enter" | "return" | "ret" => Some((0x28, b'\n', 0)),
        "space" | "spc" => Some((0x2C, b' ', 0)),
        "esc" | "escape" => Some((0x29, 0x1B, 0)),
        "tab" => Some((0x2B, b'\t', 0)),
        "backspace" | "bksp" | "bs" => Some((0x2A, 0x08, 0)),
        "del" | "delete" => Some((0x4C, 0x7F, 0)),
        "up" => Some((0x52, 0, 0)),
        "down" => Some((0x51, 0, 0)),
        "left" => Some((0x50, 0, 0)),
        "right" => Some((0x4F, 0, 0)),
        "home" => Some((0x4A, 0, 0)),
        "end" => Some((0x4D, 0, 0)),
        "pgup" | "pageup" => Some((0x4B, 0, 0)),
        "pgdn" | "pagedown" => Some((0x4E, 0, 0)),
        "f1" => Some((0x3A, 0, 0)),
        "f2" => Some((0x3B, 0, 0)),
        "f3" => Some((0x3C, 0, 0)),
        "f4" => Some((0x3D, 0, 0)),
        "f5" => Some((0x3E, 0, 0)),
        "f6" => Some((0x3F, 0, 0)),
        "f7" => Some((0x40, 0, 0)),
        "f8" => Some((0x41, 0, 0)),
        "f9" => Some((0x42, 0, 0)),
        "f10" => Some((0x43, 0, 0)),
        "f11" => Some((0x44, 0, 0)),
        "f12" => Some((0x45, 0, 0)),
        "ctrl" | "lctrl" => Some((0xE0, 0, 0x01)),
        "shift" | "lshift" => Some((0xE1, 0, 0x02)),
        "alt" | "lalt" | "mod" => Some((0xE2, 0, 0x04)),
        "minus" => Some((0x2D, b'-', 0)),
        "equal" | "equals" => Some((0x2E, b'=', 0)),
        "slash" => Some((0x38, b'/', 0)),
        "backslash" => Some((0x31, b'\\', 0)),
        "comma" => Some((0x36, b',', 0)),
        "dot" | "period" => Some((0x37, b'.', 0)),
        "semicolon" => Some((0x33, b';', 0)),
        "quote" => Some((0x34, b'\'', 0)),
        "grave" | "backtick" => Some((0x35, b'`', 0)),
        "lbracket" => Some((0x2F, b'[', 0)),
        "rbracket" => Some((0x30, b']', 0)),
        _ => None,
    };

    if let Some((kc, asc, extra_m)) = named {
        return Some(KeyBinding {
            keycode: kc,
            ascii: asc,
            modifiers: mods | extra_m,
        });
    }

    if base_token.len() == 1 {
        let ch = base_token.as_bytes()[0];
        let (kc, asc, extra_m) = match ch {
            b'a'..=b'z' => {
                let shift = (mods & 0x22) != 0;
                let a = if shift { ch.to_ascii_uppercase() } else { ch };
                (0x04 + (ch - b'a'), a, 0)
            }
            b'A'..=b'Z' => {
                // Uppercase letter without explicit modifier implies Shift unless Ctrl/Alt chord
                let extra = if mods == 0 { 0x02 } else { 0 };
                let a = if (mods | extra) & 0x22 != 0 {
                    ch
                } else {
                    ch.to_ascii_lowercase()
                };
                (0x04 + (ch - b'A'), a, extra)
            }
            b'1'..=b'9' => (0x1E + (ch - b'1'), ch, 0),
            b'0' => (0x27, b'0', 0),
            b'!' => (0x1E, b'!', 0x02),
            b'@' => (0x1F, b'@', 0x02),
            b'#' => (0x20, b'#', 0x02),
            b'$' => (0x21, b'$', 0x02),
            b'%' => (0x22, b'%', 0x02),
            b'^' => (0x23, b'^', 0x02),
            b'&' => (0x24, b'&', 0x02),
            b'*' => (0x25, b'*', 0x02),
            b'(' => (0x26, b'(', 0x02),
            b')' => (0x27, b')', 0x02),
            b'-' => (0x2D, b'-', 0),
            b'_' => (0x2D, b'_', 0x02),
            b'=' => (0x2E, b'=', 0),
            b'+' => (0x2E, b'+', 0x02),
            b'[' => (0x2F, b'[', 0),
            b'{' => (0x2F, b'{', 0x02),
            b']' => (0x30, b']', 0),
            b'}' => (0x30, b'}', 0x02),
            b'\\' => (0x31, b'\\', 0),
            b'|' => (0x31, b'|', 0x02),
            b';' => (0x33, b';', 0),
            b':' => (0x33, b':', 0x02),
            b'\'' => (0x34, b'\'', 0),
            b'"' => (0x34, b'"', 0x02),
            b'`' => (0x35, b'`', 0),
            b'~' => (0x35, b'~', 0x02),
            b',' => (0x36, b',', 0),
            b'<' => (0x36, b'<', 0x02),
            b'.' => (0x37, b'.', 0),
            b'>' => (0x37, b'>', 0x02),
            b'/' => (0x38, b'/', 0),
            b'?' => (0x38, b'?', 0x02),
            _ => return None,
        };
        return Some(KeyBinding {
            keycode: kc,
            ascii: asc,
            modifiers: mods | extra_m,
        });
    }

    None
}

fn wallpaper_store() -> &'static Mutex<String> {
    static WP_PATH: OnceLock<Mutex<String>> = OnceLock::new();
    WP_PATH.get_or_init(|| Mutex::new(String::new()))
}

fn set_wallpaper_setting(val: String) {
    if let Ok(mut g) = wallpaper_store().lock() {
        *g = val;
    }
}

pub fn wallpaper_setting() -> String {
    wallpaper_store()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn font_store() -> &'static Mutex<String> {
    static FONT_SPEC: OnceLock<Mutex<String>> = OnceLock::new();
    FONT_SPEC.get_or_init(|| Mutex::new(String::from("default")))
}

fn set_font_setting(val: String) {
    if let Ok(mut g) = font_store().lock() {
        *g = val;
    }
}

pub fn font_setting() -> String {
    font_store()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|_| String::from("default"))
}

const DEFAULT_ALIASES_INI: &str = "\
# P4 Cyberdeck Command Aliases (/sdcard/user/aliases.ini)
# Format: <alias> = <elf_path_or_command> [default_args...]
# Run 'reload' or 'alias' in terminal to apply/view changes.

desk = /apps/desktop.elf
desktop = /apps/desktop.elf
paint = /apps/paint.elf
vim = /apps/vim.elf
vi = /apps/vim.elf
doom = /apps/doom.elf
ltop = /apps/ltop.elf
jelly = /apps/jelly.elf
ll = ls -l
";

fn aliases_store() -> &'static Mutex<Option<BTreeMap<String, String>>> {
    static STORE: OnceLock<Mutex<Option<BTreeMap<String, String>>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(None))
}

fn strip_outer_quotes(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 {
        let bytes = t.as_bytes();
        let first = bytes[0];
        if (first == b'"' || first == b'\'') && bytes[t.len() - 1] == first {
            let inner = &t[1..t.len() - 1];
            let mut escaped = false;
            let mut unescaped_mid_quote = false;
            for ch in inner.chars() {
                if escaped {
                    escaped = false;
                } else if ch == '\\' && first == b'"' {
                    escaped = true;
                } else if ch as u8 == first {
                    unescaped_mid_quote = true;
                    break;
                }
            }
            if !unescaped_mid_quote {
                return unescape_ini_str(t);
            }
        }
    }
    t.to_string()
}

fn parse_aliases_into(raw: &str, out: &mut BTreeMap<String, String>) {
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
        if !val.is_empty() {
            out.insert(name.to_string(), val);
        }
    }
}

fn write_aliases_disk(map: &BTreeMap<String, String>) -> Result<(), String> {
    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, info) = crate::mount_sd_info();
        if rc != 0 {
            return Err(info);
        }
    }
    let _ = fs::create_dir_all(USER_DIR);
    let mut out = String::from(
        "# P4 Cyberdeck Command Aliases (/sdcard/user/aliases.ini)\n\
         # Format: <alias> = <elf_path_or_command> [default_args...]\n\
         # Run 'reload' or 'alias' in terminal to apply/view changes.\n\n",
    );
    for (k, v) in map {
        out.push_str(k);
        out.push_str(" = ");
        out.push_str(v);
        out.push('\n');
    }
    fs::write(ALIASES_PATH, out.as_bytes()).map_err(|e| format!("aliases.ini: {}", e))
}

pub fn reload_aliases() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, _) = crate::mount_sd_info();
        if rc != 0 {
            if let Ok(mut guard) = aliases_store().lock() {
                *guard = Some(map.clone());
            }
            return map;
        }
    }

    let _ = fs::create_dir_all(USER_DIR);
    if fs::metadata(ALIASES_PATH).is_err() && fs::metadata(ALT_ALIASES_PATH).is_err() {
        let _ = fs::write(ALIASES_PATH, DEFAULT_ALIASES_INI.as_bytes());
    }

    if let Ok(raw) = fs::read_to_string(ALIASES_PATH) {
        parse_aliases_into(&raw, &mut map);
    }
    if let Ok(raw_alt) = fs::read_to_string(ALT_ALIASES_PATH) {
        parse_aliases_into(&raw_alt, &mut map);
    }

    if let Ok(mut guard) = aliases_store().lock() {
        *guard = Some(map.clone());
    }
    map
}

pub fn get_aliases() -> BTreeMap<String, String> {
    if let Ok(guard) = aliases_store().lock() {
        if let Some(existing) = guard.as_ref() {
            return existing.clone();
        }
    }
    reload_aliases()
}

pub fn set_alias(name: &str, target: &str) -> Result<(), String> {
    let clean_name = name.trim();
    let clean_target = strip_outer_quotes(target);
    if clean_name.is_empty()
        || clean_name
            .chars()
            .any(|c| c.is_whitespace() || c == '/' || c == '=')
    {
        return Err(String::from("invalid alias name"));
    }
    if clean_target.is_empty() {
        return Err(String::from("empty alias target"));
    }
    let mut map = reload_aliases();
    map.insert(clean_name.to_string(), clean_target);
    write_aliases_disk(&map)?;
    if let Ok(mut guard) = aliases_store().lock() {
        *guard = Some(map);
    }
    Ok(())
}

pub fn remove_alias(name: &str) -> Result<bool, String> {
    let clean_name = name.trim();
    let mut map = reload_aliases();
    let existed = map.remove(clean_name).is_some();
    if existed {
        write_aliases_disk(&map)?;
        if let Ok(mut guard) = aliases_store().lock() {
            *guard = Some(map);
        }
    }
    Ok(existed)
}

pub fn load_history() -> Vec<String> {
    if unsafe { !crate::sdcard_is_mounted() } {
        return Vec::new();
    }
    let Ok(txt) = fs::read_to_string(HISTORY_PATH) else {
        return Vec::new();
    };
    let all: Vec<String> = txt
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .map(|l| l.to_string())
        .collect();
    let skip = all.len().saturating_sub(50);
    all.into_iter().skip(skip).collect()
}

pub fn append_history_disk(cmd: &str) {
    if unsafe { !crate::sdcard_is_mounted() } {
        return;
    }
    let _ = fs::create_dir_all(USER_DIR);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(HISTORY_PATH)
    {
        let _ = writeln!(f, "{}", cmd);
    }
}

fn escape_ini_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn unescape_ini_str(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let inner = &t[1..t.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                if let Some(nc) = chars.next() {
                    out.push(nc);
                } else {
                    out.push('\\');
                }
            } else {
                out.push(c);
            }
        }
        out
    } else if t.len() >= 2 && t.starts_with('\'') && t.ends_with('\'') {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

pub fn load_wifi_networks() -> Vec<WifiNetwork> {
    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, _) = crate::mount_sd_info();
        if rc != 0 {
            return Vec::new();
        }
    }
    let Ok(raw) = fs::read_to_string(WIFI_CONFIG_PATH) else {
        return Vec::new();
    };

    let mut nets: Vec<WifiNetwork> = Vec::new();
    let mut cur_ssid = String::new();
    let mut cur_pass = String::new();

    let flush_cur = |nets: &mut Vec<WifiNetwork>, ssid: &mut String, pass: &mut String| {
        if !ssid.is_empty() {
            let s = std::mem::take(ssid);
            let p = std::mem::take(pass);
            if let Some(existing) = nets.iter_mut().find(|n| n.ssid == s) {
                existing.password = p;
            } else {
                nets.push(WifiNetwork { ssid: s, password: p });
            }
        } else {
            pass.clear();
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush_cur(&mut nets, &mut cur_ssid, &mut cur_pass);
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = unescape_ini_str(v);
        match key.as_str() {
            "ssid" => {
                if !cur_ssid.is_empty() {
                    flush_cur(&mut nets, &mut cur_ssid, &mut cur_pass);
                }
                cur_ssid = val;
            }
            "password" | "pass" | "psk" => {
                cur_pass = val;
            }
            _ => {}
        }
    }
    flush_cur(&mut nets, &mut cur_ssid, &mut cur_pass);
    nets
}

pub fn save_wifi_network(ssid: &str, password: &str) -> bool {
    if ssid.is_empty() {
        return false;
    }
    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, _) = crate::mount_sd_info();
        if rc != 0 {
            return false;
        }
    }

    let file_exists = fs::metadata(WIFI_CONFIG_PATH).is_ok();
    let mut nets = load_wifi_networks();
    if file_exists && nets.iter().any(|n| n.ssid == ssid && n.password == password) {
        return true;
    }

    if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
        existing.password = password.to_string();
    } else {
        nets.push(WifiNetwork {
            ssid: ssid.to_string(),
            password: password.to_string(),
        });
    }

    let _ = fs::create_dir_all(USER_DIR);
    let mut out = String::from("# P4 Cyberdeck Saved Wi-Fi Networks (/sdcard/user/wifi.ini)\n");
    for net in &nets {
        out.push_str("\n[network]\n");
        out.push_str("ssid = ");
        out.push_str(&escape_ini_str(&net.ssid));
        out.push('\n');
        out.push_str("password = ");
        out.push_str(&escape_ini_str(&net.password));
        out.push('\n');
    }
    fs::write(WIFI_CONFIG_PATH, out.as_bytes()).is_ok()
}

pub fn parse_bda_mac(s: &str) -> Option<[u8; 6]> {
    let t = s.trim();
    let parts: Vec<&str> = t.split([':', '-']).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut out = [0u8; 6];
    for (i, part) in parts.iter().enumerate() {
        if part.len() != 2 {
            return None;
        }
        out[i] = u8::from_str_radix(part, 16).ok()?;
    }
    Some(out)
}

pub fn format_bda_mac(bda: &[u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        bda[0], bda[1], bda[2], bda[3], bda[4], bda[5]
    )
}

pub fn load_bt_devices() -> Vec<BtSavedDevice> {
    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, _) = crate::mount_sd_info();
        if rc != 0 {
            return Vec::new();
        }
    }
    let Ok(raw) = fs::read_to_string(BT_CONFIG_PATH) else {
        return Vec::new();
    };

    let mut devs: Vec<BtSavedDevice> = Vec::new();
    let mut cur_bda = String::new();
    let mut cur_name = String::new();

    let flush_cur = |devs: &mut Vec<BtSavedDevice>, bda: &mut String, name: &mut String| {
        if let Some(parsed) = parse_bda_mac(bda) {
            let norm_bda = format_bda_mac(&parsed);
            let nm = if name.is_empty() {
                norm_bda.clone()
            } else {
                std::mem::take(name)
            };
            bda.clear();
            name.clear();
            if let Some(existing) = devs.iter_mut().find(|d| d.bda == norm_bda) {
                existing.name = nm;
            } else {
                devs.push(BtSavedDevice {
                    bda: norm_bda,
                    name: nm,
                });
            }
        } else {
            bda.clear();
            name.clear();
        }
    };

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            flush_cur(&mut devs, &mut cur_bda, &mut cur_name);
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = unescape_ini_str(v);
        match key.as_str() {
            "bda" | "mac" | "addr" => {
                if !cur_bda.is_empty() {
                    flush_cur(&mut devs, &mut cur_bda, &mut cur_name);
                }
                cur_bda = val;
            }
            "name" => {
                cur_name = val;
            }
            _ => {}
        }
    }
    flush_cur(&mut devs, &mut cur_bda, &mut cur_name);
    devs
}

pub fn save_bt_device(bda: &str, name: &str) -> bool {
    let Some(parsed) = parse_bda_mac(bda) else {
        return false;
    };
    let norm_bda = format_bda_mac(&parsed);
    let clean_name = if name.trim().is_empty() {
        norm_bda.as_str()
    } else {
        name.trim()
    };

    if unsafe { !crate::sdcard_is_mounted() } {
        let (rc, _) = crate::mount_sd_info();
        if rc != 0 {
            return false;
        }
    }

    let file_exists = fs::metadata(BT_CONFIG_PATH).is_ok();
    let mut devs = load_bt_devices();
    if file_exists
        && devs
            .first()
            .is_some_and(|d| d.bda == norm_bda && d.name == clean_name)
    {
        return true;
    }

    devs.retain(|d| d.bda != norm_bda);
    let owned_name = clean_name.to_string();
    devs.insert(
        0,
        BtSavedDevice {
            bda: norm_bda,
            name: owned_name,
        },
    );

    let _ = fs::create_dir_all(USER_DIR);
    let mut out = String::from("# P4 Cyberdeck Saved Bluetooth Audio Devices (/sdcard/user/bt.ini)\n");
    for dev in &devs {
        out.push_str("\n[device]\n");
        out.push_str("bda = ");
        out.push_str(&escape_ini_str(&dev.bda));
        out.push('\n');
        out.push_str("name = ");
        out.push_str(&escape_ini_str(&dev.name));
        out.push('\n');
    }
    fs::write(BT_CONFIG_PATH, out.as_bytes()).is_ok()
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

#[inline]
pub const fn rgb_hex(r: u8, g: u8, b: u8) -> Rgb666 {
    Rgb666::new(r >> 2, g >> 2, b >> 2)
}

pub fn parse_hex_color(s: &str) -> Option<Rgb666> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(rgb_hex(r, g, b))
}
