use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::{ac97, mouse};

const MAP_W: usize = 16;
const MAP_H: usize = 16;

// Q16.16 fixed-point constants
const ONE: i32 = 1 << 16;
const FOV_Q16: i32 = 43254; // 0.66 * 65536

const QUARTER_SIN_Q16: [i32; 65] = [
    0, 1608, 3216, 4821, 6424, 8022, 9616, 11204,
    12785, 14359, 15924, 17479, 19024, 20557, 22078, 23586,
    25080, 26558, 28020, 29466, 30893, 32303, 33692, 35062,
    36410, 37736, 39040, 40320, 41576, 42806, 44011, 45190,
    46341, 47464, 48559, 49624, 50660, 51665, 52639, 53581,
    54491, 55368, 56212, 57022, 57798, 58538, 59244, 59914,
    60547, 61145, 61705, 62228, 62714, 63162, 63572, 63944,
    64277, 64571, 64827, 65043, 65220, 65358, 65457, 65516,
    65536,
];

#[inline]
fn fx_mul(a: i32, b: i32) -> i32 {
    ((a as i64 * b as i64) >> 16) as i32
}

#[inline]
fn fx_floor(x: i32) -> i32 {
    x >> 16
}

#[inline]
fn sin_q16(angle: u16) -> i32 {
    let a = (angle & 1023) as usize;
    let quad = a >> 8;
    let pos = a & 255;
    let idx = pos >> 2;
    let frac = (pos & 3) as i32;
    match quad {
        0 => {
            let v0 = QUARTER_SIN_Q16[idx];
            let v1 = QUARTER_SIN_Q16[idx + 1];
            v0 + (((v1 - v0) * frac) >> 2)
        }
        1 => {
            let v0 = QUARTER_SIN_Q16[64 - idx];
            let v1 = QUARTER_SIN_Q16[63 - idx];
            v0 + (((v1 - v0) * frac) >> 2)
        }
        2 => {
            let v0 = QUARTER_SIN_Q16[idx];
            let v1 = QUARTER_SIN_Q16[idx + 1];
            -(v0 + (((v1 - v0) * frac) >> 2))
        }
        _ => {
            let v0 = QUARTER_SIN_Q16[64 - idx];
            let v1 = QUARTER_SIN_Q16[63 - idx];
            -(v0 + (((v1 - v0) * frac) >> 2))
        }
    }
}

#[inline]
fn cos_q16(angle: u16) -> i32 {
    sin_q16(angle.wrapping_add(256))
}

// 0 = empty, 1 = Tech Cyan, 2 = Red Brick, 3 = Mossy Emerald, 4 = Gold Temple
const MAP: [[u8; MAP_W]; MAP_H] = [
    [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
    [1, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 2, 2, 0, 0, 1, 0, 3, 3, 3, 0, 4, 4, 0, 1],
    [1, 0, 2, 0, 0, 0, 0, 0, 0, 0, 3, 0, 4, 0, 0, 1],
    [1, 0, 2, 0, 0, 2, 1, 0, 0, 0, 3, 0, 0, 0, 0, 1],
    [1, 0, 0, 0, 0, 2, 1, 0, 3, 0, 0, 0, 4, 0, 4, 1],
    [1, 1, 1, 0, 1, 1, 1, 0, 3, 0, 3, 0, 4, 4, 4, 1],
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 4, 4, 0, 0, 0, 0, 0, 2, 2, 0, 0, 3, 0, 1],
    [1, 0, 4, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 3, 0, 1],
    [1, 0, 0, 0, 4, 0, 1, 1, 0, 0, 2, 0, 0, 3, 0, 1],
    [1, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    [1, 0, 2, 2, 2, 0, 0, 3, 3, 0, 0, 4, 0, 1, 0, 1],
    [1, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 4, 0, 1, 0, 1],
    [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
    [1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1],
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntityKind {
    Gem,
    Drone,
}

#[derive(Clone, Copy)]
struct Entity {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    kind: EntityKind,
    hp: i8,
    alive: bool,
    hit_flash: u8,
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct RayState {
    pos_x: i32,
    pos_y: i32,
    angle: u16,
    dir_x: i32,
    dir_y: i32,
    plane_x: i32,
    plane_y: i32,
    k_fwd: bool,
    k_back: bool,
    k_strafe_l: bool,
    k_strafe_r: bool,
    k_turn_l: bool,
    k_turn_r: bool,
    k_sprint: bool,
    show_map: bool,
    fire_cooldown: u8,
    muzzle_flash: u8,
    score: u32,
    gems_left: u8,
    drones_left: u8,
    frame: u32,
    prev_mx: i32,
    prev_left: bool,
    entities: [Entity; 10],
}

impl RayState {
    fn sync_vectors(&mut self) {
        self.dir_x = cos_q16(self.angle);
        self.dir_y = sin_q16(self.angle);
        self.plane_x = -fx_mul(self.dir_y, FOV_Q16);
        self.plane_y = fx_mul(self.dir_x, FOV_Q16);
    }

    fn reset(&mut self) {
        self.pos_x = (1 << 16) + (ONE / 2);
        self.pos_y = (1 << 16) + (ONE / 2);
        self.angle = 32;
        self.sync_vectors();
        self.k_fwd = false;
        self.k_back = false;
        self.k_strafe_l = false;
        self.k_strafe_r = false;
        self.k_turn_l = false;
        self.k_turn_r = false;
        self.k_sprint = false;
        self.show_map = true;
        self.fire_cooldown = 0;
        self.muzzle_flash = 0;
        self.score = 0;
        self.gems_left = 6;
        self.drones_left = 4;
        self.prev_mx = mouse::state_hd().0;
        self.prev_left = (mouse::state_hd().2 & 1) != 0;
        self.entities = [
            // 6 Gems
            Entity { x: 4.5, y: 1.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            Entity { x: 9.5, y: 3.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            Entity { x: 13.5, y: 3.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            Entity { x: 3.5, y: 9.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            Entity { x: 12.5, y: 13.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            Entity { x: 2.5, y: 14.5, vx: 0.0, vy: 0.0, kind: EntityKind::Gem, hp: 1, alive: true, hit_flash: 0 },
            // 4 Patrolling Sentinel Drones
            Entity { x: 7.5, y: 7.5, vx: 0.025, vy: 0.0, kind: EntityKind::Drone, hp: 2, alive: true, hit_flash: 0 },
            Entity { x: 11.5, y: 7.5, vx: 0.0, vy: 0.024, kind: EntityKind::Drone, hp: 2, alive: true, hit_flash: 0 },
            Entity { x: 8.5, y: 11.5, vx: -0.024, vy: 0.0, kind: EntityKind::Drone, hp: 2, alive: true, hit_flash: 0 },
            Entity { x: 14.5, y: 10.5, vx: 0.0, vy: -0.026, kind: EntityKind::Drone, hp: 2, alive: true, hit_flash: 0 },
        ];
    }

    fn is_free(x: i32, y: i32) -> bool {
        let margin = ONE / 5;
        let checks = [
            (x - margin, y - margin),
            (x + margin, y - margin),
            (x - margin, y + margin),
            (x + margin, y + margin),
        ];
        for (cx, cy) in checks {
            let mx = fx_floor(cx);
            let my = fx_floor(cy);
            if mx < 0 || my < 0 || mx >= MAP_W as i32 || my >= MAP_H as i32 {
                return false;
            }
            if MAP[my as usize][mx as usize] != 0 {
                return false;
            }
        }
        true
    }

    fn try_move(&mut self, dx: i32, dy: i32) {
        let nx = self.pos_x + dx;
        if Self::is_free(nx, self.pos_y) {
            self.pos_x = nx;
        }
        let ny = self.pos_y + dy;
        if Self::is_free(self.pos_x, ny) {
            self.pos_y = ny;
        }
    }

    fn fire_blaster(&mut self) -> u8 {
        // Returns 1 = laser only, 2 = hit drone, 3 = destroyed drone
        if self.fire_cooldown > 0 {
            return 0;
        }
        self.fire_cooldown = 14;
        self.muzzle_flash = 5;

        let px = self.pos_x as f32 / 65536.0;
        let py = self.pos_y as f32 / 65536.0;
        let dx = self.dir_x as f32 / 65536.0;
        let dy = self.dir_y as f32 / 65536.0;

        // Ray-check hit against closest alive drone along center crosshair
        let mut best_idx: Option<usize> = None;
        let mut best_dist = 12.0f32;
        for (i, e) in self.entities.iter().enumerate() {
            if !e.alive || e.kind != EntityKind::Drone {
                continue;
            }
            let ex = e.x - px;
            let ey = e.y - py;
            let forward = ex * dx + ey * dy;
            if forward <= 0.25 || forward >= best_dist {
                continue;
            }
            let perp = (ex * dy - ey * dx).abs();
            if perp < 0.42 {
                // Verify no wall between player and drone
                let mut blocked = false;
                let steps = (forward * 4.0) as usize;
                for st in 1..steps {
                    let t = (st as f32) / (steps as f32);
                    let wx = (px + ex * t) as usize;
                    let wy = (py + ey * t) as usize;
                    if wx < MAP_W && wy < MAP_H && MAP[wy][wx] != 0 {
                        blocked = true;
                        break;
                    }
                }
                if !blocked {
                    best_dist = forward;
                    best_idx = Some(i);
                }
            }
        }

        if let Some(idx) = best_idx {
            let e = &mut self.entities[idx];
            e.hp -= 1;
            e.hit_flash = 8;
            if e.hp <= 0 {
                e.alive = false;
                self.drones_left = self.drones_left.saturating_sub(1);
                self.score += 250;
                return 3;
            }
            self.score += 50;
            return 2;
        }
        1
    }
}

static STATE: Mutex<RayState> = Mutex::new(RayState {
    pos_x: (1 << 16) + (ONE / 2),
    pos_y: (1 << 16) + (ONE / 2),
    angle: 32,
    dir_x: ONE,
    dir_y: 0,
    plane_x: 0,
    plane_y: FOV_Q16,
    k_fwd: false,
    k_back: false,
    k_strafe_l: false,
    k_strafe_r: false,
    k_turn_l: false,
    k_turn_r: false,
    k_sprint: false,
    show_map: true,
    fire_cooldown: 0,
    muzzle_flash: 0,
    score: 0,
    gems_left: 6,
    drones_left: 4,
    frame: 0,
    prev_mx: 400,
    prev_left: false,
    entities: [Entity {
        x: 0.0,
        y: 0.0,
        vx: 0.0,
        vy: 0.0,
        kind: EntityKind::Gem,
        hp: 1,
        alive: false,
        hit_flash: 0,
    }; 10],
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    cpu_interrupts::without_interrupts(|| {
        STATE.lock().reset();
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_event(event: KeyEvent) {
    let down = event.state == KeyState::Down;
    let mut fire_sfx = 0u8;
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        match event.code {
            KeyCode::Escape => {
                if down {
                    ACTIVE.store(false, Ordering::Relaxed);
                }
            }
            KeyCode::W | KeyCode::ArrowUp => s.k_fwd = down,
            KeyCode::S | KeyCode::ArrowDown => s.k_back = down,
            KeyCode::A => s.k_strafe_l = down,
            KeyCode::D => s.k_strafe_r = down,
            KeyCode::Q | KeyCode::ArrowLeft => s.k_turn_l = down,
            KeyCode::E | KeyCode::ArrowRight => s.k_turn_r = down,
            KeyCode::LShift | KeyCode::RShift => s.k_sprint = down,
            KeyCode::Spacebar => {
                if down {
                    fire_sfx = s.fire_blaster();
                }
            }
            KeyCode::M => {
                if down {
                    s.show_map = !s.show_map;
                }
            }
            KeyCode::R => {
                if down {
                    s.reset();
                }
            }
            _ => {}
        }
    });
    play_ray_sfx(fire_sfx);
}

fn play_ray_sfx(code: u8) {
    match code {
        1 => ac97::play_sfx(920, 260, 85, 2),
        2 => ac97::play_sfx(640, 320, 90, 1),
        3 => ac97::play_sfx(300, 55, 220, 3),
        4 => ac97::play_sfx(587, 1175, 110, 0),
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    let (mx, _my, btn) = mouse::state_hd();
    let left_down = (btn & 1) != 0;
    let mut sfx = 0u8;

    let snap = cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        s.frame = s.frame.wrapping_add(1);
        if s.fire_cooldown > 0 { s.fire_cooldown -= 1; }
        if s.muzzle_flash > 0 { s.muzzle_flash -= 1; }

        // Mouse look & left-click fire
        let dmx = mx - s.prev_mx;
        s.prev_mx = mx;
        if dmx != 0 {
            s.angle = ((s.angle as i32 + dmx * 2) & 1023) as u16;
            s.sync_vectors();
        }
        if left_down && !s.prev_left {
            sfx = s.fire_blaster();
        }
        s.prev_left = left_down;

        let move_spd = if s.k_sprint { 7200 } else { 4800 };
        let rot_spd: u16 = 13;

        if s.k_turn_l {
            s.angle = s.angle.wrapping_sub(rot_spd) & 1023;
            s.sync_vectors();
        }
        if s.k_turn_r {
            s.angle = s.angle.wrapping_add(rot_spd) & 1023;
            s.sync_vectors();
        }
        if s.k_fwd {
            let dx = fx_mul(s.dir_x, move_spd);
            let dy = fx_mul(s.dir_y, move_spd);
            s.try_move(dx, dy);
        }
        if s.k_back {
            let dx = -fx_mul(s.dir_x, move_spd);
            let dy = -fx_mul(s.dir_y, move_spd);
            s.try_move(dx, dy);
        }
        if s.k_strafe_r {
            let dx = fx_mul(-s.dir_y, move_spd);
            let dy = fx_mul(s.dir_x, move_spd);
            s.try_move(dx, dy);
        }
        if s.k_strafe_l {
            let dx = fx_mul(s.dir_y, move_spd);
            let dy = fx_mul(-s.dir_x, move_spd);
            s.try_move(dx, dy);
        }

        // Update entities (drone patrol + gem pickup)
        let px = s.pos_x as f32 / 65536.0;
        let py = s.pos_y as f32 / 65536.0;
        for i in 0..s.entities.len() {
            if !s.entities[i].alive {
                continue;
            }
            if s.entities[i].hit_flash > 0 {
                s.entities[i].hit_flash -= 1;
            }
            if s.entities[i].kind == EntityKind::Drone {
                let nx = s.entities[i].x + s.entities[i].vx;
                let ny = s.entities[i].y + s.entities[i].vy;
                let wx = nx as usize;
                let wy = ny as usize;
                if wx < MAP_W && wy < MAP_H && MAP[wy][wx] == 0 {
                    s.entities[i].x = nx;
                    s.entities[i].y = ny;
                } else {
                    s.entities[i].vx = -s.entities[i].vx;
                    s.entities[i].vy = -s.entities[i].vy;
                }
            } else {
                let dx = s.entities[i].x - px;
                let dy = s.entities[i].y - py;
                if dx * dx + dy * dy < 0.38 {
                    s.entities[i].alive = false;
                    s.gems_left = s.gems_left.saturating_sub(1);
                    s.score += 100;
                    sfx = 4;
                }
            }
        }

        *s
    });

    fb::with_fb(|f| render(&snap, f, fb_w, fb_h));

    if sfx != 0 {
        play_ray_sfx(sfx);
    }
}

#[inline]
fn sample_wall_tex(wall: u8, tx: usize, ty: usize, side: bool, dist_q16: i32) -> (u8, u8, u8) {
    let (mut r, mut g, mut b): (i32, i32, i32) = match wall {
        1 => {
            // Cyan tech panels with border seams & glowing circuit stripe
            let border = tx == 0 || ty == 0 || tx == 15 || ty == 15;
            let stripe = ty == 7 && (tx >= 3 && tx <= 12);
            if stripe { (110, 245, 255) } else if border { (24, 58, 76) } else { (44, 128, 158) }
        }
        2 => {
            // Classic Red Brick masonry
            let mortar = ty % 4 == 0 || ((tx + (ty / 4) * 4) % 8 == 0);
            if mortar { (74, 54, 52) } else if ((tx ^ ty) & 1) == 0 { (186, 62, 54) } else { (166, 52, 46) }
        }
        3 => {
            // Mossy Emerald stone blocks
            let seam = tx % 8 == 0 || ty % 8 == 0;
            let moss = ((tx * 7 + ty * 13) & 15) < 4;
            if seam { (28, 52, 36) } else if moss { (64, 184, 96) } else { (56, 114, 72) }
        }
        _ => {
            // Gold temple runes
            let frame = tx == 1 || tx == 14 || ty == 1 || ty == 14;
            let rune = (tx == 7 || tx == 8) && (ty >= 4 && ty <= 11);
            if rune { (255, 232, 112) } else if frame { (148, 108, 32) } else { (196, 148, 48) }
        }
    };

    if side {
        r = (r * 3) >> 2;
        g = (g * 3) >> 2;
        b = (b * 3) >> 2;
    }

    // Smooth distance fog (darkens gradually past 2 tiles)
    let fog = (256 - ((dist_q16 >> 12).clamp(0, 210))).clamp(46, 256);
    (((r * fog) >> 8) as u8, ((g * fog) >> 8) as u8, ((b * fog) >> 8) as u8)
}

fn render(s: &RayState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    if fb_w < 320 || fb_h < 200 {
        return;
    }
    let hud_top = 26usize;
    let hud_bot = 24usize;
    let view_y = hud_top;
    let view_h = fb_h.saturating_sub(hud_top + hud_bot);
    let half_h = view_h / 2;

    // Gradient ceiling & stone floor (fast horizontal bands)
    for y in 0..half_h {
        let t = (y * 100) / half_h.max(1);
        let r = (14 + t / 6) as u8;
        let g = (20 + t / 5) as u8;
        let b = (38 + t / 3) as u8;
        f.fill_rect(0, view_y + y, fb_w, 1, r, g, b);
    }
    for y in half_h..view_h {
        let t = ((y - half_h) * 100) / half_h.max(1);
        let v = (24 + (t * 42) / 100) as u8;
        f.fill_rect(0, view_y + y, fb_w, 1, v, v.saturating_add(4), v.saturating_add(10));
    }

    // Raycast columns (4px strips + stack z-buffer for blazing 60 FPS HD performance!)
    let step_x = 4usize;
    let cols = ((fb_w + step_x - 1) / step_x).min(512);
    let mut zbuf = [i32::MAX; 512];

    for ci in 0..cols {
        let x = ci * step_x;
        let cam_x = (((2 * x as i64) << 16) / fb_w as i64) as i32 - ONE;
        let ray_dx = s.dir_x + fx_mul(s.plane_x, cam_x);
        let ray_dy = s.dir_y + fx_mul(s.plane_y, cam_x);

        let mut map_x = fx_floor(s.pos_x);
        let mut map_y = fx_floor(s.pos_y);

        let delta_dx = if ray_dx == 0 {
            i32::MAX
        } else {
            (((1i64 << 32) / ray_dx.abs() as i64).min(i32::MAX as i64)) as i32
        };
        let delta_dy = if ray_dy == 0 {
            i32::MAX
        } else {
            (((1i64 << 32) / ray_dy.abs() as i64).min(i32::MAX as i64)) as i32
        };

        let (step_mx, mut side_dx) = if ray_dx < 0 {
            (-1, fx_mul(s.pos_x - (map_x << 16), delta_dx))
        } else {
            (1, fx_mul(((map_x + 1) << 16) - s.pos_x, delta_dx))
        };
        let (step_my, mut side_dy) = if ray_dy < 0 {
            (-1, fx_mul(s.pos_y - (map_y << 16), delta_dy))
        } else {
            (1, fx_mul(((map_y + 1) << 16) - s.pos_y, delta_dy))
        };

        let mut hit = 0u8;
        let mut side = false;
        for _ in 0..48 {
            if side_dx < side_dy {
                side_dx = side_dx.saturating_add(delta_dx);
                map_x += step_mx;
                side = false;
            } else {
                side_dy = side_dy.saturating_add(delta_dy);
                map_y += step_my;
                side = true;
            }
            if map_x < 0 || map_y < 0 || map_x >= MAP_W as i32 || map_y >= MAP_H as i32 {
                hit = 1;
                break;
            }
            let tile = MAP[map_y as usize][map_x as usize];
            if tile != 0 {
                hit = tile;
                break;
            }
        }

        let perp_dist = if !side {
            (side_dx - delta_dx).max(2048)
        } else {
            (side_dy - delta_dy).max(2048)
        };
        zbuf[ci] = perp_dist;

        let line_h = (((view_h as i64) << 16) / perp_dist as i64).min((view_h * 4) as i64) as usize;
        let draw_start = (view_h as isize / 2) - (line_h as isize / 2);
        let draw_end = (view_h as isize / 2) + (line_h as isize / 2);
        let y0 = draw_start.max(0) as usize;
        let y1 = draw_end.min(view_h as isize) as usize;

        // Wall horizontal texture coordinate (0..15)
        let wall_hit = if !side {
            s.pos_y + fx_mul(perp_dist, ray_dy)
        } else {
            s.pos_x + fx_mul(perp_dist, ray_dx)
        };
        let tx = (((wall_hit & 0xFFFF) * 16) >> 16).clamp(0, 15) as usize;

        // Draw textured vertical slice in 16 texel bands (fast & crisp!)
        let mut py = y0;
        while py < y1 {
            let rel = (py as isize - draw_start) as usize;
            let ty = ((rel * 16) / line_h.max(1)).min(15);
            let (r, g, b) = sample_wall_tex(hit, tx, ty, side, perp_dist);
            let seg_end = (draw_start + (((ty + 1) * line_h) / 16) as isize).clamp(py as isize + 1, y1 as isize) as usize;
            f.fill_rect(x, view_y + py, step_x.min(fb_w - x), seg_end - py, r, g, b);
            py = seg_end;
        }
    }

    // 3D Sprite rendering (Gems & Sentinel Drones) sorted back-to-front
    let px = s.pos_x as f32 / 65536.0;
    let py = s.pos_y as f32 / 65536.0;
    let dir_x = s.dir_x as f32 / 65536.0;
    let dir_y = s.dir_y as f32 / 65536.0;
    let plane_x = s.plane_x as f32 / 65536.0;
    let plane_y = s.plane_y as f32 / 65536.0;
    let det = plane_x * dir_y - dir_x * plane_y;
    if det.abs() < 0.001 {
        return;
    }
    let inv_det = 1.0 / det;

    let mut order: [(usize, f32); 10] = [(0, 0.0); 10];
    let mut n_vis = 0usize;
    for (i, e) in s.entities.iter().enumerate() {
        if !e.alive {
            continue;
        }
        let d2 = (e.x - px) * (e.x - px) + (e.y - py) * (e.y - py);
        order[n_vis] = (i, d2);
        n_vis += 1;
    }
    // Simple bubble sort back-to-front
    for i in 0..n_vis {
        for j in (i + 1)..n_vis {
            if order[j].1 > order[i].1 {
                order.swap(i, j);
            }
        }
    }

    let bob = if (s.frame / 8) % 2 == 0 { -3isize } else { 3isize };
    for k in 0..n_vis {
        let e = s.entities[order[k].0];
        let sx = e.x - px;
        let sy = e.y - py;
        let tx = inv_det * (dir_y * sx - dir_x * sy);
        let tz = inv_det * (-plane_y * sx + plane_x * sy);
        if tz <= 0.2 {
            continue;
        }
        let scr_x = ((fb_w as f32 / 2.0) * (1.0 + tx / tz)) as isize;
        let spr_h = (((view_h as f32 / tz) * if e.kind == EntityKind::Gem { 0.45 } else { 0.72 }) as isize)
            .clamp(2, (view_h * 3) as isize);
        let spr_w = spr_h;
        let top = (view_h as isize / 2) - spr_h / 2 + bob;
        let x0 = (scr_x - spr_w / 2).clamp(0, fb_w as isize) as usize;
        let x1 = (scr_x + spr_w / 2).clamp(0, fb_w as isize) as usize;
        let tz_q16 = (tz * 65536.0) as i32;

        for x in (x0..x1).step_by(step_x) {
            let ci = x / step_x;
            if ci >= cols || tz_q16 >= zbuf[ci] {
                continue;
            }
            let u = ((x as isize - (scr_x - spr_w / 2)) * 16) / spr_w.max(1);
            let y0 = top.clamp(0, view_h as isize) as usize;
            let y1 = (top + spr_h).clamp(0, view_h as isize) as usize;
            if y1 <= y0 {
                continue;
            }
            match e.kind {
                EntityKind::Gem => {
                    // Diamond crystal shape
                    let dist_u = (u - 8).abs();
                    let inset = ((dist_u as usize) * (y1 - y0)) / 16;
                    if y0 + inset < y1.saturating_sub(inset) {
                        let (r, g, b) = if dist_u < 3 { (165, 250, 255) } else { (34, 211, 238) };
                        f.fill_rect(x, view_y + y0 + inset, step_x, (y1 - y0).saturating_sub(inset * 2), r, g, b);
                    }
                }
                EntityKind::Drone => {
                    // Hovering red armored sentinel with glowing eye
                    let dist_u = (u - 8).abs();
                    if dist_u <= 6 {
                        let (r, g, b) = if e.hit_flash > 0 {
                            (255, 255, 255)
                        } else if dist_u <= 2 {
                            (255, 210, 60)
                        } else {
                            (220, 48, 62)
                        };
                        let h = y1 - y0;
                        let body_y = view_y + y0 + h / 6;
                        let body_h = (h * 2) / 3;
                        f.fill_rect(x, body_y, step_x, body_h.max(2), r, g, b);
                    }
                }
            }
        }
    }

    // Crosshair
    let cx = fb_w / 2;
    let cy = view_y + view_h / 2;
    f.fill_rect(cx.saturating_sub(8), cy, 17, 2, 120, 255, 200);
    f.fill_rect(cx, cy.saturating_sub(8), 2, 17, 120, 255, 200);

    // Plasma Blaster weapon at bottom center (with recoil & muzzle flash!)
    let recoil = (s.fire_cooldown as usize).min(10) * 2;
    let gx = fb_w / 2 - 22;
    let gy = view_y + view_h.saturating_sub(68) + recoil;
    if s.muzzle_flash > 0 {
        f.fill_rect(gx + 8, gy.saturating_sub(26), 28, 28, 96, 235, 255);
        f.fill_rect(gx + 14, gy.saturating_sub(20), 16, 16, 255, 255, 255);
    }
    f.fill_rect(gx + 10, gy, 24, 52, 58, 70, 92);
    f.fill_rect(gx + 16, gy + 4, 12, 32, 34, 211, 238);
    f.fill_rect(gx, gy + 30, 44, 38, 38, 46, 64);
    f.draw_rect_outline(gx, gy + 30, 44, 38, 96, 120, 156);

    // Minimap (top-left)
    if s.show_map {
        let cell = 7usize;
        let mx0 = 12usize;
        let my0 = view_y + 10;
        f.fill_rect(mx0 - 2, my0 - 2, MAP_W * cell + 4, MAP_H * cell + 4, 10, 14, 24);
        for y in 0..MAP_H {
            for x in 0..MAP_W {
                let c = match MAP[y][x] {
                    1 => (44, 148, 178),
                    2 => (186, 62, 54),
                    3 => (64, 168, 96),
                    4 => (196, 152, 48),
                    _ => (18, 24, 38),
                };
                f.fill_rect(mx0 + x * cell, my0 + y * cell, cell - 1, cell - 1, c.0, c.1, c.2);
            }
        }
        for e in &s.entities {
            if !e.alive { continue; }
            let ex = mx0 + (e.x * cell as f32) as usize;
            let ey = my0 + (e.y * cell as f32) as usize;
            let c = if e.kind == EntityKind::Gem { (56, 235, 255) } else { (255, 64, 76) };
            f.fill_rect(ex.saturating_sub(1), ey.saturating_sub(1), 3, 3, c.0, c.1, c.2);
        }
        let pmx = mx0 + ((px * cell as f32) as usize);
        let pmy = my0 + ((py * cell as f32) as usize);
        f.fill_rect(pmx.saturating_sub(2), pmy.saturating_sub(2), 5, 5, 255, 255, 110);
    }

    // Victory banner
    if s.gems_left == 0 && s.drones_left == 0 {
        let bw = 340usize;
        let bh = 88usize;
        let bx = (fb_w - bw) / 2;
        let by = view_y + 44;
        f.fill_rect(bx, by, bw, bh, 14, 24, 40);
        f.draw_rect_outline(bx, by, bw, bh, 74, 244, 160);
        f.draw_str_8x8(bx + 70, by + 18, "SECTEUR NETTOYE!", 74, 244, 160, 2);
        let sc = format!("Score: {}  |  R: Recommencer", s.score);
        f.draw_str_8x8(bx + 54, by + 56, &sc, 235, 245, 255, 1);
    }

    // Top HUD
    f.fill_rect(0, 0, fb_w, hud_top, 14, 20, 34);
    f.fill_rect(0, hud_top - 2, fb_w, 2, 56, 189, 248);
    let top_txt = format!(
        "ARNSRAY 3D HD 2.0  |  SCORE: {:05}  |  GEMMES: {}/6  |  DRONES: {}/4",
        s.score,
        6 - s.gems_left,
        4 - s.drones_left
    );
    f.draw_str_8x8(12, 9, &top_txt, 235, 245, 255, 1);

    // Bottom HUD
    let bot_y = fb_h - hud_bot;
    f.fill_rect(0, bot_y, fb_w, hud_bot, 14, 20, 34);
    f.draw_str_8x8(
        12,
        bot_y + 8,
        "WASD: Bouger/Strafe | Souris/Q-E: Tourner | Shift: Sprint | Clic/SPACE: Tirer | M: Carte | R: Reset | ESC: Quitter",
        145,
        175,
        205,
        1,
    );
}
