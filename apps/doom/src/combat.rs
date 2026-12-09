use crate::prelude::*;
use super::{
    doom_cfg::SkillLevel,
    sfx::{SfxBank, SfxId},
    sprites::SpriteId,
    wad::MapData,
    world::{Player, SolidBody, World},
};

#[derive(Clone, Copy)]
pub struct RenderSprite {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub sprite: SpriteId,
    pub fullbright: bool,
    pub sector: usize,
}

#[derive(Clone, Copy)]
pub struct HudSnapshot {
    pub health: i32,
    pub armor: i32,
    pub cur_ammo: i32,
    pub uses_ammo: bool,
    pub bullets: i32,
    pub shells: i32,
    pub owned_weapons: [bool; 4], // 0:Fist, 1:Pistol, 2:Shotgun, 3:Chaingun
    pub cur_weapon: usize,
    pub keys: [bool; 3], // 0:Blue, 1:Yellow, 2:Red
    pub weapon_sprite: SpriteId,
    pub flash_sprite: Option<SpriteId>,
    pub weapon_bob_x: i16,
    pub weapon_bob_y: i16,
    pub pain_tint: u8,
    pub pickup_tint: u8,
    pub face_index: u8,
    #[allow(dead_code)]
    pub dead: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MonsterKind {
    Zombieman,
    Sergeant,
    Imp,
    Demon,
    Cacodemon,
    Baron,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActorState {
    Idle,
    Chase,
    AttackWindup,
    AttackFire,
    Pain,
    Dying(u8),
    Dead,
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
enum ActorKind {
    Monster {
        kind: MonsterKind,
        state: ActorState,
        timer: f32,
        step_toggle: bool,
        ambush: bool,
    },
    Barrel {
        hp: i32,
        exploding: Option<u8>,
        timer: f32,
    },
    Pickup {
        thing_type: u16,
        sprite: SpriteId,
        fullbright: bool,
    },
    Decor {
        sprite: SpriteId,
        solid: bool,
        fullbright: bool,
    },
}

#[derive(Clone, Copy)]
struct Actor {
    x: f32,
    y: f32,
    z: f32,
    sector: usize,
    radius: f32,
    height: f32,
    hp: i32,
    active: bool,
    kind: ActorKind,
}

#[derive(Clone, Copy)]
struct Projectile {
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
    damage: i32,
    exploding: Option<(u8, f32)>, // (stage, timer)
    from_player: bool,
}

#[derive(Clone, Copy)]
struct HitFx {
    x: f32,
    y: f32,
    z: f32,
    blood: bool,
    timer: f32,
}

pub struct CombatState {
    pub skill: SkillLevel,
    pub health: i32,
    pub armor: i32,
    pub bullets: i32,
    pub shells: i32,
    pub owned_weapons: [bool; 4],
    pub cur_weapon: usize,
    pub keys: [bool; 3],
    weapon_phase: u8,
    weapon_timer: f32,
    pain_flash: f32,
    pickup_flash: f32,
    slime_accum: f32,
    face_look: u8,
    face_timer: f32,
    face_special: u8,
    face_special_timer: f32,
    face_special_prio: u8,
    rampage_timer: f32,
    rng: u32,
    actors: Vec<Actor>,
    projectiles: Vec<Projectile>,
    fx: Vec<HitFx>,
}

impl CombatState {
    #[inline(never)]
    pub fn new_for_map(map: &MapData, skill: SkillLevel, carry: Option<&CombatState>) -> Self {
        let (health, armor, bullets, shells, owned_weapons, cur_weapon) =
            if let Some(prev) = carry.filter(|c| c.health > 0) {
                (
                    prev.health,
                    prev.armor,
                    prev.bullets,
                    prev.shells,
                    prev.owned_weapons,
                    prev.cur_weapon,
                )
            } else {
                (100, 0, 50, 0, [true, true, false, false], 1)
            };

        let mut st = Self {
            skill,
            health,
            armor,
            bullets,
            shells,
            owned_weapons,
            cur_weapon,
            keys: [false; 3],
            weapon_phase: 0,
            weapon_timer: 0.0,
            pain_flash: 0.0,
            pickup_flash: 0.0,
            slime_accum: 0.0,
            face_look: 1,
            face_timer: 0.75,
            face_special: 0,
            face_special_timer: 0.0,
            face_special_prio: 0,
            rampage_timer: 0.0,
            rng: 0x9E37_79B9,
            actors: Vec::new(),
            projectiles: Vec::new(),
            fx: Vec::new(),
        };
        st.spawn_things(map);
        st
    }

    pub fn collect_solid_bodies(&self, out: &mut Vec<SolidBody>) {
        out.clear();
        for a in &self.actors {
            if !a.active {
                continue;
            }
            let is_solid = match a.kind {
                ActorKind::Monster { state, .. } => {
                    !matches!(state, ActorState::Dying(_) | ActorState::Dead)
                }
                ActorKind::Barrel { exploding, .. } => exploding.is_none(),
                ActorKind::Decor { solid, .. } => solid,
                ActorKind::Pickup { .. } => false,
            };
            if is_solid {
                out.push(SolidBody {
                    x: a.x,
                    y: a.y,
                    z: a.z,
                    radius: a.radius,
                    height: a.height,
                });
            }
        }
    }

    pub fn clear_level_entities(&mut self) {
        self.actors = Vec::new();
        self.projectiles = Vec::new();
        self.fx = Vec::new();
    }

    #[inline]
    fn rand_u8(&mut self) -> u8 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x & 0xFF) as u8
    }

    fn spawn_things(&mut self, map: &MapData) {
        let skill_bit = self.skill.wad_flag_bit();
        for t in &map.things {
            // Skip multiplayer-only (`0x0010`) and things excluded from the chosen Doom skill level (`0x0001..0x0004`)
            if (t.flags & 0x0010) != 0 {
                continue;
            }
            if (t.flags & 0x0007) != 0 && (t.flags & skill_bit) == 0 {
                continue;
            }
            let ambush = (t.flags & 0x0008) != 0;
            let sec = World::find_sector_in(map, t.x, t.y);
            let z = map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);

            let actor_opt = match t.thing_type {
                // Monsters
                3004 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Zombieman, 20, 20.0, 56.0, ambush)),
                9 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Sergeant, 30, 20.0, 56.0, ambush)),
                3001 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Imp, 60, 20.0, 56.0, ambush)),
                3002 | 58 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Demon, 150, 30.0, 56.0, ambush)),
                3005 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Cacodemon, 400, 31.0, 56.0, ambush)),
                3003 => Some(Self::make_monster(t.x, t.y, z, sec, MonsterKind::Baron, 1000, 24.0, 64.0, ambush)),

                // Exploding Barrel
                2035 => Some(Actor {
                    x: t.x,
                    y: t.y,
                    z,
                    sector: sec,
                    radius: 12.0,
                    height: 42.0,
                    hp: 20,
                    active: true,
                    kind: ActorKind::Barrel {
                        hp: 20,
                        exploding: None,
                        timer: 0.0,
                    },
                }),

                // Keys
                5 | 40 => Some(Self::make_pickup(t.x, t.y, z, sec, 5, SpriteId::KeyBlue, true)),
                6 | 39 => Some(Self::make_pickup(t.x, t.y, z, sec, 6, SpriteId::KeyYellow, true)),
                13 | 38 => Some(Self::make_pickup(t.x, t.y, z, sec, 13, SpriteId::KeyRed, true)),

                // Health / Armor
                2011 => Some(Self::make_pickup(t.x, t.y, z, sec, 2011, SpriteId::StimA, false)),
                2012 => Some(Self::make_pickup(t.x, t.y, z, sec, 2012, SpriteId::MediA, false)),
                2014 => Some(Self::make_pickup(t.x, t.y, z, sec, 2014, SpriteId::Bon1A, false)),
                2015 => Some(Self::make_pickup(t.x, t.y, z, sec, 2015, SpriteId::Bon2A, false)),
                2013 => Some(Self::make_pickup(t.x, t.y, z, sec, 2013, SpriteId::SoulA, true)),
                2018 => Some(Self::make_pickup(t.x, t.y, z, sec, 2018, SpriteId::Arm1A, true)),
                2019 => Some(Self::make_pickup(t.x, t.y, z, sec, 2019, SpriteId::Arm2A, true)),

                // Ammo / Weapons
                2007 => Some(Self::make_pickup(t.x, t.y, z, sec, 2007, SpriteId::ClipA, false)),
                2048 => Some(Self::make_pickup(t.x, t.y, z, sec, 2048, SpriteId::AmmoA, false)),
                2008 => Some(Self::make_pickup(t.x, t.y, z, sec, 2008, SpriteId::ShelA, false)),
                2049 => Some(Self::make_pickup(t.x, t.y, z, sec, 2049, SpriteId::SboxA, false)),
                8 => Some(Self::make_pickup(t.x, t.y, z, sec, 8, SpriteId::BpakA, false)),
                2001 => Some(Self::make_pickup(t.x, t.y, z, sec, 2001, SpriteId::ShotA, false)),
                2002 => Some(Self::make_pickup(t.x, t.y, z, sec, 2002, SpriteId::MgunA, false)),
                2005 => Some(Self::make_pickup(t.x, t.y, z, sec, 2005, SpriteId::CsawA, false)),

                // Lamps & Decorations
                2028 => Some(Self::make_decor(t.x, t.y, z, sec, SpriteId::ColuA, true, true)),
                85 | 86 => Some(Self::make_decor(t.x, t.y, z, sec, SpriteId::TlmpA, true, true)),
                34 => Some(Self::make_decor(t.x, t.y, z, sec, SpriteId::CandA, false, true)),
                35 => Some(Self::make_decor(t.x, t.y, z, sec, SpriteId::CbraA, true, true)),
                10 | 12 | 15 | 24 => {
                    Some(Self::make_decor(t.x, t.y, z, sec, SpriteId::DeadMarine, false, false))
                }
                _ => None,
            };

            if let Some(a) = actor_opt {
                self.actors.push(a);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_monster(
        x: f32,
        y: f32,
        z: f32,
        sector: usize,
        kind: MonsterKind,
        hp: i32,
        radius: f32,
        height: f32,
        ambush: bool,
    ) -> Actor {
        Actor {
            x,
            y,
            z,
            sector,
            radius,
            height,
            hp,
            active: true,
            kind: ActorKind::Monster {
                kind,
                state: ActorState::Idle,
                timer: 0.2,
                step_toggle: false,
                ambush,
            },
        }
    }

    fn make_pickup(
        x: f32,
        y: f32,
        z: f32,
        sector: usize,
        thing_type: u16,
        sprite: SpriteId,
        fullbright: bool,
    ) -> Actor {
        Actor {
            x,
            y,
            z,
            sector,
            radius: 20.0,
            height: 24.0,
            hp: 0,
            active: true,
            kind: ActorKind::Pickup {
                thing_type,
                sprite,
                fullbright,
            },
        }
    }

    fn make_decor(
        x: f32,
        y: f32,
        z: f32,
        sector: usize,
        sprite: SpriteId,
        solid: bool,
        fullbright: bool,
    ) -> Actor {
        Actor {
            x,
            y,
            z,
            sector,
            radius: 16.0,
            height: 48.0,
            hp: 0,
            active: true,
            kind: ActorKind::Decor {
                sprite,
                solid,
                fullbright,
            },
        }
    }

    pub fn is_dead(&self) -> bool {
        self.health <= 0
    }

    pub fn select_weapon(&mut self, slot: usize) {
        if slot < 4 && self.owned_weapons[slot] && self.weapon_phase == 0 && !self.is_dead() {
            self.cur_weapon = slot;
        }
    }

    pub fn cycle_weapon(&mut self) {
        if self.is_dead() {
            return;
        }
        for step in 1..=4 {
            let cand = (self.cur_weapon + step) % 4;
            if self.owned_weapons[cand] && self.has_ammo_for(cand) {
                self.cur_weapon = cand;
                self.weapon_phase = 0;
                self.weapon_timer = 0.0;
                break;
            }
        }
    }

    fn has_ammo_for(&self, slot: usize) -> bool {
        match slot {
            0 => true,
            1 | 3 => self.bullets > 0,
            2 => self.shells > 0,
            _ => false,
        }
    }

    fn wake_sfx(kind: MonsterKind) -> SfxId {
        match kind {
            MonsterKind::Zombieman | MonsterKind::Sergeant => SfxId::ZombieWake,
            MonsterKind::Imp => SfxId::ImpWake,
            MonsterKind::Demon => SfxId::DemonWake,
            MonsterKind::Cacodemon | MonsterKind::Baron => SfxId::BossWake,
        }
    }

    fn death_sfx(kind: MonsterKind) -> SfxId {
        match kind {
            MonsterKind::Zombieman | MonsterKind::Sergeant => SfxId::ZombieDeath,
            MonsterKind::Imp => SfxId::ImpDeath,
            MonsterKind::Demon | MonsterKind::Cacodemon | MonsterKind::Baron => SfxId::HeavyDeath,
        }
    }

    pub fn tick(
        &mut self,
        world: &mut World,
        sfx: &SfxBank,
        fire_held: bool,
        dt: f32,
    ) -> Option<&'static str> {
        let mut toast: Option<&'static str> = None;
        self.pain_flash = (self.pain_flash - dt * 2.8).max(0.0);
        self.pickup_flash = (self.pickup_flash - dt * 3.5).max(0.0);

        if self.face_special_timer > 0.0 {
            self.face_special_timer -= dt;
            if self.face_special_timer <= 0.0 {
                self.face_special = 0;
                self.face_special_prio = 0;
            }
        }

        if self.is_dead() {
            // Sink eye down to floor when dead
            let floor_z = world
                .sec_heights
                .get(world.player.sector)
                .map(|h| h.0)
                .unwrap_or(0.0);
            world.player.eye_z = (world.player.eye_z - 75.0 * dt).max(floor_z + 10.0);
            self.update_projectiles_and_fx(world, sfx, dt);
            return None;
        }

        if fire_held && self.has_ammo_for(self.cur_weapon) {
            self.rampage_timer += dt;
            if self.rampage_timer >= 0.85 && self.face_special_prio <= 5 {
                self.face_special = 7; // STFKILL
                self.face_special_timer = 0.25;
                self.face_special_prio = 5;
            }
        } else {
            self.rampage_timer = 0.0;
        }

        self.face_timer -= dt;
        if self.face_timer <= 0.0 {
            self.face_look = self.rand_u8() % 3;
            self.face_timer = 0.45 + ((self.rand_u8() as f32) / 255.0) * 0.75;
        }

        // Damaging nukage/lava floors (`sector.special` 4, 5, 7, 16)
        if !world.noclip {
            if let Some(sec_def) = world.map.sectors.get(world.player.sector) {
                let floor_h = world.sec_heights[world.player.sector].0;
                if (world.player.z - floor_h).abs() < 1.5
                    && matches!(sec_def.special, 4 | 5 | 7 | 16)
                {
                    self.slime_accum += dt;
                    if self.slime_accum >= 0.9 {
                        self.slime_accum = 0.0;
                        let dmg = match sec_def.special {
                            7 => 5,
                            5 => 10,
                            _ => 20,
                        };
                        self.damage_player(dmg, sfx);
                    }
                }
            }
        }

        // Pickups
        if let Some(msg) = self.check_pickups(&world.player, sfx) {
            toast = Some(msg);
        }

        // Weapon state machine & firing
        self.tick_weapon(world, sfx, fire_held, dt);

        // Monsters, Barrels, Projectiles & Hit FX
        self.tick_actors(world, sfx, dt);
        self.update_projectiles_and_fx(world, sfx, dt);

        if self.is_dead() {
            toast = Some("YOU DIED - PRESS SPACE TO RESTART");
        }
        toast
    }

    fn check_pickups(&mut self, player: &Player, sfx: &SfxBank) -> Option<&'static str> {
        let mut msg: Option<&'static str> = None;
        for a in &mut self.actors {
            if !a.active {
                continue;
            }
            let ActorKind::Pickup { thing_type, .. } = a.kind else {
                continue;
            };
            let dx = a.x - player.x;
            let dy = a.y - player.y;
            if dx * dx + dy * dy > 32.0 * 32.0 || (a.z - player.z).abs() > 48.0 {
                continue;
            }

            let mut taken = true;
            let picked_msg = match thing_type {
                5 => {
                    self.keys[0] = true;
                    "PICKED UP A BLUE KEYCARD"
                }
                6 => {
                    self.keys[1] = true;
                    "PICKED UP A YELLOW KEYCARD"
                }
                13 => {
                    self.keys[2] = true;
                    "PICKED UP A RED KEYCARD"
                }
                2011 => {
                    if self.health >= 100 {
                        taken = false;
                        ""
                    } else {
                        self.health = (self.health + 10).min(100);
                        "PICKED UP A STIMPACK"
                    }
                }
                2012 => {
                    if self.health >= 100 {
                        taken = false;
                        ""
                    } else {
                        self.health = (self.health + 25).min(100);
                        "PICKED UP A MEDIKIT"
                    }
                }
                2014 => {
                    self.health = (self.health + 1).min(200);
                    "HEALTH BONUS"
                }
                2015 => {
                    self.armor = (self.armor + 1).min(200);
                    "ARMOR BONUS"
                }
                2013 => {
                    self.health = (self.health + 100).min(200);
                    "SUPERCHARGE!"
                }
                2018 => {
                    if self.armor >= 100 {
                        taken = false;
                        ""
                    } else {
                        self.armor = 100;
                        "PICKED UP THE ARMOR"
                    }
                }
                2019 => {
                    self.armor = 200;
                    "PICKED UP THE MEGAARMOR!"
                }
                2007 => {
                    if self.bullets >= 200 {
                        taken = false;
                        ""
                    } else {
                        self.bullets = (self.bullets + 10).min(200);
                        "PICKED UP A CLIP"
                    }
                }
                2048 => {
                    if self.bullets >= 200 {
                        taken = false;
                        ""
                    } else {
                        self.bullets = (self.bullets + 50).min(200);
                        "PICKED UP A BOX OF BULLETS"
                    }
                }
                2008 => {
                    if self.shells >= 50 {
                        taken = false;
                        ""
                    } else {
                        self.shells = (self.shells + 4).min(50);
                        "PICKED UP 4 SHOTGUN SHELLS"
                    }
                }
                2049 => {
                    if self.shells >= 50 {
                        taken = false;
                        ""
                    } else {
                        self.shells = (self.shells + 20).min(50);
                        "PICKED UP A BOX OF SHELLS"
                    }
                }
                8 => {
                    self.bullets = (self.bullets + 20).min(400);
                    self.shells = (self.shells + 8).min(100);
                    "PICKED UP A BACKPACK!"
                }
                2001 => {
                    let first_time = !self.owned_weapons[2];
                    self.owned_weapons[2] = true;
                    self.shells = (self.shells + 8).min(50);
                    if first_time {
                        self.cur_weapon = 2;
                    }
                    "YOU GOT THE SHOTGUN!"
                }
                2002 => {
                    let first_time = !self.owned_weapons[3];
                    self.owned_weapons[3] = true;
                    self.bullets = (self.bullets + 20).min(200);
                    if first_time {
                        self.cur_weapon = 3;
                    }
                    "YOU GOT THE CHAINGUN!"
                }
                2005 => {
                    self.owned_weapons[0] = true;
                    "A CHAINSAW! FIND SOME MEAT!"
                }
                _ => {
                    taken = false;
                    ""
                }
            };

            if taken {
                a.active = false;
                self.pickup_flash = 0.45;
                if matches!(thing_type, 2001 | 2002 | 2005) && self.face_special_prio <= 6 {
                    self.face_special = 6; // STFEVL weapon grin
                    self.face_special_timer = 1.6;
                    self.face_special_prio = 6;
                }
                let snd = match thing_type {
                    2001 | 2002 | 2005 => SfxId::WeaponUp,
                    2013 | 2019 | 8 => SfxId::PowerUp,
                    _ => SfxId::ItemUp,
                };
                sfx.play_2d(snd, 225);
                msg = Some(picked_msg);
            }
        }
        msg
    }

    fn tick_weapon(&mut self, world: &World, sfx: &SfxBank, fire_held: bool, dt: f32) {
        if self.weapon_phase > 0 {
            self.weapon_timer -= dt;
            if self.weapon_timer <= 0.0 {
                let max_phase = match self.cur_weapon {
                    2 => 5, // Shotgun cocking sequence
                    3 => 2, // Chaingun spin
                    _ => 3,
                };
                self.weapon_phase += 1;
                if self.weapon_phase > max_phase {
                    self.weapon_phase = 0;
                } else {
                    self.weapon_timer = match self.cur_weapon {
                        2 => 0.13,
                        3 => 0.06,
                        _ => 0.10,
                    };
                }
            }
            return;
        }

        if !fire_held {
            return;
        }
        if !self.has_ammo_for(self.cur_weapon) {
            self.cycle_weapon();
            return;
        }

        match self.cur_weapon {
            0 => {
                // Fist melee
                self.weapon_phase = 1;
                self.weapon_timer = 0.11;
                sfx.play_2d(SfxId::Punch, 225);
                let dmg = 10 + ((self.rand_u8() % 3) as i32) * 8;
                self.fire_hitscan(world, sfx, world.player.angle, 76.0, dmg);
            }
            1 => {
                // Pistol
                self.bullets -= 1;
                self.weapon_phase = 1;
                self.weapon_timer = 0.12;
                sfx.play_2d(SfxId::Pistol, 240);
                let spread = (((self.rand_u8() as i32) - 128) as f32) * 0.0003;
                let dmg = 10 + ((self.rand_u8() % 3) as i32) * 5;
                self.fire_hitscan(world, sfx, world.player.angle + spread, 2048.0, dmg);
            }
            2 => {
                // Shotgun (7 pellets!)
                self.shells -= 1;
                self.weapon_phase = 1;
                self.weapon_timer = 0.14;
                sfx.play_2d(SfxId::Shotgun, 255);
                for p in -3..=3 {
                    let jitter = (((self.rand_u8() as i32) - 128) as f32) * 0.00035;
                    let ang = world.player.angle + (p as f32) * 0.022 + jitter;
                    let dmg = 9 + ((self.rand_u8() % 3) as i32) * 3;
                    self.fire_hitscan(world, sfx, ang, 2048.0, dmg);
                }
            }
            3 => {
                // Chaingun
                self.bullets -= 1;
                self.weapon_phase = 1;
                self.weapon_timer = 0.055;
                sfx.play_2d(SfxId::Pistol, 235);
                let spread = (((self.rand_u8() as i32) - 128) as f32) * 0.0005;
                let dmg = 9 + ((self.rand_u8() % 3) as i32) * 4;
                self.fire_hitscan(world, sfx, world.player.angle + spread, 2048.0, dmg);
            }
            _ => {}
        }

        // Wake up nearby monsters in line-of-sight on gunshot
        if self.cur_weapon != 0 {
            self.alert_monsters_around(world, sfx);
        }
    }

    fn alert_monsters_around(&mut self, world: &World, sfx: &SfxBank) {
        let px = world.player.x;
        let py = world.player.y;
        let pz = world.player.eye_z;
        let mut wake_voices = 0u8;
        for i in 0..self.actors.len() {
            if !self.actors[i].active {
                continue;
            }
            let (ax, ay, az, ah) = (
                self.actors[i].x,
                self.actors[i].y,
                self.actors[i].z,
                self.actors[i].height,
            );
            if (ax - px).hypot(ay - py) < 1100.0
                && Self::has_line_of_sight(world, px, py, pz, ax, ay, az + ah * 0.65)
            {
                if let ActorKind::Monster {
                    kind,
                    state,
                    ambush,
                    ..
                } = &mut self.actors[i].kind
                {
                    if *state == ActorState::Idle && !*ambush {
                        *state = ActorState::Chase;
                        if wake_voices < 2 {
                            sfx.play_3d(Self::wake_sfx(*kind), ax, ay, &world.player);
                            wake_voices += 1;
                        }
                    }
                }
            }
        }
    }

    fn fire_hitscan(
        &mut self,
        world: &World,
        sfx: &SfxBank,
        angle: f32,
        max_dist: f32,
        damage: i32,
    ) {
        let (sin_a, cos_a) = angle.sin_cos();
        let px = world.player.x;
        let py = world.player.y;
        let pz = world.player.eye_z - 5.0;

        // Classic Doom 3D vertical auto-aim (`P_AimLineAttack`):
        // check sloped 3D line-of-sight directly to targets above/below crosshair
        // without pre-clipping against low steps or high ledges at horizontal `pz`.
        let mut best_actor: Option<(usize, f32, f32)> = None;
        for (i, a) in self.actors.iter().enumerate() {
            if !a.active {
                continue;
            }
            let shootable = match a.kind {
                ActorKind::Monster { state, .. } => {
                    !matches!(state, ActorState::Dying(_) | ActorState::Dead)
                }
                ActorKind::Barrel { exploding, .. } => exploding.is_none(),
                _ => false,
            };
            if !shootable {
                continue;
            }
            let dx = a.x - px;
            let dy = a.y - py;
            let forward = dx * cos_a + dy * sin_a;
            if forward <= 4.0 || forward >= max_dist {
                continue;
            }
            if let Some((_, best_d, _)) = best_actor {
                if forward >= best_d {
                    continue;
                }
            }
            let lateral = (dx * sin_a - dy * cos_a).abs();
            if lateral <= a.radius + 6.0 {
                let max_dz = forward * 0.85 + 36.0;
                for frac in [0.60f32, 0.85, 0.28] {
                    let tz = a.z + a.height * frac;
                    if (tz - pz).abs() <= max_dz
                        && Self::has_line_of_sight(world, px, py, pz, a.x, a.y, tz)
                    {
                        best_actor = Some((i, forward, tz));
                        break;
                    }
                }
            }
        }

        if let Some((hit_idx, hit_dist, hit_z)) = best_actor {
            let hx = px + cos_a * (hit_dist - 6.0);
            let hy = py + sin_a * (hit_dist - 6.0);
            let is_blood = matches!(self.actors[hit_idx].kind, ActorKind::Monster { .. });
            self.fx.push(HitFx {
                x: hx,
                y: hy,
                z: hit_z,
                blood: is_blood,
                timer: 0.22,
            });
            self.damage_actor(world, sfx, hit_idx, damage);
        } else if self.cur_weapon != 0 {
            let wall_dist = Self::wall_ray_dist(world, px, py, pz, cos_a, sin_a, max_dist);
            if wall_dist < max_dist - 1.0 {
                self.fx.push(HitFx {
                    x: px + cos_a * (wall_dist - 4.0),
                    y: py + sin_a * (wall_dist - 4.0),
                    z: pz,
                    blood: false,
                    timer: 0.20,
                });
            }
        }
    }

    fn damage_actor(&mut self, world: &World, sfx: &SfxBank, idx: usize, dmg: i32) {
        let roll = self.rand_u8();
        let mut a = self.actors[idx];
        let mut drop_item: Option<Actor> = None;
        let mut do_splash = false;

        match &mut a.kind {
            ActorKind::Monster {
                kind, state, timer, ..
            } => {
                if matches!(state, ActorState::Dying(_) | ActorState::Dead) {
                    return;
                }
                a.hp -= dmg;
                if a.hp <= 0 {
                    *state = ActorState::Dying(0);
                    *timer = 0.12;
                    sfx.play_3d(Self::death_sfx(*kind), a.x, a.y, &world.player);
                    drop_item = match *kind {
                        MonsterKind::Zombieman => Some(Self::make_pickup(
                            a.x,
                            a.y,
                            a.z,
                            a.sector,
                            2007,
                            SpriteId::ClipA,
                            false,
                        )),
                        MonsterKind::Sergeant => Some(Self::make_pickup(
                            a.x,
                            a.y,
                            a.z,
                            a.sector,
                            2001,
                            SpriteId::ShotA,
                            false,
                        )),
                        _ => None,
                    };
                } else if roll < 140 {
                    *state = ActorState::Pain;
                    *timer = 0.22;
                    sfx.play_3d(SfxId::MonsterPain, a.x, a.y, &world.player);
                } else if *state == ActorState::Idle {
                    *state = ActorState::Chase;
                    sfx.play_3d(Self::wake_sfx(*kind), a.x, a.y, &world.player);
                }
            }
            ActorKind::Barrel {
                hp,
                exploding,
                timer,
            } => {
                if exploding.is_some() {
                    return;
                }
                *hp -= dmg;
                if *hp <= 0 {
                    *exploding = Some(0);
                    *timer = 0.12;
                    do_splash = true;
                }
            }
            _ => {}
        }

        self.actors[idx] = a;
        if let Some(item) = drop_item {
            self.actors.push(item);
        }
        if do_splash {
            sfx.play_3d(SfxId::BarrelExplode, a.x, a.y, &world.player);
            self.barrel_splash(world, sfx, idx, a.x, a.y, a.z);
        }
    }

    fn barrel_splash(
        &mut self,
        world: &World,
        sfx: &SfxBank,
        src_idx: usize,
        bx: f32,
        by: f32,
        bz: f32,
    ) {
        let p_dist = (world.player.x - bx).hypot(world.player.y - by);
        if p_dist < 136.0
            && Self::has_line_of_sight(
                world,
                bx,
                by,
                bz + 20.0,
                world.player.x,
                world.player.y,
                world.player.eye_z,
            )
        {
            let dmg = ((136.0 - p_dist) * 0.65) as i32;
            self.damage_player_from(dmg, Some((bx, by)), Some(&world.player), sfx);
        }

        let len = self.actors.len();
        for i in 0..len {
            if i == src_idx || !self.actors[i].active {
                continue;
            }
            let d = (self.actors[i].x - bx).hypot(self.actors[i].y - by);
            if d < 144.0 {
                let dmg = ((144.0 - d) * 0.85) as i32;
                if dmg > 0 {
                    self.damage_actor(world, sfx, i, dmg);
                }
            }
        }
    }

    pub fn damage_player(&mut self, amount: i32, sfx: &SfxBank) {
        self.damage_player_from(amount, None, None, sfx);
    }

    fn damage_player_from(
        &mut self,
        amount: i32,
        src_pos: Option<(f32, f32)>,
        player: Option<&Player>,
        sfx: &SfxBank,
    ) {
        if amount <= 0 || self.is_dead() {
            return;
        }
        let prev_hp = self.health;
        let scaled = (((amount as f32) * self.skill.damage_scale()).round() as i32).max(1);
        let absorbed = (scaled / 3).min(self.armor);
        self.armor -= absorbed;
        self.health = (self.health - (scaled - absorbed)).max(0);
        let hp_lost = prev_hp - self.health;
        self.pain_flash = 0.55;

        if hp_lost >= 20 {
            self.face_special = 5; // STFOUCH
            self.face_special_timer = 1.05;
            self.face_special_prio = 8;
        } else if self.face_special_prio <= 7 {
            if let (Some((sx, sy)), Some(p)) = (src_pos, player) {
                let mut rel = (sy - p.y).atan2(sx - p.x) - p.angle;
                while rel > core::f32::consts::PI {
                    rel -= core::f32::consts::TAU;
                }
                while rel < -core::f32::consts::PI {
                    rel += core::f32::consts::TAU;
                }
                self.face_special = if rel > 0.45 {
                    3 // STFTL (turn toward left attacker)
                } else if rel < -0.45 {
                    4 // STFTR (turn toward right attacker)
                } else {
                    7 // STFKILL (frontal pain)
                };
            } else {
                self.face_special = 7;
            }
            self.face_special_timer = 0.90;
            self.face_special_prio = 7;
        }

        if self.health <= 0 {
            sfx.play_2d(SfxId::PlayerDeath, 255);
        } else {
            sfx.play_2d(SfxId::PlayerPain, 235);
        }
    }

    fn tick_actors(&mut self, world: &World, sfx: &SfxBank, dt: f32) {
        let px = world.player.x;
        let py = world.player.y;
        let pz = world.player.eye_z;

        let count = self.actors.len();
        for i in 0..count {
            if !self.actors[i].active {
                continue;
            }
            // Keep ground actors snapped to sector floor; flying Cacodemons glide in 3D
            let sec = self.actors[i].sector;
            if let Some(&(fh, ch)) = world.sec_heights.get(sec) {
                let is_flying_caco = matches!(
                    self.actors[i].kind,
                    ActorKind::Monster {
                        kind: MonsterKind::Cacodemon,
                        state,
                        ..
                    } if !matches!(state, ActorState::Dying(_) | ActorState::Dead)
                );
                if is_flying_caco {
                    let max_z = (ch - self.actors[i].height).max(fh);
                    self.actors[i].z = self.actors[i].z.clamp(fh, max_z);
                } else if matches!(
                    self.actors[i].kind,
                    ActorKind::Monster {
                        kind: MonsterKind::Cacodemon,
                        ..
                    }
                ) {
                    self.actors[i].z = (self.actors[i].z - 180.0 * dt).max(fh);
                } else {
                    self.actors[i].z = fh;
                }
            }

            match self.actors[i].kind {
                ActorKind::Barrel {
                    exploding: Some(stage),
                    mut timer,
                    hp,
                } => {
                    timer -= dt;
                    if timer <= 0.0 {
                        if stage >= 3 {
                            self.actors[i].active = false;
                        } else {
                            self.actors[i].kind = ActorKind::Barrel {
                                hp,
                                exploding: Some(stage + 1),
                                timer: 0.12,
                            };
                        }
                    } else {
                        self.actors[i].kind = ActorKind::Barrel {
                            hp,
                            exploding: Some(stage),
                            timer,
                        };
                    }
                }
                ActorKind::Monster {
                    kind,
                    mut state,
                    mut timer,
                    mut step_toggle,
                    ambush,
                } => {
                    timer -= dt;
                    let (ax, ay, az, ah, arad) = (
                        self.actors[i].x,
                        self.actors[i].y,
                        self.actors[i].z,
                        self.actors[i].height,
                        self.actors[i].radius,
                    );
                    let dist = (px - ax).hypot(py - ay);

                    match state {
                        ActorState::Idle => {
                            if timer <= 0.0 {
                                timer = 0.30;
                                let wake_range = if ambush { 620.0 } else { 850.0 };
                                if dist < wake_range
                                    && Self::has_line_of_sight(
                                        world,
                                        ax,
                                        ay,
                                        az + ah * 0.7,
                                        px,
                                        py,
                                        pz,
                                    )
                                {
                                    state = ActorState::Chase;
                                    sfx.play_3d(Self::wake_sfx(kind), ax, ay, &world.player);
                                }
                            }
                        }
                        ActorState::Chase => {
                            let base_speed = match kind {
                                MonsterKind::Demon => 145.0,
                                MonsterKind::Imp | MonsterKind::Baron => 82.0,
                                _ => 68.0,
                            };
                            let speed = if self.skill.fast_monsters() {
                                base_speed * 1.45
                            } else {
                                base_speed
                            };
                            if dist > 42.0 {
                                let dir_x = (px - ax) / dist;
                                let dir_y = (py - ay) / dist;
                                let step = speed * dt;
                                let fly = kind == MonsterKind::Cacodemon;
                                if Self::can_monster_step(
                                    world,
                                    &self.actors,
                                    i,
                                    ax,
                                    ay,
                                    az,
                                    ax + dir_x * step,
                                    ay + dir_y * step,
                                    arad,
                                    ah,
                                    fly,
                                ) {
                                    self.actors[i].x += dir_x * step;
                                    self.actors[i].y += dir_y * step;
                                } else if Self::can_monster_step(
                                    world,
                                    &self.actors,
                                    i,
                                    ax,
                                    ay,
                                    az,
                                    ax + dir_x * step,
                                    ay,
                                    arad,
                                    ah,
                                    fly,
                                ) {
                                    self.actors[i].x += dir_x * step;
                                } else if Self::can_monster_step(
                                    world,
                                    &self.actors,
                                    i,
                                    ax,
                                    ay,
                                    az,
                                    ax,
                                    ay + dir_y * step,
                                    arad,
                                    ah,
                                    fly,
                                ) {
                                    self.actors[i].y += dir_y * step;
                                }
                                let nsec = World::find_sector_in(
                                    &world.map,
                                    self.actors[i].x,
                                    self.actors[i].y,
                                );
                                self.actors[i].sector = nsec;
                                if fly {
                                    if let Some(&(fh, ch)) = world.sec_heights.get(nsec) {
                                        let max_z = (ch - ah).max(fh);
                                        let wish_z = (world.player.z + 12.0).clamp(fh, max_z);
                                        let dz = (wish_z - self.actors[i].z)
                                            .clamp(-64.0 * dt, 64.0 * dt);
                                        self.actors[i].z =
                                            (self.actors[i].z + dz).clamp(fh, max_z);
                                    }
                                }
                            }

                            if timer <= 0.0 {
                                step_toggle = !step_toggle;
                                timer = 0.24;
                                let melee_ok = dist < 64.0 && (pz - (az + 40.0)).abs() < 48.0;
                                let ranged_ok = kind != MonsterKind::Demon
                                    && dist < 720.0
                                    && (self.rand_u8() < 95)
                                    && Self::has_line_of_sight(
                                        world,
                                        ax,
                                        ay,
                                        az + ah * 0.7,
                                        px,
                                        py,
                                        pz,
                                    );
                                if melee_ok || ranged_ok {
                                    state = ActorState::AttackWindup;
                                    timer = 0.28;
                                }
                            }
                        }
                        ActorState::AttackWindup => {
                            if timer <= 0.0 {
                                state = ActorState::AttackFire;
                                timer = 0.22;
                                self.execute_monster_attack(
                                    world,
                                    sfx,
                                    kind,
                                    ax,
                                    ay,
                                    az + 36.0,
                                    dist,
                                );
                            }
                        }
                        ActorState::AttackFire | ActorState::Pain => {
                            if timer <= 0.0 {
                                state = ActorState::Chase;
                                timer = 0.25;
                            }
                        }
                        ActorState::Dying(stage) => {
                            if timer <= 0.0 {
                                if stage >= 4 {
                                    state = ActorState::Dead;
                                } else {
                                    state = ActorState::Dying(stage + 1);
                                    timer = 0.11;
                                }
                            }
                        }
                        ActorState::Dead => {}
                    }

                    self.actors[i].kind = ActorKind::Monster {
                        kind,
                        state,
                        timer,
                        step_toggle,
                        ambush,
                    };
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_monster_attack(
        &mut self,
        world: &World,
        sfx: &SfxBank,
        kind: MonsterKind,
        ax: f32,
        ay: f32,
        az: f32,
        dist: f32,
    ) {
        if world.noclip {
            return;
        }
        let px = world.player.x;
        let py = world.player.y;
        let pz = world.player.eye_z - 8.0;

        match kind {
            MonsterKind::Demon => {
                sfx.play_3d(SfxId::ClawAttack, ax, ay, &world.player);
                if dist < 72.0 {
                    let dmg = 8 + ((self.rand_u8() % 4) as i32) * 4;
                    self.damage_player_from(dmg, Some((ax, ay)), Some(&world.player), sfx);
                }
            }
            MonsterKind::Zombieman | MonsterKind::Sergeant => {
                let gun_snd = if kind == MonsterKind::Sergeant {
                    SfxId::Shotgun
                } else {
                    SfxId::Pistol
                };
                sfx.play_3d(gun_snd, ax, ay, &world.player);
                if Self::has_line_of_sight(world, ax, ay, az, px, py, pz) {
                    let hit_chance = if kind == MonsterKind::Sergeant { 185 } else { 155 };
                    if self.rand_u8() < hit_chance {
                        let dmg = if kind == MonsterKind::Sergeant {
                            9 + ((self.rand_u8() % 4) as i32) * 4
                        } else {
                            5 + ((self.rand_u8() % 3) as i32) * 3
                        };
                        self.damage_player_from(dmg, Some((ax, ay)), Some(&world.player), sfx);
                    }
                }
            }
            MonsterKind::Imp | MonsterKind::Cacodemon | MonsterKind::Baron => {
                if dist < 64.0 {
                    sfx.play_3d(SfxId::ClawAttack, ax, ay, &world.player);
                    let dmg = if kind == MonsterKind::Baron { 24 } else { 10 };
                    self.damage_player_from(dmg, Some((ax, ay)), Some(&world.player), sfx);
                } else {
                    sfx.play_3d(SfxId::FireballCast, ax, ay, &world.player);
                    let d3 = ((px - ax).powi(2) + (py - ay).powi(2) + (pz - az).powi(2))
                        .sqrt()
                        .max(1.0);
                    let spd = if kind == MonsterKind::Baron { 340.0 } else { 260.0 };
                    let dmg = match kind {
                        MonsterKind::Baron => 22,
                        MonsterKind::Cacodemon => 16,
                        _ => 11,
                    };
                    self.projectiles.push(Projectile {
                        x: ax,
                        y: ay,
                        z: az,
                        vx: ((px - ax) / d3) * spd,
                        vy: ((py - ay) / d3) * spd,
                        vz: ((pz - az) / d3) * spd,
                        damage: dmg,
                        exploding: None,
                        from_player: false,
                    });
                }
            }
        }
    }

    fn update_projectiles_and_fx(&mut self, world: &World, sfx: &SfxBank, dt: f32) {
        let mut p_idx = 0;
        while p_idx < self.projectiles.len() {
            let mut remove = false;
            if let Some((stage, rem)) = &mut self.projectiles[p_idx].exploding {
                *rem -= dt;
                if *rem <= 0.0 {
                    if *stage >= 1 {
                        remove = true;
                    } else {
                        *stage += 1;
                        *rem = 0.12;
                    }
                }
            } else {
                let nx = self.projectiles[p_idx].x + self.projectiles[p_idx].vx * dt;
                let ny = self.projectiles[p_idx].y + self.projectiles[p_idx].vy * dt;
                let nz = self.projectiles[p_idx].z + self.projectiles[p_idx].vz * dt;

                let sec = World::find_sector_in(&world.map, nx, ny);
                let (fh, ch) = world.sec_heights.get(sec).copied().unwrap_or((0.0, 128.0));
                let hit_wall = !Self::has_line_of_sight(
                    world,
                    self.projectiles[p_idx].x,
                    self.projectiles[p_idx].y,
                    self.projectiles[p_idx].z,
                    nx,
                    ny,
                    nz,
                ) || nz <= fh
                    || nz >= ch;

                let hit_player = !self.projectiles[p_idx].from_player
                    && !world.noclip
                    && (nx - world.player.x).hypot(ny - world.player.y) < 20.0
                    && nz >= world.player.z
                    && nz <= world.player.z + 56.0;

                if hit_player {
                    let dmg = self.projectiles[p_idx].damage;
                    let sx = self.projectiles[p_idx].x;
                    let sy = self.projectiles[p_idx].y;
                    self.damage_player_from(dmg, Some((sx, sy)), Some(&world.player), sfx);
                    sfx.play_3d(SfxId::FireballHit, nx, ny, &world.player);
                    self.projectiles[p_idx].exploding = Some((0, 0.12));
                } else if hit_wall {
                    sfx.play_3d(SfxId::FireballHit, nx, ny, &world.player);
                    self.projectiles[p_idx].exploding = Some((0, 0.12));
                } else {
                    self.projectiles[p_idx].x = nx;
                    self.projectiles[p_idx].y = ny;
                    self.projectiles[p_idx].z = nz;
                }
            }

            if remove {
                self.projectiles.swap_remove(p_idx);
            } else {
                p_idx += 1;
            }
        }

        let mut f_idx = 0;
        while f_idx < self.fx.len() {
            self.fx[f_idx].timer -= dt;
            if self.fx[f_idx].timer <= 0.0 {
                self.fx.swap_remove(f_idx);
            } else {
                f_idx += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn can_monster_step(
        world: &World,
        actors: &[Actor],
        self_idx: usize,
        ox: f32,
        oy: f32,
        oz: f32,
        nx: f32,
        ny: f32,
        rad: f32,
        height: f32,
        allow_dropoff: bool,
    ) -> bool {
        if oz < world.player.z + 56.0
            && oz + height > world.player.z
            && (nx - world.player.x).hypot(ny - world.player.y) < rad + 16.0
        {
            return false;
        }

        for (j, other) in actors.iter().enumerate() {
            if j == self_idx || !other.active {
                continue;
            }
            let solid = match other.kind {
                ActorKind::Monster { state, .. } => {
                    !matches!(state, ActorState::Dying(_) | ActorState::Dead)
                }
                ActorKind::Barrel { exploding, .. } => exploding.is_none(),
                ActorKind::Decor { solid, .. } => solid,
                ActorKind::Pickup { .. } => false,
            };
            if !solid || oz >= other.z + other.height || oz + height <= other.z {
                continue;
            }
            let min_r = rad + other.radius;
            let new_d2 = (nx - other.x).powi(2) + (ny - other.y).powi(2);
            if new_d2 < min_r * min_r {
                let old_d2 = (ox - other.x).powi(2) + (oy - other.y).powi(2);
                if new_d2 < old_d2 {
                    return false;
                }
            }
        }

        let r2 = rad * rad;
        for line in &world.map.linedefs {
            let v1 = world.map.vertexes[line.v1];
            let v2 = world.map.vertexes[line.v2];
            if dist_sq(nx, ny, v1.x, v1.y, v2.x, v2.y) < r2 {
                if (line.flags & 0x0003) != 0 {
                    return false; // ML_BLOCKING or ML_BLOCKMONSTERS
                }
                let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
                    return false;
                };
                let s1 = world.sec_heights[world.map.sidedefs[rs].sector];
                let s2 = world.sec_heights[world.map.sidedefs[ls].sector];
                let open_bot = s1.0.max(s2.0);
                let drop_bot = s1.0.min(s2.0);
                let open_top = s1.1.min(s2.1);
                if open_top - open_bot < height {
                    return false;
                }
                if !allow_dropoff && (open_bot - oz > 24.0 || oz - drop_bot > 24.0) {
                    return false;
                }
            }
        }

        let nsec = World::find_sector_in(&world.map, nx, ny);
        if let Some(&(nf, nc)) = world.sec_heights.get(nsec) {
            if nc - nf < height {
                return false;
            }
            if !allow_dropoff && (nf - oz > 24.0 || oz - nf > 24.0) {
                return false;
            }
        }
        true
    }

    fn wall_ray_dist(
        world: &World,
        px: f32,
        py: f32,
        pz: f32,
        cos_a: f32,
        sin_a: f32,
        max_dist: f32,
    ) -> f32 {
        let qx = px + cos_a * max_dist;
        let qy = py + sin_a * max_dist;
        let mut best = max_dist;

        for line in &world.map.linedefs {
            let v1 = world.map.vertexes[line.v1];
            let v2 = world.map.vertexes[line.v2];
            let Some(t) = seg_hit_t(px, py, qx, qy, v1.x, v1.y, v2.x, v2.y) else {
                continue;
            };
            let dist = t * max_dist;
            if dist >= best {
                continue;
            }
            let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
                best = dist;
                continue;
            };
            let s1 = world.sec_heights[world.map.sidedefs[rs].sector];
            let s2 = world.sec_heights[world.map.sidedefs[ls].sector];
            let open_bot = s1.0.max(s2.0);
            let open_top = s1.1.min(s2.1);
            if open_top <= open_bot || pz < open_bot + 2.0 || pz > open_top - 2.0 {
                best = dist;
            }
        }
        best
    }

    fn has_line_of_sight(
        world: &World,
        x0: f32,
        y0: f32,
        z0: f32,
        x1: f32,
        y1: f32,
        z1: f32,
    ) -> bool {
        for line in &world.map.linedefs {
            let v1 = world.map.vertexes[line.v1];
            let v2 = world.map.vertexes[line.v2];
            let Some(t) = seg_hit_t(x0, y0, x1, y1, v1.x, v1.y, v2.x, v2.y) else {
                continue;
            };
            let (Some(rs), Some(ls)) = (line.right_side, line.left_side) else {
                return false;
            };
            let s1 = world.sec_heights[world.map.sidedefs[rs].sector];
            let s2 = world.sec_heights[world.map.sidedefs[ls].sector];
            let open_bot = s1.0.max(s2.0);
            let open_top = s1.1.min(s2.1);
            if open_top <= open_bot + 2.0 {
                return false;
            }
            let z_at = z0 + (z1 - z0) * t;
            if z_at < open_bot || z_at > open_top {
                return false;
            }
        }
        true
    }

    pub fn build_render_snapshot(
        &self,
        player: &Player,
        noclip: bool,
    ) -> (Vec<RenderSprite>, HudSnapshot) {
        let mut sprites = Vec::with_capacity(self.actors.len() + self.projectiles.len() + 4);

        for a in &self.actors {
            if !a.active {
                continue;
            }
            let (spr, bright) = match a.kind {
                ActorKind::Pickup {
                    sprite, fullbright, ..
                } => (sprite, fullbright),
                ActorKind::Decor {
                    sprite, fullbright, ..
                } => (sprite, fullbright),
                ActorKind::Barrel { exploding, .. } => match exploding {
                    None => (SpriteId::Bar1A, false),
                    Some(0) => (SpriteId::BexpA, true),
                    Some(1) => (SpriteId::BexpB, true),
                    Some(2) => (SpriteId::BexpC, true),
                    _ => (SpriteId::BexpD, true),
                },
                ActorKind::Monster {
                    kind,
                    state,
                    step_toggle,
                    ..
                } => Self::monster_sprite(kind, state, step_toggle),
            };
            sprites.push(RenderSprite {
                x: a.x,
                y: a.y,
                z: a.z,
                sprite: spr,
                fullbright: bright,
                sector: a.sector,
            });
        }

        for p in &self.projectiles {
            let spr = match p.exploding {
                None => SpriteId::Bal1A,
                Some((0, _)) => SpriteId::Bal1C,
                _ => SpriteId::Bal1D,
            };
            let sec = player.sector;
            sprites.push(RenderSprite {
                x: p.x,
                y: p.y,
                z: p.z - 6.0,
                sprite: spr,
                fullbright: true,
                sector: sec,
            });
        }

        for f in &self.fx {
            let spr = if f.blood {
                SpriteId::BludA
            } else if f.timer > 0.10 {
                SpriteId::PuffA
            } else {
                SpriteId::PuffC
            };
            sprites.push(RenderSprite {
                x: f.x,
                y: f.y,
                z: f.z - 4.0,
                sprite: spr,
                fullbright: !f.blood,
                sector: player.sector,
            });
        }

        let (weapon_sprite, flash_sprite) = self.current_viewmodel_sprites();
        let speed = (player.vx.hypot(player.vy) / 240.0).min(1.0);
        let (bob_x, bob_y) = if self.weapon_phase == 0 && !self.is_dead() {
            (
                (player.bob_phase.cos() * 7.0 * speed) as i16,
                (player.bob_phase.sin().abs() * 5.0 * speed) as i16,
            )
        } else if self.is_dead() {
            (0, 42)
        } else {
            (0, 0)
        };

        let (cur_ammo, uses_ammo) = match self.cur_weapon {
            1 | 3 => (self.bullets, true),
            2 => (self.shells, true),
            _ => (0, false),
        };

        let face_index = if self.is_dead() {
            41 // STFDEAD0
        } else if noclip {
            40 // STFGOD0
        } else {
            let tier = ((100 - self.health.clamp(1, 100)) / 20).clamp(0, 4) as u8;
            let sub = if self.face_special_timer > 0.0 && self.face_special >= 3 {
                self.face_special
            } else {
                self.face_look.min(2)
            };
            tier * 8 + sub
        };

        let hud = HudSnapshot {
            health: self.health,
            armor: self.armor,
            cur_ammo,
            uses_ammo,
            bullets: self.bullets,
            shells: self.shells,
            owned_weapons: self.owned_weapons,
            cur_weapon: self.cur_weapon,
            keys: self.keys,
            weapon_sprite,
            flash_sprite,
            weapon_bob_x: bob_x,
            weapon_bob_y: bob_y,
            pain_tint: (self.pain_flash * 10.0).clamp(0.0, 8.0) as u8,
            pickup_tint: (self.pickup_flash * 6.0).clamp(0.0, 4.0) as u8,
            face_index,
            dead: self.is_dead(),
        };

        (sprites, hud)
    }

    pub fn write_save(&self, out: &mut Vec<u8>) {
        let put_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_le_bytes());
        let put_i32 = |b: &mut Vec<u8>, v: i32| b.extend_from_slice(&v.to_le_bytes());
        let put_f32 = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());

        let skill_b = match self.skill {
            SkillLevel::Baby => 0,
            SkillLevel::Easy => 1,
            SkillLevel::Normal => 2,
            SkillLevel::Hard => 3,
            SkillLevel::Nightmare => 4,
        };
        out.push(skill_b);
        put_i32(out, self.health);
        put_i32(out, self.armor);
        put_i32(out, self.bullets);
        put_i32(out, self.shells);
        for w in self.owned_weapons {
            out.push(w as u8);
        }
        put_u32(out, self.cur_weapon as u32);
        for k in self.keys {
            out.push(k as u8);
        }
        out.push(self.weapon_phase);
        put_f32(out, self.weapon_timer);
        put_u32(out, self.rng);

        put_u32(out, self.actors.len() as u32);
        for a in &self.actors {
            put_f32(out, a.x);
            put_f32(out, a.y);
            put_f32(out, a.z);
            put_u32(out, a.sector as u32);
            put_f32(out, a.radius);
            put_f32(out, a.height);
            put_i32(out, a.hp);
            out.push(a.active as u8);
            match a.kind {
                ActorKind::Monster {
                    kind,
                    state,
                    timer,
                    step_toggle,
                    ambush,
                } => {
                    out.push(0);
                    let mk = match kind {
                        MonsterKind::Zombieman => 0,
                        MonsterKind::Sergeant => 1,
                        MonsterKind::Imp => 2,
                        MonsterKind::Demon => 3,
                        MonsterKind::Cacodemon => 4,
                        MonsterKind::Baron => 5,
                    };
                    out.push(mk);
                    let (st, st_arg) = match state {
                        ActorState::Idle => (0u8, 0u8),
                        ActorState::Chase => (1, 0),
                        ActorState::AttackWindup => (2, 0),
                        ActorState::AttackFire => (3, 0),
                        ActorState::Pain => (4, 0),
                        ActorState::Dying(s) => (5, s),
                        ActorState::Dead => (6, 0),
                    };
                    out.push(st);
                    out.push(st_arg);
                    put_f32(out, timer);
                    out.push(step_toggle as u8);
                    out.push(ambush as u8);
                }
                ActorKind::Barrel {
                    hp,
                    exploding,
                    timer,
                } => {
                    out.push(1);
                    put_i32(out, hp);
                    match exploding {
                        None => {
                            out.push(0);
                            out.push(0);
                        }
                        Some(s) => {
                            out.push(1);
                            out.push(s);
                        }
                    }
                    put_f32(out, timer);
                }
                ActorKind::Pickup {
                    thing_type,
                    sprite,
                    fullbright,
                } => {
                    out.push(2);
                    put_u32(out, thing_type as u32);
                    put_u32(out, sprite as usize as u32);
                    out.push(fullbright as u8);
                }
                ActorKind::Decor {
                    sprite,
                    solid,
                    fullbright,
                } => {
                    out.push(3);
                    put_u32(out, sprite as usize as u32);
                    out.push(solid as u8);
                    out.push(fullbright as u8);
                }
            }
        }

        put_u32(out, self.projectiles.len() as u32);
        for p in &self.projectiles {
            put_f32(out, p.x);
            put_f32(out, p.y);
            put_f32(out, p.z);
            put_f32(out, p.vx);
            put_f32(out, p.vy);
            put_f32(out, p.vz);
            put_i32(out, p.damage);
            match p.exploding {
                None => {
                    out.push(0);
                    out.push(0);
                    put_f32(out, 0.0);
                }
                Some((s, rem)) => {
                    out.push(1);
                    out.push(s);
                    put_f32(out, rem);
                }
            }
            out.push(p.from_player as u8);
        }
    }

    pub fn apply_save(&mut self, cur: &mut &[u8], max_sectors: usize) -> bool {
        fn take_u8(c: &mut &[u8]) -> Option<u8> {
            let (&b, rest) = c.split_first()?;
            *c = rest;
            Some(b)
        }
        fn take_u32(c: &mut &[u8]) -> Option<u32> {
            if c.len() < 4 {
                return None;
            }
            let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            *c = &c[4..];
            Some(v)
        }
        fn take_i32(c: &mut &[u8]) -> Option<i32> {
            Some(take_u32(c)? as i32)
        }
        fn take_f32(c: &mut &[u8]) -> Option<f32> {
            Some(f32::from_bits(take_u32(c)?))
        }

        let Some(skill_b) = take_u8(cur) else {
            return false;
        };
        let (Some(health), Some(armor), Some(bullets), Some(shells)) = (
            take_i32(cur),
            take_i32(cur),
            take_i32(cur),
            take_i32(cur),
        ) else {
            return false;
        };
        let (Some(w0), Some(w1), Some(w2), Some(w3), Some(cur_wpn)) = (
            take_u8(cur),
            take_u8(cur),
            take_u8(cur),
            take_u8(cur),
            take_u32(cur),
        ) else {
            return false;
        };
        let (Some(k0), Some(k1), Some(k2), Some(w_phase), Some(w_timer), Some(rng)) = (
            take_u8(cur),
            take_u8(cur),
            take_u8(cur),
            take_u8(cur),
            take_f32(cur),
            take_u32(cur),
        ) else {
            return false;
        };

        let Some(act_len) = take_u32(cur) else {
            return false;
        };
        if act_len > 8192 {
            return false;
        }
        let sec_cap = max_sectors.saturating_sub(1);
        let mut new_actors = Vec::with_capacity(act_len as usize);
        for _ in 0..act_len {
            let (Some(x), Some(y), Some(z), Some(sec), Some(rad), Some(h), Some(hp), Some(act_b), Some(ktag)) = (
                take_f32(cur),
                take_f32(cur),
                take_f32(cur),
                take_u32(cur),
                take_f32(cur),
                take_f32(cur),
                take_i32(cur),
                take_u8(cur),
                take_u8(cur),
            ) else {
                return false;
            };
            let kind = match ktag {
                0 => {
                    let (Some(mk_b), Some(st_b), Some(st_arg), Some(tm), Some(step_b), Some(amb_b)) = (
                        take_u8(cur),
                        take_u8(cur),
                        take_u8(cur),
                        take_f32(cur),
                        take_u8(cur),
                        take_u8(cur),
                    ) else {
                        return false;
                    };
                    let mk = match mk_b {
                        0 => MonsterKind::Zombieman,
                        1 => MonsterKind::Sergeant,
                        2 => MonsterKind::Imp,
                        3 => MonsterKind::Demon,
                        4 => MonsterKind::Cacodemon,
                        _ => MonsterKind::Baron,
                    };
                    let st = match st_b {
                        0 => ActorState::Idle,
                        1 => ActorState::Chase,
                        2 => ActorState::AttackWindup,
                        3 => ActorState::AttackFire,
                        4 => ActorState::Pain,
                        5 => ActorState::Dying(st_arg),
                        _ => ActorState::Dead,
                    };
                    ActorKind::Monster {
                        kind: mk,
                        state: st,
                        timer: tm,
                        step_toggle: step_b != 0,
                        ambush: amb_b != 0,
                    }
                }
                1 => {
                    let (Some(bhp), Some(ex_b), Some(ex_s), Some(tm)) = (
                        take_i32(cur),
                        take_u8(cur),
                        take_u8(cur),
                        take_f32(cur),
                    ) else {
                        return false;
                    };
                    ActorKind::Barrel {
                        hp: bhp,
                        exploding: if ex_b != 0 { Some(ex_s) } else { None },
                        timer: tm,
                    }
                }
                2 => {
                    let (Some(tt), Some(sp_u), Some(fb_b)) =
                        (take_u32(cur), take_u32(cur), take_u8(cur))
                    else {
                        return false;
                    };
                    let Some(sprite) = SpriteId::from_usize(sp_u as usize) else {
                        return false;
                    };
                    ActorKind::Pickup {
                        thing_type: tt as u16,
                        sprite,
                        fullbright: fb_b != 0,
                    }
                }
                3 => {
                    let (Some(sp_u), Some(sol_b), Some(fb_b)) =
                        (take_u32(cur), take_u8(cur), take_u8(cur))
                    else {
                        return false;
                    };
                    let Some(sprite) = SpriteId::from_usize(sp_u as usize) else {
                        return false;
                    };
                    ActorKind::Decor {
                        sprite,
                        solid: sol_b != 0,
                        fullbright: fb_b != 0,
                    }
                }
                _ => return false,
            };
            new_actors.push(Actor {
                x,
                y,
                z,
                sector: (sec as usize).min(sec_cap),
                radius: rad,
                height: h,
                hp,
                active: act_b != 0,
                kind,
            });
        }

        let Some(proj_len) = take_u32(cur) else {
            return false;
        };
        if proj_len > 2048 {
            return false;
        }
        let mut new_projs = Vec::with_capacity(proj_len as usize);
        for _ in 0..proj_len {
            let (Some(x), Some(y), Some(z), Some(vx), Some(vy), Some(vz), Some(dmg), Some(ex_b), Some(ex_s), Some(rem), Some(fp_b)) = (
                take_f32(cur),
                take_f32(cur),
                take_f32(cur),
                take_f32(cur),
                take_f32(cur),
                take_f32(cur),
                take_i32(cur),
                take_u8(cur),
                take_u8(cur),
                take_f32(cur),
                take_u8(cur),
            ) else {
                return false;
            };
            new_projs.push(Projectile {
                x,
                y,
                z,
                vx,
                vy,
                vz,
                damage: dmg,
                exploding: if ex_b != 0 { Some((ex_s, rem)) } else { None },
                from_player: fp_b != 0,
            });
        }

        self.skill = match skill_b {
            0 => SkillLevel::Baby,
            1 => SkillLevel::Easy,
            2 => SkillLevel::Normal,
            3 => SkillLevel::Hard,
            _ => SkillLevel::Nightmare,
        };
        self.health = health;
        self.armor = armor;
        self.bullets = bullets;
        self.shells = shells;
        self.owned_weapons = [w0 != 0, w1 != 0, w2 != 0, w3 != 0];
        self.cur_weapon = (cur_wpn as usize).min(3);
        self.keys = [k0 != 0, k1 != 0, k2 != 0];
        self.weapon_phase = w_phase;
        self.weapon_timer = w_timer;
        self.pain_flash = 0.0;
        self.pickup_flash = 0.0;
        self.slime_accum = 0.0;
        self.face_look = 1;
        self.face_timer = 0.6;
        self.face_special = 0;
        self.face_special_timer = 0.0;
        self.face_special_prio = 0;
        self.rampage_timer = 0.0;
        self.rng = if rng == 0 { 0x9E37_79B9 } else { rng };
        self.actors = new_actors;
        self.projectiles = new_projs;
        self.fx.clear();
        true
    }

    fn current_viewmodel_sprites(&self) -> (SpriteId, Option<SpriteId>) {
        match self.cur_weapon {
            0 => {
                let s = match self.weapon_phase {
                    1 | 3 => SpriteId::PungB,
                    2 => SpriteId::PungC,
                    _ => SpriteId::PungA,
                };
                (s, None)
            }
            1 => match self.weapon_phase {
                1 => (SpriteId::PisgB, Some(SpriteId::PisfA)),
                2 => (SpriteId::PisgC, None),
                3 => (SpriteId::PisgB, None),
                _ => (SpriteId::PisgA, None),
            },
            2 => match self.weapon_phase {
                1 => (SpriteId::ShtgA, Some(SpriteId::ShtfA)),
                2 | 5 => (SpriteId::ShtgB, None),
                3 => (SpriteId::ShtgC, None),
                4 => (SpriteId::ShtgD, None),
                _ => (SpriteId::ShtgA, None),
            },
            _ => match self.weapon_phase {
                1 => (SpriteId::ChggA, Some(SpriteId::ChgfA)),
                2 => (SpriteId::ChggB, Some(SpriteId::ChgfB)),
                _ => (SpriteId::ChggA, None),
            },
        }
    }

    fn monster_sprite(
        kind: MonsterKind,
        state: ActorState,
        step: bool,
    ) -> (SpriteId, bool) {
        match kind {
            MonsterKind::Zombieman => match state {
                ActorState::Idle | ActorState::Chase => {
                    (if step { SpriteId::PossB } else { SpriteId::PossA }, false)
                }
                ActorState::AttackWindup => (SpriteId::PossE, false),
                ActorState::AttackFire => (SpriteId::PossF, true),
                ActorState::Pain => (SpriteId::PossG, false),
                ActorState::Dying(0) => (SpriteId::PossH, false),
                ActorState::Dying(1) => (SpriteId::PossI, false),
                ActorState::Dying(2) => (SpriteId::PossJ, false),
                ActorState::Dying(_) => (SpriteId::PossK, false),
                ActorState::Dead => (SpriteId::PossL, false),
            },
            MonsterKind::Sergeant => match state {
                ActorState::Idle | ActorState::Chase => {
                    (if step { SpriteId::SposB } else { SpriteId::SposA }, false)
                }
                ActorState::AttackWindup => (SpriteId::SposE, false),
                ActorState::AttackFire => (SpriteId::SposF, true),
                ActorState::Pain => (SpriteId::SposG, false),
                ActorState::Dying(0) => (SpriteId::SposH, false),
                ActorState::Dying(1) => (SpriteId::SposI, false),
                ActorState::Dying(2) => (SpriteId::SposJ, false),
                ActorState::Dying(_) => (SpriteId::SposK, false),
                ActorState::Dead => (SpriteId::SposL, false),
            },
            MonsterKind::Imp => match state {
                ActorState::Idle | ActorState::Chase => {
                    (if step { SpriteId::TrooB } else { SpriteId::TrooA }, false)
                }
                ActorState::AttackWindup => (SpriteId::TrooE, false),
                ActorState::AttackFire => (SpriteId::TrooG, true),
                ActorState::Pain => (SpriteId::TrooH, false),
                ActorState::Dying(0) => (SpriteId::TrooI, false),
                ActorState::Dying(1) => (SpriteId::TrooJ, false),
                ActorState::Dying(2) => (SpriteId::TrooK, false),
                ActorState::Dying(_) => (SpriteId::TrooL, false),
                ActorState::Dead => (SpriteId::TrooM, false),
            },
            MonsterKind::Demon => match state {
                ActorState::Idle | ActorState::Chase => {
                    (if step { SpriteId::SargB } else { SpriteId::SargA }, false)
                }
                ActorState::AttackWindup | ActorState::AttackFire => (SpriteId::SargE, false),
                ActorState::Pain => (SpriteId::SargH, false),
                ActorState::Dying(0) => (SpriteId::SargI, false),
                ActorState::Dying(1) => (SpriteId::SargJ, false),
                ActorState::Dying(2) => (SpriteId::SargK, false),
                ActorState::Dying(_) => (SpriteId::SargL, false),
                ActorState::Dead => (SpriteId::SargN, false),
            },
            MonsterKind::Cacodemon => match state {
                ActorState::Idle | ActorState::Chase => (SpriteId::HeadA, false),
                ActorState::AttackWindup | ActorState::AttackFire => (SpriteId::HeadC, true),
                ActorState::Pain => (SpriteId::HeadE, false),
                ActorState::Dying(0 | 1) => (SpriteId::HeadG, false),
                ActorState::Dying(_) => (SpriteId::HeadI, false),
                ActorState::Dead => (SpriteId::HeadL, false),
            },
            MonsterKind::Baron => match state {
                ActorState::Idle | ActorState::Chase => (SpriteId::BossA, false),
                ActorState::AttackWindup | ActorState::AttackFire => (SpriteId::BossE, true),
                ActorState::Pain => (SpriteId::BossH, false),
                ActorState::Dying(0 | 1) => (SpriteId::BossI, false),
                ActorState::Dying(_) => (SpriteId::BossK, false),
                ActorState::Dead => (SpriteId::BossO, false),
            },
        }
    }
}

#[inline]
fn dist_sq(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let len2 = abx * abx + aby * aby;
    let t = if len2 > 1e-6 {
        (((px - ax) * abx + (py - ay) * aby) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = px - (ax + abx * t);
    let dy = py - (ay + aby * t);
    dx * dx + dy * dy
}

#[inline]
fn seg_hit_t(
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    cx: f32,
    cy: f32,
    dx: f32,
    dy: f32,
) -> Option<f32> {
    let rx = bx - ax;
    let ry = by - ay;
    let sx = dx - cx;
    let sy = dy - cy;
    let denom = rx * sy - ry * sx;
    if denom.abs() < 1e-5 {
        return None;
    }
    let qpx = cx - ax;
    let qpy = cy - ay;
    let t = (qpx * sy - qpy * sx) / denom;
    let u = (qpx * ry - qpy * rx) / denom;
    if (0.0..=1.0).contains(&t) && (0.0..=1.0).contains(&u) {
        Some(t)
    } else {
        None
    }
}
