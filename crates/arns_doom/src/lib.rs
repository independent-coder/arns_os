//! **ArnsDoom** — 100% Pure-Rust `#![no_std]` WAD-compatible Doom Engine (Apache-2.0).
//!
//! Designed to run inside ArnsOS Ring 3 (`exec doom.elf [doom1.wad]`) via `arns_sdk`,
//! with an `arns_ui`-powered HUD and authentic Doom gameplay mechanics.

#![no_std]

extern crate alloc;

pub mod audio;
pub mod hud;
pub mod map;
pub mod render;
pub mod wad;

use alloc::string::String;
use alloc::vec::Vec;
use libm::{cosf, sinf, sqrtf};

pub use audio::{DoomAudio, SfxId};

pub use map::{ActiveDoor, ActiveLift, DoomMap, Projectile};
pub use render::{
    Camera, HudInfo, RenderBuffers, VIEW_H, VIEW_W, render_frame, render_frame_at,
    render_frame_at_buffered,
};
pub use wad::Wad;

const PLAYER_RADIUS: f32 = 16.0;
const EYE_HEIGHT: f32 = 41.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WeaponKind {
    Fist = 0,
    Pistol = 1,
    Shotgun = 2,
    Chaingun = 3,
}

impl WeaponKind {
    pub fn name(self) -> &'static str {
        match self {
            WeaponKind::Fist => "FIST",
            WeaponKind::Pistol => "PISTOL",
            WeaponKind::Shotgun => "SHOTGUN",
            WeaponKind::Chaingun => "CHAINGUN",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct InputState {
    pub forward: bool,
    pub backward: bool,
    pub strafe_left: bool,
    pub strafe_right: bool,
    pub turn_left: bool,
    pub turn_right: bool,
    pub sprint: bool,
    pub fire: bool,
    pub use_action: bool,
    pub restart: bool,
    pub weapon_select: Option<u8>, // 1..=4
    pub mouse_dx: i32,
}

pub struct DoomEngine {
    pub wad: Wad,
    pub map: DoomMap,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub vx: f32,
    pub vy: f32,
    pub angle: f32,
    pub bob_phase: f32,
    pub bob_amp: f32,
    pub health: i32,
    pub armor: i32,
    pub armor_type: u8, // 1 = green (1/3), 2 = blue (1/2)
    pub bullets: i32,
    pub shells: i32,
    pub weapon: WeaponKind,
    pub owned_weapons: [bool; 4],
    pub keys: [bool; 3], // [blue, yellow, red]
    pub kills: u32,
    pub total_kills: u32,
    pub automap: bool,
    pub muzzle_flash: u8,
    pub fire_cooldown: f32,
    pub recoil: f32,
    pub damage_flash: f32,
    pub pickup_flash: f32,
    pub hurt_floor_timer: f32,
    pub dead: bool,
    pub level_complete: bool,
    pub msg: String,
    pub msg_timer: f32,
    pub fps: u32,
    pub projectiles: Vec<Projectile>,
    pub doors: Vec<ActiveDoor>,
    pub lifts: Vec<ActiveLift>,
    pub rbuf: RenderBuffers,
    pub audio: DoomAudio,
    pub rng: u32,
}

impl DoomEngine {
    pub fn new_demo() -> Self {
        let wad = Wad::empty();
        let map = DoomMap::builtin_demo();
        Self::from_parts(wad, map)
    }

    pub fn from_wad_bytes(data: Vec<u8>, map_name: Option<&str>) -> Result<Self, &'static str> {
        let wad = Wad::parse(data)?;
        let target = match map_name {
            Some(m) => String::from(m),
            None => wad.find_first_map().ok_or("No map found in WAD")?,
        };
        let map = DoomMap::from_wad(&wad, &target)?;
        Ok(Self::from_parts(wad, map))
    }

    fn from_parts(wad: Wad, map: DoomMap) -> Self {
        let (px, py, pa) = map.player_start;
        let sec = map.sector_at(px, py);
        let floor_h = map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
        let total_kills = map.things.iter().filter(|t| t.is_monster).count() as u32;
        let audio = DoomAudio::from_wad(&wad, &map.name);
        Self {
            wad,
            map,
            x: px,
            y: py,
            z: floor_h + EYE_HEIGHT,
            vx: 0.0,
            vy: 0.0,
            angle: pa,
            bob_phase: 0.0,
            bob_amp: 0.0,
            health: 100,
            armor: 0,
            armor_type: 1,
            bullets: 50,
            shells: 0,
            weapon: WeaponKind::Pistol,
            owned_weapons: [true, true, false, false],
            keys: [false; 3],
            kills: 0,
            total_kills,
            automap: true,
            muzzle_flash: 0,
            fire_cooldown: 0.0,
            recoil: 0.0,
            damage_flash: 0.0,
            pickup_flash: 0.0,
            hurt_floor_timer: 0.0,
            dead: false,
            level_complete: false,
            msg: String::new(),
            msg_timer: 0.0,
            fps: 35,
            projectiles: Vec::new(),
            doors: Vec::new(),
            lifts: Vec::new(),
            rbuf: RenderBuffers::new(),
            audio,
            rng: 0x1993_1210,
        }
    }

    /// Active ammo count for the currently selected weapon.
    pub fn current_ammo(&self) -> i32 {
        match self.weapon {
            WeaponKind::Fist => -1,
            WeaponKind::Pistol | WeaponKind::Chaingun => self.bullets,
            WeaponKind::Shotgun => self.shells,
        }
    }

    fn next_rand(&mut self) -> u32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        self.rng >> 16
    }

    fn set_msg(&mut self, text: &str) {
        self.msg.clear();
        self.msg.push_str(text);
        self.msg_timer = 3.0;
    }

    pub fn restart_level(&mut self) {
        let map_name = self.map.name.clone();
        let new_map = if self.wad.data.is_empty() {
            DoomMap::builtin_demo()
        } else {
            DoomMap::from_wad(&self.wad, &map_name).unwrap_or_else(|_| DoomMap::builtin_demo())
        };
        let (px, py, pa) = new_map.player_start;
        let sec = new_map.sector_at(px, py);
        let floor_h = new_map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
        self.total_kills = new_map.things.iter().filter(|t| t.is_monster).count() as u32;
        self.map = new_map;
        self.x = px;
        self.y = py;
        self.z = floor_h + EYE_HEIGHT;
        self.vx = 0.0;
        self.vy = 0.0;
        self.angle = pa;
        self.health = 100;
        self.armor = 0;
        self.armor_type = 1;
        self.bullets = 50;
        self.shells = 0;
        self.weapon = WeaponKind::Pistol;
        self.owned_weapons = [true, true, false, false];
        self.keys = [false; 3];
        self.kills = 0;
        self.dead = false;
        self.level_complete = false;
        self.damage_flash = 0.0;
        self.pickup_flash = 0.0;
        self.projectiles.clear();
        self.doors.clear();
        self.lifts.clear();
        self.set_msg("LEVEL RESTARTED");
    }

    fn advance_next_map(&mut self) {
        if let Some(next_name) = self.wad.find_next_map(&self.map.name) {
            if let Ok(next_map) = DoomMap::from_wad(&self.wad, &next_name) {
                let (px, py, pa) = next_map.player_start;
                let sec = next_map.sector_at(px, py);
                let floor_h = next_map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
                self.total_kills = next_map.things.iter().filter(|t| t.is_monster).count() as u32;
                self.map = next_map;
                self.x = px;
                self.y = py;
                self.z = floor_h + EYE_HEIGHT;
                self.vx = 0.0;
                self.vy = 0.0;
                self.angle = pa;
                self.keys = [false; 3];
                self.kills = 0;
                self.projectiles.clear();
                self.doors.clear();
                self.lifts.clear();
                self.audio.load_music(&self.wad, &self.map.name);
                self.set_msg("ENTERING NEXT LEVEL!");
                return;
            }
        }
        self.level_complete = true;
        self.set_msg("LEVEL COMPLETE! PRESS R TO REPLAY");
    }

    fn damage_player(&mut self, mut dmg: i32) {
        if self.dead || dmg <= 0 {
            return;
        }
        if self.armor > 0 {
            let saved = if self.armor_type >= 2 { dmg / 2 } else { dmg / 3 };
            let absorb = saved.min(self.armor);
            self.armor -= absorb;
            dmg -= absorb;
        }
        self.health -= dmg;
        self.damage_flash = (self.damage_flash + (dmg as f32 * 0.035)).min(1.0);
        if self.health <= 0 {
            self.health = 0;
            self.dead = true;
            self.audio.play_sfx(SfxId::PlayerDeath);
            self.set_msg("YOU DIED - PRESS R TO RESTART");
        } else {
            self.audio.play_sfx(SfxId::PlayerPain);
        }
    }

    fn open_door_sector(&mut self, sec_idx: usize, stay_open: bool) {
        if let Some(existing) = self.doors.iter_mut().find(|d| d.sector == sec_idx) {
            existing.state = 0;
            existing.wait_timer = 0.0;
            return;
        }
        if let Some(sec) = self.map.sectors.get(sec_idx) {
            let target_h = (self.map.lowest_adjacent_ceiling(sec_idx) - 4.0).max(sec.floor_h + 64.0);
            self.doors.push(ActiveDoor {
                sector: sec_idx,
                state: 0,
                target_h,
                closed_h: sec.floor_h,
                wait_timer: 0.0,
                stay_open,
            });
            self.audio.play_sfx(SfxId::DoorOpen);
        }
    }

    fn trigger_lift_sector(&mut self, sec_idx: usize) {
        if self.lifts.iter().any(|l| l.sector == sec_idx) {
            return;
        }
        if let Some(sec) = self.map.sectors.get(sec_idx) {
            let low_h = self.map.lowest_adjacent_floor(sec_idx);
            if low_h < sec.floor_h - 1.0 {
                self.lifts.push(ActiveLift {
                    sector: sec_idx,
                    state: 0,
                    low_h,
                    high_h: sec.floor_h,
                    wait_timer: 0.0,
                });
                self.audio.play_sfx(SfxId::Lift);
            }
        }
    }

    fn explode_barrel(&mut self, bx: f32, by: f32, self_idx: usize) {
        self.audio.play_sfx(SfxId::BarrelExplode);
        // Damage player if within 128 units
        let pdx = self.x - bx;
        let pdy = self.y - by;
        let pd = sqrtf(pdx * pdx + pdy * pdy);
        if pd < 128.0 {
            let dmg = ((128.0 - pd) * 0.6) as i32;
            self.damage_player(dmg);
        }
        // Damage nearby monsters and chain-react other barrels
        let mut chain = Vec::new();
        for (i, th) in self.map.things.iter_mut().enumerate() {
            if i == self_idx || !th.alive || th.hp <= 0 {
                continue;
            }
            let dx = th.x - bx;
            let dy = th.y - by;
            let d = sqrtf(dx * dx + dy * dy);
            if d < 128.0 {
                let dmg = ((128.0 - d) * 0.9) as i32;
                th.hp -= dmg;
                th.awake = true;
                th.pain_timer = 0.25;
                if th.hp <= 0 {
                    if th.kind == 2035 {
                        th.anim_state = 4;
                        th.anim_timer = 0.45;
                        chain.push((th.x, th.y, i));
                    } else {
                        th.anim_state = 3;
                        if th.is_monster {
                            self.kills += 1;
                        }
                    }
                }
            }
        }
        for (cx, cy, ci) in chain {
            self.explode_barrel(cx, cy, ci);
        }
    }

    /// Advance simulation by `dt` seconds. Returns `true` if a weapon shot was fired (for audio SFX).
    pub fn tick(&mut self, input: &InputState, dt: f32) -> bool {
        let dt = dt.clamp(0.001, 0.1);

        if self.msg_timer > 0.0 {
            self.msg_timer = (self.msg_timer - dt).max(0.0);
        }
        if self.damage_flash > 0.0 {
            self.damage_flash = (self.damage_flash - dt * 2.2).max(0.0);
        }
        if self.pickup_flash > 0.0 {
            self.pickup_flash = (self.pickup_flash - dt * 3.0).max(0.0);
        }

        if input.restart && (self.dead || self.level_complete) {
            self.restart_level();
            return false;
        }
        if self.dead {
            // Slump camera to floor on death
            let sec = self.map.sector_at(self.x, self.y);
            let floor_h = self.map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
            self.z += ((floor_h + 10.0) - self.z) * (dt * 6.0).min(1.0);
            return false;
        }
        if self.level_complete {
            return false;
        }

        // Weapon selection (1..=4)
        if let Some(slot) = input.weapon_select {
            let idx = slot.saturating_sub(1) as usize;
            if idx < 4 && self.owned_weapons[idx] {
                self.weapon = match idx {
                    0 => WeaponKind::Fist,
                    1 => WeaponKind::Pistol,
                    2 => WeaponKind::Shotgun,
                    _ => WeaponKind::Chaingun,
                };
            }
        }

        let turn_speed = 2.6;
        if input.turn_left {
            self.angle += turn_speed * dt;
        }
        if input.turn_right {
            self.angle -= turn_speed * dt;
        }
        if input.mouse_dx != 0 {
            self.angle -= (input.mouse_dx as f32) * 0.0045;
        }

        // Authentic Doom momentum & friction
        let max_speed = if input.sprint { 310.0 } else { 195.0 };
        let ca = cosf(self.angle);
        let sa = sinf(self.angle);

        let mut ax = 0.0f32;
        let mut ay = 0.0f32;
        if input.forward {
            ax += ca;
            ay += sa;
        }
        if input.backward {
            ax -= ca;
            ay -= sa;
        }
        if input.strafe_left {
            ax -= sa;
            ay += ca;
        }
        if input.strafe_right {
            ax += sa;
            ay -= ca;
        }

        let alen = sqrtf(ax * ax + ay * ay);
        if alen > 0.01 {
            let accel = max_speed * 8.5 * dt;
            self.vx += (ax / alen) * accel;
            self.vy += (ay / alen) * accel;
            let spd = sqrtf(self.vx * self.vx + self.vy * self.vy);
            if spd > max_speed {
                self.vx = (self.vx / spd) * max_speed;
                self.vy = (self.vy / spd) * max_speed;
            }
        }
        // Doom floor friction (~0.90625 per 1/35s tic)
        let friction = (1.0 - 6.8 * dt).clamp(0.4, 0.99);
        self.vx *= friction;
        self.vy *= friction;

        let cur_sec = self.map.sector_at(self.x, self.y);
        let cur_floor = self.map.sectors.get(cur_sec).map(|s| s.floor_h).unwrap_or(0.0);

        let dx = self.vx * dt;
        let dy = self.vy * dt;
        if dx.abs() > 0.001 || dy.abs() > 0.001 {
            if self.map.can_move_to(self.x + dx, self.y, cur_floor, PLAYER_RADIUS) {
                self.x += dx;
            } else {
                self.vx = 0.0;
            }
            if self.map.can_move_to(self.x, self.y + dy, cur_floor, PLAYER_RADIUS) {
                self.y += dy;
            } else {
                self.vy = 0.0;
            }
            let spd = sqrtf(self.vx * self.vx + self.vy * self.vy);
            self.bob_phase += dt * 11.5;
            self.bob_amp = (spd / 55.0).min(4.0);
        } else {
            self.bob_amp *= 0.85;
        }

        let new_sec = self.map.sector_at(self.x, self.y);
        let target_z = self.map.sectors.get(new_sec).map(|s| s.floor_h).unwrap_or(0.0) + EYE_HEIGHT;
        self.z += (target_z - self.z) * (dt * 14.0).min(1.0);

        // Damaging floors (nukage / slime / lava: specials 4, 5, 7, 16)
        if let Some(sec) = self.map.sectors.get(new_sec) {
            let floor_dmg = match sec.special {
                7 => 5,
                5 => 10,
                4 | 16 => 20,
                _ => 0,
            };
            if floor_dmg > 0 {
                self.hurt_floor_timer += dt;
                if self.hurt_floor_timer >= 0.9 {
                    self.hurt_floor_timer = 0.0;
                    self.damage_player(floor_dmg);
                }
            } else {
                self.hurt_floor_timer = 0.0;
            }
        }

        // Authentic Doom Pickups
        let mut pickup_msg: Option<&'static str> = None;
        let mut picked_weapon = false;
        let mut picked_item = false;
        for th in &mut self.map.things {
            if !th.alive || th.is_monster || th.kind == 2035 {
                continue;
            }
            let ddx = th.x - self.x;
            let ddy = th.y - self.y;
            if ddx * ddx + ddy * ddy >= 28.0 * 28.0 {
                continue;
            }
            let mut picked = false;
            match th.kind {
                2014 => {
                    self.health = (self.health + 1).min(200);
                    picked = true;
                    pickup_msg = Some("PICKED UP A HEALTH BONUS.");
                }
                2015 => {
                    self.armor = (self.armor + 1).min(200);
                    picked = true;
                    pickup_msg = Some("PICKED UP AN ARMOR BONUS.");
                }
                2011 if self.health < 100 => {
                    self.health = (self.health + 10).min(100);
                    picked = true;
                    pickup_msg = Some("PICKED UP A STIMPACK.");
                }
                2012 if self.health < 100 => {
                    self.health = (self.health + 25).min(100);
                    picked = true;
                    pickup_msg = Some("PICKED UP A MEDIKIT.");
                }
                2018 if self.armor < 100 => {
                    self.armor = 100;
                    self.armor_type = 1;
                    picked = true;
                    pickup_msg = Some("PICKED UP THE ARMOR.");
                }
                2019 if self.armor < 200 => {
                    self.armor = 200;
                    self.armor_type = 2;
                    picked = true;
                    pickup_msg = Some("PICKED UP THE MEGAARMOR!");
                }
                2013 => {
                    self.health = (self.health + 100).min(200);
                    picked = true;
                    pickup_msg = Some("SUPERCHARGE!");
                }
                2007 if self.bullets < 200 => {
                    self.bullets = (self.bullets + 10).min(200);
                    picked = true;
                    pickup_msg = Some("PICKED UP A CLIP.");
                }
                2048 if self.bullets < 200 => {
                    self.bullets = (self.bullets + 50).min(200);
                    picked = true;
                    pickup_msg = Some("PICKED UP A BOX OF BULLETS.");
                }
                2008 if self.shells < 50 => {
                    self.shells = (self.shells + 4).min(50);
                    picked = true;
                    pickup_msg = Some("PICKED UP 4 SHOTGUN SHELLS.");
                }
                2049 if self.shells < 50 => {
                    self.shells = (self.shells + 20).min(50);
                    picked = true;
                    pickup_msg = Some("PICKED UP A BOX OF SHOTGUN SHELLS.");
                }
                2001 => {
                    self.owned_weapons[2] = true;
                    self.shells = (self.shells + 8).min(50);
                    self.weapon = WeaponKind::Shotgun;
                    picked = true;
                    pickup_msg = Some("YOU GOT THE SHOTGUN!");
                }
                2002 => {
                    self.owned_weapons[3] = true;
                    self.bullets = (self.bullets + 20).min(200);
                    self.weapon = WeaponKind::Chaingun;
                    picked = true;
                    pickup_msg = Some("YOU GOT THE CHAINGUN!");
                }
                5 => {
                    self.keys[0] = true;
                    picked = true;
                    pickup_msg = Some("PICKED UP A BLUE KEYCARD.");
                }
                6 => {
                    self.keys[1] = true;
                    picked = true;
                    pickup_msg = Some("PICKED UP A YELLOW KEYCARD.");
                }
                13 => {
                    self.keys[2] = true;
                    picked = true;
                    pickup_msg = Some("PICKED UP A RED KEYCARD.");
                }
                _ => {}
            }
            if picked {
                th.alive = false;
                self.pickup_flash = 0.65;
                if th.kind == 2001 || th.kind == 2002 {
                    picked_weapon = true;
                } else {
                    picked_item = true;
                }
            }
        }
        if picked_weapon {
            self.audio.play_sfx(SfxId::WeaponUp);
        } else if picked_item {
            self.audio.play_sfx(SfxId::ItemUp);
        }
        if let Some(m) = pickup_msg {
            self.set_msg(m);
        }

        // Walkover triggers (lifts 10/88, exit 52)
        let mut walk_exit = false;
        let mut walk_lift_tags = Vec::new();
        for ld in &self.map.linedefs {
            if ld.special == 10 || ld.special == 88 || ld.special == 52 {
                let a = self.map.vertices[ld.v1];
                let b = self.map.vertices[ld.v2];
                if DoomMap::dist_point_seg(self.x, self.y, a, b) < 18.0 {
                    if ld.special == 52 {
                        walk_exit = true;
                    } else if ld.tag != 0 {
                        walk_lift_tags.push(ld.tag);
                    }
                }
            }
        }
        for tag in walk_lift_tags {
            let secs: Vec<usize> = self.map.sectors.iter().enumerate().filter(|(_, s)| s.tag == tag).map(|(i, _)| i).collect();
            for s in secs {
                self.trigger_lift_sector(s);
            }
        }
        if walk_exit {
            self.advance_next_map();
            return false;
        }

        // Use action (Doors, Switches, Lifts, Level Exit)
        if input.use_action {
            let reach_x = self.x + ca * 48.0;
            let reach_y = self.y + sa * 48.0;
            let mut action_done = false;
            let mut do_exit = false;
            let mut open_secs: Vec<(usize, bool)> = Vec::new();
            let mut lift_secs: Vec<usize> = Vec::new();
            let mut lock_msg: Option<&'static str> = None;

            for ld in &self.map.linedefs {
                let a = self.map.vertices[ld.v1];
                let b = self.map.vertices[ld.v2];
                if DoomMap::dist_point_seg(reach_x, reach_y, a, b) >= 44.0 {
                    continue;
                }
                match ld.special {
                    11 => {
                        do_exit = true;
                        action_done = true;
                        break;
                    }
                    1 | 31 => {
                        if let Some(bi) = ld.back {
                            open_secs.push((self.map.sidedefs[bi].sector, ld.special == 31));
                            action_done = true;
                        }
                    }
                    26 | 32 => {
                        if self.keys[0] {
                            if let Some(bi) = ld.back {
                                open_secs.push((self.map.sidedefs[bi].sector, ld.special == 32));
                                action_done = true;
                            }
                        } else {
                            lock_msg = Some("YOU NEED A BLUE KEY TO OPEN THIS DOOR");
                        }
                    }
                    27 | 34 => {
                        if self.keys[1] {
                            if let Some(bi) = ld.back {
                                open_secs.push((self.map.sidedefs[bi].sector, ld.special == 34));
                                action_done = true;
                            }
                        } else {
                            lock_msg = Some("YOU NEED A YELLOW KEY TO OPEN THIS DOOR");
                        }
                    }
                    28 | 33 => {
                        if self.keys[2] {
                            if let Some(bi) = ld.back {
                                open_secs.push((self.map.sidedefs[bi].sector, ld.special == 33));
                                action_done = true;
                            }
                        } else {
                            lock_msg = Some("YOU NEED A RED KEY TO OPEN THIS DOOR");
                        }
                    }
                    63 | 103 | 29 => {
                        if ld.tag != 0 {
                            for (si, s) in self.map.sectors.iter().enumerate() {
                                if s.tag == ld.tag {
                                    open_secs.push((si, ld.special == 103));
                                }
                            }
                            action_done = true;
                        }
                    }
                    62 | 21 => {
                        if ld.tag != 0 {
                            for (si, s) in self.map.sectors.iter().enumerate() {
                                if s.tag == ld.tag {
                                    lift_secs.push(si);
                                }
                            }
                            action_done = true;
                        }
                    }
                    _ => {}
                }
            }

            // Fallback: open any unmarked low-ceiling door sector directly in front
            if !action_done && lock_msg.is_none() {
                for ld in &self.map.linedefs {
                    if let Some(bi) = ld.back {
                        let a = self.map.vertices[ld.v1];
                        let b = self.map.vertices[ld.v2];
                        if DoomMap::dist_point_seg(reach_x, reach_y, a, b) < 42.0 {
                            let si = self.map.sidedefs[bi].sector;
                            if self.map.sectors[si].ceil_h <= self.map.sectors[si].floor_h + 16.0 {
                                open_secs.push((si, false));
                                break;
                            }
                        }
                    }
                }
            }

            if let Some(m) = lock_msg {
                self.set_msg(m);
            }
            for (si, stay) in open_secs {
                self.open_door_sector(si, stay);
            }
            for si in lift_secs {
                self.trigger_lift_sector(si);
            }
            if do_exit {
                self.audio.play_sfx(SfxId::Switch);
                self.advance_next_map();
                return false;
            }
        }

        // Update animated doors (70 u/s, 4s wait)
        let mut keep_doors = Vec::with_capacity(self.doors.len());
        for mut d in self.doors.drain(..) {
            if let Some(sec) = self.map.sectors.get_mut(d.sector) {
                match d.state {
                    0 => {
                        sec.ceil_h += 75.0 * dt;
                        if sec.ceil_h >= d.target_h {
                            sec.ceil_h = d.target_h;
                            if d.stay_open {
                                continue;
                            }
                            d.state = 1;
                            d.wait_timer = 4.0;
                        }
                        keep_doors.push(d);
                    }
                    1 => {
                        d.wait_timer -= dt;
                        if d.wait_timer <= 0.0 {
                            d.state = 2;
                            self.audio.play_sfx(SfxId::DoorClose);
                        }
                        keep_doors.push(d);
                    }
                    _ => {
                        // Don't crush player standing inside doorway
                        if new_sec == d.sector {
                            d.state = 0;
                            keep_doors.push(d);
                        } else {
                            sec.ceil_h -= 75.0 * dt;
                            if sec.ceil_h <= d.closed_h {
                                sec.ceil_h = d.closed_h;
                            } else {
                                keep_doors.push(d);
                            }
                        }
                    }
                }
            }
        }
        self.doors = keep_doors;

        // Update animated lifts (140 u/s, 3s wait)
        let mut keep_lifts = Vec::with_capacity(self.lifts.len());
        for mut l in self.lifts.drain(..) {
            if let Some(sec) = self.map.sectors.get_mut(l.sector) {
                match l.state {
                    0 => {
                        sec.floor_h -= 140.0 * dt;
                        if sec.floor_h <= l.low_h {
                            sec.floor_h = l.low_h;
                            l.state = 1;
                            l.wait_timer = 3.0;
                        }
                        keep_lifts.push(l);
                    }
                    1 => {
                        l.wait_timer -= dt;
                        if l.wait_timer <= 0.0 {
                            l.state = 2;
                        }
                        keep_lifts.push(l);
                    }
                    _ => {
                        sec.floor_h += 140.0 * dt;
                        if sec.floor_h >= l.high_h {
                            sec.floor_h = l.high_h;
                        } else {
                            keep_lifts.push(l);
                        }
                    }
                }
            }
        }
        self.lifts = keep_lifts;

        // Weapon firing (authentic Fist / Pistol / Shotgun / Chaingun)
        if self.muzzle_flash > 0 {
            self.muzzle_flash -= 1;
        }
        if self.fire_cooldown > 0.0 {
            self.fire_cooldown = (self.fire_cooldown - dt).max(0.0);
        }
        self.recoil *= 0.78;

        let mut fired = false;
        let can_fire = match self.weapon {
            WeaponKind::Fist => true,
            WeaponKind::Pistol | WeaponKind::Chaingun => self.bullets > 0,
            WeaponKind::Shotgun => self.shells > 0,
        };
        if input.fire && self.fire_cooldown <= 0.0 && can_fire {
            let (pellets, spread, max_range, base_dmg, cd) = match self.weapon {
                WeaponKind::Fist => (1, 0.0, 68.0, 14, 0.35),
                WeaponKind::Pistol => {
                    self.bullets -= 1;
                    (1, 0.025, 1024.0, 12, 0.34)
                }
                WeaponKind::Shotgun => {
                    self.shells -= 1;
                    (7, 0.11, 800.0, 10, 0.82)
                }
                WeaponKind::Chaingun => {
                    self.bullets -= 1;
                    (1, 0.045, 1024.0, 11, 0.12)
                }
            };
            self.muzzle_flash = if self.weapon == WeaponKind::Fist { 0 } else { 3 };
            self.fire_cooldown = cd;
            self.recoil = if self.weapon == WeaponKind::Shotgun { 1.4 } else { 1.0 };
            fired = true;
            self.audio.play_sfx(match self.weapon {
                WeaponKind::Fist => SfxId::Punch,
                WeaponKind::Shotgun => SfxId::Shotgun,
                WeaponKind::Pistol | WeaponKind::Chaingun => SfxId::Pistol,
            });

            // Wake monsters within earshot (gunshot noise)
            if self.weapon != WeaponKind::Fist {
                for i in 0..self.map.things.len() {
                    let th = self.map.things[i];
                    if th.alive && th.is_monster && th.hp > 0 && !th.awake {
                        let d2 = (th.x - self.x) * (th.x - self.x) + (th.y - self.y) * (th.y - self.y);
                        if d2 < 900.0 * 900.0 && self.map.has_line_of_sight(self.x, self.y, th.x, th.y) {
                            self.map.things[i].awake = true;
                        }
                    }
                }
            }

            let mut barrels_to_boom = Vec::new();
            for _ in 0..pellets {
                let jitter = (((self.next_rand() % 1000) as f32 / 1000.0) - 0.5) * spread;
                let ray_a = self.angle + jitter;
                let rca = cosf(ray_a);
                let rsa = sinf(ray_a);
                let mut best: Option<(usize, f32)> = None;
                for (i, th) in self.map.things.iter().enumerate() {
                    if !th.alive || th.hp <= 0 {
                        continue;
                    }
                    let tdx = th.x - self.x;
                    let tdy = th.y - self.y;
                    let fwd = tdx * rca + tdy * rsa;
                    let lat = (tdx * rsa - tdy * rca).abs();
                    let hit_r = if th.kind == 3005 || th.kind == 3002 { 26.0 } else { 20.0 };
                    if fwd > 8.0 && fwd < max_range && lat < hit_r + fwd * 0.03 {
                        if best.map(|(_, d)| fwd < d).unwrap_or(true)
                            && self.map.has_line_of_sight(self.x, self.y, th.x, th.y)
                        {
                            best = Some((i, fwd));
                        }
                    }
                }
                if let Some((i, _)) = best {
                    let dmg = base_dmg + (self.next_rand() % 6) as i32;
                    let th = &mut self.map.things[i];
                    th.hp -= dmg;
                    th.awake = true;
                    th.pain_timer = 0.22;
                    if th.hp <= 0 {
                        if th.kind == 2035 {
                            th.anim_state = 4;
                            th.anim_timer = 0.45;
                            barrels_to_boom.push((th.x, th.y, i));
                        } else {
                            th.anim_state = 3; // Dead corpse stays on floor!
                            if th.is_monster {
                                self.kills += 1;
                                self.audio.play_sfx(SfxId::MonsterDeath);
                                if th.kind == 9 {
                                    // Shotgun Guy drops Shotgun/shells!
                                    if !self.owned_weapons[2] {
                                        self.owned_weapons[2] = true;
                                        self.shells = (self.shells + 4).min(50);
                                    } else {
                                        self.shells = (self.shells + 4).min(50);
                                    }
                                }
                            }
                        }
                    } else if th.is_monster {
                        self.audio.play_sfx(SfxId::MonsterPain);
                    }
                }
            }
            for (bx, by, bi) in barrels_to_boom {
                self.explode_barrel(bx, by, bi);
            }
        }

        // Update exploding barrels & Monster AI
        let px = self.x;
        let py = self.y;
        let pz = self.z;
        let mut monster_hits_dmg = 0i32;
        let mut new_projs: Vec<Projectile> = Vec::new();
        let n_things = self.map.things.len();

        for i in 0..n_things {
            let th = self.map.things[i];
            if !th.alive {
                continue;
            }
            // Exploding barrel animation
            if th.kind == 2035 && th.anim_state == 4 {
                let t = th.anim_timer - dt;
                self.map.things[i].anim_timer = t;
                self.map.things[i].frame = if t > 0.30 { 0 } else if t > 0.15 { 1 } else { 2 };
                if t <= 0.0 {
                    self.map.things[i].alive = false;
                }
                continue;
            }
            if !th.is_monster || th.hp <= 0 {
                continue;
            }

            let dx = px - th.x;
            let dy = py - th.y;
            let dist = sqrtf(dx * dx + dy * dy).max(1.0);

            if !th.awake {
                if dist < 750.0 && self.map.has_line_of_sight(th.x, th.y, px, py) {
                    self.map.things[i].awake = true;
                } else {
                    continue;
                }
            }

            let mut pain = (th.pain_timer - dt).max(0.0);
            let mut cd = (th.attack_cd - dt).max(0.0);
            let mut anim_t = th.anim_timer + dt;
            let mut frame = th.frame;
            if anim_t >= 0.18 {
                anim_t = 0.0;
                frame = frame.wrapping_add(1);
            }

            let mut state = 0u8;
            if pain > 0.0 {
                state = 2;
            } else if cd <= 0.0 && dist < 680.0 && self.map.has_line_of_sight(th.x, th.y, px, py) {
                // Monster attacks!
                state = 1;
                match th.kind {
                    3004 => {
                        // Zombieman hitscan
                        cd = 1.35;
                        if (self.next_rand() % 100) < 60 {
                            monster_hits_dmg += 4 + (self.next_rand() % 8) as i32;
                        }
                    }
                    9 => {
                        // Shotgun Guy hitscan
                        cd = 1.55;
                        if (self.next_rand() % 100) < 68 {
                            monster_hits_dmg += 8 + (self.next_rand() % 10) as i32;
                        }
                    }
                    3002 | 58 => {
                        // Pinky melee bite
                        if dist < 54.0 {
                            cd = 0.95;
                            monster_hits_dmg += 10 + (self.next_rand() % 12) as i32;
                        } else {
                            state = 0;
                        }
                    }
                    3001 | 3005 | 3003 => {
                        // Imp / Cacodemon / Baron fireball projectile
                        cd = if th.kind == 3001 { 1.6 } else { 1.45 };
                        let p_spd = if th.kind == 3001 { 260.0 } else { 290.0 };
                        let sec = self.map.sector_at(th.x, th.y);
                        let mz = self.map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0) + 32.0;
                        let dz = (pz - 8.0) - mz;
                        let d3 = sqrtf(dx * dx + dy * dy + dz * dz).max(1.0);
                        new_projs.push(Projectile {
                            x: th.x + (dx / dist) * 20.0,
                            y: th.y + (dy / dist) * 20.0,
                            z: mz,
                            vx: (dx / d3) * p_spd,
                            vy: (dy / d3) * p_spd,
                            vz: (dz / d3) * p_spd,
                            damage: if th.kind == 3001 { 10 } else { 18 },
                            from_player: false,
                            kind: if th.kind == 3001 { 0 } else { 1 },
                            ttl: 4.0,
                        });
                    }
                    _ => {}
                }
            } else {
                // Chase player
                let spd = match th.kind {
                    3002 | 58 => 105.0, // Fast Pinky
                    3004 | 9 => 55.0,
                    _ => 65.0,
                };
                if dist > 42.0 {
                    let sec = self.map.sector_at(th.x, th.y);
                    let fl = self.map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
                    let mx = (dx / dist) * spd * dt;
                    let my = (dy / dist) * spd * dt;
                    if self.map.can_move_to(th.x + mx, th.y, fl, 18.0) {
                        self.map.things[i].x += mx;
                    }
                    if self.map.can_move_to(self.map.things[i].x, th.y + my, fl, 18.0) {
                        self.map.things[i].y += my;
                    }
                }
            }

            if pain > 0.0 {
                pain = pain.max(0.0);
            }
            self.map.things[i].pain_timer = pain;
            self.map.things[i].attack_cd = cd;
            self.map.things[i].anim_timer = anim_t;
            self.map.things[i].frame = frame;
            self.map.things[i].anim_state = state;
        }
        if monster_hits_dmg > 0 {
            self.damage_player(monster_hits_dmg);
        }
        if !new_projs.is_empty() {
            self.audio.play_sfx(SfxId::ImpFire);
        }
        self.projectiles.extend(new_projs);

        // Update flying projectiles
        let mut keep_projs = Vec::with_capacity(self.projectiles.len());
        let mut proj_player_dmg = 0i32;
        for mut p in self.projectiles.drain(..) {
            p.ttl -= dt;
            if p.ttl <= 0.0 {
                continue;
            }
            let nx = p.x + p.vx * dt;
            let ny = p.y + p.vy * dt;
            let nz = p.z + p.vz * dt;
            // Wall collision
            if !self.map.has_line_of_sight(p.x, p.y, nx, ny) {
                continue;
            }
            p.x = nx;
            p.y = ny;
            p.z = nz;
            // Player collision
            if !p.from_player {
                let ddx = p.x - self.x;
                let ddy = p.y - self.y;
                if ddx * ddx + ddy * ddy < 22.0 * 22.0 {
                    proj_player_dmg += p.damage;
                    continue;
                }
            }
            keep_projs.push(p);
        }
        self.projectiles = keep_projs;
        if proj_player_dmg > 0 {
            self.damage_player(proj_player_dmg);
        }

        fired
    }

    /// Mix real-time 48 kHz stereo PCM (WAD `D_*` MUS music + polyphonic `DS*` SFX).
    pub fn mix_audio(&mut self, out_stereo_48k: &mut [i16]) {
        self.audio.mix_stereo_48k(out_stereo_48k);
    }

    pub fn render(&mut self, fb: &mut [u32]) {
        self.render_at(fb, VIEW_W, VIEW_H);
    }

    pub fn render_at(&mut self, fb: &mut [u32], w: usize, h: usize) {
        let cam = Camera {
            x: self.x,
            y: self.y,
            z: self.z,
            angle: self.angle,
            bob: sinf(self.bob_phase) * self.bob_amp,
            muzzle_flash: self.muzzle_flash,
            recoil: self.recoil,
            weapon: self.weapon,
            damage_flash: self.damage_flash,
            pickup_flash: self.pickup_flash,
        };
        let hud = HudInfo {
            map_name: &self.map.name,
            weapon_name: self.weapon.name(),
            health: self.health,
            ammo: self.current_ammo(),
            armor: self.armor,
            keys: self.keys,
            kills: self.kills,
            total_kills: self.total_kills,
            fps: self.fps,
            automap: self.automap,
            dead: self.dead,
            level_complete: self.level_complete,
            msg: if self.msg_timer > 0.0 { &self.msg } else { "" },
        };
        render_frame_at_buffered(
            &self.wad,
            &self.map,
            &self.projectiles,
            &cam,
            &hud,
            fb,
            w,
            h,
            &mut self.rbuf,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn wad_rejects_invalid_and_parses_synthetic_iwad() {
        assert!(Wad::parse(vec![0u8; 4]).is_err());
        assert!(Wad::parse(b"NOPE00000000".to_vec()).is_err());

        let payload = b"HELLO";
        let mut wad_bytes = Vec::new();
        wad_bytes.extend_from_slice(b"IWAD");
        wad_bytes.extend_from_slice(&1u32.to_le_bytes());
        wad_bytes.extend_from_slice(&(12u32 + payload.len() as u32).to_le_bytes());
        wad_bytes.extend_from_slice(payload);
        wad_bytes.extend_from_slice(&12u32.to_le_bytes());
        wad_bytes.extend_from_slice(&5u32.to_le_bytes());
        wad_bytes.extend_from_slice(b"TEST\0\0\0\0");

        let wad = Wad::parse(wad_bytes).expect("valid IWAD");
        assert_eq!(wad.find_lump_bytes("TEST"), Some(&payload[..]));
    }

    #[test]
    fn demo_map_renders_non_blank_frame_and_moves() {
        let mut eng = DoomEngine::new_demo();
        let mut fb = vec![0u32; VIEW_W * VIEW_H];
        eng.render(&mut fb);
        assert!(fb.iter().any(|&p| p != 0));

        let y0 = eng.y;
        let inp = InputState { forward: true, ..Default::default() };
        eng.tick(&inp, 0.05);
        assert!(eng.y > y0);
    }

    #[test]
    fn hitscan_fire_consumes_ammo() {
        let mut eng = DoomEngine::new_demo();
        let a0 = eng.bullets;
        let inp = InputState { fire: true, ..Default::default() };
        assert!(eng.tick(&inp, 0.03));
        assert_eq!(eng.bullets, a0 - 1);
    }

    #[test]
    fn dynamic_resolution_renders_cleanly() {
        let mut eng = DoomEngine::new_demo();
        let mut fb = vec![0u32; 640 * 400];
        eng.render_at(&mut fb, 640, 400);
        assert!(fb.iter().any(|&p| p != 0));
    }

    #[test]
    fn dmx_sfx_decodes_and_mixes_audio() {
        // Synthetic DMX lump: format=3, rate=11025, count=8, 8 samples
        let mut lump = Vec::new();
        lump.extend_from_slice(&3u16.to_le_bytes());
        lump.extend_from_slice(&11025u16.to_le_bytes());
        lump.extend_from_slice(&8u32.to_le_bytes());
        lump.extend_from_slice(&[200, 220, 240, 255, 40, 20, 10, 128]);
        let sfx = audio::decode_dmx_sfx(&lump).expect("valid DMX SFX");
        assert!(sfx.pcm.len() == 8);

        let mut eng = DoomEngine::new_demo();
        eng.audio.play_sfx(SfxId::Pistol);
        let mut out = vec![0i16; 512 * 2];
        eng.mix_audio(&mut out);
        assert!(out.iter().any(|&s| s != 0));
    }
}
