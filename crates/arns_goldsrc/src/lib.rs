//! **ArnsGoldSrc** — 100% Pure-Rust `#![no_std]` True-3D GoldSrc (BSP v30 / WAD3 / MDL / WAV) Engine.
//!
//! Completely independent from `arns_doom`: true 6-DOF 3D camera (yaw + pitch),
//! BSP v30 PVS + bilinear 24-bit RGB lightmaps, StudioModel v10 skeletal animations,
//! native `.wav` polyphonic 48 kHz audio, Half-Life weapons (Crowbar/Glock/Shotgun/MP5),
//! hostile monster AI, pickups, interactive doors/buttons/crates/ladders, and `arns_ui` HEV HUD.

#![no_std]

extern crate alloc;

pub mod audio;
pub mod bsp;
pub mod hud;
pub mod mdl;
pub mod raster;
pub mod wad3;

use alloc::string::String;
use alloc::vec::Vec;
use libm::{atan2f, cosf, sinf, sqrtf};

pub use audio::{GoldSrcAudio, HlSfx};
pub use bsp::{BSP_VERSION_GOLDSRC, BrushEntity, BrushKind, BspMap, PointEntity, Vec3, WorldFace};
pub use mdl::{ModelBank, StudioModel};
pub use raster::{
    Camera3D, Hud3D, MdlProjectedTri, ProjectedTri, RenderBuffers, VIEW_H, VIEW_W,
    finish_frame_overlay, prepare_frame_tris, raster_band, render_frame_3d,
};
pub use wad3::{Texture3D, Wad3};

const EYE_OFFSET: f32 = 56.0;
const PLAYER_RADIUS: f32 = 16.0;
const GRAVITY: f32 = 800.0;
const JUMP_SPEED: f32 = 270.0;
const STEP_HEIGHT: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HlWeapon {
    Crowbar = 0,
    Glock = 1,
    Shotgun = 2,
    Mp5 = 3,
}

impl HlWeapon {
    pub fn name(self) -> &'static str {
        match self {
            HlWeapon::Crowbar => "CROWBAR",
            HlWeapon::Glock => "9MM GLOCK",
            HlWeapon::Shotgun => "SPAS-12",
            HlWeapon::Mp5 => "MP5 SMG",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Input3D {
    pub forward: bool,
    pub backward: bool,
    pub strafe_left: bool,
    pub strafe_right: bool,
    pub look_left: bool,
    pub look_right: bool,
    pub look_up: bool,
    pub look_down: bool,
    pub jump: bool,
    pub crouch: bool,
    pub sprint: bool,
    pub attack: bool,
    pub use_action: bool,
    pub weapon_select: Option<u8>, // 1..=4
    pub mouse_dx: i32,
    pub mouse_dy: i32,
}

#[derive(Clone)]
pub struct LevelTransition {
    pub next_map: String,
    pub landmark: String,
    pub rel_offset: Option<Vec3>,
    pub yaw: f32,
    pub pitch: f32,
}

pub struct GoldSrcEngine {
    pub map: BspMap,
    pub feet: Vec3,
    pub vel: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub noclip: bool,
    pub flashlight: bool,
    pub health: i32,
    pub suit: i32,
    pub weapon: HlWeapon,
    pub owned_weapons: [bool; 4],
    pub ammo_9mm: i32,
    pub ammo_shells: i32,
    pub kills: u32,
    pub dead: bool,
    pub bob_phase: f32,
    pub bob_amp: f32,
    pub swing_timer: f32,
    pub fire_cd: f32,
    pub muzzle_flash: u8,
    pub damage_flash: f32,
    pub pickup_flash: f32,
    pub step_timer: f32,
    pub anim_time: f32,
    pub faces_drawn: u32,
    pub fps: u32,
    pub msg: String,
    pub msg_timer: f32,
    pub pending_changelevel: Option<LevelTransition>,
    pub audio: GoldSrcAudio,
    pub rbuf: RenderBuffers,
    rng: u32,
}

impl GoldSrcEngine {
    pub fn new_demo() -> Self {
        Self::from_map(BspMap::builtin_demo())
    }

    pub fn from_bsp_bytes(bsp_data: &[u8], map_name: &str, wad3_data: Option<&[u8]>) -> Result<Self, &'static str> {
        let wad = match wad3_data {
            Some(bytes) => Some(Wad3::parse(bytes)?),
            None => None,
        };
        Self::from_bsp_with_wad(bsp_data, map_name, wad.as_ref())
    }

    pub fn from_bsp_with_wad(bsp_data: &[u8], map_name: &str, wad3: Option<&Wad3>) -> Result<Self, &'static str> {
        let map = BspMap::parse(bsp_data, map_name, wad3)?;
        Ok(Self::from_map(map))
    }

    fn from_map(map: BspMap) -> Self {
        let (start_pos, yaw) = map.player_start;
        // GoldSrc `info_player_start` origin is player center (36 u above feet) — supports NEGATIVE Z (e.g. c1a0 Z=-240)!
        let mut eng = Self {
            map,
            feet: Vec3::new(start_pos.x, start_pos.y, start_pos.z - 36.0),
            vel: Vec3::default(),
            yaw,
            pitch: 0.0,
            on_ground: false,
            noclip: false,
            flashlight: false,
            health: 100,
            suit: 100,
            weapon: HlWeapon::Crowbar,
            owned_weapons: [true, true, true, true],
            ammo_9mm: 68,
            ammo_shells: 16,
            kills: 0,
            dead: false,
            bob_phase: 0.0,
            bob_amp: 0.0,
            swing_timer: 0.0,
            fire_cd: 0.0,
            muzzle_flash: 0,
            damage_flash: 0.0,
            pickup_flash: 0.0,
            step_timer: 0.0,
            anim_time: 0.0,
            faces_drawn: 0,
            fps: 30,
            msg: String::new(),
            msg_timer: 0.0,
            pending_changelevel: None,
            audio: GoldSrcAudio::new_with_fallbacks(),
            rbuf: RenderBuffers::new(),
            rng: 0x1998_1119,
        };
        eng.snap_entities_to_floor();
        eng
    }

    /// Snap player & all grounded point entities (NPCs, monsters, items) cleanly onto the BSP floor!
    fn snap_entities_to_floor(&mut self) {
        if let Some(fz) = self.find_floor_z(self.feet.x, self.feet.y, self.feet.z + 48.0) {
            self.feet.z = fz;
            self.on_ground = true;
        }
        for i in 0..self.map.point_entities.len() {
            let orig = self.map.point_entities[i].origin;
            if let Some(fz) = self.find_floor_z(orig.x, orig.y, orig.z + 32.0) {
                self.map.point_entities[i].origin.z = fz;
            }
        }
    }

    pub fn current_ammo(&self) -> i32 {
        match self.weapon {
            HlWeapon::Crowbar => -1,
            HlWeapon::Glock | HlWeapon::Mp5 => self.ammo_9mm,
            HlWeapon::Shotgun => self.ammo_shells,
        }
    }

    fn next_rand(&mut self) -> u32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        self.rng >> 16
    }

    pub fn set_msg(&mut self, text: &str) {
        self.msg.clear();
        self.msg.push_str(text);
        self.msg_timer = 2.5;
    }

    pub fn toggle_flashlight(&mut self) {
        self.flashlight = !self.flashlight;
        self.audio.play(HlSfx::Flashlight);
    }

    pub fn apply_landmark(&mut self, tr: &LevelTransition) {
        self.yaw = tr.yaw;
        self.pitch = tr.pitch;
        if let Some(rel) = tr.rel_offset {
            if let Some(&new_lm) = self.map.landmarks.get(&tr.landmark) {
                self.feet = new_lm.add(rel);
                self.vel = Vec3::default();
            }
        }
    }

    pub fn reset_camera(&mut self) {
        let (sp, syaw) = self.map.player_start;
        self.feet = Vec3::new(sp.x, sp.y, sp.z - 36.0);
        if let Some(fz) = self.find_floor_z(self.feet.x, self.feet.y, self.feet.z + 48.0) {
            self.feet.z = fz;
            self.on_ground = true;
        }
        self.vel = Vec3::default();
        self.yaw = syaw;
        self.pitch = 0.0;
        self.health = 100;
        self.suit = 100;
        self.dead = false;
        self.damage_flash = 0.0;
    }

    pub fn eye_pos(&self) -> Vec3 {
        Vec3::new(self.feet.x, self.feet.y, self.feet.z + if self.dead { 12.0 } else { EYE_OFFSET })
    }

    fn damage_player(&mut self, mut dmg: i32) {
        if self.dead || dmg <= 0 {
            return;
        }
        if self.suit > 0 {
            let absorb = (dmg / 2).min(self.suit);
            self.suit -= absorb;
            dmg -= absorb;
        }
        self.health -= dmg;
        self.damage_flash = (self.damage_flash + dmg as f32 * 0.04).min(1.0);
        self.audio.play(HlSfx::PlayerPain);
        if self.health <= 0 {
            self.health = 0;
            self.dead = true;
            self.set_msg("CRITICAL DAMAGE - PRESS R TO RESPAWN");
        }
    }

    /// Advance 3D simulation by `dt` seconds.
    pub fn tick(&mut self, inp: &Input3D, dt: f32) -> bool {
        let dt = dt.clamp(0.001, 0.1);
        self.anim_time += dt;
        if self.msg_timer > 0.0 {
            self.msg_timer = (self.msg_timer - dt).max(0.0);
        }
        if self.damage_flash > 0.0 {
            self.damage_flash = (self.damage_flash - dt * 2.2).max(0.0);
        }
        if self.pickup_flash > 0.0 {
            self.pickup_flash = (self.pickup_flash - dt * 3.0).max(0.0);
        }
        if self.muzzle_flash > 0 {
            self.muzzle_flash -= 1;
        }
        if self.swing_timer > 0.0 {
            self.swing_timer = (self.swing_timer - dt).max(0.0);
        }
        if self.fire_cd > 0.0 {
            self.fire_cd = (self.fire_cd - dt).max(0.0);
        }

        if self.dead {
            return false;
        }

        // Weapon selection (1..=4)
        if let Some(slot) = inp.weapon_select {
            let idx = slot.saturating_sub(1) as usize;
            if idx < 4 && self.owned_weapons[idx] {
                self.weapon = match idx {
                    0 => HlWeapon::Crowbar,
                    1 => HlWeapon::Glock,
                    2 => HlWeapon::Shotgun,
                    _ => HlWeapon::Mp5,
                };
            }
        }

        // 6-DOF look (mouse + keyboard)
        let key_turn = 2.4 * dt;
        if inp.look_left { self.yaw += key_turn; }
        if inp.look_right { self.yaw -= key_turn; }
        if inp.look_up { self.pitch += key_turn * 0.75; }
        if inp.look_down { self.pitch -= key_turn * 0.75; }
        if inp.mouse_dx != 0 { self.yaw -= (inp.mouse_dx as f32) * 0.0042; }
        if inp.mouse_dy != 0 { self.pitch -= (inp.mouse_dy as f32) * 0.0036; }
        self.pitch = self.pitch.clamp(-1.35, 1.35);

        let cy = cosf(self.yaw);
        let sy = sinf(self.yaw);
        let cp = cosf(self.pitch);
        let sp = sinf(self.pitch);
        let look_dir = Vec3::new(cy * cp, sy * cp, sp);

        // Weapon fire / Crowbar swing
        let mut fired = false;
        let can_fire = match self.weapon {
            HlWeapon::Crowbar => true,
            HlWeapon::Glock | HlWeapon::Mp5 => self.ammo_9mm > 0,
            HlWeapon::Shotgun => self.ammo_shells > 0,
        };
        if inp.attack && self.fire_cd <= 0.0 && can_fire {
            fired = true;
            let (pellets, spread, range, base_dmg, cd, sfx): (usize, f32, f32, i32, f32, HlSfx) = match self.weapon {
                HlWeapon::Crowbar => {
                    self.swing_timer = 0.28;
                    (1, 0.0, 82.0, 25, 0.34, HlSfx::CrowbarSwing)
                }
                HlWeapon::Glock => {
                    self.ammo_9mm -= 1;
                    self.muzzle_flash = 3;
                    (1, 0.025, 1200.0, 14, 0.26, HlSfx::GlockFire)
                }
                HlWeapon::Shotgun => {
                    self.ammo_shells -= 1;
                    self.muzzle_flash = 4;
                    (6, 0.10, 900.0, 11, 0.75, HlSfx::ShotgunFire)
                }
                HlWeapon::Mp5 => {
                    self.ammo_9mm -= 1;
                    self.muzzle_flash = 2;
                    (1, 0.05, 1100.0, 10, 0.11, HlSfx::Mp5Fire)
                }
            };
            self.fire_cd = cd;
            self.audio.play(sfx);

            // Check breakable crates/vents in front
            let reach = self.eye_pos().add(look_dir.scale(range.min(180.0)));
            let mut broke = false;
            for ent in &mut self.map.entities {
                if !ent.active || ent.kind != BrushKind::Breakable {
                    continue;
                }
                if point_near_aabb(reach, ent.world_mins(), ent.world_maxs(), 42.0) {
                    ent.health -= base_dmg;
                    if self.weapon == HlWeapon::Crowbar {
                        self.audio.play(HlSfx::CrowbarHit);
                    }
                    if ent.health <= 0 {
                        ent.active = false;
                        ent.solid = false;
                        ent.visible = false;
                        broke = true;
                    }
                    break;
                }
            }
            if broke {
                self.audio.play(HlSfx::BreakCrate);
                self.set_msg("BROKEN!");
            }

            // Hitscan pellets against hostile `.mdl` monsters
            let eye = self.eye_pos();
            for _ in 0..pellets {
                let jx = (((self.next_rand() % 1000) as f32 / 1000.0) - 0.5) * spread;
                let jy = (((self.next_rand() % 1000) as f32 / 1000.0) - 0.5) * spread;
                let ray = Vec3::new(look_dir.x + jx, look_dir.y + jy, look_dir.z).normalize();
                let mut best: Option<(usize, f32)> = None;
                for (i, pe) in self.map.point_entities.iter().enumerate() {
                    if !pe.alive || !pe.hostile || pe.hp <= 0 {
                        continue;
                    }
                    let target_c = pe.origin.add(Vec3::new(0.0, 0.0, 28.0));
                    let d = target_c.sub(eye);
                    let fwd = d.dot(ray);
                    if fwd > 8.0 && fwd < range {
                        let perp = d.sub(ray.scale(fwd)).len();
                        if perp < 28.0 + fwd * 0.03 {
                            if best.map(|(_, bd)| fwd < bd).unwrap_or(true) {
                                best = Some((i, fwd));
                            }
                        }
                    }
                }
                if let Some((idx, _)) = best {
                    let pe = &mut self.map.point_entities[idx];
                    pe.hp -= base_dmg;
                    pe.awake = true;
                    if pe.hp <= 0 {
                        pe.alive = false;
                        self.kills += 1;
                        self.audio.play(HlSfx::MonsterDeath);
                    } else {
                        self.audio.play(HlSfx::MonsterPain);
                    }
                }
            }
        }

        // Interactive brush entities + pickups + NPC dialogue/follow + monster AI
        self.update_entities(inp.use_action, look_dir, dt);
        self.update_point_entities(inp.use_action, dt);

        let speed = if inp.sprint { 360.0 } else { 220.0 };

        if self.noclip {
            let mut mv = Vec3::default();
            if inp.forward { mv = mv.add(look_dir); }
            if inp.backward { mv = mv.sub(look_dir); }
            if inp.strafe_right { mv = mv.add(Vec3::new(sy, -cy, 0.0)); }
            if inp.strafe_left { mv = mv.sub(Vec3::new(sy, -cy, 0.0)); }
            if inp.jump { mv.z += 1.0; }
            if inp.crouch { mv.z -= 1.0; }
            let l = mv.len();
            if l > 0.01 {
                self.feet = self.feet.add(mv.scale((speed * 1.4 * dt) / l));
            }
            self.vel = Vec3::default();
            self.bob_amp *= 0.85;
            return fired;
        }

        let on_ladder = self.map.entities.iter().any(|e| {
            e.active
                && e.kind == BrushKind::Ladder
                && point_near_aabb(self.feet.add(Vec3::new(0.0, 0.0, 32.0)), e.world_mins(), e.world_maxs(), 18.0)
        });

        let mut ax = 0.0f32;
        let mut ay = 0.0f32;
        if inp.forward { ax += cy; ay += sy; }
        if inp.backward { ax -= cy; ay -= sy; }
        if inp.strafe_right { ax += sy; ay -= cy; }
        if inp.strafe_left { ax -= sy; ay += cy; }
        let alen = sqrtf(ax * ax + ay * ay);

        if on_ladder {
            self.vel.z = if inp.forward || inp.jump {
                160.0
            } else if inp.backward || inp.crouch {
                -160.0
            } else {
                0.0
            };
            self.vel.x = if alen > 0.01 { (ax / alen) * 90.0 } else { 0.0 };
            self.vel.y = if alen > 0.01 { (ay / alen) * 90.0 } else { 0.0 };
        } else {
            if alen > 0.01 {
                let accel = if self.on_ground { speed * 10.0 * dt } else { speed * 2.5 * dt };
                self.vel.x += (ax / alen) * accel;
                self.vel.y += (ay / alen) * accel;
                let hspd = sqrtf(self.vel.x * self.vel.x + self.vel.y * self.vel.y);
                if hspd > speed {
                    self.vel.x = (self.vel.x / hspd) * speed;
                    self.vel.y = (self.vel.y / hspd) * speed;
                }
            }
            if self.on_ground {
                let fric = (1.0 - 7.5 * dt).clamp(0.3, 0.99);
                self.vel.x *= fric;
                self.vel.y *= fric;
                if inp.jump {
                    self.vel.z = JUMP_SPEED;
                    self.on_ground = false;
                }
            }
            self.vel.z -= GRAVITY * dt;
        }

        let next_x = self.feet.x + self.vel.x * dt;
        let next_y = self.feet.y + self.vel.y * dt;
        let (rx, ry) = self.resolve_walls(next_x, next_y, self.feet.z);
        self.feet.x = rx;
        self.feet.y = ry;

        let next_z = self.feet.z + self.vel.z * dt;
        if let Some(floor_z) = self.find_floor_z(self.feet.x, self.feet.y, self.feet.z + STEP_HEIGHT) {
            if next_z <= floor_z && self.vel.z <= 0.0 {
                self.feet.z = floor_z;
                self.vel.z = 0.0;
                self.on_ground = true;
            } else {
                self.feet.z = next_z;
                self.on_ground = false;
            }
        } else {
            self.feet.z = next_z;
            self.on_ground = false;
            if self.feet.z < -2048.0 {
                self.reset_camera();
            }
        }

        let hspd = sqrtf(self.vel.x * self.vel.x + self.vel.y * self.vel.y);
        if self.on_ground && hspd > 20.0 {
            self.bob_phase += dt * 11.0;
            self.bob_amp = (hspd / 65.0).min(3.2);
            self.step_timer += dt;
            if self.step_timer >= 0.42 {
                self.step_timer = 0.0;
                self.audio.play(HlSfx::Step);
            }
        } else {
            self.bob_amp *= 0.85;
        }
        fired
    }

    fn update_point_entities(&mut self, use_pressed: bool, dt: f32) {
        let ppos = self.feet;
        let mut dmg_to_player = 0i32;
        let mut pickup_sfx: Option<HlSfx> = None;
        let mut pickup_msg: Option<&'static str> = None;

        for i in 0..self.map.point_entities.len() {
            if !self.map.point_entities[i].alive {
                continue;
            }
            self.map.point_entities[i].anim_phase += dt * 3.5;

            let pe = self.map.point_entities[i].clone();
            let dx = ppos.x - pe.origin.x;
            let dy = ppos.y - pe.origin.y;
            let dz = (ppos.z - pe.origin.z).abs();
            let dist = sqrtf(dx * dx + dy * dy).max(1.0);

            // Pickups (HEV Suit, Medkit, Battery, Weapons)
            if !pe.hostile && dist < 44.0 && dz < 64.0 {
                let mut picked = false;
                match pe.classname.as_str() {
                    "item_suit" => {
                        self.suit = 100;
                        picked = true;
                        pickup_sfx = Some(HlSfx::HevSuit);
                        pickup_msg = Some("HEV MARK IV PROTECTIVE SYSTEM ONLINE");
                    }
                    "item_healthkit" if self.health < 100 => {
                        self.health = (self.health + 25).min(100);
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP MEDKIT (+25 HP)");
                    }
                    "item_battery" if self.suit < 100 => {
                        self.suit = (self.suit + 15).min(100);
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP HEV BATTERY (+15)");
                    }
                    "weapon_crowbar" => {
                        self.owned_weapons[0] = true;
                        self.weapon = HlWeapon::Crowbar;
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP CROWBAR");
                    }
                    "weapon_9mmhandgun" | "weapon_glock" => {
                        self.owned_weapons[1] = true;
                        self.ammo_9mm = (self.ammo_9mm + 17).min(250);
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP 9MM HANDGUN");
                    }
                    "weapon_shotgun" => {
                        self.owned_weapons[2] = true;
                        self.ammo_shells = (self.ammo_shells + 8).min(125);
                        self.weapon = HlWeapon::Shotgun;
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP SPAS-12 SHOTGUN");
                    }
                    "weapon_9mmAR" | "weapon_mp5" => {
                        self.owned_weapons[3] = true;
                        self.ammo_9mm = (self.ammo_9mm + 25).min(250);
                        self.weapon = HlWeapon::Mp5;
                        picked = true;
                        pickup_sfx = Some(HlSfx::PickupItem);
                        pickup_msg = Some("PICKED UP MP5 SMG");
                    }
                    _ => {}
                }
                if picked {
                    self.map.point_entities[i].alive = false;
                    self.pickup_flash = 0.6;
                    continue;
                }
            }

            // Friendly NPCs (Barney / Scientists): press E to talk & toggle follow!
            if !pe.hostile {
                if pe.classname.starts_with("monster_") {
                    if dist < 200.0 && dz < 96.0 {
                        self.map.point_entities[i].yaw = atan2f(dy, dx);
                    }
                    if use_pressed && dist < 110.0 && dz < 84.0 {
                        let now_follow = !pe.following;
                        self.map.point_entities[i].following = now_follow;
                        if pe.classname == "monster_barney" {
                            if now_follow {
                                pickup_sfx = Some(HlSfx::BarneyFollow);
                                pickup_msg = Some("BARNEY: RIGHT BEHIND YOU, GORDON!");
                            } else {
                                pickup_sfx = Some(HlSfx::BarneyHello);
                                pickup_msg = Some("BARNEY: CATCH ME LATER, ILL BUY YOU A BEER.");
                            }
                        } else {
                            if now_follow {
                                pickup_sfx = Some(HlSfx::SciFollow);
                                pickup_msg = Some("SCIENTIST: LEAD THE WAY, DR. FREEMAN.");
                            } else {
                                pickup_sfx = Some(HlSfx::SciHello);
                                pickup_msg = Some("SCIENTIST: HELLO GORDON! ILL WAIT HERE.");
                            }
                        }
                    }
                    if self.map.point_entities[i].following && dist > 68.0 && dist < 560.0 {
                        let spd = 95.0;
                        let nx = pe.origin.x + (dx / dist) * spd * dt;
                        let ny = pe.origin.y + (dy / dist) * spd * dt;
                        self.map.point_entities[i].origin.x = nx;
                        self.map.point_entities[i].origin.y = ny;
                        self.map.point_entities[i].anim_phase += dt * 4.0;
                        if let Some(fz) = self.find_floor_z(nx, ny, pe.origin.z + 32.0) {
                            self.map.point_entities[i].origin.z = fz;
                        }
                    }
                }
                continue;
            }

            // Hostile monster AI (Headcrab, Zombie, Houndeye, Vortigaunt, Human Grunt)
            if !pe.awake {
                if dist < 520.0 && dz < 140.0 {
                    self.map.point_entities[i].awake = true;
                } else {
                    continue;
                }
            }

            self.map.point_entities[i].yaw = atan2f(dy, dx);
            let cd = (pe.attack_cd - dt).max(0.0);
            self.map.point_entities[i].attack_cd = cd;

            let is_ranged = pe.classname == "monster_human_grunt" || pe.classname == "monster_alien_slave";
            let attack_range = if is_ranged { 380.0 } else { 58.0 };

            if dist <= attack_range && dz < 96.0 && cd <= 0.0 {
                self.map.point_entities[i].attack_cd = if is_ranged { 1.4 } else { 1.1 };
                dmg_to_player += if pe.classname == "monster_headcrab" { 6 } else { 12 };
            } else if dist > 48.0 {
                let spd = match pe.classname.as_str() {
                    "monster_headcrab" | "monster_houndeye" => 115.0,
                    "monster_zombie" => 52.0,
                    _ => 85.0,
                };
                let nx = pe.origin.x + (dx / dist) * spd * dt;
                let ny = pe.origin.y + (dy / dist) * spd * dt;
                self.map.point_entities[i].origin.x = nx;
                self.map.point_entities[i].origin.y = ny;
                if let Some(fz) = self.find_floor_z(nx, ny, pe.origin.z + 32.0) {
                    self.map.point_entities[i].origin.z = fz;
                }
            }
        }

        if let Some(s) = pickup_sfx {
            self.audio.play(s);
        }
        if let Some(m) = pickup_msg {
            self.set_msg(m);
        }
        if dmg_to_player > 0 {
            self.damage_player(dmg_to_player);
        }
    }

    fn update_entities(&mut self, use_pressed: bool, look_dir: Vec3, dt: f32) {
        let player_mid = self.feet.add(Vec3::new(0.0, 0.0, 32.0));
        let reach_pt = self.eye_pos().add(look_dir.scale(52.0));
        let mut trigger_targets: Vec<String> = Vec::new();
        let mut toast: Option<&'static str> = None;
        let mut sfx_to_play: Option<HlSfx> = None;
        let mut next_lvl: Option<(String, String)> = None;

        for ent in &mut self.map.entities {
            if !ent.active {
                continue;
            }
            let wmin = ent.world_mins();
            let wmax = ent.world_maxs();

            match ent.kind {
                BrushKind::ChangeLevel => {
                    if !ent.next_map.is_empty() && point_near_aabb(player_mid, wmin, wmax, 12.0) {
                        next_lvl = Some((ent.next_map.clone(), ent.landmark.clone()));
                    }
                }
                BrushKind::Button => {
                    if use_pressed && point_near_aabb(reach_pt, wmin, wmax, 42.0) {
                        if !ent.target.is_empty() {
                            trigger_targets.push(ent.target.clone());
                        }
                        ent.state = 1;
                        toast = Some("BUTTON ACTIVATED");
                        sfx_to_play = Some(HlSfx::Button);
                    }
                }
                BrushKind::Door => {
                    let near_use = use_pressed && point_near_aabb(reach_pt, wmin, wmax, 48.0);
                    let near_auto = ent.targetname.is_empty() && point_near_aabb(player_mid, wmin, wmax, 48.0);
                    if (near_use || near_auto) && (ent.state == 0 || ent.state == 3) {
                        ent.state = 1;
                        sfx_to_play = Some(HlSfx::DoorOpen);
                        if near_use {
                            toast = Some("DOOR OPENING");
                        }
                    }
                }
                BrushKind::Plat => {
                    let near = point_near_aabb(player_mid, wmin, wmax, 36.0);
                    if (near || (use_pressed && point_near_aabb(reach_pt, wmin, wmax, 56.0))) && ent.state == 0 {
                        ent.state = 1;
                        sfx_to_play = Some(HlSfx::DoorOpen);
                        toast = Some("LIFT ACTIVATED");
                    }
                }
                _ => {}
            }
        }

        if !trigger_targets.is_empty() {
            for ent in &mut self.map.entities {
                if !ent.active || ent.targetname.is_empty() {
                    continue;
                }
                if trigger_targets.iter().any(|t| t.eq_ignore_ascii_case(&ent.targetname)) {
                    if ent.kind == BrushKind::Door || ent.kind == BrushKind::Plat {
                        ent.state = 1;
                    }
                }
            }
        }

        for ent in &mut self.map.entities {
            if !ent.active || (ent.kind != BrushKind::Door && ent.kind != BrushKind::Plat) {
                continue;
            }
            let rel = ent.cur_offset.sub(ent.base_origin);
            let cur_dist = rel.dot(ent.move_dir);
            match ent.state {
                1 => {
                    let next_d = (cur_dist + ent.speed * dt).min(ent.move_dist);
                    ent.cur_offset = ent.base_origin.add(ent.move_dir.scale(next_d));
                    if next_d >= ent.move_dist - 0.1 {
                        ent.state = 2;
                        ent.wait_timer = ent.wait;
                    }
                }
                2 => {
                    if ent.wait >= 0.0 {
                        ent.wait_timer -= dt;
                        if ent.wait_timer <= 0.0 {
                            ent.state = 3;
                        }
                    }
                }
                3 => {
                    let next_d = (cur_dist - ent.speed * dt).max(0.0);
                    ent.cur_offset = ent.base_origin.add(ent.move_dir.scale(next_d));
                    if next_d <= 0.1 {
                        ent.cur_offset = ent.base_origin;
                        ent.state = 0;
                    }
                }
                _ => {}
            }
        }

        if let Some(s) = sfx_to_play {
            self.audio.play(s);
        }
        if let Some(m) = toast {
            self.set_msg(m);
        }
        if let Some((lvl, landmark)) = next_lvl {
            if self.pending_changelevel.is_none() {
                let rel_offset = self
                    .map
                    .landmarks
                    .get(&landmark)
                    .map(|&old_lm| self.feet.sub(old_lm));
                self.set_msg("CHANGING LEVEL...");
                self.pending_changelevel = Some(LevelTransition {
                    next_map: lvl,
                    landmark,
                    rel_offset,
                    yaw: self.yaw,
                    pitch: self.pitch,
                });
            }
        }
    }

    fn find_floor_z(&self, x: f32, y: f32, max_z: f32) -> Option<f32> {
        let mut best: Option<f32> = None;
        for f in &self.map.faces[..self.map.world_face_count.min(self.map.faces.len())] {
            if f.normal.z < 0.65 {
                continue;
            }
            let dx = x - f.center.x;
            let dy = y - f.center.y;
            if dx * dx + dy * dy > (f.radius + 4.0) * (f.radius + 4.0) {
                continue;
            }
            let z = (f.dist - f.normal.x * x - f.normal.y * y) / f.normal.z;
            if z > max_z || z < max_z - 512.0 {
                continue;
            }
            if point_in_face_xy(x, y, f) {
                best = Some(match best {
                    Some(cur) => cur.max(z),
                    None => z,
                });
            }
        }
        for ent in &self.map.entities {
            if !ent.active || !ent.solid {
                continue;
            }
            let mn = ent.world_mins();
            let mx = ent.world_maxs();
            if x >= mn.x - 4.0 && x <= mx.x + 4.0 && y >= mn.y - 4.0 && y <= mx.y + 4.0 {
                if mx.z <= max_z && mx.z >= max_z - 512.0 {
                    best = Some(match best {
                        Some(cur) => cur.max(mx.z),
                        None => mx.z,
                    });
                }
            }
        }
        best
    }

    fn resolve_walls(&self, mut x: f32, mut y: f32, feet_z: f32) -> (f32, f32) {
        let z_lo = feet_z + STEP_HEIGHT;
        let z_hi = feet_z + 64.0;
        for f in &self.map.faces[..self.map.world_face_count.min(self.map.faces.len())] {
            if f.normal.z.abs() > 0.45 {
                continue;
            }
            let mut fmin_z = f32::MAX;
            let mut fmax_z = f32::MIN;
            let mut fmin_x = f32::MAX;
            let mut fmax_x = f32::MIN;
            let mut fmin_y = f32::MAX;
            let mut fmax_y = f32::MIN;
            for v in &f.verts {
                if v.pos.z < fmin_z { fmin_z = v.pos.z; }
                if v.pos.z > fmax_z { fmax_z = v.pos.z; }
                if v.pos.x < fmin_x { fmin_x = v.pos.x; }
                if v.pos.x > fmax_x { fmax_x = v.pos.x; }
                if v.pos.y < fmin_y { fmin_y = v.pos.y; }
                if v.pos.y > fmax_y { fmax_y = v.pos.y; }
            }
            if fmax_z <= z_lo || fmin_z >= z_hi {
                continue;
            }
            if x < fmin_x - PLAYER_RADIUS
                || x > fmax_x + PLAYER_RADIUS
                || y < fmin_y - PLAYER_RADIUS
                || y > fmax_y + PLAYER_RADIUS
            {
                continue;
            }
            let signed_d = f.normal.x * x + f.normal.y * y + f.normal.z * (feet_z + 32.0) - f.dist;
            if signed_d > -8.0 && signed_d < PLAYER_RADIUS {
                let push = PLAYER_RADIUS - signed_d;
                x += f.normal.x * push;
                y += f.normal.y * push;
            }
        }
        for ent in &self.map.entities {
            if !ent.active || !ent.solid {
                continue;
            }
            let mn = ent.world_mins();
            let mx = ent.world_maxs();
            if mx.z <= z_lo || mn.z >= z_hi {
                continue;
            }
            let ex0 = mn.x - PLAYER_RADIUS;
            let ex1 = mx.x + PLAYER_RADIUS;
            let ey0 = mn.y - PLAYER_RADIUS;
            let ey1 = mx.y + PLAYER_RADIUS;
            if x > ex0 && x < ex1 && y > ey0 && y < ey1 {
                let dl = x - ex0;
                let dr = ex1 - x;
                let db = y - ey0;
                let dt_y = ey1 - y;
                let m = dl.min(dr).min(db).min(dt_y);
                if m == dl { x = ex0; }
                else if m == dr { x = ex1; }
                else if m == db { y = ey0; }
                else { y = ey1; }
            }
        }
        (x, y)
    }

    pub fn camera(&self) -> Camera3D {
        let swing = if self.swing_timer > 0.0 {
            sinf((self.swing_timer / 0.28) * core::f32::consts::PI)
        } else {
            0.0
        };
        Camera3D {
            pos: self.eye_pos(),
            yaw: self.yaw,
            pitch: self.pitch,
            bob: sinf(self.bob_phase) * self.bob_amp,
            swing,
            weapon: self.weapon,
            muzzle_flash: self.muzzle_flash,
            damage_flash: self.damage_flash,
            pickup_flash: self.pickup_flash,
            flashlight: self.flashlight,
        }
    }

    pub fn hud_info(&self) -> Hud3D<'_> {
        Hud3D {
            map_name: &self.map.name,
            weapon_name: self.weapon.name(),
            ammo: self.current_ammo(),
            health: self.health,
            suit: self.suit,
            kills: self.kills,
            noclip: self.noclip,
            flashlight: self.flashlight,
            dead: self.dead,
            faces_drawn: self.faces_drawn,
            total_faces: self.map.faces.len() as u32,
            fps: self.fps,
            pos: self.feet,
            msg: if self.msg_timer > 0.0 { &self.msg } else { "" },
        }
    }

    pub fn prepare_frame(&mut self, models: &ModelBank, w: usize, h: usize) -> (Camera3D, usize) {
        let cam = self.camera();
        let (play_h, drawn) = prepare_frame_tris(&self.map, models, &cam, w, h, &mut self.rbuf);
        self.faces_drawn = drawn;
        (cam, play_h)
    }

    pub fn render_at(&mut self, fb: &mut [u32], w: usize, h: usize) {
        let empty = ModelBank::new();
        self.render_at_with_models(&empty, fb, w, h);
    }

    pub fn render_at_with_models(&mut self, models: &ModelBank, fb: &mut [u32], w: usize, h: usize) {
        let cam = self.camera();
        let hud = Hud3D {
            map_name: &self.map.name,
            weapon_name: self.weapon.name(),
            ammo: self.current_ammo(),
            health: self.health,
            suit: self.suit,
            kills: self.kills,
            noclip: self.noclip,
            flashlight: self.flashlight,
            dead: self.dead,
            faces_drawn: self.faces_drawn,
            total_faces: self.map.faces.len() as u32,
            fps: self.fps,
            pos: self.feet,
            msg: if self.msg_timer > 0.0 { &self.msg } else { "" },
        };
        self.faces_drawn = render_frame_3d(&self.map, models, &cam, &hud, fb, w, h, &mut self.rbuf);
    }
}

#[inline]
fn point_near_aabb(p: Vec3, mn: Vec3, mx: Vec3, pad: f32) -> bool {
    p.x >= mn.x - pad
        && p.x <= mx.x + pad
        && p.y >= mn.y - pad
        && p.y <= mx.y + pad
        && p.z >= mn.z - pad
        && p.z <= mx.z + pad
}

fn point_in_face_xy(px: f32, py: f32, f: &WorldFace) -> bool {
    let n = f.verts.len();
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let xi = f.verts[i].pos.x;
        let yi = f.verts[i].pos.y;
        let xj = f.verts[j].pos.x;
        let yj = f.verts[j].pos.y;
        if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn bsp_and_wad3_reject_invalid_headers() {
        assert!(BspMap::parse(&[0u8; 8], "bad", None).is_err());
        let mut wrong_ver = vec![0u8; 256];
        wrong_ver[0..4].copy_from_slice(&29u32.to_le_bytes());
        assert!(BspMap::parse(&wrong_ver, "q1", None).is_err());
        assert!(Wad3::parse(b"WAD200000000").is_err());
    }

    #[test]
    fn demo_3d_chamber_renders_and_moves_with_gravity() {
        let mut eng = GoldSrcEngine::new_demo();
        let mut fb = vec![0u32; VIEW_W * VIEW_H];
        eng.render_at(&mut fb, VIEW_W, VIEW_H);
        assert!(eng.faces_drawn > 0);
        assert!(fb.iter().any(|&p| p != 0));

        let idle = Input3D::default();
        for _ in 0..20 {
            eng.tick(&idle, 0.03);
        }
        assert!(eng.on_ground);

        let y0 = eng.feet.y;
        let mv = Input3D { forward: true, jump: true, ..Default::default() };
        eng.tick(&mv, 0.03);
        assert!(eng.feet.y > y0);
        assert!(!eng.on_ground);
    }

    #[test]
    fn noclip_flies_freely_in_3d() {
        let mut eng = GoldSrcEngine::new_demo();
        eng.noclip = true;
        let z0 = eng.feet.z;
        let up = Input3D { jump: true, ..Default::default() };
        eng.tick(&up, 0.05);
        assert!(eng.feet.z > z0);
    }

    #[test]
    fn wav_decoder_and_audio_mixer_work() {
        // Minimal 8-bit mono RIFF/WAVE with 4 samples
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&40u32.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&22050u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&8u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[200, 240, 40, 128]);
        let sample = audio::decode_wav(&wav).expect("valid WAV");
        assert_eq!(sample.pcm.len(), 4);

        let mut eng = GoldSrcEngine::new_demo();
        eng.audio.play(HlSfx::GlockFire);
        let mut out = vec![0i16; 256 * 2];
        eng.audio.mix_stereo_48k(&mut out);
        assert!(out.iter().any(|&s| s != 0));
    }
}
