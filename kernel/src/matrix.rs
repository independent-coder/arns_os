use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::DecodedKey;
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_buffer::{self, Color};

const MAX_WIDTH: usize = 160;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// (Head, Bright trail, Dark trail)
const PALETTES: [(Color, Color, Color); 6] = [
    (Color::White, Color::LightGreen, Color::Green),   // 1: Classic Matrix
    (Color::White, Color::LightCyan, Color::Cyan),     // 2: Cyber Cyan
    (Color::Yellow, Color::LightRed, Color::Red),      // 3: Red Pill
    (Color::White, Color::Pink, Color::Magenta),       // 4: Synthwave
    (Color::White, Color::Yellow, Color::Brown),       // 5: Amber CRT
    (Color::White, Color::LightBlue, Color::Blue),     // 6: Ice Blue
];

#[derive(Clone, Copy)]
struct Column {
    y: i16,
    len: i16,
    speed: u8,
    counter: u8,
}

struct MatrixState {
    cols: [Column; MAX_WIDTH],
    rng: u64,
    palette_idx: usize,
}

impl MatrixState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn rand_char(&mut self) -> u8 {
        // Printable ASCII characters from '!' (33) to '~' (126)
        33 + (self.next_rand() % 94) as u8
    }

    fn reset_col(&mut self, i: usize, stagger: bool) {
        let offset = if stagger {
            (self.next_rand() % 30) as i16
        } else {
            (self.next_rand() % 12) as i16
        };
        self.cols[i] = Column {
            y: -offset,
            len: 5 + (self.next_rand() % 14) as i16,
            speed: 1 + (self.next_rand() % 2) as u8, // 1 = fast, 2 = slower
            counter: 0,
        };
    }
}

static STATE: Mutex<MatrixState> = Mutex::new(MatrixState {
    cols: [Column {
        y: 0,
        len: 8,
        speed: 1,
        counter: 0,
    }; MAX_WIDTH],
    rng: 1,
    palette_idx: 0,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xCAFE_BABE;
        state.palette_idx = 0;
        let (w, _) = vga_buffer::dims();
        let w = w.min(MAX_WIDTH);
        for i in 0..w {
            state.reset_col(i, true);
        }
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
            DecodedKey::Unicode('c' | 'C' | ' ' | '\t') => {
                state.palette_idx = (state.palette_idx + 1) % PALETTES.len();
            }
            DecodedKey::Unicode(d @ '1'..='6') => {
                state.palette_idx = (d as u8 - b'1') as usize;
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
        let (head_col, bright_col, dark_col) = PALETTES[state.palette_idx];

        let (w, h) = vga_buffer::dims();
        let w = w.min(MAX_WIDTH);
        let h = h as i16;

        for x in 0..w {
            state.cols[x].counter += 1;
            if state.cols[x].counter < state.cols[x].speed {
                continue;
            }
            state.cols[x].counter = 0;

            let y = state.cols[x].y;
            let len = state.cols[x].len;

            // 1. Bright leading character
            if y >= 0 && y < h {
                let ch = state.rand_char();
                vga_buffer::write_char_at(y as usize, x, ch, head_col, Color::Black);
            }

            // 2. Bright trail just behind the head
            let body1 = y - 1;
            if body1 >= 0 && body1 < h {
                let ch = state.rand_char();
                vga_buffer::write_char_at(body1 as usize, x, ch, bright_col, Color::Black);
            }

            // 3. Darker fading trail
            let body2 = y - 4;
            if body2 >= 0 && body2 < h {
                let ch = state.rand_char();
                vga_buffer::write_char_at(body2 as usize, x, ch, dark_col, Color::Black);
            }

            // 4. Erase the tail
            let tail = y - len;
            if tail >= 0 && tail < h {
                vga_buffer::write_char_at(tail as usize, x, b' ', Color::Black, Color::Black);
            }

            state.cols[x].y += 1;
            if state.cols[x].y - len > h {
                state.reset_col(x, false);
            }
        }
    });
}