use alloc::format;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb;

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 200;
pub const FB_SIZE: usize = WIDTH * HEIGHT;

static IN_MODE_13H: AtomicBool = AtomicBool::new(false);
static SHOW_FPS: AtomicBool = AtomicBool::new(true);
static FPS_FRAMES: AtomicU32 = AtomicU32::new(0);
static FPS_LAST_TICK: AtomicU64 = AtomicU64::new(0);
static FPS_CURRENT: AtomicU32 = AtomicU32::new(0);
static BACKBUFFER: Mutex<[u8; FB_SIZE]> = Mutex::new([0; FB_SIZE]);
static PALETTE: Mutex<[(u8, u8, u8); 256]> = Mutex::new([(0, 0, 0); 256]);

pub fn toggle_fps() -> bool {
    let next = !SHOW_FPS.load(Ordering::Relaxed);
    SHOW_FPS.store(next, Ordering::Relaxed);
    next
}

pub fn show_fps() -> bool {
    SHOW_FPS.load(Ordering::Relaxed)
}

pub fn is_mode_13h() -> bool {
    IN_MODE_13H.load(Ordering::Relaxed)
}

pub fn enter_mode_13h() {
    cpu_interrupts::without_interrupts(|| {
        if IN_MODE_13H.load(Ordering::Relaxed) {
            return;
        }
        fb::clear(0, 0, 0);
        BACKBUFFER.lock().fill(0);
        IN_MODE_13H.store(true, Ordering::Relaxed);
    });
}

pub fn exit_mode_13h() {
    cpu_interrupts::without_interrupts(|| {
        if !IN_MODE_13H.load(Ordering::Relaxed) {
            return;
        }
        IN_MODE_13H.store(false, Ordering::Relaxed);
    });
    crate::vga_buffer::clear_screen();
}

/// Set one entry in the 256-color software palette (r, g, b are 6-bit: 0..=63).
pub fn set_palette_color(index: u8, r: u8, g: u8, b: u8) {
    let mut pal = PALETTE.lock();
    pal[index as usize] = (
        ((r & 0x3F) << 2) | ((r & 0x3F) >> 4),
        ((g & 0x3F) << 2) | ((g & 0x3F) >> 4),
        ((b & 0x3F) << 2) | ((b & 0x3F) >> 4),
    );
}

pub fn clear(color: u8) {
    BACKBUFFER.lock().fill(color);
}

#[inline]
pub fn put_pixel(buf: &mut [u8; FB_SIZE], x: isize, y: isize, color: u8) {
    if x >= 0 && x < WIDTH as isize && y >= 0 && y < HEIGHT as isize {
        buf[(y as usize) * WIDTH + (x as usize)] = color;
    }
}

pub fn fill_rect(buf: &mut [u8; FB_SIZE], x: isize, y: isize, w: isize, h: isize, color: u8) {
    let x0 = x.max(0).min(WIDTH as isize) as usize;
    let y0 = y.max(0).min(HEIGHT as isize) as usize;
    let x1 = (x + w).max(0).min(WIDTH as isize) as usize;
    let y1 = (y + h).max(0).min(HEIGHT as isize) as usize;

    for py in y0..y1 {
        let row = py * WIDTH;
        buf[row + x0..row + x1].fill(color);
    }
}

pub fn draw_line(
    buf: &mut [u8; FB_SIZE],
    mut x0: isize,
    mut y0: isize,
    x1: isize,
    y1: isize,
    color: u8,
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;

    loop {
        put_pixel(buf, x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

pub fn draw_circle(buf: &mut [u8; FB_SIZE], cx: isize, cy: isize, radius: isize, color: u8) {
    let mut x = radius;
    let mut y = 0;
    let mut err = 1 - x;

    while x >= y {
        put_pixel(buf, cx + x, cy + y, color);
        put_pixel(buf, cx + y, cy + x, color);
        put_pixel(buf, cx - y, cy + x, color);
        put_pixel(buf, cx - x, cy + y, color);
        put_pixel(buf, cx - x, cy - y, color);
        put_pixel(buf, cx - y, cy - x, color);
        put_pixel(buf, cx + y, cy - x, color);
        put_pixel(buf, cx + x, cy - y, color);
        y += 1;
        if err < 0 {
            err += 2 * y + 1;
        } else {
            x -= 1;
            err += 2 * (y - x + 1);
        }
    }
}

pub fn draw_char_8x8(buf: &mut [u8; FB_SIZE], x: isize, y: isize, ch: u8, color: u8) {
    if let Some(glyph) = BASIC_FONTS.get(ch as char) {
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..8usize {
                if (bits & (1 << col)) != 0 {
                    put_pixel(buf, x + col as isize, y + row as isize, color);
                }
            }
        }
    }
}

pub fn draw_str_8x8(buf: &mut [u8; FB_SIZE], mut x: isize, y: isize, s: &str, color: u8) {
    for &b in s.as_bytes() {
        draw_char_8x8(buf, x, y, b, color);
        x += 8;
    }
}

pub fn draw_str(buf: &mut [u8; FB_SIZE], x: isize, y: isize, s: &str, color: u8) {
    draw_str_8x8(buf, x, y, s, color);
}

pub fn with_backbuffer<F, R>(f: F) -> R
where
    F: FnOnce(&mut [u8; FB_SIZE]) -> R,
{
    let mut buf = BACKBUFFER.lock();
    f(&mut buf)
}

/// Blit the shared 320x200 backbuffer upscaled & centered onto the HD framebuffer.
pub fn present() {
    let now = crate::interrupts::ticks();
    let frames = FPS_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    let last = FPS_LAST_TICK.load(Ordering::Relaxed);
    let elapsed = now.wrapping_sub(last);
    if elapsed >= crate::interrupts::TIMER_HZ / 2 {
        let fps = (frames as u64 * crate::interrupts::TIMER_HZ) / elapsed.max(1);
        FPS_CURRENT.store(fps as u32, Ordering::Relaxed);
        FPS_FRAMES.store(0, Ordering::Relaxed);
        FPS_LAST_TICK.store(now, Ordering::Relaxed);
    }

    cpu_interrupts::without_interrupts(|| {
        if is_mode_13h() {
            let buf = BACKBUFFER.lock();
            let pal = PALETTE.lock();
            fb::blit_indexed_scaled(&buf, &pal);
            if SHOW_FPS.load(Ordering::Relaxed) {
                let fps = FPS_CURRENT.load(Ordering::Relaxed);
                let label = format!("FPS:{:>2}", fps);
                let (fb_w, _) = fb::dimensions();
                let bw = label.len() * 8 + 8;
                let bx = fb_w.saturating_sub(bw + 4);
                fb::with_fb(|f| {
                    f.fill_rect(bx, 4, bw, 14, 12, 16, 26);
                    f.draw_str_8x8(bx + 4, 7, &label, 120, 255, 140, 1);
                });
            }
        }
    });
}
