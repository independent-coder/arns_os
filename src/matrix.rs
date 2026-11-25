use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::interrupts;
use crate::vga_buffer::{self, Color};

const WIDTH: usize = 80;
const HEIGHT: i16 = 25;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct Column {
    y: i16,
    len: i16,
    speed: u8,
    counter: u8,
}

struct MatrixState {
    cols: [Column; WIDTH],
    rng: u64,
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
    }; WIDTH],
    rng: 1,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

    let mut state = STATE.lock();
    state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xCAFE_BABE;
    for i in 0..WIDTH {
        state.reset_col(i, true);
    }

    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
}

pub fn update() {
    let mut state = STATE.lock();

    for x in 0..WIDTH {
        state.cols[x].counter += 1;
        if state.cols[x].counter < state.cols[x].speed {
            continue;
        }
        state.cols[x].counter = 0;

        let y = state.cols[x].y;
        let len = state.cols[x].len;

        // 1. Bright white leading character
        if y >= 0 && y < HEIGHT {
            let ch = state.rand_char();
            vga_buffer::write_char_at(y as usize, x, ch, Color::White, Color::Black);
        }

        // 2. Light green just behind the head
        let body1 = y - 1;
        if body1 >= 0 && body1 < HEIGHT {
            let ch = state.rand_char();
            vga_buffer::write_char_at(body1 as usize, x, ch, Color::LightGreen, Color::Black);
        }

        // 3. Dark green for the fading trail
        let body2 = y - 4;
        if body2 >= 0 && body2 < HEIGHT {
            let ch = state.rand_char();
            vga_buffer::write_char_at(body2 as usize, x, ch, Color::Green, Color::Black);
        }

        // 4. Erase the tail
        let tail = y - len;
        if tail >= 0 && tail < HEIGHT {
            vga_buffer::write_char_at(tail as usize, x, b' ', Color::Black, Color::Black);
        }

        state.cols[x].y += 1;
        if state.cols[x].y - len > HEIGHT {
            state.reset_col(x, false);
        }
    }
}