use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::mouse;

const HUD_H: usize = 20;
const SHIFT: u32 = 60;
const ONE: i128 = 1i128 << SHIFT; // Q4.60 fixed-point (|x| < 4 -> x*x < 2^124 < i128::MAX)
const ESCAPE_R2: i128 = 4 * ONE;
const MIN_SCALE: i128 = 1i128 << 12;

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct MandelState {
    cx: i128,      // center X in Q4.60
    cy: i128,      // center Y in Q4.60
    scale: i128,   // height of viewport in Q4.60
    max_iter: u32,
    palette: u8,
    zoom_lvl: u64,
    prev_left: bool,
    prev_right: bool,
    cursor_x: i32,
    cursor_y: i32,
    cursor_drawn: bool,
    dirty: bool,
}

fn xor_crosshair(f: &mut Framebuffer, cx: i32, cy: i32) {
    for d in -5..=5 {
        let x = cx + d;
        if x >= 0 && cy >= HUD_H as i32 {
            f.invert_pixel(x as usize, cy as usize);
        }
        if d != 0 {
            let y = cy + d;
            if cx >= 0 && y >= HUD_H as i32 {
                f.invert_pixel(cx as usize, y as usize);
            }
        }
    }
}

impl MandelState {
    fn reset(&mut self) {
        self.cx = -(ONE / 2); // -0.5
        self.cy = 0;
        self.scale = (ONE * 5) / 2; // 2.5
        self.max_iter = 96;
        self.palette = 0;
        self.zoom_lvl = 1;
        self.prev_left = false;
        self.prev_right = false;
        self.cursor_x = -1;
        self.cursor_y = -1;
        self.cursor_drawn = false;
        self.dirty = true;
    }

    fn palette_name(&self) -> &'static str {
        match self.palette {
            1 => "MAGMA",
            2 => "CYBER",
            _ => "OCEAN",
        }
    }

    #[inline]
    fn color_for(&self, iter: u32) -> (u8, u8, u8) {
        if iter >= self.max_iter {
            return (0, 0, 0);
        }
        // Smooth cyclic ramp 0..255
        let t = ((iter * 10) & 255) as u8;
        match self.palette {
            1 => {
                // Magma: black -> red -> orange -> yellow -> white
                if t < 85 {
                    (t * 3, 0, 0)
                } else if t < 170 {
                    (255, (t - 85) * 3, 0)
                } else {
                    (255, 255, (t - 170) * 3)
                }
            }
            2 => {
                // Cyber: deep purple -> magenta -> cyan -> white
                if t < 85 {
                    (t * 2, 0, 40 + t * 2)
                } else if t < 170 {
                    let u = t - 85;
                    (170 - u * 2, u * 3, 210 + (u / 2))
                } else {
                    let u = t - 170;
                    (u * 3, 255, 255)
                }
            }
            _ => {
                // Ocean: deep navy -> electric blue -> cyan -> gold -> white
                if t < 64 {
                    (0, t * 2, 48 + t * 3)
                } else if t < 128 {
                    let u = t - 64;
                    (u * 2, 128 + u * 2, 240)
                } else if t < 192 {
                    let u = t - 128;
                    (128 + u * 2, 255 - u, 240 - u * 3)
                } else {
                    let u = t - 192;
                    (255, 192 - u * 3, 48 - (u / 2))
                }
            }
        }
    }

    fn render(&self, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
        // HUD bar
        f.fill_rect(0, 0, fb_w, HUD_H, 16, 22, 36);
        f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);
        let hud = format!(
            "MANDELBROT | Zoom: x{} | Iter: {} | Pal: {} (P) | Click/+-:Zoom Arrows:Pan R:Reset Esc:Quit",
            self.zoom_lvl,
            self.max_iter,
            self.palette_name()
        );
        f.draw_str_8x8(6, 6, &hud, 220, 240, 255, 1);

        let view_h = fb_h.saturating_sub(HUD_H);
        if view_h == 0 || fb_w == 0 {
            return;
        }

        // Render at 2x2 pixel blocks for instant HD responsiveness
        let step = 2usize;
        let dy_per_px = self.scale / (view_h as i128);
        let dx_per_px = dy_per_px;
        let x_start = self.cx - dx_per_px * (fb_w as i128 / 2);
        let y_start = self.cy - dy_per_px * (view_h as i128 / 2);
        let max_it = self.max_iter;

        let mut py = 0usize;
        while py < view_h {
            let c_im = y_start + dy_per_px * (py as i128);
            let mut px = 0usize;
            while px < fb_w {
                let c_re = x_start + dx_per_px * (px as i128);
                let mut z_re: i128 = 0;
                let mut z_im: i128 = 0;
                let mut iter: u32 = 0;

                while iter < max_it {
                    let re2 = (z_re * z_re) >> SHIFT;
                    let im2 = (z_im * z_im) >> SHIFT;
                    if re2 + im2 > ESCAPE_R2 {
                        break;
                    }
                    let new_im = ((z_re * z_im) >> (SHIFT - 1)) + c_im;
                    z_re = re2 - im2 + c_re;
                    z_im = new_im;
                    iter += 1;
                }

                let (r, g, b) = self.color_for(iter);
                f.fill_rect(px, HUD_H + py, step, step, r, g, b);
                px += step;
            }
            py += step;
        }
    }
}

static STATE: Mutex<MandelState> = Mutex::new(MandelState {
    cx: -(ONE / 2),
    cy: 0,
    scale: (ONE * 5) / 2,
    max_iter: 96,
    palette: 0,
    zoom_lvl: 1,
    prev_left: false,
    prev_right: false,
    cursor_x: -1,
    cursor_y: -1,
    cursor_drawn: false,
    dirty: true,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    STATE.lock().reset();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    let (raw_x, raw_y, buttons) = mouse::state();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;
    let right = (buttons & 0x02) != 0;

    let mut s = STATE.lock();
    let just_left = left && !s.prev_left;
    let just_right = right && !s.prev_right;
    s.prev_left = left;
    s.prev_right = right;

    let view_h = fb_h.saturating_sub(HUD_H) as i128;
    if just_left && my >= HUD_H as i32 && view_h > 0 {
        let dy_per_px = s.scale / view_h;
        let target_x = s.cx + dy_per_px * (mx as i128 - (fb_w as i128 / 2));
        let target_y = s.cy + dy_per_px * ((my as i128 - HUD_H as i128) - (view_h / 2));
        s.cx = target_x;
        s.cy = target_y;
        if s.scale > MIN_SCALE {
            s.scale /= 2;
            s.zoom_lvl = s.zoom_lvl.saturating_mul(2);
        }
        s.dirty = true;
    } else if just_right {
        if s.scale < 6 * ONE {
            s.scale *= 2;
            s.zoom_lvl = (s.zoom_lvl / 2).max(1);
        }
        s.dirty = true;
    }

    if s.dirty {
        s.dirty = false;
        fb::with_fb(|f| {
            s.render(f, fb_w, fb_h);
            xor_crosshair(f, mx, my);
        });
        s.cursor_x = mx;
        s.cursor_y = my;
        s.cursor_drawn = true;
    } else if !s.cursor_drawn || mx != s.cursor_x || my != s.cursor_y {
        let old_x = s.cursor_x;
        let old_y = s.cursor_y;
        let was_drawn = s.cursor_drawn;
        fb::with_fb(|f| {
            if was_drawn {
                xor_crosshair(f, old_x, old_y);
            }
            xor_crosshair(f, mx, my);
        });
        s.cursor_x = mx;
        s.cursor_y = my;
        s.cursor_drawn = true;
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    let pan = (s.scale / 6).max(1);
    match key {
        DecodedKey::Unicode('\x1b')
        | DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            s.cx -= pan;
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            s.cx += pan;
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
            s.cy -= pan;
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            s.cy += pan;
            s.dirty = true;
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') | DecodedKey::Unicode('z') | DecodedKey::Unicode('Z') => {
            if s.scale > MIN_SCALE {
                s.scale /= 2;
                s.zoom_lvl = s.zoom_lvl.saturating_mul(2);
                s.dirty = true;
            }
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('x') | DecodedKey::Unicode('X') => {
            if s.scale < 6 * ONE {
                s.scale *= 2;
                s.zoom_lvl = (s.zoom_lvl / 2).max(1);
                s.dirty = true;
            }
        }
        DecodedKey::Unicode('p') | DecodedKey::Unicode('P') => {
            s.palette = (s.palette + 1) % 3;
            s.dirty = true;
        }
        DecodedKey::Unicode('i') | DecodedKey::Unicode('I') => {
            s.max_iter = (s.max_iter + 32).min(512);
            s.dirty = true;
        }
        DecodedKey::Unicode('o') | DecodedKey::Unicode('O') => {
            s.max_iter = s.max_iter.saturating_sub(32).max(32);
            s.dirty = true;
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            s.reset();
        }
        _ => {}
    }
}
