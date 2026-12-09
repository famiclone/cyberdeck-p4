#![no_std]
#![no_main]

extern crate alloc;

pub(crate) mod prelude {
    pub use crate::math::FloatExt;
    pub use alloc::{
        boxed::Box,
        format,
        string::{String, ToString},
        sync::Arc,
        vec,
        vec::Vec,
    };
}

mod math;
pub mod bsp;
pub mod combat;
pub mod doom_cfg;
pub mod music;
pub mod sfx;
pub mod sprites;
pub mod wad;
pub mod world;

use crate::prelude::*;
use bsp::{BspRenderer, PauseMenuView, RENDER_H, RENDER_W};
use combat::{CombatState, HudSnapshot, RenderSprite};
use cyberdeck_sdk::{
    abi::{
        APP_FLAG_NEEDS_TICK, APP_FLAG_REALTIME, APP_FLAG_SINGLETON, BLIT_320X200_1TO1,
        BLIT_320X200_PROG_480X280, BLIT_320X200_TURBO_480X280, BLIT_320X200_WIDE_480X200,
    },
    export_app, fs, sleep_ms,
    sync::{slot_channel, SlotReceiver, SlotSender, WorkerThread},
    time_us, AppAction, CyberdeckApp, HostContext,
};
use doom_cfg::{DoomConfig, DOOM_DIR};
use music::MusicPlayer;
use sfx::{SfxBank, SfxId};
use sprites::SpriteBank;
use wad::{MapData, PsramBuf, WadArchive};
use world::{MoveInput, Player, SolidBody, World, WorldEvent};

const LCD_WIDTH: u16 = 480;
const BAR_HEIGHT: u16 = 18;
const WORKSPACE_Y: u16 = 18;
const WORKSPACE_H: u16 = 284;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PauseScreen {
    Main,
    SaveSlot,
    LoadSlot,
}

pub enum DoomAction {
    None,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VideoMode {
    Prog480x280,
    Turbo480x280,
    Wide480x200,
    Native320x200,
}

impl VideoMode {
    fn next(self) -> Self {
        match self {
            Self::Prog480x280 => Self::Turbo480x280,
            Self::Turbo480x280 => Self::Wide480x200,
            Self::Wide480x200 => Self::Native320x200,
            Self::Native320x200 => Self::Prog480x280,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Prog480x280 => "VIDEO: 480X280 PROG",
            Self::Turbo480x280 => "VIDEO: 480X280 TURBO",
            Self::Wide480x200 => "VIDEO: 480X200 WIDE",
            Self::Native320x200 => "VIDEO: 320X200 1:1",
        }
    }
}

const DEFAULT_WAD_CANDIDATES: &[&str] = &[
    "/sdcard/doom/doom1.wad",
    "/sdcard/doom/DOOM1.WAD",
    "/sdcard/doom1.wad",
    "/sdcard/DOOM1.WAD",
    "/sdcard/doom/doom.wad",
    "/sdcard/doom/DOOM.WAD",
    "/sdcard/doom/doom2.wad",
    "/sdcard/doom/DOOM2.WAD",
    "/sdcard/doom/freedoom1.wad",
    "/sdcard/user/doom1.wad",
];

struct RenderJob {
    wad: Arc<WadArchive>,
    map: Arc<MapData>,
    sprites_bank: Arc<SpriteBank>,
    sec_heights: Vec<(f32, f32)>,
    sprites: Vec<RenderSprite>,
    hud: HudSnapshot,
    player: Player,
    automap: bool,
    automap_zoom: f32,
    crosshair: bool,
    top_banner: String,
    pause_menu: Option<PauseMenuView>,
    fb: PsramBuf,
}

pub struct DoomApp {
    cfg: DoomConfig,
    wad: Arc<WadArchive>,
    sprites_bank: Arc<SpriteBank>,
    sfx: SfxBank,
    music: MusicPlayer,
    world: World,
    combat: CombatState,
    solid_buf: Vec<SolidBody>,
    map_idx: usize,
    held_keys: Box<[bool; 256]>,
    pending_use: bool,
    pending_fire_tap: bool,
    pending_map_switch: Option<(usize, bool)>,
    pending_save_slot: Option<usize>,
    pending_load_slot: Option<usize>,
    paused: Option<(PauseScreen, usize)>,
    slot_labels: [String; 3],
    automap: bool,
    automap_zoom: f32,
    video_mode: VideoMode,
    needs_border_clear: bool,
    strip_hashes: Vec<u32>,
    in_flight_tint: (u8, u8),
    last_pal_idx: usize,
    frame_parity: u8,
    last_us: i64,
    fps_accum_us: i64,
    fps_frames: u32,
    fps_display: u32,
    ms_display: u32,
    toast: Option<(&'static str, f32)>,
    touch_forward: f32,
    touch_turn: f32,
    touch_fire: bool,
    job_tx: Option<SlotSender<RenderJob>>,
    done_rx: SlotReceiver<PsramBuf>,
    spare_fb: Option<PsramBuf>,
    worker_join: Option<WorkerThread>,
}

impl Drop for DoomApp {
    fn drop(&mut self) {
        sfx::audio_sfx_mixer_stop();
        self.job_tx.take();
        while self.done_rx.try_recv().is_ok() {}
        if let Some(h) = self.worker_join.take() {
            h.join();
        }
    }
}

impl DoomApp {
    #[inline(never)]
    fn create_app(requested_path: Option<String>) -> Self {
        let cfg = DoomConfig::ensure_and_load();
        let path_pref = requested_path.or_else(|| {
            if cfg.wad.is_empty() {
                None
            } else {
                Some(cfg.wad.clone())
            }
        });
        let wad = Arc::new(Self::resolve_and_load_wad(path_pref));
        let sprites_bank = Arc::new(SpriteBank::load(&wad));
        let sfx = SfxBank::load(&wad, cfg.sfx, cfg.sfx_volume);
        let mut music = MusicPlayer::new(&wad, cfg.music, cfg.music_volume);
        let map_idx = 0;
        let map = Arc::new(
            wad.load_map(map_idx)
                .unwrap_or_else(|_| WadArchive::builtin_demo().load_map(0).unwrap()),
        );
        music.play_for_map(&wad, &map.name);
        if cfg.sfx || cfg.music {
            let _ = sfx::audio_sfx_mixer_start();
        }
        let combat = CombatState::new_for_map(&map, cfg.skill, None);
        let world = World::new(Arc::clone(&map));
        let toast = if wad.is_demo {
            Some(("DEMO: PUT DOOM1.WAD IN /SDCARD/DOOM", 4.0))
        } else {
            None
        };

        let (job_tx, job_rx) = slot_channel::<RenderJob>();
        let (done_tx, done_rx) = slot_channel::<PsramBuf>();

        let worker = WorkerThread::spawn_pinned(16384, 1, move || {
            let mut renderer = BspRenderer::new();
            while let Ok(mut job) = job_rx.recv() {
                if job.automap {
                    BspRenderer::render_automap(
                        &mut job.fb,
                        &job.wad,
                        &job.map,
                        &job.sec_heights,
                        &job.player,
                        job.automap_zoom,
                    );
                } else {
                    renderer.render_3d(
                        &mut job.fb,
                        &job.wad,
                        &job.map,
                        &job.sec_heights,
                        &job.player,
                    );
                    renderer.render_sprites(
                        &mut job.fb,
                        &job.wad,
                        &job.map,
                        &job.sprites_bank,
                        &job.sprites,
                        &job.player,
                    );
                    if job.crosshair {
                        BspRenderer::draw_crosshair(&mut job.fb, &job.wad.rgb666_pal);
                    }
                }

                BspRenderer::render_viewmodel_and_hud(
                    &mut job.fb,
                    &job.wad,
                    &job.map,
                    &job.sprites_bank,
                    &job.hud,
                    job.player.sector,
                    !job.automap,
                );

                if !job.top_banner.is_empty() {
                    BspRenderer::draw_hud_banner(
                        &mut job.fb,
                        &job.wad.rgb666_pal,
                        &job.top_banner,
                    );
                }

                if let Some(menu) = &job.pause_menu {
                    BspRenderer::draw_pause_menu(&mut job.fb, &job.wad, menu);
                }

                if done_tx.send(job.fb).is_err() {
                    break;
                }
            }
        });

        let (init_sprites, init_hud) = combat.build_render_snapshot(&world.player, world.noclip);
        let first_job = RenderJob {
            wad: Arc::clone(&wad),
            map: Arc::clone(&world.map),
            sprites_bank: Arc::clone(&sprites_bank),
            sec_heights: world.sec_heights.clone(),
            sprites: init_sprites,
            hud: init_hud,
            player: world.player,
            automap: false,
            automap_zoom: 0.14,
            crosshair: cfg.crosshair,
            top_banner: String::new(),
            pause_menu: None,
            fb: PsramBuf::fast_or_psram(RENDER_W * RENDER_H, 0),
        };
        let _ = job_tx.send(first_job);

        let video_mode = cfg.video_mode;
        let now = time_us();

        Self {
            cfg,
            wad,
            sprites_bank,
            sfx,
            music,
            world,
            combat,
            solid_buf: Vec::with_capacity(96),
            map_idx,
            held_keys: vec![false; 256].into_boxed_slice().try_into().unwrap(),
            pending_use: false,
            pending_fire_tap: false,
            pending_map_switch: None,
            pending_save_slot: None,
            pending_load_slot: None,
            paused: None,
            slot_labels: [
                String::from("SLOT 1: [EMPTY]"),
                String::from("SLOT 2: [EMPTY]"),
                String::from("SLOT 3: [EMPTY]"),
            ],
            automap: false,
            automap_zoom: 0.14,
            video_mode,
            needs_border_clear: true,
            strip_hashes: vec![0u32; 70],
            in_flight_tint: (0, 0),
            last_pal_idx: 0,
            frame_parity: 0,
            last_us: now,
            fps_accum_us: 0,
            fps_frames: 0,
            fps_display: 0,
            ms_display: 0,
            toast,
            touch_forward: 0.0,
            touch_turn: 0.0,
            touch_fire: false,
            job_tx: Some(job_tx),
            done_rx,
            spare_fb: Some(PsramBuf::fast_or_psram(RENDER_W * RENDER_H, 0)),
            worker_join: Some(worker),
        }
    }

    fn resolve_and_load_wad(requested_path: Option<String>) -> WadArchive {
        fs::ensure_sd();
        if let Some(p) = requested_path {
            if !p.is_empty() {
                if let Ok(w) = WadArchive::load_from_file(&p) {
                    return w;
                }
            }
        }
        for &cand in DEFAULT_WAD_CANDIDATES {
            if fs::exists(cand) {
                if let Ok(w) = WadArchive::load_from_file(cand) {
                    return w;
                }
            }
        }
        WadArchive::builtin_demo()
    }

    fn sync_audio_mixer(&self) {
        if self.sfx.enabled || self.music.is_enabled() {
            let _ = sfx::audio_sfx_mixer_start();
        } else {
            sfx::audio_sfx_mixer_stop();
        }
    }

    pub fn mark_full_redraw(&mut self) {
        self.cfg = DoomConfig::ensure_and_load();
        self.sfx.enabled = self.cfg.sfx;
        self.sfx.master_vol = self.cfg.sfx_volume;
        self.music.set_config(self.cfg.music, self.cfg.music_volume);
        self.sync_audio_mixer();
        self.needs_border_clear = true;
        self.strip_hashes.fill(0);
        self.held_keys.fill(false);
        self.last_us = time_us();
    }

    pub fn handle_key_event(&mut self, event_type: u8, keycode: u8, ascii: u8) -> DoomAction {
        let idx = keycode as usize;
        if event_type == 4 {
            self.held_keys[idx] = false;
            return DoomAction::None;
        }
        if event_type != 3 {
            return DoomAction::None;
        }

        if let Some((screen, cur)) = self.paused {
            return self.handle_pause_key(screen, cur, keycode, ascii);
        }

        if keycode == 0x29 || ascii == 0x1B {
            self.open_pause_menu();
            return DoomAction::None;
        }

        self.held_keys[idx] = true;

        if self.combat.is_dead() && (ascii == b' ' || ascii == b'\n' || keycode == 0x28) {
            self.pending_map_switch = Some((self.map_idx, false));
            return DoomAction::None;
        }

        match ascii.to_ascii_lowercase() {
            b'1' => self.combat.select_weapon(0),
            b'2' => self.combat.select_weapon(1),
            b'3' => self.combat.select_weapon(2),
            b'4' => self.combat.select_weapon(3),
            b'9' => {
                let on = self.music.toggle_enabled();
                self.sync_audio_mixer();
                self.toast = Some((if on { "MUSIC: ON" } else { "MUSIC: OFF" }, 1.6));
            }
            b'0' => {
                self.sfx.enabled = !self.sfx.enabled;
                self.sync_audio_mixer();
                self.toast = Some((
                    if self.sfx.enabled {
                        "SFX: ON"
                    } else {
                        "SFX: OFF"
                    },
                    1.6,
                ));
            }
            b'r' => self.combat.cycle_weapon(),
            b'\n' | b'h' | b';' => self.pending_fire_tap = true,
            b' ' | b'u' | b'f' => self.pending_use = true,
            b'\t' | b'm' => {
                self.automap = !self.automap;
                self.strip_hashes.fill(0);
            }
            b'v' => {
                self.video_mode = self.video_mode.next();
                self.needs_border_clear = true;
                self.strip_hashes.fill(0);
                self.fps_accum_us = 0;
                self.fps_frames = 0;
                self.toast = Some((self.video_mode.label(), 1.8));
            }
            b'n' => {
                if !self.wad.map_names.is_empty() {
                    let next = (self.map_idx + 1) % self.wad.map_names.len();
                    self.pending_map_switch = Some((next, true));
                }
            }
            b'c' => {
                self.world.noclip = !self.world.noclip;
                self.toast = Some((
                    if self.world.noclip {
                        "IDCLIP ON"
                    } else {
                        "IDCLIP OFF"
                    },
                    1.8,
                ));
            }
            b'=' | b'+' if self.automap => {
                self.automap_zoom = (self.automap_zoom * 1.25).min(1.2);
            }
            b'-' | b'_' if self.automap => {
                self.automap_zoom = (self.automap_zoom / 1.25).max(0.03);
            }
            _ => {}
        }
        DoomAction::None
    }

    pub fn handle_touch(
        &mut self,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> DoomAction {
        if let Some((screen, _cur)) = self.paused {
            self.touch_forward = 0.0;
            self.touch_turn = 0.0;
            self.touch_fire = false;
            if just_pressed && py >= (BAR_HEIGHT as i32) && py < ((WORKSPACE_Y + WORKSPACE_H) as i32)
            {
                let (lx, ly) = match self.video_mode {
                    VideoMode::Prog480x280 | VideoMode::Turbo480x280 => {
                        let vy0 = (WORKSPACE_Y + (WORKSPACE_H - 280) / 2) as i32;
                        ((px * 320) / (LCD_WIDTH as i32), ((py - vy0) * 200) / 280)
                    }
                    VideoMode::Wide480x200 => {
                        let vy0 = (WORKSPACE_Y + (WORKSPACE_H - (RENDER_H as u16)) / 2) as i32;
                        ((px * 320) / (LCD_WIDTH as i32), py - vy0)
                    }
                    VideoMode::Native320x200 => {
                        let vx0 = ((LCD_WIDTH - (RENDER_W as u16)) / 2) as i32;
                        let vy0 = (WORKSPACE_Y + (WORKSPACE_H - (RENDER_H as u16)) / 2) as i32;
                        (px - vx0, py - vy0)
                    }
                };
                let rows = match screen {
                    PauseScreen::Main => 5i32,
                    PauseScreen::SaveSlot | PauseScreen::LoadSlot => 4i32,
                };
                let box_w = 216i32;
                let box_h = (52 + rows * 16).min(176);
                let x0 = (RENDER_W as i32 - box_w) / 2;
                let y0 = ((RENDER_H as i32 - box_h) / 2).max(8);
                if lx >= x0 + 8 && lx <= x0 + box_w - 8 && ly >= y0 && ly <= y0 + box_h {
                    for r in 0..rows {
                        let ry = y0 + 35 + r * 15;
                        if ly >= ry - 4 && ly <= ry + 10 {
                            self.paused = Some((screen, r as usize));
                            return self.activate_pause_item(screen, r as usize);
                        }
                    }
                } else {
                    self.pause_back(screen);
                }
            }
            return DoomAction::None;
        }

        if !pressed || py < (BAR_HEIGHT as i32) || py >= ((WORKSPACE_Y + WORKSPACE_H) as i32) {
            self.touch_forward = 0.0;
            self.touch_turn = 0.0;
            self.touch_fire = false;
            return DoomAction::None;
        }
        let nx = ((px as f32) / (LCD_WIDTH as f32)) * 2.0 - 1.0;
        let ny = (((py - BAR_HEIGHT as i32) as f32) / (WORKSPACE_H as f32)) * 2.0 - 1.0;

        if self.combat.is_dead() && just_pressed {
            self.pending_map_switch = Some((self.map_idx, false));
            return DoomAction::None;
        }

        if nx > 0.35 && ny > 0.25 {
            self.touch_fire = true;
            self.touch_forward = 0.0;
            self.touch_turn = 0.0;
            return DoomAction::None;
        }
        self.touch_fire = false;
        if just_pressed && nx.abs() < 0.32 && ny.abs() < 0.32 {
            self.pending_use = true;
        }
        self.touch_turn = if nx.abs() > 0.25 { -nx } else { 0.0 };
        self.touch_forward = if ny.abs() > 0.25 { -ny } else { 0.0 };
        DoomAction::None
    }

    #[inline(never)]
    fn perform_map_switch(&mut self, target_idx: usize, carry_inventory: bool) {
        if self.wad.map_names.is_empty() {
            return;
        }
        self.cfg = DoomConfig::ensure_and_load();

        let next_idx = target_idx % self.wad.map_names.len();
        if next_idx != self.map_idx {
            self.music.unload_track();
        }
        self.world = World::new(Arc::new(MapData::empty()));
        self.combat.clear_level_entities();

        self.map_idx = next_idx;
        if let Ok(next_map) = self.wad.load_map(self.map_idx) {
            let arc_map = Arc::new(next_map);
            let next_combat = CombatState::new_for_map(
                &arc_map,
                self.cfg.skill,
                if carry_inventory {
                    Some(&self.combat)
                } else {
                    None
                },
            );
            self.combat = next_combat;
            self.world = World::new(arc_map);
            self.sfx.enabled = self.cfg.sfx;
            self.sfx.master_vol = self.cfg.sfx_volume;
            self.music.set_config(self.cfg.music, self.cfg.music_volume);
            self.music.play_for_map(&self.wad, &self.world.map.name);
            self.sync_audio_mixer();
            self.strip_hashes.fill(0);
            self.held_keys.fill(false);
            self.last_us = time_us();
            self.toast = if carry_inventory {
                Some(("ENTERING NEXT LEVEL", 2.0))
            } else {
                None
            };
        }
    }

    fn gather_input(&mut self) -> (MoveInput, bool) {
        let k = &self.held_keys;
        if self.combat.is_dead() {
            self.pending_use = false;
            self.pending_fire_tap = false;
            return (MoveInput::default(), false);
        }

        let mut forward = self.touch_forward;
        let mut strafe = 0.0f32;
        let mut turn = self.touch_turn;

        if k[0x1A] || k[0x52] || k[0x0C] {
            forward += 1.0;
        }
        if k[0x16] || k[0x51] || k[0x0E] {
            forward -= 1.0;
        }

        let alt_strafe = k[0xE2] || k[0xE6];
        if alt_strafe {
            if k[0x04] || k[0x50] || k[0x0D] {
                strafe -= 1.0;
            }
            if k[0x07] || k[0x4F] || k[0x0F] {
                strafe += 1.0;
            }
        } else {
            if k[0x04] || k[0x50] || k[0x0D] {
                turn += 1.0;
            }
            if k[0x07] || k[0x4F] || k[0x0F] {
                turn -= 1.0;
            }
        }

        if k[0x14] || k[0x36] {
            strafe -= 1.0;
        }
        if k[0x08] || k[0x37] {
            strafe += 1.0;
        }

        let fire_held = self.pending_fire_tap
            || self.touch_fire
            || k[0x28]
            || k[0xE0]
            || k[0xE4]
            || k[0x0B]
            || k[0x33];
        self.pending_fire_tap = false;

        let shift_held = k[0xE1] || k[0xE5];
        let run = if self.cfg.always_run {
            !shift_held
        } else {
            shift_held
        };
        let use_pressed = self.pending_use;
        self.pending_use = false;

        (
            MoveInput {
                forward: forward.clamp(-1.0, 1.0),
                strafe: strafe.clamp(-1.0, 1.0),
                turn: turn.clamp(-1.0, 1.0),
                run,
                use_pressed,
                keys: self.combat.keys,
            },
            fire_held,
        )
    }

    fn open_pause_menu(&mut self) {
        self.held_keys.fill(false);
        self.touch_forward = 0.0;
        self.touch_turn = 0.0;
        self.touch_fire = false;
        self.pending_use = false;
        self.pending_fire_tap = false;
        self.paused = Some((PauseScreen::Main, 0));
        self.sfx.play_2d(SfxId::SwitchOn, 210);
    }

    fn pause_back(&mut self, screen: PauseScreen) {
        match screen {
            PauseScreen::Main => {
                self.paused = None;
                self.held_keys.fill(false);
                self.last_us = time_us();
                self.sfx.play_2d(SfxId::SwitchOn, 195);
            }
            PauseScreen::SaveSlot => {
                self.paused = Some((PauseScreen::Main, 1));
                self.sfx.play_2d(SfxId::ItemUp, 195);
            }
            PauseScreen::LoadSlot => {
                self.paused = Some((PauseScreen::Main, 2));
                self.sfx.play_2d(SfxId::ItemUp, 195);
            }
        }
    }

    fn handle_pause_key(
        &mut self,
        screen: PauseScreen,
        cur: usize,
        keycode: u8,
        ascii: u8,
    ) -> DoomAction {
        if keycode == 0x29 || ascii == 0x1B {
            self.pause_back(screen);
            return DoomAction::None;
        }

        let count = match screen {
            PauseScreen::Main => 5usize,
            PauseScreen::SaveSlot | PauseScreen::LoadSlot => 4usize,
        };
        let low = ascii.to_ascii_lowercase();

        if keycode == 0x52 || matches!(low, b'w' | b'i') {
            let next = if cur == 0 { count - 1 } else { cur - 1 };
            self.paused = Some((screen, next));
            self.sfx.play_2d(SfxId::ItemUp, 185);
            return DoomAction::None;
        }
        if keycode == 0x51 || matches!(low, b's' | b'k') {
            let next = (cur + 1) % count;
            self.paused = Some((screen, next));
            self.sfx.play_2d(SfxId::ItemUp, 185);
            return DoomAction::None;
        }
        if keycode == 0x28 || matches!(low, b'\n' | b'\r' | b' ') {
            return self.activate_pause_item(screen, cur);
        }
        if matches!(low, b'1'..=b'5') {
            let pick = (low - b'1') as usize;
            if pick < count {
                self.paused = Some((screen, pick));
                return self.activate_pause_item(screen, pick);
            }
        }
        DoomAction::None
    }

    fn activate_pause_item(&mut self, screen: PauseScreen, cur: usize) -> DoomAction {
        match screen {
            PauseScreen::Main => match cur {
                0 => {
                    self.paused = None;
                    self.held_keys.fill(false);
                    self.last_us = time_us();
                    self.sfx.play_2d(SfxId::SwitchOn, 210);
                }
                1 => {
                    self.refresh_save_slot_labels();
                    self.paused = Some((PauseScreen::SaveSlot, 0));
                    self.sfx.play_2d(SfxId::SwitchOn, 210);
                }
                2 => {
                    self.refresh_save_slot_labels();
                    self.paused = Some((PauseScreen::LoadSlot, 0));
                    self.sfx.play_2d(SfxId::SwitchOn, 210);
                }
                3 => {
                    self.paused = None;
                    self.held_keys.fill(false);
                    self.pending_map_switch = Some((self.map_idx, false));
                    self.sfx.play_2d(SfxId::SwitchOn, 210);
                }
                _ => {
                    self.sfx.play_2d(SfxId::SwitchExit, 225);
                    return DoomAction::Close;
                }
            },
            PauseScreen::SaveSlot => {
                if cur < 3 {
                    self.pending_save_slot = Some(cur);
                } else {
                    self.pause_back(screen);
                }
            }
            PauseScreen::LoadSlot => {
                if cur < 3 {
                    self.pending_load_slot = Some(cur);
                } else {
                    self.pause_back(screen);
                }
            }
        }
        DoomAction::None
    }

    fn save_slot_path(&self, slot: usize) -> String {
        let mut tag = String::new();
        for ch in self.wad.source_label.chars() {
            if ch == '.' {
                break;
            }
            if ch.is_ascii_alphanumeric() {
                tag.push(ch.to_ascii_lowercase());
            }
        }
        if tag.is_empty() {
            tag.push_str("wad");
        }
        format!("{}/save_{}_{}.sav", DOOM_DIR, tag, slot + 1)
    }

    fn ensure_sd_save_dir() -> bool {
        if !fs::ensure_sd() {
            return false;
        }
        let _ = fs::create_dir_all(DOOM_DIR);
        true
    }

    #[inline(never)]
    fn refresh_save_slot_labels(&mut self) {
        let mounted = Self::ensure_sd_save_dir();
        for slot in 0..3 {
            let prefix = format!("SLOT {}: ", slot + 1);
            if !mounted {
                self.slot_labels[slot] = format!("{}[NO SD]", prefix);
                continue;
            }
            let path = self.save_slot_path(slot);
            let mut hdr = [0u8; 24];
            let ok = fs::File::open(&path)
                .and_then(|mut f| f.read_exact(&mut hdr))
                .is_ok();
            if ok && &hdr[0..8] == b"DMSV0001" {
                let name_end = hdr[12..20].iter().position(|&c| c == 0).unwrap_or(8);
                let map_str = String::from_utf8_lossy(&hdr[12..12 + name_end]);
                let hp = i32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
                self.slot_labels[slot] = format!("{}{} HP:{}%", prefix, map_str, hp.max(0));
            } else {
                self.slot_labels[slot] = format!("{}[EMPTY]", prefix);
            }
        }
    }

    #[inline(never)]
    fn perform_save_slot(&mut self, slot: usize) {
        if self.combat.is_dead() {
            self.toast = Some(("CANNOT SAVE WHEN DEAD", 2.0));
            self.sfx.play_2d(SfxId::Oof, 210);
            return;
        }
        if !Self::ensure_sd_save_dir() {
            self.toast = Some(("SAVE FAILED: NO SDCARD", 2.2));
            self.sfx.play_2d(SfxId::Oof, 210);
            return;
        }

        let mut data = Vec::with_capacity(8192);
        data.extend_from_slice(b"DMSV0001");
        data.extend_from_slice(&(self.map_idx as u32).to_le_bytes());
        let mut mname = [0u8; 8];
        for (i, b) in self.world.map.name.as_bytes().iter().take(8).enumerate() {
            mname[i] = b.to_ascii_uppercase();
        }
        data.extend_from_slice(&mname);
        data.extend_from_slice(&self.combat.health.to_le_bytes());

        self.world.write_save(&mut data);
        self.combat.write_save(&mut data);

        let path = self.save_slot_path(slot);
        if fs::write(&path, &data).is_ok() {
            self.refresh_save_slot_labels();
            self.paused = None;
            self.held_keys.fill(false);
            self.last_us = time_us();
            self.sfx.play_2d(SfxId::PowerUp, 230);
            self.toast = Some((
                match slot {
                    0 => "GAME SAVED TO SLOT 1",
                    1 => "GAME SAVED TO SLOT 2",
                    _ => "GAME SAVED TO SLOT 3",
                },
                2.0,
            ));
        } else {
            self.sfx.play_2d(SfxId::Oof, 210);
            self.toast = Some(("SAVE WRITE ERROR", 2.2));
        }
    }

    #[inline(never)]
    fn perform_load_slot(&mut self, slot: usize) {
        if !Self::ensure_sd_save_dir() {
            self.toast = Some(("LOAD FAILED: NO SDCARD", 2.2));
            self.sfx.play_2d(SfxId::Oof, 210);
            return;
        }
        let path = self.save_slot_path(slot);
        let Ok(bytes) = fs::read(&path) else {
            self.sfx.play_2d(SfxId::Oof, 210);
            self.toast = Some(("SAVE SLOT IS EMPTY", 1.8));
            return;
        };
        if bytes.len() < 24 || &bytes[0..8] != b"DMSV0001" {
            self.sfx.play_2d(SfxId::Oof, 210);
            self.toast = Some(("INVALID SAVE FILE", 2.0));
            return;
        }

        let target_idx = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        if !self.wad.map_names.is_empty() && target_idx >= self.wad.map_names.len() {
            self.sfx.play_2d(SfxId::Oof, 210);
            self.toast = Some(("SAVE MAP OUT OF RANGE", 2.0));
            return;
        }

        if target_idx != self.map_idx || self.world.map.sectors.is_empty() {
            self.music.unload_track();
            self.world = World::new(Arc::new(MapData::empty()));
            self.combat.clear_level_entities();
            let Ok(next_map) = self.wad.load_map(target_idx) else {
                self.perform_map_switch(self.map_idx, false);
                self.toast = Some(("FAILED TO LOAD MAP", 2.2));
                return;
            };
            let arc_map = Arc::new(next_map);
            self.combat = CombatState::new_for_map(&arc_map, self.cfg.skill, None);
            self.world = World::new(arc_map);
            self.map_idx = target_idx;
            self.music.play_for_map(&self.wad, &self.world.map.name);
        }

        let mut cur = &bytes[24..];
        let sec_count = self.world.sec_heights.len();
        if self.world.apply_save(&mut cur) && self.combat.apply_save(&mut cur, sec_count) {
            self.paused = None;
            self.held_keys.fill(false);
            self.strip_hashes.fill(0);
            self.last_us = time_us();
            self.sfx.play_2d(SfxId::WeaponUp, 235);
            self.toast = Some((
                match slot {
                    0 => "LOADED SLOT 1",
                    1 => "LOADED SLOT 2",
                    _ => "LOADED SLOT 3",
                },
                2.0,
            ));
        } else {
            let cur_idx = self.map_idx;
            self.perform_map_switch(cur_idx, false);
            self.paused = None;
            self.toast = Some(("CORRUPT SAVE - MAP RESET", 2.4));
        }
    }

    fn build_pause_menu_view(&self) -> Option<PauseMenuView> {
        let (screen, selected) = self.paused?;
        let subtitle = format!(
            "{} | HP:{}%",
            self.world.map.name,
            self.combat.health.max(0)
        );
        let (title, items) = match screen {
            PauseScreen::Main => (
                "DOOM - PAUSED",
                vec![
                    String::from("RESUME GAME"),
                    String::from("SAVE GAME"),
                    String::from("LOAD GAME"),
                    String::from("RESTART LEVEL"),
                    String::from("EXIT DOOM"),
                ],
            ),
            PauseScreen::SaveSlot => (
                "SAVE GAME",
                vec![
                    self.slot_labels[0].clone(),
                    self.slot_labels[1].clone(),
                    self.slot_labels[2].clone(),
                    String::from("BACK"),
                ],
            ),
            PauseScreen::LoadSlot => (
                "LOAD GAME",
                vec![
                    self.slot_labels[0].clone(),
                    self.slot_labels[1].clone(),
                    self.slot_labels[2].clone(),
                    String::from("BACK"),
                ],
            ),
        };
        Some(PauseMenuView {
            title,
            subtitle,
            items,
            selected,
        })
    }

    fn tick_and_render(&mut self, ctx: &mut HostContext<'_>) {
        let frame_start = time_us();
        let raw_dt_us = (frame_start - self.last_us).max(1);
        self.last_us = frame_start;

        let dt = (raw_dt_us.clamp(1_000, 100_000) as f32) * 1e-6;

        if self.paused.is_none() {
            let (input, fire_held) = self.gather_input();
            self.combat.collect_solid_bodies(&mut self.solid_buf);

            match self.world.step(input, &self.solid_buf, dt, &self.sfx) {
                WorldEvent::None => {}
                WorldEvent::Message(msg) => self.toast = Some((msg, 1.6)),
                WorldEvent::ExitLevel => {
                    if !self.wad.map_names.is_empty() {
                        let next = (self.map_idx + 1) % self.wad.map_names.len();
                        self.pending_map_switch = Some((next, true));
                    }
                }
            }

            if let Some(combat_msg) = self.combat.tick(&mut self.world, &self.sfx, fire_held, dt) {
                self.toast = Some((combat_msg, if self.combat.is_dead() { 99.0 } else { 1.8 }));
            }

            if let Some((_, rem)) = &mut self.toast {
                if !self.combat.is_dead() {
                    *rem -= dt;
                    if *rem <= 0.0 {
                        self.toast = None;
                    }
                }
            }
        }

        ctx.set_spi_mhz(60);

        let Ok(ready_fb) = self.done_rx.recv() else {
            return;
        };

        if let Some((target_idx, carry)) = self.pending_map_switch.take() {
            self.perform_map_switch(target_idx, carry);
        }
        if let Some(slot) = self.pending_save_slot.take() {
            self.perform_save_slot(slot);
        }
        if let Some(slot) = self.pending_load_slot.take() {
            self.perform_load_slot(slot);
        }

        let top_banner = if self.cfg.debug_hud {
            if let Some((msg, _)) = self.toast {
                format!(
                    "{} | {}FPS ({}MS) | {}",
                    self.world.map.name, self.fps_display, self.ms_display, msg
                )
            } else if self.fps_display > 0 {
                format!(
                    "{} | {} FPS ({} MS)",
                    self.world.map.name, self.fps_display, self.ms_display
                )
            } else {
                self.world.map.name.clone()
            }
        } else if let Some((msg, _)) = self.toast {
            String::from(msg)
        } else {
            String::new()
        };

        if self.needs_border_clear {
            ctx.fill_rect(0, WORKSPACE_Y, LCD_WIDTH, WORKSPACE_H, 0x000000);
            self.needs_border_clear = false;
            self.strip_hashes.fill(0);
        }

        let (sprites, hud) = self
            .combat
            .build_render_snapshot(&self.world.player, self.world.noclip);

        let blit_start = time_us();
        self.dispatch_and_blit(ctx, ready_fb, sprites, hud, top_banner);
        let frame_end = time_us();
        let blit_us = frame_end - blit_start;

        if self.cfg.debug_hud && blit_us >= 3_500 {
            let active_us = (frame_end - frame_start).max(1);
            self.fps_accum_us += active_us;
            self.fps_frames += 1;
            if self.fps_accum_us >= 350_000 {
                let avg_us =
                    (self.fps_accum_us + (self.fps_frames as i64) / 2) / (self.fps_frames as i64);
                self.ms_display = ((avg_us + 500) / 1_000).max(1) as u32;
                self.fps_display = ((1_000_000 + avg_us / 2) / avg_us.max(1)) as u32;
                self.fps_accum_us = 0;
                self.fps_frames = 0;
            }
        } else if blit_us < 2_500 {
            sleep_ms(6);
        }
    }

    fn dispatch_and_blit(
        &mut self,
        ctx: &mut HostContext<'_>,
        ready_fb: PsramBuf,
        sprites: Vec<RenderSprite>,
        hud: HudSnapshot,
        top_banner: String,
    ) {
        let (pain_t, pick_t) = if self.paused.is_some() {
            (0, 0)
        } else {
            self.in_flight_tint
        };
        self.in_flight_tint = if self.paused.is_some() {
            (0, 0)
        } else {
            (hud.pain_tint, hud.pickup_tint)
        };
        let pause_menu = self.build_pause_menu_view();

        let buf_for_core1 = self
            .spare_fb
            .take()
            .unwrap_or_else(|| PsramBuf::fast_or_psram(RENDER_W * RENDER_H, 0));
        if let Some(tx) = &self.job_tx {
            let _ = tx.send(RenderJob {
                wad: Arc::clone(&self.wad),
                map: Arc::clone(&self.world.map),
                sprites_bank: Arc::clone(&self.sprites_bank),
                sec_heights: self.world.sec_heights.clone(),
                sprites,
                hud,
                player: self.world.player,
                automap: self.automap,
                automap_zoom: self.automap_zoom,
                crosshair: self.cfg.crosshair,
                top_banner,
                pause_menu,
                fb: buf_for_core1,
            });
        }

        let (pal_idx, active_pal) = self.wad.active_palette(pain_t, pick_t);
        if pal_idx != self.last_pal_idx {
            self.strip_hashes.fill(0);
            self.last_pal_idx = pal_idx;
        }

        self.frame_parity ^= 1;
        let (mode, x0, y0) = match self.video_mode {
            VideoMode::Turbo480x280 => (
                BLIT_320X200_TURBO_480X280,
                0,
                WORKSPACE_Y + (WORKSPACE_H - 280) / 2,
            ),
            VideoMode::Wide480x200 => (
                BLIT_320X200_WIDE_480X200,
                0,
                WORKSPACE_Y + (WORKSPACE_H - (RENDER_H as u16)) / 2,
            ),
            VideoMode::Native320x200 => (
                BLIT_320X200_1TO1,
                (LCD_WIDTH - (RENDER_W as u16)) / 2,
                WORKSPACE_Y + (WORKSPACE_H - (RENDER_H as u16)) / 2,
            ),
            VideoMode::Prog480x280 => (
                BLIT_320X200_PROG_480X280,
                0,
                WORKSPACE_Y + (WORKSPACE_H - 280) / 2,
            ),
        };
        let _ = ctx.blit_indexed_320x200(
            mode,
            x0,
            y0,
            &ready_fb,
            active_pal,
            &mut self.strip_hashes,
            self.frame_parity,
        );
        self.spare_fb = Some(ready_fb);
    }
}

impl CyberdeckApp for DoomApp {
    fn new(_ctx: &mut HostContext<'_>, arg: &str) -> Self {
        let req = if arg.trim().is_empty() {
            None
        } else {
            Some(String::from(arg.trim()))
        };
        Self::create_app(req)
    }

    fn tab_title(&self) -> String {
        format!("doom:{}", self.world.map.name)
    }

    fn flags(&self) -> u32 {
        APP_FLAG_SINGLETON | APP_FLAG_NEEDS_TICK | APP_FLAG_REALTIME
    }

    fn render_full(&mut self, ctx: &mut HostContext<'_>) {
        self.mark_full_redraw();
        self.tick_and_render(ctx);
    }

    fn on_tick(&mut self, ctx: &mut HostContext<'_>) -> AppAction {
        self.tick_and_render(ctx);
        AppAction::None
    }

    fn on_touch(
        &mut self,
        _ctx: &mut HostContext<'_>,
        pressed: bool,
        just_pressed: bool,
        px: i32,
        py: i32,
    ) -> AppAction {
        match self.handle_touch(pressed, just_pressed, px, py) {
            DoomAction::None => AppAction::None,
            DoomAction::Close => AppAction::Close,
        }
    }

    fn on_key(
        &mut self,
        _ctx: &mut HostContext<'_>,
        event_type: u8,
        keycode: u8,
        ascii: u8,
        _modifiers: u8,
    ) -> AppAction {
        match self.handle_key_event(event_type, keycode, ascii) {
            DoomAction::None => AppAction::None,
            DoomAction::Close => AppAction::Close,
        }
    }
}

export_app!(DoomApp);
