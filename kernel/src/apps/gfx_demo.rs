use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::DecodedKey;
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::interrupts;

const HUD_H: usize = 24;
const CELL: usize = 4;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Quarter-wave sine table: round(127 * sin(i * pi / 128)) for i in 0..=64
const QUARTER_SIN: [u8; 65] = [
    0, 3, 6, 9, 12, 16, 19, 22,
    25, 28, 31, 34, 37, 40, 43, 46,
    49, 51, 54, 57, 60, 63, 65, 68,
    71, 73, 76, 78, 81, 83, 85, 88,
    90, 92, 94, 96, 98, 100, 102, 104,
    106, 107, 109, 111, 112, 113, 115, 116,
    117, 118, 120, 121, 122, 122, 123, 124,
    125, 125, 126, 126, 126, 127, 127, 127,
    127,
];

#[inline]
fn sin256(a: u8) -> i16 {
    let idx = (a & 0x3F) as usize;
    match a >> 6 {
        0 => QUARTER_SIN[idx] as i16,
        1 => QUARTER_SIN[64 - idx] as i16,
        2 => -(QUARTER_SIN[idx] as i16),
        _ => -(QUARTER_SIN[64 - idx] as i16),
    }
}

#[inline]
fn rainbow_rgb(a: u8) -> (u8, u8, u8) {
    (
        (sin256(a) + 128).clamp(0, 255) as u8,
        (sin256(a.wrapping_add(85)) + 128).clamp(0, 255) as u8,
        (sin256(a.wrapping_add(170)) + 128).clamp(0, 255) as u8,
    )
}

#[inline]
fn fire_rgb(i: u8) -> (u8, u8, u8) {
    if i < 64 {
        (i << 2, 0, 0)
    } else if i < 128 {
        (255, (i - 64) << 2, 0)
    } else if i < 192 {
        (255, 255, (i - 128) << 2)
    } else {
        (255, 255, 255)
    }
}

struct DemoState {
    mode: u8, // 0 = Plasma, 1 = Pixel Fire, 2 = HD RGB Test
    frame: u32,
    rng: u64,
    gw: usize,
    gh: usize,
    fire_buf: Vec<u8>,
}

impl DemoState {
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

    fn setup_mode(&mut self, mode: u8, fb_w: usize, fb_h: usize) {
        self.mode = mode % 3;
        self.frame = 0;
        self.gw = (fb_w / CELL).max(1);
        self.gh = (fb_h.saturating_sub(HUD_H) / CELL).max(1);
        if self.mode == 1 {
            let len = self.gw * self.gh;
            self.fire_buf = vec![0; len];
            let start = (self.gh - 1) * self.gw;
            self.fire_buf[start..start + self.gw].fill(255);
        } else {
            self.fire_buf = Vec::new();
        }
    }
}

static STATE: Mutex<DemoState> = Mutex::new(DemoState {
    mode: 0,
    frame: 0,
    rng: 1,
    gw: 0,
    gh: 0,
    fire_buf: Vec::new(),
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(mode: u8) {
    let (fb_w, fb_h) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x1337_C0DE;
        state.setup_mode(mode, fb_w, fb_h);
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
    STATE.lock().fire_buf = Vec::new();
}

pub fn handle_key(key: DecodedKey) {
    let mut should_stop = false;
    let (fb_w, fb_h) = fb::dimensions();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        match key {
            DecodedKey::Unicode('q' | 'Q' | '\x1b') => {
                should_stop = true;
            }
            DecodedKey::Unicode(' ' | '\t' | 'c' | 'C') => {
                let next = (state.mode + 1) % 3;
                state.setup_mode(next, fb_w, fb_h);
            }
            DecodedKey::Unicode('1') => state.setup_mode(0, fb_w, fb_h),
            DecodedKey::Unicode('2') => state.setup_mode(1, fb_w, fb_h),
            DecodedKey::Unicode('3') => state.setup_mode(2, fb_w, fb_h),
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

pub fn update() {
    let (fb_w, fb_h) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        let t = state.frame;
        state.frame = state.frame.wrapping_add(1);

        fb::with_fb(|f| {
            let mode_name = match state.mode {
                0 => "1:PLASMA",
                1 => "2:FIRE",
                _ => "3:RGB TEST",
            };
            f.fill_rect(0, 0, fb_w, HUD_H, 16, 22, 36);
            f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);
            let hud = format!("GFX HD [{}] | 1-3 / Space: Switch Mode | Q/Esc: Exit", mode_name);
            f.draw_str_8x8(8, 8, &hud, 220, 240, 255, 1);

            match state.mode {
                0 => render_plasma(f, state.gw, state.gh, t),
                1 => render_pixel_fire(&mut state, f),
                _ => render_rgb_test(f, fb_w, fb_h, t),
            }
            fb::tick_and_draw_fps(f);
        });
    });
}

fn render_plasma(f: &mut Framebuffer, gw: usize, gh: usize, t: u32) {
    let t1 = (t.wrapping_mul(2)) as u8;
    let t2 = (t.wrapping_mul(3)) as u8;
    let phase = t as u8;

    let mut pal32 = [0u32; 256];
    for i in 0..256 {
        let (r, g, b) = rainbow_rgb((i as u8).wrapping_add(phase));
        pal32[i] = f.pack_rgb(r, g, b);
    }

    let stride = f.stride();
    let fb_w = f.width();
    let fb_h = f.height();
    let row_px = (gw * CELL).min(fb_w);
    if let Some(buf) = f.backbuffer_u32_mut() {
        for y in 0..gh {
            let py = HUD_H + y * CELL;
            if py >= fb_h {
                break;
            }
            let y_wave = sin256((y as u8).wrapping_mul(2).wrapping_add(t1));
            let base = py * stride;
            let mut dx = 0usize;
            for x in 0..gw {
                let x_wave = sin256((x as u8).wrapping_mul(2).wrapping_sub(t2));
                let diag = sin256(((x + y) as u8).wrapping_add(t1));
                let val = ((x_wave + y_wave + diag) >> 2).wrapping_add(128) as u8;
                let px = pal32[val as usize];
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
        for y in 0..gh {
            let y_wave = sin256((y as u8).wrapping_mul(2).wrapping_add(t1));
            let py = HUD_H + y * CELL;
            for x in 0..gw {
                let x_wave = sin256((x as u8).wrapping_mul(2).wrapping_sub(t2));
                let diag = sin256(((x + y) as u8).wrapping_add(t1));
                let val = ((x_wave + y_wave + diag) >> 2).wrapping_add(128) as u8;
                let (r, g, b) = rainbow_rgb(val.wrapping_add(phase));
                f.fill_rect(x * CELL, py, CELL, CELL, r, g, b);
            }
        }
    }
}

fn render_pixel_fire(state: &mut DemoState, f: &mut Framebuffer) {
    let gw = state.gw;
    let gh = state.gh;
    if gw == 0 || gh == 0 || state.fire_buf.len() < gw * gh {
        return;
    }

    for y in 1..gh {
        let src_row = y * gw;
        let dst_row = (y - 1) * gw;
        for x in 0..gw {
            let heat = state.fire_buf[src_row + x];
            if heat == 0 {
                state.fire_buf[dst_row + x] = 0;
            } else {
                let r = state.next_rand();
                let decay = (r & 3) as u8;
                let shift = ((r >> 2) & 3) as isize - 1;
                let nx = (x as isize + shift).clamp(0, (gw - 1) as isize) as usize;
                state.fire_buf[dst_row + nx] = heat.saturating_sub(decay);
            }
        }
    }

    let mut pal32 = [0u32; 256];
    for i in 0..256 {
        let (r, g, b) = fire_rgb(i as u8);
        pal32[i] = f.pack_rgb(r, g, b);
    }
    let stride = f.stride();
    let fb_w = f.width();
    let fb_h = f.height();
    let row_px = (gw * CELL).min(fb_w);
    if let Some(buf) = f.backbuffer_u32_mut() {
        for y in 0..gh {
            let py = HUD_H + y * CELL;
            if py >= fb_h {
                break;
            }
            let row = y * gw;
            let base = py * stride;
            let mut dx = 0usize;
            for x in 0..gw {
                let px = pal32[state.fire_buf[row + x] as usize];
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
        for y in 0..gh {
            let py = HUD_H + y * CELL;
            let row = y * gw;
            for x in 0..gw {
                let (r, g, b) = fire_rgb(state.fire_buf[row + x]);
                f.fill_rect(x * CELL, py, CELL, CELL, r, g, b);
            }
        }
    }
}

fn render_rgb_test(f: &mut Framebuffer, fb_w: usize, fb_h: usize, t: u32) {
    let view_h = fb_h.saturating_sub(HUD_H);
    f.fill_rect(0, HUD_H, fb_w, view_h, 10, 14, 24);

    // 16x16 color palette grid on the left
    let tile = 20usize;
    for c in 0..256usize {
        let gx = 24 + (c % 16) * (tile + 2);
        let gy = HUD_H + 24 + (c / 16) * (tile + 2);
        let (r, g, b) = rainbow_rgb((c as u8).wrapping_add(t as u8));
        f.fill_rect(gx, gy, tile, tile, r, g, b);
    }

    // Smooth RGB gradient bars on the right
    let rx = 24 + 16 * (tile + 2) + 32;
    let bar_w = fb_w.saturating_sub(rx + 24);
    if bar_w > 16 {
        for x in 0..bar_w {
            let v = ((x * 255) / bar_w) as u8;
            f.fill_rect(rx + x, HUD_H + 40, 1, 48, v, 0, 0);
            f.fill_rect(rx + x, HUD_H + 104, 1, 48, 0, v, 0);
            f.fill_rect(rx + x, HUD_H + 168, 1, 48, 0, 0, v);
            let (r, g, b) = rainbow_rgb(v.wrapping_add(t as u8));
            f.fill_rect(rx + x, HUD_H + 232, 1, 64, r, g, b);
        }
    }
}
