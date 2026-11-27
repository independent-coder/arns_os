use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_gfx::{self, FB_SIZE, WIDTH};

const TILE: isize = 8;
const HUD_H: isize = 16;
const GRID_W: usize = 38; // 38 * 8 = 304 px (8 px margin each side)
const GRID_H: usize = 22; // 22 * 8 = 176 px
const ARENA_X: isize = 8;
const ARENA_Y: isize = 20;
const MAX_LEN: usize = GRID_W * GRID_H;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Custom Mode 13h palette indices
const COL_BG_OUTER: u8 = 0;
const COL_TILE_A: u8 = 1;
const COL_TILE_B: u8 = 2;
const COL_BORDER: u8 = 3;
const COL_HUD_BG: u8 = 4;
const COL_TEXT: u8 = 5;
const COL_ACCENT: u8 = 6;
const COL_HEAD: u8 = 7;
const COL_BODY_LIGHT: u8 = 8;
const COL_BODY_DARK: u8 = 9;
const COL_EYE: u8 = 10;
const COL_APPLE: u8 = 11;
const COL_APPLE_LEAF: u8 = 12;
const COL_BANNER_BG: u8 = 13;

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

struct StrBuf {
    buf: [u8; 48],
    len: usize,
}

impl StrBuf {
    fn new() -> Self {
        Self {
            buf: [0; 48],
            len: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for StrBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

struct SnakeState {
    body: [(u8, u8); MAX_LEN],
    head_idx: usize,
    len: usize,
    dir: Dir,
    next_dir: Dir,
    food: (u8, u8),
    score: u32,
    high_score: u32,
    tick_acc: u8,
    paused: bool,
    game_over: bool,
    dirty: bool,
    rng: u64,
}

impl SnakeState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0xA076_1D64_78BD_642F;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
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

    fn spawn_food(&mut self) {
        for _ in 0..64 {
            let x = (self.next_rand() % GRID_W as u64) as u8;
            let y = (self.next_rand() % GRID_H as u64) as u8;
            if !self.contains((x, y), false) {
                self.food = (x, y);
                return;
            }
        }

        for y in 0..GRID_H as u8 {
            for x in 0..GRID_W as u8 {
                if !self.contains((x, y), false) {
                    self.food = (x, y);
                    return;
                }
            }
        }
    }

    fn move_delay(&self) -> u8 {
        // Starts at 6 ticks (~10 steps/s), speeds up down to 2 ticks (~30 steps/s)
        let speedups = (self.score / 5).min(4) as u8;
        6 - speedups
    }

    fn reset(&mut self) {
        self.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x5A4E_414B;
        self.dir = Dir::Right;
        self.next_dir = Dir::Right;
        self.score = 0;
        self.tick_acc = 0;
        self.paused = false;
        self.game_over = false;

        // Start as a 4-segment snake in the center
        self.len = 4;
        self.head_idx = 3;
        for i in 0..4 {
            self.body[i] = (17 + i as u8, 11);
        }

        self.spawn_food();
        self.dirty = true;
    }
}

static STATE: Mutex<SnakeState> = Mutex::new(SnakeState {
    body: [(0, 0); MAX_LEN],
    head_idx: 0,
    len: 0,
    dir: Dir::Right,
    next_dir: Dir::Right,
    food: (0, 0),
    score: 0,
    high_score: 0,
    tick_acc: 0,
    paused: false,
    game_over: false,
    dirty: true,
    rng: 1,
});

fn load_palette() {
    vga_gfx::set_palette_color(COL_BG_OUTER, 4, 5, 9);
    vga_gfx::set_palette_color(COL_TILE_A, 7, 9, 14);
    vga_gfx::set_palette_color(COL_TILE_B, 9, 11, 17);
    vga_gfx::set_palette_color(COL_BORDER, 14, 48, 56);
    vga_gfx::set_palette_color(COL_HUD_BG, 8, 12, 24);
    vga_gfx::set_palette_color(COL_TEXT, 63, 63, 63);
    vga_gfx::set_palette_color(COL_ACCENT, 63, 52, 16);
    vga_gfx::set_palette_color(COL_HEAD, 42, 63, 18);
    vga_gfx::set_palette_color(COL_BODY_LIGHT, 16, 54, 22);
    vga_gfx::set_palette_color(COL_BODY_DARK, 8, 34, 14);
    vga_gfx::set_palette_color(COL_EYE, 2, 2, 2);
    vga_gfx::set_palette_color(COL_APPLE, 60, 12, 14);
    vga_gfx::set_palette_color(COL_APPLE_LEAF, 20, 56, 20);
    vga_gfx::set_palette_color(COL_BANNER_BG, 46, 10, 12);
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_gfx::enter_mode_13h();
    load_palette();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.reset();
    });

    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    let mut should_stop = false;

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        match key {
            DecodedKey::Unicode('q' | 'Q' | '\x1b') => {
                should_stop = true;
            }
            DecodedKey::Unicode('r' | 'R') => {
                state.reset();
            }
            DecodedKey::Unicode('\n') if state.game_over => {
                state.reset();
            }
            DecodedKey::Unicode('p' | 'P' | ' ') if !state.game_over => {
                state.paused = !state.paused;
                state.dirty = true;
            }
            DecodedKey::Unicode('w' | 'W') | DecodedKey::RawKey(KeyCode::ArrowUp) => {
                if !state.dir.is_opposite(Dir::Up) {
                    state.next_dir = Dir::Up;
                }
            }
            DecodedKey::Unicode('s' | 'S') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
                if !state.dir.is_opposite(Dir::Down) {
                    state.next_dir = Dir::Down;
                }
            }
            DecodedKey::Unicode('a' | 'A') | DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                if !state.dir.is_opposite(Dir::Left) {
                    state.next_dir = Dir::Left;
                }
            }
            DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::ArrowRight) => {
                if !state.dir.is_opposite(Dir::Right) {
                    state.next_dir = Dir::Right;
                }
            }
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

pub fn update() {
    let mut should_present = false;
    let mut play_eat_sfx = false;
    let mut play_over_sfx = false;

    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let state = &mut *guard;

        if !state.paused && !state.game_over {
            state.tick_acc += 1;
            if state.tick_acc >= state.move_delay() {
                state.tick_acc = 0;
                state.dir = state.next_dir;
                let (hx, hy) = state.body[state.head_idx];

                let next_pos = match state.dir {
                    Dir::Up if hy > 0 => Some((hx, hy - 1)),
                    Dir::Down if (hy as usize) + 1 < GRID_H => Some((hx, hy + 1)),
                    Dir::Left if hx > 0 => Some((hx - 1, hy)),
                    Dir::Right if (hx as usize) + 1 < GRID_W => Some((hx + 1, hy)),
                    _ => None,
                };

                match next_pos {
                    None => {
                        state.game_over = true;
                        state.dirty = true;
                        play_over_sfx = true;
                    }
                    Some((nx, ny)) => {
                        let will_eat = (nx, ny) == state.food;
                        if state.contains((nx, ny), !will_eat) {
                            state.game_over = true;
                            state.dirty = true;
                            play_over_sfx = true;
                        } else {
                            let new_head = (state.head_idx + 1) % MAX_LEN;
                            state.head_idx = new_head;
                            state.body[new_head] = (nx, ny);

                            if will_eat {
                                state.len += 1;
                                state.score += 1;
                                if state.score > state.high_score {
                                    state.high_score = state.score;
                                }
                                play_eat_sfx = true;
                                if state.len >= MAX_LEN {
                                    state.game_over = true;
                                    play_over_sfx = true;
                                } else {
                                    state.spawn_food();
                                }
                            }
                            state.dirty = true;
                        }
                    }
                }
            }
        }

        if state.dirty {
            state.dirty = false;
            vga_gfx::with_backbuffer(|buf| render(state, buf));
            should_present = true;
        }
    });

    if play_over_sfx {
        crate::sound::play_game_over();
    } else if play_eat_sfx {
        crate::sound::play_eat();
    }

    if should_present {
        vga_gfx::present();
    }
}

fn render(state: &SnakeState, buf: &mut [u8; FB_SIZE]) {
    buf.fill(COL_BG_OUTER);

    // 1. Top HUD bar
    vga_gfx::fill_rect(buf, 0, 0, WIDTH as isize, HUD_H, COL_HUD_BG);
    let status = if state.game_over {
        "OVER"
    } else if state.paused {
        "PAUS"
    } else {
        "PLAY"
    };

    let mut hud = StrBuf::new();
    let _ = write!(
        hud,
        "SNAKE S:{:<3} B:{:<3} [{}] P/R/Q",
        state.score, state.high_score, status
    );
    vga_gfx::draw_str_8x8(buf, 8, 4, hud.as_str(), COL_TEXT);

    // 2. Arena border
    let arena_w = GRID_W as isize * TILE;
    let arena_h = GRID_H as isize * TILE;
    vga_gfx::fill_rect(buf, ARENA_X - 2, ARENA_Y - 2, arena_w + 4, arena_h + 4, COL_BORDER);

    // 3. Checkerboard floor
    for gy in 0..GRID_H {
        let py = ARENA_Y + gy as isize * TILE;
        for gx in 0..GRID_W {
            let px = ARENA_X + gx as isize * TILE;
            let col = if (gx + gy) % 2 == 0 {
                COL_TILE_A
            } else {
                COL_TILE_B
            };
            vga_gfx::fill_rect(buf, px, py, TILE, TILE, col);
        }
    }

    // 4. Apple (pixel art)
    let fx = ARENA_X + state.food.0 as isize * TILE;
    let fy = ARENA_Y + state.food.1 as isize * TILE;
    vga_gfx::fill_rect(buf, fx + 1, fy + 2, 6, 5, COL_APPLE);
    vga_gfx::fill_rect(buf, fx + 2, fy + 1, 4, 6, COL_APPLE);
    vga_gfx::put_pixel(buf, fx + 4, fy, COL_APPLE_LEAF);
    vga_gfx::put_pixel(buf, fx + 5, fy, COL_APPLE_LEAF);
    vga_gfx::put_pixel(buf, fx + 2, fy + 3, COL_TEXT); // Shine

    // 5. Snake body (tail to head)
    for i in (0..state.len).rev() {
        let idx = (state.head_idx + MAX_LEN - i) % MAX_LEN;
        let (sx, sy) = state.body[idx];
        let px = ARENA_X + sx as isize * TILE;
        let py = ARENA_Y + sy as isize * TILE;

        if i == 0 {
            // Head
            vga_gfx::fill_rect(buf, px, py, TILE, TILE, COL_BODY_DARK);
            vga_gfx::fill_rect(buf, px + 1, py + 1, TILE - 2, TILE - 2, COL_HEAD);
            // Directional eyes
            let (e1, e2) = match state.dir {
                Dir::Right => ((px + 5, py + 2), (px + 5, py + 5)),
                Dir::Left => ((px + 2, py + 2), (px + 2, py + 5)),
                Dir::Up => ((px + 2, py + 2), (px + 5, py + 2)),
                Dir::Down => ((px + 2, py + 5), (px + 5, py + 5)),
            };
            vga_gfx::put_pixel(buf, e1.0, e1.1, COL_EYE);
            vga_gfx::put_pixel(buf, e2.0, e2.1, COL_EYE);
        } else {
            // Shaded body segment
            vga_gfx::fill_rect(buf, px + 1, py + 1, TILE - 2, TILE - 2, COL_BODY_DARK);
            vga_gfx::fill_rect(buf, px + 2, py + 2, TILE - 4, TILE - 4, COL_BODY_LIGHT);
        }
    }

    // 6. Pause / Game Over overlay
    if state.game_over {
        vga_gfx::fill_rect(buf, 56, 82, 208, 40, COL_BORDER);
        vga_gfx::fill_rect(buf, 58, 84, 204, 36, COL_BANNER_BG);
        vga_gfx::draw_str_8x8(buf, 120, 90, "GAME OVER!", COL_TEXT);
        vga_gfx::draw_str_8x8(buf, 68, 104, "[R/ENT]RETRY [Q]EXIT", COL_ACCENT);
    } else if state.paused {
        vga_gfx::fill_rect(buf, 110, 88, 100, 24, COL_BORDER);
        vga_gfx::fill_rect(buf, 112, 90, 96, 20, COL_HUD_BG);
        vga_gfx::draw_str_8x8(buf, 136, 96, "PAUSED", COL_ACCENT);
    }
}