use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_buffer::{self, Color};

const WIDTH: usize = 80;
const FIRE_HEIGHT: usize = 24; // Rows 0..23 for fire
const HUD_ROW: usize = 24;     // Row 24 reserved for control bar
const MAX_HEAT: u8 = 35;

static ACTIVE: AtomicBool = AtomicBool::new(false);

type Palette = [(u8, Color, Color); 14];

const PALETTE_FIRE: Palette = [
    (b' ', Color::Black, Color::Black),
    (0xB0, Color::Red, Color::Black),
    (0xB1, Color::Red, Color::Black),
    (0xB2, Color::Red, Color::Black),
    (0xDB, Color::Red, Color::Black),
    (0xB0, Color::LightRed, Color::Red),
    (0xB1, Color::LightRed, Color::Red),
    (0xB2, Color::LightRed, Color::Red),
    (0xDB, Color::LightRed, Color::Black),
    (0xB0, Color::Yellow, Color::Red),
    (0xB1, Color::Yellow, Color::Red),
    (0xB2, Color::Yellow, Color::Red),
    (0xDB, Color::Yellow, Color::Black),
    (0xDB, Color::White, Color::Black),
];

const PALETTE_BLUE: Palette = [
    (b' ', Color::Black, Color::Black),
    (0xB0, Color::Blue, Color::Black),
    (0xB1, Color::Blue, Color::Black),
    (0xB2, Color::Blue, Color::Black),
    (0xDB, Color::Blue, Color::Black),
    (0xB0, Color::LightBlue, Color::Blue),
    (0xB1, Color::LightBlue, Color::Blue),
    (0xB2, Color::LightBlue, Color::Blue),
    (0xDB, Color::LightBlue, Color::Black),
    (0xB0, Color::LightCyan, Color::Cyan),
    (0xB1, Color::LightCyan, Color::Cyan),
    (0xB2, Color::LightCyan, Color::Cyan),
    (0xDB, Color::LightCyan, Color::Black),
    (0xDB, Color::White, Color::Black),
];

const PALETTE_TOXIC: Palette = [
    (b' ', Color::Black, Color::Black),
    (0xB0, Color::Green, Color::Black),
    (0xB1, Color::Green, Color::Black),
    (0xB2, Color::Green, Color::Black),
    (0xDB, Color::Green, Color::Black),
    (0xB0, Color::LightGreen, Color::Green),
    (0xB1, Color::LightGreen, Color::Green),
    (0xB2, Color::LightGreen, Color::Green),
    (0xDB, Color::LightGreen, Color::Black),
    (0xB0, Color::Yellow, Color::Green),
    (0xB1, Color::Yellow, Color::Green),
    (0xB2, Color::Yellow, Color::Green),
    (0xDB, Color::Yellow, Color::Black),
    (0xDB, Color::White, Color::Black),
];

struct FireState {
    pixels: [u8; WIDTH * FIRE_HEIGHT],
    rng: u64,
    intensity: u8,
    wind: i32,
    max_decay: u8,
    palette_idx: usize,
}

impl FireState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0xD1B5_4A32_D192_ED03;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn apply_fuel(&mut self) {
        let bottom_row = (FIRE_HEIGHT - 1) * WIDTH;
        for x in 0..WIDTH {
            self.pixels[bottom_row + x] = self.intensity;
        }
    }

    fn palette(&self) -> (&'static Palette, &'static str) {
        match self.palette_idx {
            1 => (&PALETTE_BLUE, "BLUE"),
            2 => (&PALETTE_TOXIC, "GRN "),
            _ => (&PALETTE_FIRE, "FIRE"),
        }
    }
}

// Tiny stack-allocated formatter for the 80-char HUD bar (no heap required)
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

static STATE: Mutex<FireState> = Mutex::new(FireState {
    pixels: [0; WIDTH * FIRE_HEIGHT],
    rng: 1,
    intensity: MAX_HEAT,
    wind: 0,
    max_decay: 3,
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
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xDEAD_BEEF;
        state.intensity = MAX_HEAT;
        state.wind = 0;
        state.max_decay = 3;
        state.palette_idx = 0;
        state.pixels.fill(0);
        state.apply_fuel();
        draw_hud(&state);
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
            DecodedKey::Unicode('w' | 'W' | '+') | DecodedKey::RawKey(KeyCode::ArrowUp) => {
                state.intensity = (state.intensity + 5).min(MAX_HEAT);
                state.apply_fuel();
            }
            DecodedKey::Unicode('s' | 'S' | '-') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
                state.intensity = state.intensity.saturating_sub(5);
                state.apply_fuel();
            }
            DecodedKey::Unicode('a' | 'A') | DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                state.wind = (state.wind - 1).max(-2);
            }
            DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::ArrowRight) => {
                state.wind = (state.wind + 1).min(2);
            }
            DecodedKey::Unicode('z' | 'Z') => {
                state.max_decay = (state.max_decay.saturating_sub(1)).max(1);
            }
            DecodedKey::Unicode('x' | 'X') => {
                state.max_decay = (state.max_decay + 1).min(6);
            }
            DecodedKey::Unicode('c' | 'C') => {
                state.palette_idx = (state.palette_idx + 1) % 3;
            }
            _ => return,
        }

        if !should_stop {
            draw_hud(&state);
        }
    });

    if should_stop {
        stop();
    }
}

fn draw_hud(state: &FireState) {
    let (_, pal_name) = state.palette();
    let mut hud = HudBuf::new();
    let _ = write!(
        hud,
        " [W/S]Heat:{:2}  [A/D]Wind:{:+2}  [Z/X]Decay:{}  [C]Col:{}  [Q/Esc]Exit",
        state.intensity, state.wind, state.max_decay, pal_name
    );

    for (x, &byte) in hud.buf.iter().enumerate() {
        vga_buffer::write_char_at(HUD_ROW, x, byte, Color::White, Color::Blue);
    }
}

pub fn update() {
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();

        // 1. Propagate heat upward across rows 1..FIRE_HEIGHT
        for x in 0..WIDTH {
            for y in 1..FIRE_HEIGHT {
                let src = y * WIDTH + x;
                let heat = state.pixels[src];

                if heat == 0 {
                    state.pixels[(y - 1) * WIDTH + x] = 0;
                } else {
                    let decay = (state.next_rand() % (state.max_decay as u64 + 1)) as u8;
                    let shift = state.wind - (decay as i32) + 1;
                    let dst_x = (x as i32 + shift).rem_euclid(WIDTH as i32) as usize;
                    state.pixels[(y - 1) * WIDTH + dst_x] = heat.saturating_sub(decay);
                }
            }
        }

        // 2. Render fire rows 0..FIRE_HEIGHT
        let (palette, _) = state.palette();
        for y in 0..FIRE_HEIGHT {
            for x in 0..WIDTH {
                let heat = state.pixels[y * WIDTH + x] as usize;
                let idx = (heat * (palette.len() - 1)) / MAX_HEAT as usize;
                let (ch, fg, bg) = palette[idx];
                vga_buffer::write_char_at(y, x, ch, fg, bg);
            }
        }
    });
}