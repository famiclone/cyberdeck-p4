use crate::prelude::*;
use super::VideoMode;
use cyberdeck_sdk::{config as sdk_cfg, fs};

pub const DOOM_DIR: &str = "/sdcard/user/.doom";
pub const DOOM_CONFIG_PATH: &str = "/sdcard/user/.config/doom.ini";
const LEGACY_DOOM_CONFIG_PATH: &str = "/sdcard/user/.doom/config.ini";

const DEFAULT_DOOM_INI: &str = "\
# P4 Cyberdeck DOOM Configuration (/sdcard/user/.config/doom.ini)

# Difficulty: baby, easy, normal, hard, nightmare
skill = easy

# Show top-left debug line (MAP | FPS | MS)
debug_hud = false

# Default video mode: prog (480x280), turbo (480x280 fast), wide (480x200), 1:1 (320x200)
video_mode = prog

# Always run without holding Shift
always_run = true

# Sound effects enabled & relative volume (0..100)
sfx = true
sfx_volume = 100

# Background music (WAD MUS/MIDI OPL synth) & relative volume (0..100)
music = true
music_volume = 75

# Center crosshair dot
crosshair = false

# Optional default WAD path (empty = auto-search in /sdcard/doom/)
wad = 
";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SkillLevel {
    Baby,
    Easy,
    Normal,
    Hard,
    Nightmare,
}

impl SkillLevel {
    /// Doom WAD `THINGS` skill flag mask (`0x0001` = Skill 1-2, `0x0002` = Skill 3, `0x0004` = Skill 4-5)
    pub fn wad_flag_bit(self) -> u16 {
        match self {
            Self::Baby | Self::Easy => 0x0001,
            Self::Normal => 0x0002,
            Self::Hard | Self::Nightmare => 0x0004,
        }
    }

    pub fn damage_scale(self) -> f32 {
        match self {
            Self::Baby | Self::Easy => 0.5,
            Self::Normal | Self::Hard => 1.0,
            Self::Nightmare => 1.25,
        }
    }

    pub fn fast_monsters(self) -> bool {
        matches!(self, Self::Nightmare)
    }
}

#[derive(Clone)]
pub struct DoomConfig {
    pub skill: SkillLevel,
    pub debug_hud: bool,
    pub video_mode: VideoMode,
    pub always_run: bool,
    pub sfx: bool,
    pub sfx_volume: u8,
    pub music: bool,
    pub music_volume: u8,
    pub crosshair: bool,
    pub wad: String,
}

impl Default for DoomConfig {
    fn default() -> Self {
        Self {
            skill: SkillLevel::Easy,
            debug_hud: false,
            video_mode: VideoMode::Prog480x280,
            always_run: true,
            sfx: true,
            sfx_volume: 100,
            music: true,
            music_volume: 75,
            crosshair: false,
            wad: String::new(),
        }
    }
}

impl DoomConfig {
    pub fn ensure_and_load() -> Self {
        let mut cfg = Self::default();
        if !fs::ensure_sd() {
            return cfg;
        }

        let _ = sdk_cfg::ensure_config_dir();
        let _ = fs::create_dir_all(DOOM_DIR);
        if !fs::exists(DOOM_CONFIG_PATH) {
            if let Ok(legacy_bytes) = fs::read(LEGACY_DOOM_CONFIG_PATH) {
                let _ = fs::write(DOOM_CONFIG_PATH, &legacy_bytes);
            } else {
                let _ = fs::write(DOOM_CONFIG_PATH, DEFAULT_DOOM_INI.as_bytes());
            }
        }

        let Ok(raw_bytes) = fs::read(DOOM_CONFIG_PATH) else {
            return cfg;
        };
        let raw = String::from_utf8_lossy(&raw_bytes);

        let mut saw_skill = false;
        let mut saw_sfx = false;
        let mut saw_music = false;
        for line in raw.lines() {
            let clean = line.split('#').next().unwrap_or("").trim();
            if clean.is_empty() {
                continue;
            }
            let Some((k, v)) = clean.split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches(['"', '\'']);

            match key.as_str() {
                "skill" | "difficulty" => {
                    saw_skill = true;
                    cfg.skill = match val.to_ascii_lowercase().as_str() {
                        "1" | "baby" | "itytd" => SkillLevel::Baby,
                        "2" | "easy" | "hntr" => SkillLevel::Easy,
                        "3" | "normal" | "medium" | "hmp" => SkillLevel::Normal,
                        "4" | "hard" | "uv" | "ultraviolence" => SkillLevel::Hard,
                        "5" | "nightmare" | "nm" => SkillLevel::Nightmare,
                        _ => SkillLevel::Easy,
                    };
                }
                "debug_hud" | "debug" => {
                    cfg.debug_hud = matches!(
                        val.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    );
                }
                "always_run" => {
                    cfg.always_run = !matches!(
                        val.to_ascii_lowercase().as_str(),
                        "0" | "false" | "no" | "off"
                    );
                }
                "sfx" | "sound" => {
                    saw_sfx = true;
                    cfg.sfx = !matches!(
                        val.to_ascii_lowercase().as_str(),
                        "0" | "false" | "no" | "off"
                    );
                }
                "sfx_volume" | "volume" => {
                    cfg.sfx_volume = val.parse::<u8>().unwrap_or(100).min(100);
                }
                "music" | "bgm" => {
                    saw_music = true;
                    cfg.music = !matches!(
                        val.to_ascii_lowercase().as_str(),
                        "0" | "false" | "no" | "off"
                    );
                }
                "music_volume" | "bgm_volume" => {
                    cfg.music_volume = val.parse::<u8>().unwrap_or(75).min(100);
                }
                "crosshair" => {
                    cfg.crosshair = matches!(
                        val.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on"
                    );
                }
                "video_mode" | "video" => {
                    cfg.video_mode = match val.to_ascii_lowercase().as_str() {
                        "turbo" | "interlace" => VideoMode::Turbo480x280,
                        "wide" | "480x200" => VideoMode::Wide480x200,
                        "1:1" | "320x200" | "native" => VideoMode::Native320x200,
                        _ => VideoMode::Prog480x280,
                    };
                }
                "wad" => {
                    if !val.is_empty() {
                        cfg.wad = if val.starts_with('/') {
                            if val.starts_with("/sdcard") {
                                val.to_string()
                            } else {
                                format!("/sdcard{}", val)
                            }
                        } else {
                            format!("/sdcard/{}", val)
                        };
                    }
                }
                _ => {}
            }
        }

        // Backfill newly introduced options into existing config.ini files
        if !saw_skill || !saw_sfx || !saw_music {
            if let Ok(mut f) = fs::File::open_append(DOOM_CONFIG_PATH) {
                if !saw_skill {
                    let _ = f.write_all(
                        b"\n# Difficulty: baby, easy, normal, hard, nightmare\nskill = easy\n",
                    );
                }
                if !saw_sfx {
                    let _ = f.write_all(
                        b"\n# Sound effects enabled & relative volume (0..100)\nsfx = true\nsfx_volume = 100\n",
                    );
                }
                if !saw_music {
                    let _ = f.write_all(
                        b"\n# Background music (WAD MUS/MIDI OPL synth) & relative volume (0..100)\nmusic = true\nmusic_volume = 75\n",
                    );
                }
            }
        }

        cfg
    }
}
