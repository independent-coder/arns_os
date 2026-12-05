use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{ac97, interrupts, mouse, ramfs};

const HUD_H: usize = 32;
const ROWS: usize = 7;
const COLS: usize = 12;
const HI_FILE: &str = "breakout.hi";

static ACTIVE: AtomicBool = AtomicBool::new(false);

const ROW_COLORS: [(u8, u8, u8); ROWS] = [
    (244, 63, 94),  // Rose
    (251, 146, 60), // Orange
    (250, 204, 21), // Gold
    (74, 222, 128), // Emerald
    (56, 189, 248), // Sky
    (129, 140, 248),// Indigo
    (192, 132, 252),// Purple
];

#[derive(Clone, Copy)]
struct Ball {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    trail: [(f32, f32); 6],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PowerKind {
    Wide,
    MultiBall,
    Fireball,
    ExtraLife,
    Slow,
}

impl PowerKind {
    fn tag(self) -> (&'static str, (u8, u8, u8)) {
        match self {
            PowerKind::Wide => ("W", (56, 189, 248)),
            PowerKind::MultiBall => ("M", (192, 132, 252)),
            PowerKind::Fireball => ("F", (251, 113, 36)),
            PowerKind::ExtraLife => ("+", (74, 222, 128)),
            PowerKind::Slow => ("S", (250, 204, 21)),
        }
    }
}

#[derive(Clone, Copy)]
struct PowerUp {
    x: f32,
    y: f32,
    kind: PowerKind,
}

#[derive(Clone, Copy)]
struct Particle {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    r: u8,
    g: u8,
    b: u8,
    life: u8,
}

struct BreakoutState {
    // 0 = empty, 1 = normal, 2 = armored (2 HP), 3 = unbreakable bumper
    bricks: [[u8; COLS]; ROWS],
    paddle_x: f32,
    balls: Vec<Ball>,
    powerups: Vec<PowerUp>,
    particles: Vec<Particle>,
    launched: bool,
    score: u32,
    best: u32,
    combo: u32,
    lives: u8,
    level: u32,
    wide_timer: u16,
    fire_timer: u16,
    slow_timer: u16,
    paused: bool,
    game_over: bool,
    k_left: bool,
    k_right: bool,
    prev_mouse_x: i32,
    prev_left: bool,
    rng: u64,
}

impl BreakoutState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0xB4EA_C0DE_517C_9911;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn load_hi(&mut self) {
        if let Some(bytes) = ramfs::read(HI_FILE) {
            if let Ok(s) = core::str::from_utf8(&bytes) {
                if let Ok(v) = s.trim().parse::<u32>() {
                    self.best = self.best.max(v);
                }
            }
        }
    }

    fn save_hi(&self) {
        let txt = format!("{}\n", self.best);
        ramfs::write_nosync(HI_FILE, txt.into_bytes());
    }

    fn paddle_half_w(&self) -> f32 {
        if self.wide_timer > 0 { 0.115 } else { 0.075 }
    }

    fn load_stage(&mut self) {
        self.bricks = [[0; COLS]; ROWS];
        let stage = (self.level.saturating_sub(1)) % 5;
        for r in 0..ROWS {
            for c in 0..COLS {
                self.bricks[r][c] = match stage {
                    0 => {
                        if r == 0 { 2 } else if r < 6 { 1 } else { 0 }
                    }
                    1 => {
                        // Fortress with armored outer wall
                        if r == 0 || c == 0 || c == COLS - 1 {
                            2
                        } else if r == 5 && (c == 3 || c == 8) {
                            3
                        } else if r < 6 {
                            1
                        } else {
                            0
                        }
                    }
                    2 => {
                        // Pyramid
                        let dist = (c as isize * 2 - (COLS as isize - 1)).unsigned_abs();
                        if dist <= r * 2 + 1 {
                            if r == ROWS - 1 { 2 } else { 1 }
                        } else {
                            0
                        }
                    }
                    3 => {
                        // Checkerboard
                        if (r + c) % 2 == 0 {
                            if r < 2 { 2 } else { 1 }
                        } else {
                            0
                        }
                    }
                    _ => {
                        // Diamond Core
                        let dr = (r as isize - 3).abs();
                        let dc = ((c as isize * 2 - 11).abs()) / 2;
                        if dr + dc <= 4 {
                            if dr + dc == 4 { 2 } else if dr == 0 && (dc == 2) { 3 } else { 1 }
                        } else {
                            0
                        }
                    }
                };
            }
        }
    }

    fn reset_ball(&mut self) {
        self.launched = false;
        self.combo = 0;
        self.balls.clear();
        let spd = 0.0092 + (self.level.saturating_sub(1) as f32) * 0.0012;
        let bx = self.paddle_x;
        let by = 0.865;
        self.balls.push(Ball {
            x: bx,
            y: by,
            vx: spd * 0.72,
            vy: -spd,
            trail: [(bx, by); 6],
        });
    }

    fn reset_game(&mut self) {
        self.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xB4EA_0084;
        self.paddle_x = 0.5;
        self.score = 0;
        self.combo = 0;
        self.lives = 3;
        self.level = 1;
        self.wide_timer = 0;
        self.fire_timer = 0;
        self.slow_timer = 0;
        self.paused = false;
        self.game_over = false;
        self.k_left = false;
        self.k_right = false;
        self.powerups.clear();
        self.particles.clear();
        self.prev_mouse_x = mouse::state_hd().0;
        self.prev_left = (mouse::state_hd().2 & 1) != 0;
        self.load_stage();
        self.reset_ball();
    }

    fn breakable_left(&self) -> usize {
        let mut n = 0;
        for r in 0..ROWS {
            for c in 0..COLS {
                if self.bricks[r][c] == 1 || self.bricks[r][c] == 2 {
                    n += 1;
                }
            }
        }
        n
    }

    fn spawn_particles(&mut self, x: f32, y: f32, r: u8, g: u8, b: u8, count: usize) {
        for _ in 0..count {
            let rx = ((self.next_rand() & 0xFF) as i32 - 128) as f32 * 0.00012;
            let ry = (((self.next_rand() >> 8) & 0xFF) as i32 - 128) as f32 * 0.00014;
            let life = 14 + (self.next_rand() % 16) as u8;
            self.particles.push(Particle {
                x,
                y,
                vx: rx,
                vy: ry,
                r,
                g,
                b,
                life,
            });
        }
    }

    fn maybe_spawn_powerup(&mut self, x: f32, y: f32) {
        if self.powerups.len() >= 4 || (self.next_rand() % 100) >= 22 {
            return;
        }
        let kind = match self.next_rand() % 5 {
            0 => PowerKind::Wide,
            1 => PowerKind::MultiBall,
            2 => PowerKind::Fireball,
            3 => PowerKind::Slow,
            _ => PowerKind::ExtraLife,
        };
        self.powerups.push(PowerUp { x, y, kind });
    }
}

static STATE: Mutex<BreakoutState> = Mutex::new(BreakoutState {
    bricks: [[0; COLS]; ROWS],
    paddle_x: 0.5,
    balls: Vec::new(),
    powerups: Vec::new(),
    particles: Vec::new(),
    launched: false,
    score: 0,
    best: 0,
    combo: 0,
    lives: 3,
    level: 1,
    wide_timer: 0,
    fire_timer: 0,
    slow_timer: 0,
    paused: false,
    game_over: false,
    k_left: false,
    k_right: false,
    prev_mouse_x: 400,
    prev_left: false,
    rng: 0x1234_5678,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    {
        let mut s = STATE.lock();
        s.load_hi();
        s.reset_game();
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    match key {
        DecodedKey::Unicode('\x1b' | 'q' | 'Q') | DecodedKey::RawKey(KeyCode::Escape) => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('a' | 'A') | DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            s.k_left = true;
            s.k_right = false;
        }
        DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::ArrowRight) => {
            s.k_right = true;
            s.k_left = false;
        }
        DecodedKey::Unicode('p' | 'P') => {
            if !s.game_over {
                s.paused = !s.paused;
            }
        }
        DecodedKey::Unicode(' ') => {
            if s.game_over {
                s.reset_game();
            } else if s.paused {
                s.paused = false;
            } else {
                s.launched = true;
            }
        }
        DecodedKey::Unicode('r' | 'R') => {
            s.reset_game();
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    let (mx, my, btn) = mouse::state_hd();
    let left_down = (btn & 1) != 0;

    let mut sfx_evt: Option<(u32, u32, u32, u8)> = None;

    {
        let mut s = STATE.lock();
        let clicked = left_down && !s.prev_left;
        s.prev_left = left_down;

        if mx != s.prev_mouse_x && fb_w > 0 {
            s.paddle_x = (mx as f32 / fb_w as f32).clamp(0.06, 0.94);
            s.prev_mouse_x = mx;
            s.k_left = false;
            s.k_right = false;
        } else {
            if s.k_left {
                s.paddle_x = (s.paddle_x - 0.022).max(0.06);
                s.k_left = false;
            }
            if s.k_right {
                s.paddle_x = (s.paddle_x + 0.022).min(0.94);
                s.k_right = false;
            }
        }

        if clicked {
            if s.game_over {
                s.reset_game();
            } else if !s.paused {
                s.launched = true;
            }
        }

        // Particles always animate
        let mut pi = 0;
        while pi < s.particles.len() {
            let p = &mut s.particles[pi];
            p.x += p.vx;
            p.y += p.vy;
            p.vy += 0.00025;
            if p.life <= 1 {
                s.particles.swap_remove(pi);
            } else {
                p.life -= 1;
                pi += 1;
            }
        }

        if !s.game_over && !s.paused {
            if s.wide_timer > 0 { s.wide_timer -= 1; }
            if s.fire_timer > 0 { s.fire_timer -= 1; }
            if s.slow_timer > 0 { s.slow_timer -= 1; }

            let half_pw = s.paddle_half_w();
            let paddle_y = 0.905f32;
            let speed_scale = if s.slow_timer > 0 { 0.65 } else { 1.0 };

            if !s.launched {
                let px_cur = s.paddle_x;
                if let Some(b) = s.balls.first_mut() {
                    b.x = px_cur;
                    b.y = paddle_y - 0.032;
                    for t in &mut b.trail {
                        *t = (b.x, b.y);
                    }
                }
            } else {
                // Step falling powerups
                let mut ui = 0;
                while ui < s.powerups.len() {
                    s.powerups[ui].y += 0.0065;
                    let pu = s.powerups[ui];
                    if pu.y >= paddle_y - 0.025
                        && pu.y <= paddle_y + 0.03
                        && (pu.x - s.paddle_x).abs() <= half_pw + 0.025
                    {
                        s.powerups.swap_remove(ui);
                        sfx_evt = Some((520, 1040, 120, 2));
                        match pu.kind {
                            PowerKind::Wide => s.wide_timer = 540,
                            PowerKind::Fireball => s.fire_timer = 420,
                            PowerKind::Slow => s.slow_timer = 420,
                            PowerKind::ExtraLife => s.lives = (s.lives + 1).min(5),
                            PowerKind::MultiBall => {
                                if let Some(src) = s.balls.first().copied() {
                                    for sign in [-1.0f32, 1.0f32] {
                                        if s.balls.len() < 5 {
                                            s.balls.push(Ball {
                                                x: src.x,
                                                y: src.y,
                                                vx: (src.vx + sign * 0.004).clamp(-0.014, 0.014),
                                                vy: -src.vy.abs().max(0.008),
                                                trail: src.trail,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                    } else if pu.y > 1.04 {
                        s.powerups.swap_remove(ui);
                    } else {
                        ui += 1;
                    }
                }

                // Step all balls
                let fire_on = s.fire_timer > 0;
                let top_margin = 0.11f32;
                let brick_h = 0.044f32;
                let brick_w = 1.0 / COLS as f32;

                let mut bi = 0;
                while bi < s.balls.len() {
                    let mut b = s.balls[bi];
                    for ti in (1..b.trail.len()).rev() {
                        b.trail[ti] = b.trail[ti - 1];
                    }
                    b.trail[0] = (b.x, b.y);
                    b.x += b.vx * speed_scale;
                    b.y += b.vy * speed_scale;

                    // Wall bounces
                    if b.x < 0.015 {
                        b.x = 0.015;
                        b.vx = b.vx.abs();
                        sfx_evt = Some((320, 280, 35, 1));
                    } else if b.x > 0.985 {
                        b.x = 0.985;
                        b.vx = -b.vx.abs();
                        sfx_evt = Some((320, 280, 35, 1));
                    }
                    if b.y < 0.025 {
                        b.y = 0.025;
                        b.vy = b.vy.abs();
                        sfx_evt = Some((360, 320, 35, 1));
                    }

                    // Paddle bounce
                    if b.vy > 0.0
                        && b.y >= paddle_y - 0.022
                        && b.y <= paddle_y + 0.024
                        && (b.x - s.paddle_x).abs() <= half_pw + 0.016
                    {
                        b.y = paddle_y - 0.022;
                        b.vy = -b.vy.abs();
                        let offset = ((b.x - s.paddle_x) / half_pw).clamp(-1.0, 1.0);
                        b.vx = offset * 0.0145;
                        s.combo = 0;
                        sfx_evt = Some((260, 390, 45, 0));
                    }

                    // Brick collision
                    if b.y >= top_margin && b.y <= top_margin + ROWS as f32 * brick_h {
                        let r = ((b.y - top_margin) / brick_h) as usize;
                        let c = (b.x / brick_w) as usize;
                        if r < ROWS && c < COLS && s.bricks[r][c] > 0 {
                            let kind = s.bricks[r][c];
                            if kind == 3 && !fire_on {
                                // Unbreakable bumper
                                b.vy = -b.vy;
                                sfx_evt = Some((200, 180, 40, 1));
                            } else {
                                if fire_on || kind == 1 {
                                    s.bricks[r][c] = 0;
                                    s.combo += 1;
                                    let pts = ((ROWS - r) as u32 * 10) * s.combo.min(5);
                                    s.score += pts;
                                    if s.score > s.best {
                                        s.best = s.score;
                                        s.save_hi();
                                    }
                                    let col = ROW_COLORS[r];
                                    s.spawn_particles(b.x, b.y, col.0, col.1, col.2, 10);
                                    s.maybe_spawn_powerup(
                                        (c as f32 + 0.5) * brick_w,
                                        top_margin + (r as f32 + 0.5) * brick_h,
                                    );
                                } else if kind == 2 {
                                    s.bricks[r][c] = 1;
                                    s.score += 15;
                                    s.spawn_particles(b.x, b.y, 200, 215, 235, 6);
                                }
                                if !fire_on {
                                    b.vy = -b.vy;
                                }
                                let pitch = 420 + (ROWS - r) as u32 * 70;
                                sfx_evt = Some((pitch, pitch + 140, 55, 0));
                            }
                        }
                    }

                    if b.y > 1.03 {
                        s.balls.swap_remove(bi);
                    } else {
                        s.balls[bi] = b;
                        bi += 1;
                    }
                }

                // All balls lost?
                if s.balls.is_empty() {
                    if s.lives > 1 {
                        s.lives -= 1;
                        s.reset_ball();
                        sfx_evt = Some((240, 90, 180, 3));
                    } else {
                        s.lives = 0;
                        s.game_over = true;
                        sfx_evt = Some((200, 55, 280, 3));
                    }
                } else if s.breakable_left() == 0 {
                    s.level += 1;
                    s.score += 250;
                    if s.score > s.best {
                        s.best = s.score;
                        s.save_hi();
                    }
                    s.powerups.clear();
                    s.load_stage();
                    s.reset_ball();
                    sfx_evt = Some((440, 880, 220, 0));
                }
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h, mx, my));
    }

    if let Some((f0, f1, dur, w)) = sfx_evt {
        ac97::play_sfx(f0, f1, dur, w);
    }
}

fn render(s: &BreakoutState, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
    if fb_w < 320 || fb_h < 200 {
        return;
    }

    f.clear(9, 13, 24);

    // Top HUD
    f.fill_rect(0, 0, fb_w, HUD_H, 16, 24, 42);
    f.fill_rect(0, HUD_H - 2, fb_w, 2, 56, 189, 248);
    let hud = format!(
        "ARNSBREAKOUT HD 2.0  |  SCORE: {:05}  BEST: {:05}  LVL: {}  VIES: {}",
        s.score, s.best, s.level, s.lives
    );
    f.draw_str_8x8(12, 11, &hud, 235, 245, 255, 1);

    // Active powerup badges on right of HUD
    let mut bx = fb_w.saturating_sub(240);
    if s.wide_timer > 0 {
        f.fill_rect(bx, 6, 66, 20, 22, 68, 108);
        f.draw_str_8x8(bx + 6, 12, "WIDE", 120, 225, 255, 1);
        bx += 72;
    }
    if s.fire_timer > 0 {
        f.fill_rect(bx, 6, 66, 20, 118, 42, 18);
        f.draw_str_8x8(bx + 6, 12, "FIRE", 255, 195, 95, 1);
        bx += 72;
    }
    if s.slow_timer > 0 {
        f.fill_rect(bx, 6, 66, 20, 96, 82, 16);
        f.draw_str_8x8(bx + 6, 12, "SLOW", 255, 230, 110, 1);
    }

    let play_y = HUD_H;
    let play_h = fb_h.saturating_sub(HUD_H);
    let top_y = play_y + (play_h as f32 * 0.11) as usize;
    let bh = (play_h as f32 * 0.044) as usize;
    let bw = fb_w / COLS;

    // Bricks
    for r in 0..ROWS {
        for c in 0..COLS {
            let kind = s.bricks[r][c];
            if kind == 0 {
                continue;
            }
            let x = c * bw + 3;
            let y = top_y + r * bh + 3;
            let w = bw.saturating_sub(6);
            let h = bh.saturating_sub(6);
            let (cr, cg, cb) = match kind {
                2 => (148, 163, 184), // Armored steel
                3 => (234, 179, 8),   // Gold bumper
                _ => ROW_COLORS[r],
            };
            f.fill_rect(x, y, w, h, cr, cg, cb);
            f.fill_rect(x, y, w, 3, cr.saturating_add(40), cg.saturating_add(40), cb.saturating_add(40));
            f.draw_rect_outline(x, y, w, h, cr / 2, cg / 2, cb / 2);
            if kind == 2 {
                // Rivet dots on armored brick
                f.fill_rect(x + 4, y + h / 2, 3, 3, 240, 248, 255);
                f.fill_rect(x + w.saturating_sub(7), y + h / 2, 3, 3, 240, 248, 255);
            }
        }
    }

    // Falling power-ups
    for pu in &s.powerups {
        let px = (pu.x * fb_w as f32) as usize;
        let py = play_y + (pu.y * play_h as f32) as usize;
        let (lbl, (pr, pg, pb)) = pu.kind.tag();
        f.fill_rect(px.saturating_sub(13), py.saturating_sub(9), 26, 18, pr / 3, pg / 3, pb / 3);
        f.draw_rect_outline(px.saturating_sub(13), py.saturating_sub(9), 26, 18, pr, pg, pb);
        f.draw_str_8x8(px.saturating_sub(4), py.saturating_sub(4), lbl, 255, 255, 255, 1);
    }

    // Paddle
    let pw = (fb_w as f32 * s.paddle_half_w() * 2.0) as usize;
    let ph = 14usize;
    let px = ((s.paddle_x * fb_w as f32) as usize).saturating_sub(pw / 2);
    let py = play_y + (play_h as f32 * 0.905) as usize;
    let (pr, pg, pb) = if s.fire_timer > 0 {
        (249, 115, 22)
    } else if s.wide_timer > 0 {
        (56, 189, 248)
    } else {
        (96, 165, 250)
    };
    f.fill_rect(px, py, pw, ph, pr, pg, pb);
    f.fill_rect(px + 2, py + 2, pw.saturating_sub(4), 3, 235, 248, 255);
    f.draw_rect_outline(px, py, pw, ph, 255, 255, 255);

    // Balls + trails
    for b in &s.balls {
        for (ti, &(tx, ty)) in b.trail.iter().enumerate().rev() {
            let bx_t = (tx * fb_w as f32) as usize;
            let by_t = play_y + (ty * play_h as f32) as usize;
            let fade = 200usize.saturating_sub(ti * 32) as u8;
            let sz = (8usize).saturating_sub(ti).max(2);
            let (tr, tg, tb) = if s.fire_timer > 0 {
                (fade, fade / 2, 20)
            } else {
                (fade / 2, fade, 255)
            };
            f.fill_rect(bx_t.saturating_sub(sz / 2), by_t.saturating_sub(sz / 2), sz, sz, tr, tg, tb);
        }
        let bx = (b.x * fb_w as f32) as usize;
        let by = play_y + (b.y * play_h as f32) as usize;
        let (br, bg, bb) = if s.fire_timer > 0 { (255, 175, 45) } else { (255, 255, 255) };
        f.fill_rect(bx.saturating_sub(5), by.saturating_sub(5), 11, 11, br, bg, bb);
    }

    // Particles
    for p in &s.particles {
        let px = (p.x * fb_w as f32) as i32;
        let py = play_y as i32 + (p.y * play_h as f32) as i32;
        if px >= 0 && py >= play_y as i32 && (px as usize) + 3 < fb_w && (py as usize) + 3 < fb_h {
            f.fill_rect(px as usize, py as usize, 3, 3, p.r, p.g, p.b);
        }
    }

    // Overlays
    if !s.launched && !s.game_over {
        let msg = "CLIC ou SPACE pour lancer  |  Souris / A-D  |  P: Pause  |  ESC: Quitter";
        let lx = fb_w.saturating_sub(msg.len() * 8) / 2;
        f.draw_str_8x8(lx, play_y + (play_h as f32 * 0.72) as usize, msg, 180, 215, 255, 1);
    } else if s.paused || s.game_over {
        let cw = 340usize.min(fb_w.saturating_sub(40));
        let ch = 108usize;
        let cx = (fb_w - cw) / 2;
        let cy = (fb_h - ch) / 2;
        f.fill_rect(cx, cy, cw, ch, 14, 20, 36);
        let oc = if s.game_over { (244, 63, 94) } else { (56, 189, 248) };
        f.draw_rect_outline(cx, cy, cw, ch, oc.0, oc.1, oc.2);
        if s.game_over {
            f.draw_str_8x8(cx + 88, cy + 18, "GAME OVER", 255, 96, 110, 2);
            let sc = format!("Score: {}   Record: {}", s.score, s.best);
            f.draw_str_8x8(cx + 58, cy + 56, &sc, 235, 245, 255, 1);
            f.draw_str_8x8(cx + 38, cy + 80, "SPACE / R / Clic : Rejouer   ESC : Quitter", 160, 195, 230, 1);
        } else {
            f.draw_str_8x8(cx + 116, cy + 26, "PAUSE", 96, 220, 255, 2);
            f.draw_str_8x8(cx + 58, cy + 68, "SPACE / P : Reprendre   ESC : Quitter", 180, 210, 240, 1);
        }
    }

    // Subtle HD mouse indicator
    let cx = mx.clamp(0, fb_w as i32 - 1) as usize;
    let cy = my.clamp(0, fb_h as i32 - 1) as usize;
    f.fill_rect(cx.saturating_sub(4), cy, 9, 1, 180, 230, 255);
    f.fill_rect(cx, cy.saturating_sub(4), 1, 9, 180, 230, 255);
}
