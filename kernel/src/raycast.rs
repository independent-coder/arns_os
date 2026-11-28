use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::vga_gfx::{self, FB_SIZE, HEIGHT, WIDTH};

const MAP_W: usize = 16;
const MAP_H: usize = 16;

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

// Palette Mode 13h :
// 0..16  : Dégradé sol/plafond
// 16..32 : Mur 1 (Cyan)
// 32..48 : Mur 2 (Rouge)
// 48..64 : Mur 3 (Vert)
// 64..80 : Mur 4 (Or)
const COL_MAP_BG: u8 = 80;
const COL_MAP_WALL: u8 = 81;
const COL_MAP_PLAYER: u8 = 82;
const COL_TEXT: u8 = 83;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Petits helpers f32 100% no_std
#[inline]
fn fabs(x: f32) -> f32 {
    if x < 0.0 { -x } else { x }
}

#[inline]
fn ffloor(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}

#[inline]
fn fsin(mut x: f32) -> f32 {
    const PI: f32 = 3.14159265;
    const TWO_PI: f32 = 6.28318530;
    while x > PI {
        x -= TWO_PI;
    }
    while x < -PI {
        x += TWO_PI;
    }
    let x2 = x * x;
    x * (1.0 - x2 * (1.0 / 6.0 - x2 * (1.0 / 120.0 - x2 / 5040.0)))
}

#[inline]
fn fcos(x: f32) -> f32 {
    fsin(x + 1.57079632)
}

struct RayState {
    pos_x: f32,
    pos_y: f32,
    dir_x: f32,
    dir_y: f32,
    plane_x: f32,
    plane_y: f32,
    k_up: bool,
    k_down: bool,
    k_left: bool,
    k_right: bool,
    show_map: bool,
}

impl RayState {
    fn reset(&mut self) {
        self.pos_x = 1.5;
        self.pos_y = 1.5;
        self.dir_x = 1.0;
        self.dir_y = 0.0;
        self.plane_x = 0.0;
        self.plane_y = 0.66;
        self.k_up = false;
        self.k_down = false;
        self.k_left = false;
        self.k_right = false;
        self.show_map = true;
    }

    fn is_wall(x: f32, y: f32) -> bool {
        let mx = ffloor(x);
        let my = ffloor(y);
        if mx < 0 || my < 0 || mx >= MAP_W as i32 || my >= MAP_H as i32 {
            return true;
        }
        MAP[my as usize][mx as usize] != 0
    }

    fn rotate(&mut self, angle: f32) {
        let c = fcos(angle);
        let s = fsin(angle);
        let old_dx = self.dir_x;
        self.dir_x = self.dir_x * c - self.dir_y * s;
        self.dir_y = old_dx * s + self.dir_y * c;
        let old_px = self.plane_x;
        self.plane_x = self.plane_x * c - self.plane_y * s;
        self.plane_y = old_px * s + self.plane_y * c;
    }
}

static STATE: Mutex<RayState> = Mutex::new(RayState {
    pos_x: 1.5,
    pos_y: 1.5,
    dir_x: 1.0,
    dir_y: 0.0,
    plane_x: 0.0,
    plane_y: 0.66,
    k_up: false,
    k_down: false,
    k_left: false,
    k_right: false,
    show_map: true,
});

fn load_palette() {
    // 0..16 : sol/plafond avec brouillard
    for i in 0..16u8 {
        let v = i * 2;
        vga_gfx::set_palette_color(i, v / 2, v / 2, v);
    }

    // 4 couleurs de murs x 16 niveaux de luminosité (0 = sombre/loin, 15 = clair/proche)
    let bases: [(u8, u8, u8); 4] = [
        (16, 56, 63), // 1: Cyan
        (63, 18, 16), // 2: Rouge
        (18, 60, 26), // 3: Vert
        (63, 48, 14), // 4: Or
    ];

    for (w, &(br, bg, bb)) in bases.iter().enumerate() {
        let base_idx = 16 + (w as u8) * 16;
        for shade in 0..16u8 {
            let k = (shade as u16) + 2; // garde un minimum visible
            let r = ((br as u16 * k) / 17).min(63) as u8;
            let g = ((bg as u16 * k) / 17).min(63) as u8;
            let b = ((bb as u16 * k) / 17).min(63) as u8;
            vga_gfx::set_palette_color(base_idx + shade, r, g, b);
        }
    }

    vga_gfx::set_palette_color(COL_MAP_BG, 4, 6, 10);
    vga_gfx::set_palette_color(COL_MAP_WALL, 26, 34, 44);
    vga_gfx::set_palette_color(COL_MAP_PLAYER, 63, 60, 12);
    vga_gfx::set_palette_color(COL_TEXT, 63, 63, 63);
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_gfx::enter_mode_13h();
    load_palette();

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
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();

        const MOVE_SPEED: f32 = 0.065;
        const ROT_SPEED: f32 = 0.055;
        const MARGIN: f32 = 0.22;

        if s.k_left {
            s.rotate(-ROT_SPEED);
        }
        if s.k_right {
            s.rotate(ROT_SPEED);
        }

        let mut step = 0.0f32;
        if s.k_up {
            step += MOVE_SPEED;
        }
        if s.k_down {
            step -= MOVE_SPEED;
        }

        if step != 0.0 {
            let nx = s.pos_x + s.dir_x * step;
            let ny = s.pos_y + s.dir_y * step;
            let mx = if s.dir_x * step > 0.0 { MARGIN } else { -MARGIN };
            let my = if s.dir_y * step > 0.0 { MARGIN } else { -MARGIN };

            if !RayState::is_wall(nx + mx, s.pos_y) {
                s.pos_x = nx;
            }
            if !RayState::is_wall(s.pos_x, ny + my) {
                s.pos_y = ny;
            }
        }

        vga_gfx::with_backbuffer(|buf| render(&s, buf));
    });

    vga_gfx::present();
}

fn render(s: &RayState, buf: &mut [u8; FB_SIZE]) {
    let half_h = HEIGHT / 2;

    // 1. Plafond & sol avec dégradé de profondeur
    for y in 0..half_h {
        let col = ((half_h - y) * 10 / half_h) as u8;
        let top_row = y * WIDTH;
        let bot_row = (HEIGHT - 1 - y) * WIDTH;
        buf[top_row..top_row + WIDTH].fill(col / 2);
        buf[bot_row..bot_row + WIDTH].fill(col);
    }

    // 2. Raycasting colonne par colonne (320 rayons)
    for x in 0..WIDTH {
        let camera_x = 2.0 * (x as f32) / (WIDTH as f32) - 1.0;
        let ray_dir_x = s.dir_x + s.plane_x * camera_x;
        let ray_dir_y = s.dir_y + s.plane_y * camera_x;

        let mut map_x = ffloor(s.pos_x);
        let mut map_y = ffloor(s.pos_y);

        let delta_dist_x = if ray_dir_x == 0.0 { 1e30 } else { fabs(1.0 / ray_dir_x) };
        let delta_dist_y = if ray_dir_y == 0.0 { 1e30 } else { fabs(1.0 / ray_dir_y) };

        let (step_x, mut side_dist_x) = if ray_dir_x < 0.0 {
            (-1, (s.pos_x - map_x as f32) * delta_dist_x)
        } else {
            (1, (map_x as f32 + 1.0 - s.pos_x) * delta_dist_x)
        };

        let (step_y, mut side_dist_y) = if ray_dir_y < 0.0 {
            (-1, (s.pos_y - map_y as f32) * delta_dist_y)
        } else {
            (1, (map_y as f32 + 1.0 - s.pos_y) * delta_dist_y)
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

        if hit == 0 {
            continue;
        }

        let perp_dist = if side == 0 {
            side_dist_x - delta_dist_x
        } else {
            side_dist_y - delta_dist_y
        }
        .max(0.05);

        let line_h = (HEIGHT as f32 / perp_dist) as isize;
        let draw_start = (-line_h / 2 + half_h as isize).max(0) as usize;
        let draw_end = (line_h / 2 + half_h as isize).min((HEIGHT - 1) as isize) as usize;

        // Calcul de la teinte selon la distance + face touchée
        let mut shade = (15.0 - perp_dist * 1.4) as i32;
        if side == 1 {
            shade -= 3;
        }
        let shade = shade.clamp(0, 15) as u8;
        let wall_base = 16 + ((hit - 1) & 3) * 16;
        let color = wall_base + shade;

        for y in draw_start..=draw_end {
            buf[y * WIDTH + x] = color;
        }
    }

    // 3. Minimap (en haut à gauche)
    if s.show_map {
        let scale = 3isize;
        let ox = 6isize;
        let oy = 6isize;
        vga_gfx::fill_rect(
            buf,
            ox - 1,
            oy - 1,
            MAP_W as isize * scale + 2,
            MAP_H as isize * scale + 2,
            COL_MAP_BG,
        );
        for my in 0..MAP_H {
            for mx in 0..MAP_W {
                if MAP[my][mx] != 0 {
                    vga_gfx::fill_rect(
                        buf,
                        ox + mx as isize * scale,
                        oy + my as isize * scale,
                        scale,
                        scale,
                        COL_MAP_WALL,
                    );
                }
            }
        }
        let px = ox + (s.pos_x * scale as f32) as isize;
        let py = oy + (s.pos_y * scale as f32) as isize;
        vga_gfx::fill_rect(buf, px - 1, py - 1, 3, 3, COL_MAP_PLAYER);
        vga_gfx::draw_line(
            buf,
            px,
            py,
            px + (s.dir_x * 6.0) as isize,
            py + (s.dir_y * 6.0) as isize,
            COL_TEXT,
        );
    }

    // 4. Petit rappel des touches en bas
    vga_gfx::draw_str_8x8(buf, 36, 189, "WASD:MOVE  M:MAP  Q:EXIT", COL_TEXT);
}