use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_gfx::{self, HEIGHT, WIDTH};

const HUD_H: isize = 16;
const FIRE_TOP: isize = HUD_H;
const FIRE_BOT: isize = HEIGHT as isize;
const FIRE_H: usize = (FIRE_BOT - FIRE_TOP) as usize; // 184 px
const MAX_HEAT: u8 = 63;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Palette indices for Fire Mode 13h:
// 0 = black background
// 1..=63 = heat ramp (updated dynamically when switching palette)
// 64 = HUD background
// 65 = HUD text
// 66 = HUD accent
const COL_BG: u8 = 0;
const COL_HUD_BG: u8 = 64;
const COL_TEXT: u8 = 65;
const COL_ACCENT: u8 = 66;

struct StrBuf {
    buf: [u8; 48],
    len: usize,
}

impl StrBuf {
    fn new() -> Self {
        Self { buf: [0; 48], len: 0 }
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

struct FireState {
    heat: [u8; WIDTH * FIRE_H],
    rng: u64,
    intensity: u8, // 0..=63
    wind: i32,     // -2..=2
    max_decay: u8, // 1..=6
    palette_idx: usize,
    palette_dirty: bool,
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
        let bottom_row = (FIRE_H - 1) * WIDTH;
        self.heat[bottom_row..bottom_row + WIDTH].fill(self.intensity);
    }

    fn palette_name(&self) -> &'static str {
        match self.palette_idx {
            1 => "BLUE",
            2 => "GRN ",
            _ => "FIRE",
        }
    }
}

static STATE: Mutex<FireState> = Mutex::new(FireState {
    heat: [0; WIDTH * FIRE_H],
    rng: 1,
    intensity: MAX_HEAT,
    wind: 0,
    max_decay: 3,
    palette_idx: 0,
    palette_dirty: true,
});

fn load_fire_palette(palette_idx: usize) {
    vga_gfx::set_palette_color(COL_BG, 0, 0, 0);
    vga_gfx::set_palette_color(COL_HUD_BG, 8, 12, 24);
    vga_gfx::set_palette_color(COL_TEXT, 63, 63, 63);
    vga_gfx::set_palette_color(COL_ACCENT, 63, 52, 16);

    for i in 1..=63u8 {
        let (r, g, b) = match palette_idx {
            // 1: Electric Blue -> Cyan -> White
            1 => {
                if i < 21 {
                    (0, 0, i * 3)
                } else if i < 42 {
                    (0, (i - 21) * 3, 63)
                } else {
                    ((i - 42) * 3, 63, 63)
                }
            }
            // 2: Toxic Green -> Yellow -> White
            2 => {
                if i < 21 {
                    (0, i * 3, 0)
                } else if i < 42 {
                    ((i - 21) * 3, 63, 0)
                } else {
                    (63, 63, (i - 42) * 3)
                }
            }
            // 0: Classic DOOM Fire (Black -> Red -> Yellow -> White)
            _ => {
                if i < 21 {
                    (i * 3, 0, 0)
                } else if i < 42 {
                    (63, (i - 21) * 3, 0)
                } else {
                    (63, 63, (i - 42) * 3)
                }
            }
        };
        vga_gfx::set_palette_color(i, r.min(63), g.min(63), b.min(63));
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_gfx::enter_mode_13h();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xDEAD_BEEF;
        state.intensity = MAX_HEAT;
        state.wind = 0;
        state.max_decay = 3;
        state.palette_idx = 0;
        state.heat.fill(0);
        state.apply_fuel();
        state.palette_dirty = true;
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
                state.intensity = (state.intensity + 6).min(MAX_HEAT);
                state.apply_fuel();
            }
            DecodedKey::Unicode('s' | 'S' | '-') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
                state.intensity = state.intensity.saturating_sub(6);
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
                state.palette_dirty = true;
            }
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

pub fn update() {
    let mut load_pal: Option<usize> = None;

    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let state = &mut *guard;

        if state.palette_dirty {
            state.palette_dirty = false;
            load_pal = Some(state.palette_idx);
        }

        // Keep bottom row fueled
        state.apply_fuel();

        // 1. Propagate heat upward across rows 1..FIRE_H
        let decay_mod = (state.max_decay as u64 + 1).max(2);
        let wind = state.wind;

        for y in 1..FIRE_H {
            let src_row = y * WIDTH;
            let dst_row = (y - 1) * WIDTH;
            for x in 0..WIDTH {
                let h = state.heat[src_row + x];
                if h == 0 {
                    state.heat[dst_row + x] = 0;
                } else {
                    let r = state.next_rand();
                    let decay = (r % decay_mod) as u8;
                    let shift = wind - (decay as i32) + 1;
                    let nx = (x as isize + shift as isize).clamp(0, (WIDTH - 1) as isize) as usize;
                    state.heat[dst_row + nx] = h.saturating_sub(decay);
                }
            }
        }

        // 2. Render to shared backbuffer
        let pal_name = state.palette_name();
        let intensity = state.intensity;
        let max_decay = state.max_decay;
        let heat_slice = &state.heat;

        vga_gfx::with_backbuffer(|buf| {
            // Fire area
            for y in 0..FIRE_H {
                let fb_off = (FIRE_TOP as usize + y) * WIDTH;
                let h_off = y * WIDTH;
                for x in 0..WIDTH {
                    buf[fb_off + x] = heat_slice[h_off + x];
                }
            }

            // Top HUD bar
            vga_gfx::fill_rect(buf, 0, 0, WIDTH as isize, HUD_H, COL_HUD_BG);
            let mut hud = StrBuf::new();
            let _ = write!(
                hud,
                "{} H:{:2} W:{:+2} D:{} Q:EXIT",
                pal_name, intensity, wind, max_decay
            );
            vga_gfx::draw_str_8x8(buf, 8, 4, hud.as_str(), COL_TEXT);
        });
    });

    if let Some(p_idx) = load_pal {
        load_fire_palette(p_idx);
    }

    vga_gfx::present();
}