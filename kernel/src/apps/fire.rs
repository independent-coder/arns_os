use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::interrupts;

const HUD_H: usize = 24;
const CELL: usize = 4;
const MAX_HEAT: u8 = 63;

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct FireState {
    gw: usize,
    gh: usize,
    heat: Vec<u8>,
    rng: u64,
    intensity: u8, // 0..=63
    wind: i32,     // -2..=2
    max_decay: u8, // 1..=6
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
        if self.gw == 0 || self.gh == 0 {
            return;
        }
        let bottom_row = (self.gh - 1) * self.gw;
        self.heat[bottom_row..bottom_row + self.gw].fill(self.intensity);
    }

    fn palette_name(&self) -> &'static str {
        match self.palette_idx {
            1 => "BLUE",
            2 => "GRN ",
            _ => "FIRE",
        }
    }

    #[inline]
    fn heat_rgb(&self, i: u8) -> (u8, u8, u8) {
        if i == 0 {
            return (0, 0, 0);
        }
        let (r6, g6, b6) = match self.palette_idx {
            1 => {
                if i < 21 {
                    (0, 0, i * 3)
                } else if i < 42 {
                    (0, (i - 21) * 3, 63)
                } else {
                    ((i - 42) * 3, 63, 63)
                }
            }
            2 => {
                if i < 21 {
                    (0, i * 3, 0)
                } else if i < 42 {
                    ((i - 21) * 3, 63, 0)
                } else {
                    (63, 63, (i - 42) * 3)
                }
            }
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
        (
            r6.min(63) << 2,
            g6.min(63) << 2,
            b6.min(63) << 2,
        )
    }
}

static STATE: Mutex<FireState> = Mutex::new(FireState {
    gw: 0,
    gh: 0,
    heat: Vec::new(),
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
    let (fb_w, fb_h) = fb::dimensions();
    let gw = (fb_w / CELL).max(1);
    let gh = (fb_h.saturating_sub(HUD_H) / CELL).max(1);

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.gw = gw;
        state.gh = gh;
        state.heat = vec![0; gw * gh];
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0xDEAD_BEEF;
        state.intensity = MAX_HEAT;
        state.wind = 0;
        state.max_decay = 3;
        state.palette_idx = 0;
        state.apply_fuel();
    });

    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
    STATE.lock().heat = Vec::new();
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
            }
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

pub fn update() {
    let (fb_w, _) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let state = &mut *guard;
        let gw = state.gw;
        let gh = state.gh;
        if gw == 0 || gh == 0 {
            return;
        }

        state.apply_fuel();

        let decay_mod = (state.max_decay as u64 + 1).max(2);
        let wind = state.wind;

        for y in 1..gh {
            let src_row = y * gw;
            let dst_row = (y - 1) * gw;
            for x in 0..gw {
                let h = state.heat[src_row + x];
                if h == 0 {
                    state.heat[dst_row + x] = 0;
                } else {
                    let r = state.next_rand();
                    let decay = (r % decay_mod) as u8;
                    let shift = wind - (decay as i32) + 1;
                    let nx = (x as isize + shift as isize).clamp(0, (gw - 1) as isize) as usize;
                    state.heat[dst_row + nx] = h.saturating_sub(decay);
                }
            }
        }

        fb::with_fb(|f| render(state, f, fb_w));
    });
}

fn render(state: &FireState, f: &mut Framebuffer, fb_w: usize) {
    f.fill_rect(0, 0, fb_w, HUD_H, 20, 28, 46);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 255, 140, 40);
    let hud = format!(
        "DOOM FIRE [{}] | Heat:{:2} (W/S) | Wind:{:+2} (A/D) | Decay:{} (Z/X) | C:Palette | Q:Exit",
        state.palette_name(),
        state.intensity,
        state.wind,
        state.max_decay
    );
    f.draw_str_8x8(8, 8, &hud, 235, 240, 250, 1);

    let mut pal32 = [0u32; 64];
    for i in 0..64 {
        let (r, g, b) = state.heat_rgb(i as u8);
        pal32[i] = f.pack_rgb(r, g, b);
    }

    let stride = f.stride();
    let fb_h = f.height();
    let row_px = (state.gw * CELL).min(fb_w);
    if let Some(buf) = f.backbuffer_u32_mut() {
        for y in 0..state.gh {
            let py = HUD_H + y * CELL;
            if py >= fb_h {
                break;
            }
            let row = y * state.gw;
            let base = py * stride;
            let mut dx = 0usize;
            for x in 0..state.gw {
                let px = pal32[(state.heat[row + x] as usize) & 63];
                let end = (dx + CELL).min(row_px);
                buf[base + dx..base + end].fill(px);
                dx += CELL;
            }
            for dy in 1..CELL {
                if py + dy >= fb_h {
                    break;
                }
                let dst = (py + dy) * stride;
                buf.copy_within(base..base + row_px, dst);
            }
        }
    } else {
        for y in 0..state.gh {
            let py = HUD_H + y * CELL;
            let row = y * state.gw;
            for x in 0..state.gw {
                let (r, g, b) = state.heat_rgb(state.heat[row + x]);
                f.fill_rect(x * CELL, py, CELL, CELL, r, g, b);
            }
        }
    }

    fb::tick_and_draw_fps(f);
}
