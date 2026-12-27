//! **ArnsDoom** — 100% Pure-Rust `#![no_std]` WAD-compatible Doom Engine (Apache-2.0).
//!
//! Designed to run inside ArnsOS Ring 3 (`exec doom.elf [doom1.wad]`) via `arns_sdk`,
//! and fully testable natively on the host with `cargo test`.

#![no_std]

extern crate alloc;

pub mod map;
pub mod render;
pub mod wad;

use alloc::vec::Vec;
use libm::{cosf, sinf, sqrtf};

pub use map::DoomMap;
pub use render::{Camera, HudInfo, VIEW_H, VIEW_W, render_frame};
pub use wad::Wad;

const PLAYER_RADIUS: f32 = 16.0;
const EYE_HEIGHT: f32 = 41.0;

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
    pub mouse_dx: i32,
}

pub struct DoomEngine {
    pub wad: Wad,
    pub map: DoomMap,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub angle: f32,
    pub bob_phase: f32,
    pub bob_amp: f32,
    pub health: i32,
    pub armor: i32,
    pub ammo: i32,
    pub kills: u32,
    pub total_kills: u32,
    pub automap: bool,
    pub muzzle_flash: u8,
    pub fire_cooldown: u8,
    pub recoil: f32,
    pub fps: u32,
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
            Some(m) => alloc::string::String::from(m),
            None => wad.find_first_map().ok_or("No map found in WAD")?,
        };
        let map = DoomMap::from_wad(&wad, &target)?;
        Ok(Self::from_parts(wad, map))
    }

    fn from_parts(wad: Wad, map: DoomMap) -> Self {
        let (px, py, pa) = map.player_start;
        let sec = map.sector_at(px, py);
        let floor_h = map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
        let total_kills = map.things.iter().filter(|t| t.hp > 0).count() as u32;
        Self {
            wad,
            map,
            x: px,
            y: py,
            z: floor_h + EYE_HEIGHT,
            angle: pa,
            bob_phase: 0.0,
            bob_amp: 0.0,
            health: 100,
            armor: 50,
            ammo: 50,
            kills: 0,
            total_kills,
            automap: true,
            muzzle_flash: 0,
            fire_cooldown: 0,
            recoil: 0.0,
            fps: 35,
        }
    }

    /// Advance simulation by `dt` seconds. Returns `true` if a weapon shot was fired (for audio SFX).
    pub fn tick(&mut self, input: &InputState, dt: f32) -> bool {
        let dt = dt.clamp(0.001, 0.1);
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

        let speed = if input.sprint { 260.0 } else { 165.0 };
        let ca = cosf(self.angle);
        let sa = sinf(self.angle);

        let mut vx = 0.0f32;
        let mut vy = 0.0f32;
        if input.forward {
            vx += ca;
            vy += sa;
        }
        if input.backward {
            vx -= ca;
            vy -= sa;
        }
        if input.strafe_left {
            vx -= sa;
            vy += ca;
        }
        if input.strafe_right {
            vx += sa;
            vy -= ca;
        }

        let vlen = sqrtf(vx * vx + vy * vy);
        let cur_sec = self.map.sector_at(self.x, self.y);
        let cur_floor = self.map.sectors.get(cur_sec).map(|s| s.floor_h).unwrap_or(0.0);

        if vlen > 0.01 {
            let step = (speed * dt) / vlen;
            let dx = vx * step;
            let dy = vy * step;
            // Slide along X and Y independently for smooth Doom wall-sliding
            if self.map.can_move_to(self.x + dx, self.y, cur_floor, PLAYER_RADIUS) {
                self.x += dx;
            }
            if self.map.can_move_to(self.x, self.y + dy, cur_floor, PLAYER_RADIUS) {
                self.y += dy;
            }
            self.bob_phase += dt * 11.0;
            self.bob_amp = (self.bob_amp + dt * 14.0).min(3.5);
        } else {
            self.bob_amp *= 0.82;
        }

        let new_sec = self.map.sector_at(self.x, self.y);
        let target_z = self.map.sectors.get(new_sec).map(|s| s.floor_h).unwrap_or(0.0) + EYE_HEIGHT;
        self.z += (target_z - self.z) * (dt * 14.0).min(1.0);

        // Pickups (medkits)
        for th in &mut self.map.things {
            if th.alive && (th.kind == 2012 || th.kind == 2011) {
                let ddx = th.x - self.x;
                let ddy = th.y - self.y;
                if ddx * ddx + ddy * ddy < 28.0 * 28.0 && self.health < 100 {
                    th.alive = false;
                    self.health = (self.health + 25).min(100);
                }
            }
        }

        // Open nearby doors (raise low ceiling sectors on Use)
        if input.use_action {
            let reach_x = self.x + ca * 48.0;
            let reach_y = self.y + sa * 48.0;
            for ld in &self.map.linedefs {
                if let Some(bi) = ld.back {
                    let a = self.map.vertices[ld.v1];
                    let b = self.map.vertices[ld.v2];
                    if DoomMap::dist_point_seg(reach_x, reach_y, a, b) < 42.0 {
                        let sidx = self.map.sidedefs[bi].sector;
                        if let Some(sec) = self.map.sectors.get_mut(sidx) {
                            if sec.ceil_h <= sec.floor_h + 16.0 {
                                sec.ceil_h = sec.floor_h + 112.0;
                            }
                        }
                    }
                }
            }
        }

        // Hitscan shooting
        if self.muzzle_flash > 0 {
            self.muzzle_flash -= 1;
        }
        if self.fire_cooldown > 0 {
            self.fire_cooldown -= 1;
        }
        self.recoil *= 0.78;

        let mut fired = false;
        if input.fire && self.fire_cooldown == 0 && self.ammo > 0 {
            self.ammo -= 1;
            self.muzzle_flash = 3;
            self.fire_cooldown = 8;
            self.recoil = 1.0;
            fired = true;

            // Find closest shootable thing within center cone
            let mut best: Option<(usize, f32)> = None;
            for (i, th) in self.map.things.iter().enumerate() {
                if !th.alive || th.hp <= 0 {
                    continue;
                }
                let dx = th.x - self.x;
                let dy = th.y - self.y;
                let fwd = dx * ca + dy * sa;
                let lat = (dx * sa - dy * ca).abs();
                if fwd > 8.0 && fwd < 700.0 && lat < 24.0 + fwd * 0.05 {
                    if best.map(|(_, d)| fwd < d).unwrap_or(true) {
                        best = Some((i, fwd));
                    }
                }
            }
            if let Some((i, _)) = best {
                let th = &mut self.map.things[i];
                th.hp -= 25;
                if th.hp <= 0 {
                    th.alive = false;
                    self.kills += 1;
                }
            }
        }
        fired
    }

    pub fn render(&self, fb: &mut [u32]) {
        let cam = Camera {
            x: self.x,
            y: self.y,
            z: self.z,
            angle: self.angle,
            bob: sinf(self.bob_phase) * self.bob_amp,
            muzzle_flash: self.muzzle_flash,
            recoil: self.recoil,
        };
        let hud = HudInfo {
            map_name: &self.map.name,
            health: self.health,
            ammo: self.ammo,
            armor: self.armor,
            kills: self.kills,
            total_kills: self.total_kills,
            fps: self.fps,
            automap: self.automap,
        };
        render_frame(&self.wad, &self.map, &cam, &hud, fb);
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

        // Build a minimal valid IWAD with 1 lump ("TEST" -> "HELLO")
        let payload = b"HELLO";
        let mut wad_bytes = Vec::new();
        wad_bytes.extend_from_slice(b"IWAD");
        wad_bytes.extend_from_slice(&1u32.to_le_bytes()); // 1 lump
        wad_bytes.extend_from_slice(&(12u32 + payload.len() as u32).to_le_bytes()); // dir offset
        wad_bytes.extend_from_slice(payload);
        // Directory entry: offset=12, size=5, name="TEST\0\0\0\0"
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
        let a0 = eng.ammo;
        let inp = InputState { fire: true, ..Default::default() };
        assert!(eng.tick(&inp, 0.03));
        assert_eq!(eng.ammo, a0 - 1);
    }
}
