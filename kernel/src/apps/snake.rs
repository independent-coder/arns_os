use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::{ac97, interrupts, mouse, ramfs};

const GRID_W: usize = 36;
const GRID_H: usize = 20;
const MAX_LEN: usize = GRID_W * GRID_H;
const HI_FILE: &str = "snake.hi";

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    fn is_opposite(self, other: Dir) -> bool {
        matches!(
            (self, other),
            (Dir::Up, Dir::Down)
                | (Dir::Down, Dir::Up)
                | (Dir::Left, Dir::Right)
                | (Dir::Right, Dir::Left)
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GameMode {
    Classic,
    Portal,
    Labyrinth,
}

impl GameMode {
    fn next(self) -> Self {
        match self {
            GameMode::Classic => GameMode::Portal,
            GameMode::Portal => GameMode::Labyrinth,
            GameMode::Labyrinth => GameMode::Classic,
        }
    }

    fn label(self) -> &'static str {
        match self {
            GameMode::Classic => "CLASSIC",
            GameMode::Portal => "PORTAL",
            GameMode::Labyrinth => "LABYRINTH",
        }
    }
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

struct SnakeState {
    body: [(u8, u8); MAX_LEN],
    head_idx: usize,
    len: usize,
    dir: Dir,
    dir_q: [Option<Dir>; 2],
    food: (u8, u8),
    golden: Option<((u8, u8), u16)>, // (pos, ticks_left)
    obstacles: [[bool; GRID_W]; GRID_H],
    mode: GameMode,
    score: u32,
    high_score: u32,
    apples_eaten: u32,
    combo: u8,
    combo_timer: u16,
    tick_acc: u8,
    frame: u32,
    paused: bool,
    game_over: bool,
    particles: Vec<Particle>,
    rng: u64,
    prev_left: bool,
}

impl SnakeState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0x517C_C1B7_2722_0A95;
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
                    self.high_score = self.high_score.max(v);
                }
            }
        }
    }

    fn save_hi(&self) {
        let txt = format!("{}\n", self.high_score);
        ramfs::write_nosync(HI_FILE, txt.into_bytes());
    }

    fn build_obstacles(&mut self) {
        self.obstacles = [[false; GRID_W]; GRID_H];
        if self.mode != GameMode::Labyrinth {
            return;
        }
        // Symmetric stone pillars leaving center & spawn lane completely clear
        for y in 4..8 {
            self.obstacles[y][8] = true;
            self.obstacles[y][GRID_W - 9] = true;
            self.obstacles[GRID_H - 1 - y][8] = true;
            self.obstacles[GRID_H - 1 - y][GRID_W - 9] = true;
        }
        for x in 14..22 {
            self.obstacles[4][x] = true;
            self.obstacles[GRID_H - 5][x] = true;
        }
    }

    fn contains(&self, pos: (u8, u8), ignore_tail: bool) -> bool {
        let check_len = if ignore_tail {
            self.len.saturating_sub(1)
        } else {
            self.len
        };
        for i in 0..check_len {
            let idx = (self.head_idx + MAX_LEN - i) % MAX_LEN;
            if self.body[idx] == pos {
                return true;
            }
        }
        false
    }

    fn is_free(&self, pos: (u8, u8)) -> bool {
        let (x, y) = (pos.0 as usize, pos.1 as usize);
        if x >= GRID_W || y >= GRID_H || self.obstacles[y][x] {
            return false;
        }
        if self.contains(pos, false) {
            return false;
        }
        if let Some((gpos, _)) = self.golden {
            if gpos == pos {
                return false;
            }
        }
        true
    }

    fn spawn_food(&mut self) {
        for _ in 0..512 {
            let fx = (self.next_rand() % GRID_W as u64) as u8;
            let fy = (self.next_rand() % GRID_H as u64) as u8;
            if self.is_free((fx, fy)) {
                self.food = (fx, fy);
                return;
            }
        }
        for y in 0..GRID_H as u8 {
            for x in 0..GRID_W as u8 {
                if self.is_free((x, y)) {
                    self.food = (x, y);
                    return;
                }
            }
        }
    }

    fn spawn_golden(&mut self) {
        for _ in 0..256 {
            let gx = (self.next_rand() % GRID_W as u64) as u8;
            let gy = (self.next_rand() % GRID_H as u64) as u8;
            if (gx, gy) != self.food && self.is_free((gx, gy)) {
                self.golden = Some(((gx, gy), 320));
                return;
            }
        }
    }

    fn spawn_burst(&mut self, gx: u8, gy: u8, r: u8, g: u8, b: u8, count: usize) {
        let cx = gx as f32 + 0.5;
        let cy = gy as f32 + 0.5;
        for _ in 0..count {
            let a = (self.next_rand() & 0xFF) as i32 - 128;
            let b2 = ((self.next_rand() >> 8) & 0xFF) as i32 - 128;
            let vx = (a as f32) * 0.0028;
            let vy = (b2 as f32) * 0.0028;
            let life = 16 + (self.next_rand() % 18) as u8;
            self.particles.push(Particle {
                x: cx,
                y: cy,
                vx,
                vy,
                r,
                g,
                b,
                life,
            });
        }
    }

    fn queue_dir(&mut self, d: Dir) {
        let last = self.dir_q[1].or(self.dir_q[0]).unwrap_or(self.dir);
        if d == last || last.is_opposite(d) {
            return;
        }
        if self.dir_q[0].is_none() {
            self.dir_q[0] = Some(d);
        } else if self.dir_q[1].is_none() {
            self.dir_q[1] = Some(d);
        }
    }

    fn move_delay(&self) -> u8 {
        let reduction = (self.apples_eaten / 4).min(4) as u8;
        7u8.saturating_sub(reduction).max(3)
    }

    fn reset(&mut self) {
        self.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x5A4E_A4E5;
        self.dir = Dir::Right;
        self.dir_q = [None, None];
        self.len = 4;
        self.head_idx = 3;
        self.score = 0;
        self.apples_eaten = 0;
        self.combo = 1;
        self.combo_timer = 0;
        self.tick_acc = 0;
        self.paused = false;
        self.game_over = false;
        self.golden = None;
        self.particles.clear();
        self.build_obstacles();

        let cy = (GRID_H / 2) as u8;
        let cx = (GRID_W / 2) as u8;
        for i in 0..self.len {
            self.body[i] = (cx - (self.len - 1 - i) as u8, cy);
        }
        self.spawn_food();
    }

    fn step_particles(&mut self) {
        let mut i = 0;
        while i < self.particles.len() {
            let p = &mut self.particles[i];
            p.x += p.vx;
            p.y += p.vy;
            p.vx *= 0.94;
            p.vy *= 0.94;
            if p.life <= 1 {
                self.particles.swap_remove(i);
            } else {
                p.life -= 1;
                i += 1;
            }
        }
    }

    fn step_game(&mut self) -> u8 {
        // Returns SFX event code: 0 = none, 1 = eat, 2 = golden, 3 = crash
        if let Some(d) = self.dir_q[0] {
            self.dir = d;
            self.dir_q[0] = self.dir_q[1];
            self.dir_q[1] = None;
        }

        let (hx, hy) = self.body[self.head_idx];
        let mut nx = hx as isize;
        let mut ny = hy as isize;
        match self.dir {
            Dir::Up => ny -= 1,
            Dir::Down => ny += 1,
            Dir::Left => nx -= 1,
            Dir::Right => nx += 1,
        }

        if self.mode == GameMode::Portal {
            if nx < 0 {
                nx = GRID_W as isize - 1;
            } else if nx >= GRID_W as isize {
                nx = 0;
            }
            if ny < 0 {
                ny = GRID_H as isize - 1;
            } else if ny >= GRID_H as isize {
                ny = 0;
            }
        } else if nx < 0 || nx >= GRID_W as isize || ny < 0 || ny >= GRID_H as isize {
            self.game_over = true;
            self.spawn_burst(hx, hy, 255, 80, 70, 22);
            return 3;
        }

        let next = (nx as u8, ny as u8);
        if self.obstacles[next.1 as usize][next.0 as usize] {
            self.game_over = true;
            self.spawn_burst(hx, hy, 255, 80, 70, 22);
            return 3;
        }

        let ate_food = next == self.food;
        let ate_gold = self.golden.map(|(p, _)| p == next).unwrap_or(false);

        if self.contains(next, !(ate_food || ate_gold)) {
            self.game_over = true;
            self.spawn_burst(next.0, next.1, 255, 80, 70, 22);
            return 3;
        }

        self.head_idx = (self.head_idx + 1) % MAX_LEN;
        self.body[self.head_idx] = next;

        if ate_gold {
            self.golden = None;
            if self.len < MAX_LEN {
                self.len += 1;
            }
            self.combo = (self.combo + 1).min(8);
            self.combo_timer = 260;
            self.score += 50 * self.combo as u32;
            if self.score > self.high_score {
                self.high_score = self.score;
                self.save_hi();
            }
            self.spawn_burst(next.0, next.1, 255, 224, 72, 24);
            return 2;
        }

        if ate_food {
            if self.len < MAX_LEN {
                self.len += 1;
            }
            self.apples_eaten += 1;
            if self.combo_timer > 0 {
                self.combo = (self.combo + 1).min(8);
            } else {
                self.combo = 1;
            }
            self.combo_timer = 240;
            self.score += 10 * self.combo as u32;
            if self.score > self.high_score {
                self.high_score = self.score;
                self.save_hi();
            }
            self.spawn_burst(next.0, next.1, 255, 92, 92, 16);
            if self.len == MAX_LEN {
                self.game_over = true;
                return 2;
            }
            self.spawn_food();
            if self.apples_eaten % 5 == 0 && self.golden.is_none() {
                self.spawn_golden();
            }
            return 1;
        }

        0
    }
}

static STATE: Mutex<SnakeState> = Mutex::new(SnakeState {
    body: [(0, 0); MAX_LEN],
    head_idx: 0,
    len: 4,
    dir: Dir::Right,
    dir_q: [None, None],
    food: (10, 10),
    golden: None,
    obstacles: [[false; GRID_W]; GRID_H],
    mode: GameMode::Classic,
    score: 0,
    high_score: 0,
    apples_eaten: 0,
    combo: 1,
    combo_timer: 0,
    tick_acc: 0,
    frame: 0,
    paused: false,
    game_over: false,
    particles: Vec::new(),
    rng: 0x1234_5678_9ABC_DEF0,
    prev_left: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        s.load_hi();
        s.reset();
        s.prev_left = (mouse::state_hd().2 & 1) != 0;
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b' | 'q' | 'Q') => {
                ACTIVE.store(false, Ordering::Relaxed);
            }
            DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w' | 'W') => {
                s.queue_dir(Dir::Up);
            }
            DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('s' | 'S') => {
                s.queue_dir(Dir::Down);
            }
            DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a' | 'A') => {
                s.queue_dir(Dir::Left);
            }
            DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d' | 'D') => {
                s.queue_dir(Dir::Right);
            }
            DecodedKey::Unicode(' ') => {
                if s.game_over {
                    s.reset();
                } else {
                    s.paused = !s.paused;
                }
            }
            DecodedKey::Unicode('r' | 'R') => {
                s.reset();
            }
            DecodedKey::Unicode('m' | 'M') => {
                s.mode = s.mode.next();
                s.reset();
            }
            _ => {}
        }
    });
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (mx, my, btn) = mouse::state_hd();
    let left = (btn & 1) != 0;
    let (fb_w, fb_h) = fb::dimensions();

    let mut sfx = 0u8;
    let mut combo_lvl = 1u8;

    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        let clicked = left && !s.prev_left;
        s.prev_left = left;

        // Mouse click on top-right Mode badge or Game Over restart
        if clicked {
            if my >= 4 && my <= 28 && mx >= fb_w as i32 - 220 && mx <= fb_w as i32 - 80 {
                s.mode = s.mode.next();
                s.reset();
            } else if s.game_over {
                s.reset();
            }
        }

        s.frame = s.frame.wrapping_add(1);
        s.step_particles();

        if !s.paused && !s.game_over {
            if s.combo_timer > 0 {
                s.combo_timer -= 1;
                if s.combo_timer == 0 {
                    s.combo = 1;
                }
            }
            if let Some((pos, t)) = s.golden {
                if t <= 1 {
                    s.golden = None;
                } else {
                    s.golden = Some((pos, t - 1));
                }
            }
            s.tick_acc += 1;
            if s.tick_acc >= s.move_delay() {
                s.tick_acc = 0;
                sfx = s.step_game();
                combo_lvl = s.combo;
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h, mx, my));
    });

    match sfx {
        1 => {
            let base = 440 + (combo_lvl as u32) * 55;
            ac97::play_sfx(base, base + 220, 75, 0);
        }
        2 => ac97::play_sfx(587, 1175, 160, 0),
        3 => ac97::play_sfx(240, 65, 240, 3),
        _ => {}
    }
}

fn render(s: &SnakeState, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
    if fb_w < 320 || fb_h < 200 {
        return;
    }

    let hud_h = 34usize;
    let footer_h = 22usize;
    f.clear(10, 14, 22);

    // Top HUD bar
    f.fill_rect(0, 0, fb_w, hud_h, 16, 24, 38);
    f.fill_rect(0, hud_h - 2, fb_w, 2, 52, 211, 153);
    f.draw_str_8x8(14, 11, "ARNSSNAKE HD 2.0", 74, 244, 180, 1);

    let score_txt = format!("SCORE: {:05}   BEST: {:05}", s.score, s.high_score);
    f.draw_str_8x8(170, 11, &score_txt, 240, 245, 255, 1);

    if s.combo > 1 && s.combo_timer > 0 {
        let cb = format!("COMBO x{}!", s.combo);
        f.draw_str_8x8(405, 11, &cb, 255, 215, 70, 1);
    }

    // Clickable Mode badge
    let mode_x = fb_w.saturating_sub(220);
    f.fill_rect(mode_x, 6, 132, 22, 28, 42, 66);
    f.draw_rect_outline(mode_x, 6, 132, 22, 74, 222, 160);
    let mtxt = format!("MODE: {}", s.mode.label());
    f.draw_str_8x8(mode_x + 8, 13, &mtxt, 220, 250, 240, 1);

    // Compute board geometry
    let avail_w = fb_w.saturating_sub(32);
    let avail_h = fb_h.saturating_sub(hud_h + footer_h + 24);
    let cell = (avail_w / GRID_W).min(avail_h / GRID_H).max(8);
    let board_w = cell * GRID_W;
    let board_h = cell * GRID_H;
    let ox = (fb_w - board_w) / 2;
    let oy = hud_h + (fb_h - hud_h - footer_h - board_h) / 2;

    // Board glow border
    let border_col = if s.mode == GameMode::Portal {
        (56, 189, 248)
    } else if s.game_over {
        (239, 68, 68)
    } else {
        (52, 211, 153)
    };
    f.draw_rect_outline(ox.saturating_sub(2), oy.saturating_sub(2), board_w + 4, board_h + 4, border_col.0, border_col.1, border_col.2);

    // Checkered grass/slate floor & obstacles
    for y in 0..GRID_H {
        for x in 0..GRID_W {
            let px = ox + x * cell;
            let py = oy + y * cell;
            if s.obstacles[y][x] {
                f.fill_rect(px, py, cell, cell, 68, 76, 94);
                f.fill_rect(px + 2, py + 2, cell.saturating_sub(4), cell.saturating_sub(4), 92, 102, 124);
                f.draw_rect_outline(px, py, cell, cell, 42, 48, 62);
            } else if (x + y) % 2 == 0 {
                f.fill_rect(px, py, cell, cell, 15, 23, 34);
            } else {
                f.fill_rect(px, py, cell, cell, 19, 29, 42);
            }
        }
    }

    // Pulsing Apple
    let pulse = if (s.frame / 10) % 2 == 0 { 2 } else { 3 };
    let fx = ox + s.food.0 as usize * cell;
    let fy = oy + s.food.1 as usize * cell;
    let fsize = cell.saturating_sub(pulse * 2).max(4);
    f.fill_rect(fx + pulse, fy + pulse, fsize, fsize, 235, 48, 68);
    f.fill_rect(fx + pulse + 2, fy + pulse + 2, (fsize / 3).max(2), (fsize / 3).max(2), 255, 165, 175);
    f.fill_rect(fx + cell / 2, fy + pulse.saturating_sub(2), 3, 3, 72, 224, 108); // leaf

    // Golden Apple (if active)
    if let Some(((gx, gy), ticks_left)) = s.golden {
        let gpx = ox + gx as usize * cell;
        let gpy = oy + gy as usize * cell;
        let gpulse = if (s.frame / 6) % 2 == 0 { 1 } else { 3 };
        let gsize = cell.saturating_sub(gpulse * 2).max(4);
        f.fill_rect(gpx + gpulse, gpy + gpulse, gsize, gsize, 252, 204, 44);
        f.fill_rect(gpx + gpulse + 2, gpy + gpulse + 2, (gsize / 3).max(2), (gsize / 3).max(2), 255, 250, 200);
        // Mini timer bar under golden apple
        let bar = ((ticks_left as usize * cell) / 320).min(cell);
        f.fill_rect(gpx, gpy + cell.saturating_sub(2), bar, 2, 255, 230, 80);
    }

    // Snake body (tail -> head) with smooth emerald-to-cyan gradient
    for i in (0..s.len).rev() {
        let idx = (s.head_idx + MAX_LEN - i) % MAX_LEN;
        let (sx, sy) = s.body[idx];
        let px = ox + sx as usize * cell;
        let py = oy + sy as usize * cell;
        let pad = if i == 0 { 1 } else { 2 };
        let sz = cell.saturating_sub(pad * 2).max(4);

        let t = (i * 255) / s.len.max(1);
        let (r, g, b) = if i == 0 {
            (92, 255, 168)
        } else {
            (
                (34 + (t * 20) / 255) as u8,
                (224usize.saturating_sub((t * 85) / 255)) as u8,
                (112 + (t * 110) / 255) as u8,
            )
        };
        f.fill_rect(px + pad, py + pad, sz, sz, r, g, b);
        if sz >= 8 {
            f.fill_rect(px + pad + 1, py + pad + 1, sz - 2, 2, r.saturating_add(30), g.saturating_add(20), b.saturating_add(25));
        }

        // Head eyes & animated tongue
        if i == 0 && cell >= 10 {
            let e = (cell / 6).max(2);
            let (e1, e2) = match s.dir {
                Dir::Right => ((px + cell - e - 3, py + 3), (px + cell - e - 3, py + cell - e - 3)),
                Dir::Left => ((px + 3, py + 3), (px + 3, py + cell - e - 3)),
                Dir::Up => ((px + 3, py + 3), (px + cell - e - 3, py + 3)),
                Dir::Down => ((px + 3, py + cell - e - 3), (px + cell - e - 3, py + cell - e - 3)),
            };
            f.fill_rect(e1.0, e1.1, e, e, 12, 18, 28);
            f.fill_rect(e2.0, e2.1, e, e, 12, 18, 28);
        }
    }

    // Particle bursts
    for p in &s.particles {
        let px = ox as i32 + (p.x * cell as f32) as i32;
        let py = oy as i32 + (p.y * cell as f32) as i32;
        if px >= ox as i32 && py >= oy as i32 && (px as usize) + 3 < ox + board_w && (py as usize) + 3 < oy + board_h {
            f.fill_rect(px as usize, py as usize, 3, 3, p.r, p.g, p.b);
        }
    }

    // Overlays
    if s.paused || s.game_over {
        let bw = 340usize.min(fb_w.saturating_sub(40));
        let bh = 112usize;
        let bx = (fb_w - bw) / 2;
        let by = (fb_h - bh) / 2;
        f.fill_rect(bx, by, bw, bh, 14, 20, 34);
        let oc = if s.game_over { (244, 63, 94) } else { (56, 189, 248) };
        f.draw_rect_outline(bx, by, bw, bh, oc.0, oc.1, oc.2);
        if s.game_over {
            f.draw_str_8x8(bx + 86, by + 20, "GAME OVER", 255, 96, 110, 2);
            let sc = format!("Score: {}   Record: {}", s.score, s.high_score);
            f.draw_str_8x8(bx + 54, by + 58, &sc, 235, 240, 250, 1);
            f.draw_str_8x8(bx + 36, by + 82, "SPACE / R / Clic : Rejouer   ESC : Quitter", 160, 195, 225, 1);
        } else {
            f.draw_str_8x8(bx + 114, by + 24, "PAUSE", 96, 220, 255, 2);
            f.draw_str_8x8(bx + 42, by + 68, "SPACE : Reprendre   M : Mode   ESC : Quitter", 180, 205, 230, 1);
        }
    }

    // Footer hints
    let fy_bar = fb_h.saturating_sub(footer_h);
    f.fill_rect(0, fy_bar, fb_w, footer_h, 14, 20, 32);
    f.draw_str_8x8(
        14,
        fy_bar + 7,
        "WASD/Fleches: Diriger | M: Mode (Classic/Portal/Labyrinth) | SPACE: Pause | R: Reset | ESC: Quitter",
        140,
        165,
        195,
        1,
    );

    // Subtle HD mouse cursor
    let cx = mx.clamp(0, fb_w as i32 - 1) as usize;
    let cy = my.clamp(0, fb_h as i32 - 1) as usize;
    f.fill_rect(cx, cy, 2, 10, 255, 255, 255);
    f.fill_rect(cx, cy, 10, 2, 255, 255, 255);
}
