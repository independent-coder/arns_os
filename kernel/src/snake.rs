use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::interrupts;

const GRID_W: usize = 36;
const GRID_H: usize = 20;
const MAX_LEN: usize = GRID_W * GRID_H;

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
            x = 0x517C_C1B7_2722_0A95;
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
        for _ in 0..512 {
            let fx = (self.next_rand() % GRID_W as u64) as u8;
            let fy = (self.next_rand() % GRID_H as u64) as u8;
            if !self.contains((fx, fy), false) {
                self.food = (fx, fy);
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
        let reduction = (self.score / 5).min(4) as u8;
        7u8.saturating_sub(reduction).max(3)
    }

    fn reset(&mut self) {
        self.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x5A4E_A4E5;
        self.dir = Dir::Right;
        self.next_dir = Dir::Right;
        self.len = 4;
        self.head_idx = 3;
        self.score = 0;
        self.tick_acc = 0;
        self.paused = false;
        self.game_over = false;

        let cy = (GRID_H / 2) as u8;
        let cx = (GRID_W / 2) as u8;
        for i in 0..self.len {
            self.body[i] = (cx - (self.len - 1 - i) as u8, cy);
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

pub fn handle_key(key: DecodedKey) {
    let mut should_stop = false;

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        match key {
            DecodedKey::Unicode('q' | 'Q' | '\x1b') => should_stop = true,
            DecodedKey::Unicode('r' | 'R') => state.reset(),
            DecodedKey::Unicode('\n') if state.game_over => state.reset(),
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
            should_present = true;
        }
    });

    if play_over_sfx {
        crate::sound::play_game_over();
    } else if play_eat_sfx {
        crate::sound::play_eat();
    }

    if should_present {
        let (fb_w, fb_h) = fb::dimensions();
        let state = STATE.lock();
        fb::with_fb(|f| render(&state, f, fb_w, fb_h));
    }
}

fn render(state: &SnakeState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let hud_h = 28usize;
    f.clear(14, 18, 30);

    // 1. Top HD HUD bar
    f.fill_rect(0, 0, fb_w, hud_h, 20, 28, 46);
    f.fill_rect(0, hud_h - 1, fb_w, 1, 56, 189, 248);
    let status = if state.game_over {
        "GAME OVER"
    } else if state.paused {
        "PAUSED"
    } else {
        "PLAYING"
    };
    let hud = format!(
        "SNAKE HD  |  Score: {}  |  Best: {}  |  [{}]  |  WASD/Arrows  P:Pause  R:Retry  Q:Exit",
        state.score, state.high_score, status
    );
    f.draw_str_8x8(12, 10, &hud, 235, 245, 255, 1);

    // 2. Dynamic centered HD arena
    let tile = ((fb_w.saturating_sub(32)) / GRID_W)
        .min((fb_h.saturating_sub(hud_h + 24)) / GRID_H)
        .max(8);
    let arena_w = GRID_W * tile;
    let arena_h = GRID_H * tile;
    let ax = (fb_w.saturating_sub(arena_w)) / 2;
    let ay = hud_h + (fb_h.saturating_sub(hud_h + arena_h)) / 2;

    f.fill_rect(ax.saturating_sub(3), ay.saturating_sub(3), arena_w + 6, arena_h + 6, 56, 189, 248);

    // 3. Checkerboard floor
    for gy in 0..GRID_H {
        let py = ay + gy * tile;
        for gx in 0..GRID_W {
            let px = ax + gx * tile;
            let (r, g, b) = if (gx + gy) % 2 == 0 { (24, 30, 46) } else { (30, 38, 56) };
            f.fill_rect(px, py, tile, tile, r, g, b);
        }
    }

    // 4. Apple
    let fx = ax + state.food.0 as usize * tile;
    let fy = ay + state.food.1 as usize * tile;
    let pad = (tile / 6).max(2);
    f.fill_rect(fx + pad, fy + pad, tile - pad * 2, tile - pad * 2, 235, 50, 60);
    f.fill_rect(fx + tile / 2, fy + 1, (tile / 5).max(2), (pad + 1).min(tile), 80, 220, 90);
    f.fill_rect(fx + pad + 2, fy + pad + 2, (tile / 6).max(2), (tile / 6).max(2), 255, 210, 210);

    // 5. Snake body (tail to head)
    for i in (0..state.len).rev() {
        let idx = (state.head_idx + MAX_LEN - i) % MAX_LEN;
        let (sx, sy) = state.body[idx];
        let px = ax + sx as usize * tile;
        let py = ay + sy as usize * tile;

        if i == 0 {
            f.fill_rect(px + 1, py + 1, tile - 2, tile - 2, 32, 130, 56);
            f.fill_rect(px + 2, py + 2, tile - 4, tile - 4, 150, 245, 70);
            let es = (tile / 5).max(2);
            let (e1, e2) = match state.dir {
                Dir::Right => ((px + tile - es - 3, py + 4), (px + tile - es - 3, py + tile - es - 4)),
                Dir::Left => ((px + 3, py + 4), (px + 3, py + tile - es - 4)),
                Dir::Up => ((px + 4, py + 3), (px + tile - es - 4, py + 3)),
                Dir::Down => ((px + 4, py + tile - es - 3), (px + tile - es - 4, py + tile - es - 3)),
            };
            f.fill_rect(e1.0, e1.1, es, es, 10, 12, 16);
            f.fill_rect(e2.0, e2.1, es, es, 10, 12, 16);
        } else {
            f.fill_rect(px + 1, py + 1, tile - 2, tile - 2, 32, 130, 56);
            f.fill_rect(px + 3, py + 3, tile.saturating_sub(6), tile.saturating_sub(6), 64, 210, 90);
        }
    }

    // 6. Pause / Game Over banner
    if state.game_over {
        let bw = 340usize;
        let bh = 74usize;
        let bx = (fb_w.saturating_sub(bw)) / 2;
        let by = (fb_h.saturating_sub(bh)) / 2;
        f.fill_rect(bx, by, bw, bh, 170, 36, 48);
        f.draw_rect_outline(bx, by, bw, bh, 255, 200, 80);
        f.draw_str_8x8(bx + 92, by + 16, "GAME OVER!", 255, 255, 255, 2);
        f.draw_str_8x8(bx + 52, by + 46, "[R / ENTER] RETRY   [Q] EXIT", 255, 230, 120, 1);
    } else if state.paused {
        let bw = 200usize;
        let bh = 52usize;
        let bx = (fb_w.saturating_sub(bw)) / 2;
        let by = (fb_h.saturating_sub(bh)) / 2;
        f.fill_rect(bx, by, bw, bh, 20, 30, 52);
        f.draw_rect_outline(bx, by, bw, bh, 85, 220, 255);
        f.draw_str_8x8(bx + 52, by + 18, "PAUSED", 255, 230, 120, 2);
    }
}
