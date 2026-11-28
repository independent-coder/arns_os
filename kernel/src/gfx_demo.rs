use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::DecodedKey;
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::interrupts;
use crate::vga_gfx::{self, FB_SIZE, HEIGHT, WIDTH};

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

struct DemoState {
    mode: u8, // 0 = Plasma, 1 = Pixel Fire, 2 = Primitives & Palette
    frame: u32,
    rng: u64,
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

fn setup_mode(&mut self, mode: u8) {
        self.mode = mode % 3;
        self.frame = 0;

        vga_gfx::with_backbuffer(|buf| {
            buf.fill(0);
            match self.mode {
                0 => load_plasma_palette(0),
                1 => {
                    load_fire_palette();
                    let start = (HEIGHT - 1) * WIDTH;
                    buf[start..start + WIDTH].fill(255);
                }
                _ => load_rainbow_palette(),
            }
        });
    }
}

static STATE: Mutex<DemoState> = Mutex::new(DemoState {
    mode: 0,
    frame: 0,
    rng: 1,
});

fn load_plasma_palette(phase: u8) {
    for i in 0..=255u8 {
        let a = i.wrapping_add(phase);
        let r = ((sin256(a) + 127) >> 2) as u8;
        let g = ((sin256(a.wrapping_add(85)) + 127) >> 2) as u8;
        let b = ((sin256(a.wrapping_add(170)) + 127) >> 2) as u8;
        vga_gfx::set_palette_color(i, r, g, b);
    }
}

fn load_fire_palette() {
    for i in 0..=255u8 {
        let (r, g, b) = if i < 64 {
            (i, 0, 0)
        } else if i < 128 {
            (63, i - 64, 0)
        } else if i < 192 {
            (63, 63, i - 128)
        } else {
            (63, 63, 63)
        };
        vga_gfx::set_palette_color(i, r, g, b);
    }
}

fn load_rainbow_palette() {
    vga_gfx::set_palette_color(0, 0, 0, 0);
    vga_gfx::set_palette_color(255, 63, 63, 63);
    for i in 1..255u8 {
        let r = ((sin256(i) + 127) >> 2) as u8;
        let g = ((sin256(i.wrapping_add(85)) + 127) >> 2) as u8;
        let b = ((sin256(i.wrapping_add(170)) + 127) >> 2) as u8;
        vga_gfx::set_palette_color(i, r, g, b);
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(mode: u8) {
    vga_gfx::enter_mode_13h();
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x1337_C0DE;
        state.setup_mode(mode);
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
            DecodedKey::Unicode(' ' | '\t' | 'c' | 'C') => {
                let next = (state.mode + 1) % 3;
                state.setup_mode(next);
            }
            DecodedKey::Unicode('1') => state.setup_mode(0),
            DecodedKey::Unicode('2') => state.setup_mode(1),
            DecodedKey::Unicode('3') => state.setup_mode(2),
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
        let t = state.frame;
        state.frame = state.frame.wrapping_add(1);

        vga_gfx::with_backbuffer(|buf| match state.mode {
            0 => render_plasma(buf, t),
            1 => render_pixel_fire(&mut state, buf),
            _ => render_primitives(buf, t),
        });
    });

    vga_gfx::present();
}

fn render_plasma(buf: &mut [u8; FB_SIZE], t: u32) {
    let t1 = (t.wrapping_mul(2)) as u8;
    let t2 = (t.wrapping_mul(3)) as u8;
    load_plasma_palette(t as u8);

    for y in 0..HEIGHT {
        let y_wave = sin256((y as u8).wrapping_mul(2).wrapping_add(t1));
        let row = y * WIDTH;
        for x in 0..WIDTH {
            let x_wave = sin256((x as u8).wrapping_mul(2).wrapping_sub(t2));
            let diag = sin256(((x + y) as u8).wrapping_add(t1));
            let val = ((x_wave + y_wave + diag) >> 2).wrapping_add(128) as u8;
            buf[row + x] = val;
        }
    }
}

fn render_pixel_fire(state: &mut DemoState, buf: &mut [u8; FB_SIZE]) {
    for y in 1..HEIGHT {
        let src_row = y * WIDTH;
        let dst_row = (y - 1) * WIDTH;
        for x in 0..WIDTH {
            let heat = buf[src_row + x];
            if heat == 0 {
                buf[dst_row + x] = 0;
            } else {
                let r = state.next_rand();
                let decay = (r & 3) as u8;
                let shift = ((r >> 2) & 3) as isize - 1;
                let nx = (x as isize + shift).clamp(0, (WIDTH - 1) as isize) as usize;
                buf[dst_row + nx] = heat.saturating_sub(decay);
            }
        }
    }
}

fn render_primitives(buf: &mut [u8; FB_SIZE], t: u32) {
    buf.fill(0);

    // 16x16 grid showing all 256 palette colors at top-left
    for c in 0..256usize {
        let gx = (c % 16) * 6 + 10;
        let gy = (c / 16) * 6 + 10;
        vga_gfx::fill_rect(buf, gx as isize, gy as isize, 5, 5, c as u8);
    }

    // Animated bouncing circle & rotating cross on the right
    let cx = 210 + (sin256((t * 2) as u8) as isize * 45) / 127;
    let cy = 100 + (sin256((t * 3 + 64) as u8) as isize * 45) / 127;

    for r in (10..=40).step_by(6) {
        let col = ((t as usize * 3 + r) & 0xFF) as u8;
        vga_gfx::draw_circle(buf, cx, cy, r as isize, col.max(1));
    }

    let lx = 210 + (sin256((t * 4) as u8) as isize * 70) / 127;
    let ly = 100 + (sin256((t * 4 + 64) as u8) as isize * 70) / 127;
    vga_gfx::draw_line(buf, 210, 100, lx, ly, 255);
}