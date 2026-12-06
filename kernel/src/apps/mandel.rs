use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::mouse;

const HUD_H: usize = 20;

// Normal mode: Q4.60 in i128 (up to 2^50 ≈ 10^15x zoom)
const SHIFT: u32 = 60;
const ONE: i128 = 1i128 << SHIFT;
const ESCAPE_R2: i128 = 4 * ONE;
const MIN_SCALE_128: i128 = 1i128 << 12;

// Extreme mode: Q8.248 sign-magnitude 256-bit (up to 2^230 ≈ 10^69x zoom!)
// ONE_256 = 1 << 248 -> limbs = [0, 0, 0, 1 << 56]
const F256_ONE_TOP: u64 = 1u64 << 56;
const F256_ESCAPE_TOP: u64 = 4u64 << 56;

#[derive(Clone, Copy)]
struct F256 {
    neg: bool,
    limbs: [u64; 4], // little-endian: limbs[0] lowest, limbs[3] highest
}

impl F256 {
    const ZERO: Self = Self { neg: false, limbs: [0; 4] };

    fn from_q60(v: i128) -> Self {
        let neg = v < 0;
        let abs = v.unsigned_abs();
        // Shift left by (248 - 60) = 188 bits = 2 * 64 + 60 bits
        let lo = abs as u64;
        let hi = (abs >> 64) as u64;
        let l2 = lo << 60;
        let l3 = (lo >> 4) | (hi << 60);
        Self {
            neg: neg && (l2 != 0 || l3 != 0),
            limbs: [0, 0, l2, l3],
        }
    }

    #[inline]
    fn cmp_mag(a: &[u64; 4], b: &[u64; 4]) -> core::cmp::Ordering {
        for i in (0..4).rev() {
            if a[i] != b[i] {
                return a[i].cmp(&b[i]);
            }
        }
        core::cmp::Ordering::Equal
    }

    #[inline]
    fn add_mag(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let s = a[i] as u128 + b[i] as u128 + carry;
            out[i] = s as u64;
            carry = s >> 64;
        }
        out
    }

    #[inline]
    fn sub_mag(a: &[u64; 4], b: &[u64; 4]) -> [u64; 4] {
        // Assumes a >= b
        let mut out = [0u64; 4];
        let mut borrow = 0i128;
        for i in 0..4 {
            let diff = a[i] as i128 - b[i] as i128 - borrow;
            if diff < 0 {
                out[i] = (diff + (1i128 << 64)) as u64;
                borrow = 1;
            } else {
                out[i] = diff as u64;
                borrow = 0;
            }
        }
        out
    }

    #[inline]
    fn add(self, other: Self) -> Self {
        if self.neg == other.neg {
            Self {
                neg: self.neg,
                limbs: Self::add_mag(&self.limbs, &other.limbs),
            }
        } else {
            match Self::cmp_mag(&self.limbs, &other.limbs) {
                core::cmp::Ordering::Greater => Self {
                    neg: self.neg,
                    limbs: Self::sub_mag(&self.limbs, &other.limbs),
                },
                core::cmp::Ordering::Less => Self {
                    neg: other.neg,
                    limbs: Self::sub_mag(&other.limbs, &self.limbs),
                },
                core::cmp::Ordering::Equal => Self::ZERO,
            }
        }
    }

    #[inline]
    fn sub(self, mut other: Self) -> Self {
        if other.limbs != [0; 4] {
            other.neg = !other.neg;
        }
        self.add(other)
    }

    #[inline]
    fn mul_q248(self, other: Self) -> Self {
        let mut prod = [0u64; 8];
        for i in 0..4 {
            let ai = self.limbs[i] as u128;
            if ai == 0 {
                continue;
            }
            let mut carry = 0u128;
            for j in 0..4 {
                let idx = i + j;
                let s = prod[idx] as u128 + ai * (other.limbs[j] as u128) + carry;
                prod[idx] = s as u64;
                carry = s >> 64;
            }
            prod[i + 4] = prod[i + 4].wrapping_add(carry as u64);
        }
        // Shift right by 248 bits = 3 * 64 + 56 bits
        let l0 = (prod[3] >> 56) | (prod[4] << 8);
        let l1 = (prod[4] >> 56) | (prod[5] << 8);
        let l2 = (prod[5] >> 56) | (prod[6] << 8);
        let l3 = (prod[6] >> 56) | (prod[7] << 8);
        let limbs = [l0, l1, l2, l3];
        Self {
            neg: (self.neg ^ other.neg) && limbs != [0; 4],
            limbs,
        }
    }

    #[inline]
    fn shl1(self) -> Self {
        let l0 = self.limbs[0] << 1;
        let l1 = (self.limbs[1] << 1) | (self.limbs[0] >> 63);
        let l2 = (self.limbs[2] << 1) | (self.limbs[1] >> 63);
        let l3 = (self.limbs[3] << 1) | (self.limbs[2] >> 63);
        Self { neg: self.neg, limbs: [l0, l1, l2, l3] }
    }

    #[inline]
    fn shr1(self) -> Self {
        let l3 = self.limbs[3] >> 1;
        let l2 = (self.limbs[2] >> 1) | (self.limbs[3] << 63);
        let l1 = (self.limbs[1] >> 1) | (self.limbs[2] << 63);
        let l0 = (self.limbs[0] >> 1) | (self.limbs[1] << 63);
        Self { neg: self.neg, limbs: [l0, l1, l2, l3] }
    }

    fn div_u64(self, d: u64) -> Self {
        let mut out = [0u64; 4];
        let mut rem = 0u128;
        let dv = d as u128;
        for i in (0..4).rev() {
            let cur = (rem << 64) | (self.limbs[i] as u128);
            out[i] = (cur / dv) as u64;
            rem = cur % dv;
        }
        Self { neg: self.neg && out != [0; 4], limbs: out }
    }

    fn mul_i64(self, k: i64) -> Self {
        let neg = self.neg ^ (k < 0);
        let ku = k.unsigned_abs() as u128;
        let mut out = [0u64; 4];
        let mut carry = 0u128;
        for i in 0..4 {
            let s = (self.limbs[i] as u128) * ku + carry;
            out[i] = s as u64;
            carry = s >> 64;
        }
        Self { neg: neg && out != [0; 4], limbs: out }
    }
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct MandelState {
    // Normal mode (i128 Q4.60)
    cx: i128,
    cy: i128,
    scale: i128,
    // Extreme mode (256-bit Q8.248)
    extreme: bool,
    cx256: F256,
    cy256: F256,
    scale256: F256,
    zoom_exp: u32, // zoom = 2^zoom_exp
    max_iter: u32,
    palette: u8,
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
        self.extreme = false;
        self.cx256 = F256::from_q60(self.cx);
        self.cy256 = F256::from_q60(self.cy);
        self.scale256 = F256::from_q60(self.scale);
        self.zoom_exp = 0;
        self.max_iter = 96;
        self.palette = 0;
        self.prev_left = false;
        self.prev_right = false;
        self.cursor_x = -1;
        self.cursor_y = -1;
        self.cursor_drawn = false;
        self.dirty = true;
    }

    fn toggle_extreme(&mut self) {
        if !self.extreme {
            // Upgrade current i128 position seamlessly into 256-bit!
            self.cx256 = F256::from_q60(self.cx);
            self.cy256 = F256::from_q60(self.cy);
            self.scale256 = F256::from_q60(self.scale);
            self.extreme = true;
            self.dirty = true;
        } else {
            // Returning to normal resets if zoomed past i128 range
            if self.zoom_exp > 50 {
                self.reset();
            } else {
                self.extreme = false;
                self.dirty = true;
            }
        }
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
        let t = ((iter * 10) & 255) as u8;
        match self.palette {
            1 => {
                if t < 85 {
                    (t * 3, 0, 0)
                } else if t < 170 {
                    (255, (t - 85) * 3, 0)
                } else {
                    (255, 255, (t - 170) * 3)
                }
            }
            2 => {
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
        let mode_tag = if self.extreme { "EXTREME 256b" } else { "FAST 128b" };
        let hud = format!(
            "MANDEL [{}] | Zoom: 2^{} | Iter: {} | {} (P) | E:Mode Click/+-:Zoom R:Reset Esc:Quit",
            mode_tag,
            self.zoom_exp,
            self.max_iter,
            self.palette_name()
        );
        let hud_col = if self.extreme { (255, 180, 80) } else { (220, 240, 255) };
        f.draw_str_8x8(6, 6, &hud, hud_col.0, hud_col.1, hud_col.2, 1);

        let view_h = fb_h.saturating_sub(HUD_H);
        if view_h == 0 || fb_w == 0 {
            return;
        }

        let max_it = self.max_iter;

        if !self.extreme {
            let step = 2usize;
            let rows = (view_h + step - 1) / step;
            let cols = (fb_w + step - 1) / step;
            let dy_per_px = self.scale / (view_h as i128);
            let dx_per_px = dy_per_px;
            let x_start = self.cx - dx_per_px * (fb_w as i128 / 2);
            let y_start = self.cy - dy_per_px * (view_h as i128 / 2);

            let mut iters = alloc::vec![0u32; rows * cols];
            let iters_ptr = iters.as_mut_ptr() as usize;
            crate::smp::parallel_for(rows, |r0, r1| {
                let base = iters_ptr as *mut u32;
                for row in r0..r1 {
                    let py = row * step;
                    let c_im = y_start + dy_per_px * (py as i128);
                    let row_slice = unsafe { core::slice::from_raw_parts_mut(base.add(row * cols), cols) };
                    for col in 0..cols {
                        let px = col * step;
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
                        row_slice[col] = iter;
                    }
                }
            });
            for row in 0..rows {
                let py = row * step;
                let base = row * cols;
                for col in 0..cols {
                    let (r, g, b) = self.color_for(iters[base + col]);
                    f.fill_rect(col * step, HUD_H + py, step, step, r, g, b);
                }
            }
        } else {
            // Extreme 256-bit mode (4x4 blocks, SMP multi-core parallel!)
            let step = 4usize;
            let rows = (view_h + step - 1) / step;
            let cols = (fb_w + step - 1) / step;
            let dpx = self.scale256.div_u64(view_h as u64);
            let dstep = dpx.mul_i64(step as i64);
            let x_start = self.cx256.sub(dpx.mul_i64((fb_w / 2) as i64));
            let y_start = self.cy256.sub(dpx.mul_i64((view_h / 2) as i64));

            let mut iters = alloc::vec![0u32; rows * cols];
            let iters_ptr = iters.as_mut_ptr() as usize;
            crate::smp::parallel_for(rows, |r0, r1| {
                let base = iters_ptr as *mut u32;
                let mut c_im = y_start.add(dstep.mul_i64(r0 as i64));
                for row in r0..r1 {
                    let mut c_re = x_start;
                    let row_slice = unsafe { core::slice::from_raw_parts_mut(base.add(row * cols), cols) };
                    for col in 0..cols {
                        let mut z_re = F256::ZERO;
                        let mut z_im = F256::ZERO;
                        let mut iter: u32 = 0;
                        while iter < max_it {
                            let re2 = z_re.mul_q248(z_re);
                            let im2 = z_im.mul_q248(z_im);
                            let mag = re2.add(im2);
                            if mag.limbs[3] > F256_ESCAPE_TOP {
                                break;
                            }
                            let new_im = z_re.mul_q248(z_im).shl1().add(c_im);
                            z_re = re2.sub(im2).add(c_re);
                            z_im = new_im;
                            iter += 1;
                        }
                        row_slice[col] = iter;
                        c_re = c_re.add(dstep);
                    }
                    c_im = c_im.add(dstep);
                }
            });
            for row in 0..rows {
                let py = row * step;
                let base = row * cols;
                for col in 0..cols {
                    let (r, g, b) = self.color_for(iters[base + col]);
                    f.fill_rect(col * step, HUD_H + py, step, step, r, g, b);
                }
            }
        }
    }
}

static STATE: Mutex<MandelState> = Mutex::new(MandelState {
    cx: -(ONE / 2),
    cy: 0,
    scale: (ONE * 5) / 2,
    extreme: false,
    cx256: F256::ZERO,
    cy256: F256::ZERO,
    scale256: F256 { neg: false, limbs: [0, 0, 0, F256_ONE_TOP] },
    zoom_exp: 0,
    max_iter: 96,
    palette: 0,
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

    let view_h = fb_h.saturating_sub(HUD_H);
    if just_left && my >= HUD_H as i32 && view_h > 0 {
        let dx_px = mx as i64 - (fb_w as i64 / 2);
        let dy_px = (my as i64 - HUD_H as i64) - (view_h as i64 / 2);
        if !s.extreme {
            let d = s.scale / (view_h as i128);
            s.cx += d * (dx_px as i128);
            s.cy += d * (dy_px as i128);
            if s.scale > MIN_SCALE_128 {
                s.scale /= 2;
                s.zoom_exp += 1;
            }
        } else {
            let d = s.scale256.div_u64(view_h as u64);
            s.cx256 = s.cx256.add(d.mul_i64(dx_px));
            s.cy256 = s.cy256.add(d.mul_i64(dy_px));
            if s.zoom_exp < 230 {
                s.scale256 = s.scale256.shr1();
                s.zoom_exp += 1;
            }
        }
        s.dirty = true;
    } else if just_right {
        if s.zoom_exp > 0 {
            if !s.extreme {
                s.scale *= 2;
            } else {
                s.scale256 = s.scale256.shl1();
            }
            s.zoom_exp -= 1;
            s.dirty = true;
        }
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
    match key {
        DecodedKey::Unicode('\x1b')
        | DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('e') | DecodedKey::Unicode('E') => {
            s.toggle_extreme();
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            if !s.extreme {
                s.cx -= (s.scale / 6).max(1);
            } else {
                let pan = s.scale256.div_u64(6);
                s.cx256 = s.cx256.sub(pan);
            }
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            if !s.extreme {
                s.cx += (s.scale / 6).max(1);
            } else {
                let pan = s.scale256.div_u64(6);
                s.cx256 = s.cx256.add(pan);
            }
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
            if !s.extreme {
                s.cy -= (s.scale / 6).max(1);
            } else {
                let pan = s.scale256.div_u64(6);
                s.cy256 = s.cy256.sub(pan);
            }
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            if !s.extreme {
                s.cy += (s.scale / 6).max(1);
            } else {
                let pan = s.scale256.div_u64(6);
                s.cy256 = s.cy256.add(pan);
            }
            s.dirty = true;
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') | DecodedKey::Unicode('z') | DecodedKey::Unicode('Z') => {
            if !s.extreme {
                if s.scale > MIN_SCALE_128 {
                    s.scale /= 2;
                    s.zoom_exp += 1;
                    s.dirty = true;
                }
            } else if s.zoom_exp < 230 {
                s.scale256 = s.scale256.shr1();
                s.zoom_exp += 1;
                s.dirty = true;
            }
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('x') | DecodedKey::Unicode('X') => {
            if s.zoom_exp > 0 {
                if !s.extreme {
                    s.scale *= 2;
                } else {
                    s.scale256 = s.scale256.shl1();
                }
                s.zoom_exp -= 1;
                s.dirty = true;
            }
        }
        DecodedKey::Unicode('p') | DecodedKey::Unicode('P') => {
            s.palette = (s.palette + 1) % 3;
            s.dirty = true;
        }
        DecodedKey::Unicode('i') | DecodedKey::Unicode('I') => {
            let step = (s.max_iter / 2).max(32);
            s.max_iter = (s.max_iter + step).min(16_384);
            s.dirty = true;
        }
        DecodedKey::Unicode('o') | DecodedKey::Unicode('O') => {
            let step = (s.max_iter / 3).max(32);
            s.max_iter = s.max_iter.saturating_sub(step).max(32);
            s.dirty = true;
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            s.reset();
        }
        _ => {}
    }
}
