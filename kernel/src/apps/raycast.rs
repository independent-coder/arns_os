use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};

const MAP_W: usize = 16;
const MAP_H: usize = 16;

// Q16.16 fixed-point constants
const ONE: i32 = 1 << 16; // 65536
const FOV_Q16: i32 = 43254; // 0.66 * 65536

// Quarter-wave sine table in Q16.16: round(65536 * sin(i * pi / 128)) for i in 0..=64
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

/// Sine in Q16.16 for angle in 0..1024 (full circle = 1024), linearly interpolated.
#[inline]
fn sin_q16(angle: u16) -> i32 {
    let a = (angle & 1023) as usize;
    let quad = a >> 8; // 0..3
    let pos = a & 255; // 0..255
    let idx = pos >> 2; // 0..63
    let frac = (pos & 3) as i32; // 0..3
    let val = match quad {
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
    };
    val
}

#[inline]
fn cos_q16(angle: u16) -> i32 {
    sin_q16(angle.wrapping_add(256))
}

// 0 = vide, 1 = Cyan, 2 = Rouge, 3 = Vert, 4 = Or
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

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct RayState {
    pos_x: i32,   // Q16.16
    pos_y: i32,   // Q16.16
    angle: u16,   // 0..1024
    dir_x: i32,   // Q16.16
    dir_y: i32,   // Q16.16
    plane_x: i32, // Q16.16
    plane_y: i32, // Q16.16
    k_up: bool,
    k_down: bool,
    k_left: bool,
    k_right: bool,
    show_map: bool,
}

impl RayState {
    fn sync_vectors(&mut self) {
        self.dir_x = cos_q16(self.angle);
        self.dir_y = sin_q16(self.angle);
        self.plane_x = -fx_mul(self.dir_y, FOV_Q16);
        self.plane_y = fx_mul(self.dir_x, FOV_Q16);
    }

    fn reset(&mut self) {
        self.pos_x = ONE + (ONE / 2); // 1.5
        self.pos_y = ONE + (ONE / 2); // 1.5
        self.angle = 0;
        self.sync_vectors();
        self.k_up = false;
        self.k_down = false;
        self.k_left = false;
        self.k_right = false;
        self.show_map = true;
    }

    fn is_wall(x: i32, y: i32) -> bool {
        let mx = fx_floor(x);
        let my = fx_floor(y);
        if mx < 0 || my < 0 || mx >= MAP_W as i32 || my >= MAP_H as i32 {
            return true;
        }
        MAP[my as usize][mx as usize] != 0
    }

    fn rotate(&mut self, delta: i16) {
        self.angle = ((self.angle as i32 + delta as i32) & 1023) as u16;
        self.sync_vectors();
    }
}

static STATE: Mutex<RayState> = Mutex::new(RayState {
    pos_x: ONE + (ONE / 2),
    pos_y: ONE + (ONE / 2),
    angle: 0,
    dir_x: ONE,
    dir_y: 0,
    plane_x: 0,
    plane_y: FOV_Q16,
    k_up: false,
    k_down: false,
    k_left: false,
    k_right: false,
    show_map: true,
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

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
}

pub fn handle_event(event: KeyEvent) {
    let mut should_stop = false;
    let down = event.state == KeyState::Down;

    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        match event.code {
            KeyCode::Q | KeyCode::Escape if down => should_stop = true,
            KeyCode::M if down => s.show_map = !s.show_map,
            KeyCode::W | KeyCode::ArrowUp => s.k_up = down,
            KeyCode::S | KeyCode::ArrowDown => s.k_down = down,
            KeyCode::A | KeyCode::ArrowLeft => s.k_left = down,
            KeyCode::D | KeyCode::ArrowRight => s.k_right = down,
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

pub fn update() {
    let (fb_w, fb_h) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();

        const MOVE_SPEED: i32 = 4260; // 0.065 * 65536
        const ROT_SPEED: i16 = 9;     // ~0.055 rad in 0..1024 units
        const MARGIN: i32 = 14418;    // 0.22 * 65536

        if s.k_left {
            s.rotate(-ROT_SPEED);
        }
        if s.k_right {
            s.rotate(ROT_SPEED);
        }

        let mut step = 0i32;
        if s.k_up {
            step += MOVE_SPEED;
        }
        if s.k_down {
            step -= MOVE_SPEED;
        }

        if step != 0 {
            let dx = fx_mul(s.dir_x, step);
            let dy = fx_mul(s.dir_y, step);
            let nx = s.pos_x + dx;
            let ny = s.pos_y + dy;
            let mx = if dx > 0 { MARGIN } else { -MARGIN };
            let my = if dy > 0 { MARGIN } else { -MARGIN };

            if !RayState::is_wall(nx + mx, s.pos_y) {
                s.pos_x = nx;
            }
            if !RayState::is_wall(s.pos_x, ny + my) {
                s.pos_y = ny;
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h));
    });
}

#[inline]
fn wall_rgb(hit: u8, shade: u8) -> (u8, u8, u8) {
    let f = shade as u16; // 0..=15
    match (hit.saturating_sub(1)) & 3 {
        0 => ((f * 4) as u8, (40 + f * 14) as u8, (60 + f * 13) as u8),
        1 => ((60 + f * 13) as u8, (16 + f * 4) as u8, (16 + f * 4) as u8),
        2 => ((16 + f * 5) as u8, (50 + f * 13) as u8, (20 + f * 5) as u8),
        _ => ((60 + f * 13) as u8, (48 + f * 12) as u8, (10 + f * 3) as u8),
    }
}

fn render(s: &RayState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let half_h = fb_h / 2;

    // 1. Ceiling & floor gradient (native HD)
    let bands = 16usize;
    let band_h = (half_h / bands).max(1);
    for b in 0..bands {
        let y_top = b * band_h;
        let y_bot = fb_h.saturating_sub((b + 1) * band_h);
        let h = if b + 1 == bands { half_h.saturating_sub(y_top) } else { band_h };
        let c = ((bands - b) * 140 / bands) as u8;
        f.fill_rect(0, y_top, fb_w, h, c / 5, c / 4, c / 2);
        f.fill_rect(0, y_bot, fb_w, h, c / 3, c / 3, c / 2);
    }

    // 2. Raycasting in pure Q16.16 fixed-point (2px columns -> 640 rays in 720p)
    let col_w = 2usize;
    let fb_w_i64 = fb_w as i64;
    let fb_h_q16 = (fb_h as i64) << 16;
    let start_map_x = fx_floor(s.pos_x);
    let start_map_y = fx_floor(s.pos_y);
    let frac_x_neg = (s.pos_x - (start_map_x << 16)) as i64;
    let frac_x_pos = (((start_map_x + 1) << 16) - s.pos_x) as i64;
    let frac_y_neg = (s.pos_y - (start_map_y << 16)) as i64;
    let frac_y_pos = (((start_map_y + 1) << 16) - s.pos_y) as i64;

    let mut x = 0usize;
    while x < fb_w {
        let camera_x = ((((x as i64) * 2) << 16) / fb_w_i64) as i32 - ONE;
        let ray_dir_x = s.dir_x + fx_mul(s.plane_x, camera_x);
        let ray_dir_y = s.dir_y + fx_mul(s.plane_y, camera_x);

        let mut map_x = start_map_x;
        let mut map_y = start_map_y;

        let delta_dist_x: i64 = if ray_dir_x == 0 {
            1i64 << 30
        } else {
            (1i64 << 32) / (ray_dir_x.abs() as i64)
        };
        let delta_dist_y: i64 = if ray_dir_y == 0 {
            1i64 << 30
        } else {
            (1i64 << 32) / (ray_dir_y.abs() as i64)
        };

        let (step_x, mut side_dist_x) = if ray_dir_x < 0 {
            (-1, (frac_x_neg * delta_dist_x) >> 16)
        } else {
            (1, (frac_x_pos * delta_dist_x) >> 16)
        };

        let (step_y, mut side_dist_y) = if ray_dir_y < 0 {
            (-1, (frac_y_neg * delta_dist_y) >> 16)
        } else {
            (1, (frac_y_pos * delta_dist_y) >> 16)
        };

        let mut hit = 0u8;
        let mut side = 0u8;

        for _ in 0..48 {
            if side_dist_x < side_dist_y {
                side_dist_x += delta_dist_x;
                map_x += step_x;
                side = 0;
            } else {
                side_dist_y += delta_dist_y;
                map_y += step_y;
                side = 1;
            }

            if map_x < 0 || map_y < 0 || map_x >= MAP_W as i32 || map_y >= MAP_H as i32 {
                hit = 1;
                break;
            }
            let cell = MAP[map_y as usize][map_x as usize];
            if cell != 0 {
                hit = cell;
                break;
            }
        }

        if hit != 0 {
            let perp_dist = if side == 0 {
                side_dist_x - delta_dist_x
            } else {
                side_dist_y - delta_dist_y
            }
            .max(3277); // 0.05 in Q16.16

            let line_h = (fb_h_q16 / perp_dist) as isize;
            let draw_start = (-line_h / 2 + half_h as isize).max(0) as usize;
            let draw_end = (line_h / 2 + half_h as isize).min((fb_h - 1) as isize) as usize;

            // 1.3 in Q16.16 = 85197
            let mut shade = 15 - ((perp_dist * 85197) >> 32) as i32;
            if side == 1 {
                shade -= 3;
            }
            let (r, g, b) = wall_rgb(hit, shade.clamp(0, 15) as u8);
            f.fill_rect(x, draw_start, col_w, draw_end.saturating_sub(draw_start) + 1, r, g, b);
        }
        x += col_w;
    }

    // 3. HD Minimap (top-left)
    if s.show_map {
        let scale = 8usize;
        let ox = 12usize;
        let oy = 12usize;
        f.fill_rect(ox - 2, oy - 2, MAP_W * scale + 4, MAP_H * scale + 4, 14, 18, 28);
        f.draw_rect_outline(ox - 2, oy - 2, MAP_W * scale + 4, MAP_H * scale + 4, 70, 110, 160);
        for my in 0..MAP_H {
            for mx in 0..MAP_W {
                if MAP[my][mx] != 0 {
                    let (r, g, b) = wall_rgb(MAP[my][mx], 12);
                    f.fill_rect(ox + mx * scale, oy + my * scale, scale - 1, scale - 1, r, g, b);
                }
            }
        }
        let px = ox + ((s.pos_x as i64 * scale as i64) >> 16) as usize;
        let py = oy + ((s.pos_y as i64 * scale as i64) >> 16) as usize;
        f.fill_rect(px.saturating_sub(2), py.saturating_sub(2), 5, 5, 255, 255, 255);
    }

    // 4. HD Bottom HUD + FPS
    let hud = "WASD/ARROWS: MOVE  |  M: MINIMAP  |  Q/ESC: EXIT";
    let hx = fb_w.saturating_sub(hud.len() * 8) / 2;
    f.fill_rect(0, fb_h - 22, fb_w, 22, 12, 16, 26);
    f.draw_str_8x8(hx, fb_h - 15, hud, 220, 235, 255, 1);
    fb::tick_and_draw_fps(f);
}
