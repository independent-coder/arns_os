use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_buffer::{self, Color};

const WIDTH: usize = 80;
const ARENA_LEFT: u8 = 1;
const ARENA_RIGHT: u8 = 78;
const ARENA_TOP: u8 = 2;
const ARENA_BOTTOM: u8 = 23;
const MAX_LEN: usize = ((ARENA_RIGHT - ARENA_LEFT + 1) as usize)
    * ((ARENA_BOTTOM - ARENA_TOP + 1) as usize);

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

struct HudBuf {
    buf: [u8; WIDTH],
    len: usize,
}

impl HudBuf {
    fn new() -> Self {
        Self {
            buf: [b' '; WIDTH],
            len: 0,
        }
    }
}

impl Write for HudBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < WIDTH {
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
        let w = (ARENA_RIGHT - ARENA_LEFT + 1) as u64;
        let h = (ARENA_BOTTOM - ARENA_TOP + 1) as u64;

        for _ in 0..64 {
            let x = ARENA_LEFT + (self.next_rand() % w) as u8;
            let y = ARENA_TOP + (self.next_rand() % h) as u8;
            if !self.contains((x, y), false) {
                self.food = (x, y);
                return;
            }
        }

        // Fallback scan if the board is nearly full
        for y in ARENA_TOP..=ARENA_BOTTOM {
            for x in ARENA_LEFT..=ARENA_RIGHT {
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
            self.body[i] = (37 + i as u8, 12);
        }

        self.spawn_food();
        draw_full_board(self);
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
    rng: 1,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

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
                draw_hud(&state);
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
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        if state.paused || state.game_over {
            return;
        }

        state.tick_acc += 1;
        if state.tick_acc < state.move_delay() {
            return;
        }
        state.tick_acc = 0;

        state.dir = state.next_dir;
        let (hx, hy) = state.body[state.head_idx];

        let (nx, ny) = match state.dir {
            Dir::Up => (hx, hy - 1),
            Dir::Down => (hx, hy + 1),
            Dir::Left => (hx - 1, hy),
            Dir::Right => (hx + 1, hy),
        };

        // Wall collision
        if nx < ARENA_LEFT || nx > ARENA_RIGHT || ny < ARENA_TOP || ny > ARENA_BOTTOM {
            trigger_game_over(&mut state);
            return;
        }

        let will_eat = (nx, ny) == state.food;

        // Self collision (vacating tail cell is safe when not growing)
        if state.contains((nx, ny), !will_eat) {
            trigger_game_over(&mut state);
            return;
        }

        // Turn previous head into a green body segment
        vga_buffer::write_char_at(hy as usize, hx as usize, 0xDB, Color::LightGreen, Color::Black);

        if !will_eat {
            // Erase old tail
            let tail_idx = (state.head_idx + MAX_LEN + 1 - state.len) % MAX_LEN;
            let (tx, ty) = state.body[tail_idx];
            vga_buffer::write_char_at(ty as usize, tx as usize, b' ', Color::Black, Color::Black);
        } else {
            state.len += 1;
            state.score += 1;
            if state.score > state.high_score {
                state.high_score = state.score;
            }
        }

        // Advance ring buffer head
        // Advance ring buffer head
        let new_head = (state.head_idx + 1) % MAX_LEN;
        state.head_idx = new_head;
        state.body[new_head] = (nx, ny);
        vga_buffer::write_char_at(ny as usize, nx as usize, 0xDB, Color::Yellow, Color::Black);

        if will_eat {
            crate::sound::play_eat();
            if state.len >= MAX_LEN {
                trigger_game_over(&mut state);
                return;
            }
            state.spawn_food();
            let (fx, fy) = state.food;
            vga_buffer::write_char_at(fy as usize, fx as usize, 0x04, Color::LightRed, Color::Black);
            draw_hud(&state);
        }
    });
}

fn trigger_game_over(state: &mut SnakeState) {
    crate::sound::play_game_over();
    state.game_over = true;
    draw_hud(state);
    draw_banner(11, "       GAME OVER!       ", Color::White, Color::Red);
    draw_banner(12, " [R/Enter] Retry [Q]Exit", Color::Yellow, Color::Red);
}

fn draw_banner(row: usize, text: &str, fg: Color, bg: Color) {
    let start_col = (WIDTH - text.len()) / 2;
    for (i, &b) in text.as_bytes().iter().enumerate() {
        vga_buffer::write_char_at(row, start_col + i, b, fg, bg);
    }
}

fn draw_hud(state: &SnakeState) {
    let status = if state.game_over {
        "OVER  "
    } else if state.paused {
        "PAUSED"
    } else {
        "PLAY  "
    };

    let mut hud = HudBuf::new();
    let _ = write!(
        hud,
        " SNAKE  Score:{:4}  Best:{:4}  [{}]  [WASD/Arrows] [P]Pause [R]Reset [Q]Exit",
        state.score, state.high_score, status
    );

    for (x, &byte) in hud.buf.iter().enumerate() {
        vga_buffer::write_char_at(0, x, byte, Color::White, Color::Blue);
    }
}

fn draw_full_board(state: &SnakeState) {
    // Clear arena rows 1..25
    for y in 1..25 {
        for x in 0..WIDTH {
            vga_buffer::write_char_at(y, x, b' ', Color::Black, Color::Black);
        }
    }

    draw_hud(state);

    // Double-line CP437 border around rows 1..=24
    vga_buffer::write_char_at(1, 0, 0xC9, Color::LightCyan, Color::Black);       // ╔
    vga_buffer::write_char_at(1, 79, 0xBB, Color::LightCyan, Color::Black);      // ╗
    vga_buffer::write_char_at(24, 0, 0xC8, Color::LightCyan, Color::Black);      // ╚
    vga_buffer::write_char_at(24, 79, 0xBC, Color::LightCyan, Color::Black);     // ╝

    for x in 1..79 {
        vga_buffer::write_char_at(1, x, 0xCD, Color::LightCyan, Color::Black);   // ═
        vga_buffer::write_char_at(24, x, 0xCD, Color::LightCyan, Color::Black);  // ═
    }
    for y in 2..24 {
        vga_buffer::write_char_at(y, 0, 0xBA, Color::LightCyan, Color::Black);   // ║
        vga_buffer::write_char_at(y, 79, 0xBA, Color::LightCyan, Color::Black);  // ║
    }

    // Draw initial snake
    for i in 0..state.len {
        let idx = (state.head_idx + MAX_LEN - i) % MAX_LEN;
        let (sx, sy) = state.body[idx];
        let color = if i == 0 { Color::Yellow } else { Color::LightGreen };
        vga_buffer::write_char_at(sy as usize, sx as usize, 0xDB, color, Color::Black);
    }

    // Draw initial food (CP437 diamond ♦)
    let (fx, fy) = state.food;
    vga_buffer::write_char_at(fy as usize, fx as usize, 0x04, Color::LightRed, Color::Black);
}