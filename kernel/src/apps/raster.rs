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

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Classic Windows GDI Raster Operations (ROPs)
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Rop {
    SrcCopy = 0,    // dst = src
    SrcInvert = 1,  // dst = dst ^ src  (XOR)
    SrcAnd = 2,     // dst = dst & src  (AND)
    SrcPaint = 3,   // dst = dst | src  (OR)
    NotSrcCopy = 4, // dst = !src
    DstInvert = 5,  // dst = !dst
}

impl Rop {
    fn name(self) -> &'static str {
        match self {
            Rop::SrcCopy => "SRCCOPY",
            Rop::SrcInvert => "SRCINVERT(XOR)",
            Rop::SrcAnd => "SRCAND",
            Rop::SrcPaint => "SRCPAINT(OR)",
            Rop::NotSrcCopy => "NOTSRCCOPY",
            Rop::DstInvert => "DSTINVERT",
        }
    }

    fn next(self) -> Self {
        match self {
            Rop::SrcCopy => Rop::SrcInvert,
            Rop::SrcInvert => Rop::SrcAnd,
            Rop::SrcAnd => Rop::SrcPaint,
            Rop::SrcPaint => Rop::NotSrcCopy,
            Rop::NotSrcCopy => Rop::DstInvert,
            Rop::DstInvert => Rop::SrcCopy,
        }
    }

    #[inline]
    fn apply(self, dst: u32, src: u32) -> u32 {
        match self {
            Rop::SrcCopy => src,
            Rop::SrcInvert => (dst ^ src) & 0x00FF_FFFF,
            Rop::SrcAnd => dst & src,
            Rop::SrcPaint => dst | src,
            Rop::NotSrcCopy => (!src) & 0x00FF_FFFF,
            Rop::DstInvert => (!dst) & 0x00FF_FFFF,
        }
    }
}

/// GDI-style BitBlt from `src` to `dst` with clipping and ROP.
fn bitblt(
    dst: &mut [u32],
    src: &[u32],
    stride: usize,
    fb_w: usize,
    fb_h: usize,
    dx: isize,
    dy: isize,
    w: usize,
    h: usize,
    sx: isize,
    sy: isize,
    rop: Rop,
) {
    let min_y = HUD_H as isize;
    for row in 0..h as isize {
        let ty = dy + row;
        let fy = sy + row;
        if ty < min_y || ty >= fb_h as isize || fy < min_y || fy >= fb_h as isize {
            continue;
        }
        let d_row = (ty as usize) * stride;
        let s_row = (fy as usize) * stride;
        for col in 0..w as isize {
            let tx = dx + col;
            let fx = sx + col;
            if tx < 0 || tx >= fb_w as isize || fx < 0 || fx >= fb_w as isize {
                continue;
            }
            let di = d_row + tx as usize;
            let si = s_row + fx as usize;
            if di < dst.len() && si < src.len() {
                dst[di] = rop.apply(dst[di], src[si]);
            }
        }
    }
}

/// GDI-style PatBlt (fill rectangle with solid color + ROP).
fn patblt(
    dst: &mut [u32],
    stride: usize,
    fb_w: usize,
    fb_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: u32,
    rop: Rop,
) {
    let x1 = (x + w).min(fb_w);
    let y0 = y.max(HUD_H);
    let y1 = (y + h).min(fb_h);
    if x >= x1 || y0 >= y1 {
        return;
    }
    for py in y0..y1 {
        let row = py * stride;
        if rop == Rop::SrcCopy {
            dst[row + x..row + x1].fill(color);
        } else {
            for px in x..x1 {
                let idx = row + px;
                dst[idx] = rop.apply(dst[idx], color);
            }
        }
    }
}

/// GDI-style StretchBlt (nearest-neighbor scaled blit with ROP).
fn stretch_blt(
    dst: &mut [u32],
    src: &[u32],
    stride: usize,
    fb_w: usize,
    fb_h: usize,
    dx: usize,
    dy: usize,
    dw: usize,
    dh: usize,
    sx: usize,
    sy: usize,
    sw: usize,
    sh: usize,
    rop: Rop,
) {
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    let y_end = (dy + dh).min(fb_h);
    let x_end = (dx + dw).min(fb_w);
    for py in dy.max(HUD_H)..y_end {
        let fy = sy + ((py - dy) * sh) / dh;
        if fy >= fb_h {
            continue;
        }
        let d_row = py * stride;
        let s_row = fy * stride;
        for px in dx..x_end {
            let fx = sx + ((px - dx) * sw) / dw;
            if fx >= fb_w {
                continue;
            }
            let di = d_row + px;
            let si = s_row + fx;
            if di < dst.len() && si < src.len() {
                dst[di] = rop.apply(dst[di], src[si]);
            }
        }
    }
}

// Quarter-wave sine table (-127..127)
const QSIN: [i16; 65] = [
    0, 3, 6, 9, 12, 16, 19, 22, 25, 28, 31, 34, 37, 40, 43, 46,
    49, 51, 54, 57, 60, 63, 65, 68, 71, 73, 76, 78, 81, 83, 85, 88,
    90, 92, 94, 96, 98, 100, 102, 104, 106, 107, 109, 111, 112, 113, 115, 116,
    117, 118, 120, 121, 122, 122, 123, 124, 125, 125, 126, 126, 126, 127, 127, 127, 127,
];

#[inline]
fn sin256(a: u8) -> i16 {
    let idx = (a & 0x3F) as usize;
    match a >> 6 {
        0 => QSIN[idx],
        1 => QSIN[64 - idx],
        2 => -QSIN[idx],
        _ => -QSIN[64 - idx],
    }
}

struct RasterState {
    effect: u8, // 0..6
    rop: Rop,
    intensity: usize, // 1..=8
    frame: u32,
    rng: u64,
    canvas: Vec<u32>,
    scratch: Vec<u32>,
    orig_screen: Vec<u32>,
    use_pattern: bool,
    stride: usize,
    fb_w: usize,
    fb_h: usize,
}

impl RasterState {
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

    fn effect_name(&self) -> &'static str {
        match self.effect {
            0 => "1:MELT",
            1 => "2:TUNNEL",
            2 => "3:XOR-TILES",
            3 => "4:SINE-WAVE",
            4 => "5:RGB-GLITCH",
            _ => "6:GDI-CHAOS",
        }
    }

    fn fill_retro_pattern(&mut self, f: &Framebuffer) {
        let len = self.stride * self.fb_h;
        if self.canvas.len() != len {
            self.canvas = vec![0u32; len];
        }
        for y in HUD_H..self.fb_h {
            let row = y * self.stride;
            for x in 0..self.fb_w {
                let checker = ((x / 32) ^ (y / 32)) & 1;
                let r = ((x * 255) / self.fb_w.max(1)) as u8;
                let g = ((y * 255) / self.fb_h.max(1)) as u8;
                let b = if checker != 0 { 220 } else { 60 };
                self.canvas[row + x] = f.pack_rgb(r, g, b);
            }
        }
    }

    fn reset_canvas(&mut self, f: &Framebuffer) {
        if !self.use_pattern && !self.orig_screen.is_empty() {
            self.canvas.clone_from(&self.orig_screen);
        } else {
            self.fill_retro_pattern(f);
        }
    }
}

static STATE: Mutex<RasterState> = Mutex::new(RasterState {
    effect: 0,
    rop: Rop::SrcCopy,
    intensity: 3,
    frame: 0,
    rng: 1,
    canvas: Vec::new(),
    scratch: Vec::new(),
    orig_screen: Vec::new(),
    use_pattern: false,
    stride: 0,
    fb_w: 0,
    fb_h: 0,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    cpu_interrupts::without_interrupts(|| {
        fb::with_fb_no_present(|f| {
            let mut s = STATE.lock();
            s.fb_w = f.width();
            s.fb_h = f.height();
            s.stride = f.stride();
            s.effect = 0;
            s.rop = Rop::SrcCopy;
            s.intensity = 3;
            s.frame = 0;
            s.rng = interrupts::ticks().wrapping_mul(6364136223846793005) ^ 0x6D1B_17B1;
            s.orig_screen = f.snapshot_u32();
            // If launched from a mostly-black terminal, default to the colorful retro pattern;
            // if launched from ArnsWM 2.0 (rich desktop), capture & melt the live desktop!
            let non_black = s
                .orig_screen
                .iter()
                .step_by(37)
                .filter(|&&px| (px & 0x00FF_FFFF) != 0)
                .count();
            let sampled = (s.orig_screen.len() + 36) / 37;
            s.use_pattern = s.orig_screen.is_empty() || non_black * 5 < sampled;
            s.scratch = vec![0u32; s.stride * s.fb_h];
            s.reset_canvas(f);
        });
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
    let mut s = STATE.lock();
    s.canvas = Vec::new();
    s.scratch = Vec::new();
    s.orig_screen = Vec::new();
}

pub fn handle_key(key: DecodedKey) {
    let mut should_stop = false;
    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let s = &mut *guard;
        match key {
            DecodedKey::Unicode('q' | 'Q' | '\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
                should_stop = true;
            }
            DecodedKey::Unicode(' ') => {
                s.effect = (s.effect + 1) % 6;
                s.frame = 0;
            }
            DecodedKey::Unicode('1') => { s.effect = 0; s.rop = Rop::SrcCopy; }
            DecodedKey::Unicode('2') => { s.effect = 1; s.rop = Rop::SrcCopy; }
            DecodedKey::Unicode('3') => { s.effect = 2; s.rop = Rop::SrcInvert; }
            DecodedKey::Unicode('4') => { s.effect = 3; s.rop = Rop::SrcCopy; }
            DecodedKey::Unicode('5') => { s.effect = 4; s.rop = Rop::SrcPaint; }
            DecodedKey::Unicode('6') => { s.effect = 5; s.rop = Rop::SrcInvert; }
            DecodedKey::Unicode('r' | 'R') => {
                s.rop = s.rop.next();
            }
            DecodedKey::Unicode('c' | 'C') => {
                s.use_pattern = !s.use_pattern;
                fb::with_fb_no_present(|f| s.reset_canvas(f));
            }
            DecodedKey::Unicode('+' | '=') => {
                s.intensity = (s.intensity + 1).min(8);
            }
            DecodedKey::Unicode('-') => {
                s.intensity = (s.intensity.saturating_sub(1)).max(1);
            }
            _ => {}
        }
    });
    if should_stop {
        stop();
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let s = &mut *guard;
        if s.canvas.is_empty() || s.fb_w == 0 || s.fb_h <= HUD_H {
            return;
        }
        s.frame = s.frame.wrapping_add(1);
        let fb_w = s.fb_w;
        let fb_h = s.fb_h;
        let stride = s.stride;
        let rop = s.rop;
        let intensity = s.intensity;
        let frame = s.frame;

        // Snapshot current canvas into scratch for clean src -> dst BitBlt
        s.scratch.copy_from_slice(&s.canvas);

        match s.effect {
            // 1. Classic Windows Screen Melt (vertical BitBlt strips)
            0 => {
                let strips = intensity * 6;
                for _ in 0..strips {
                    let r1 = s.next_rand() as usize;
                    let r2 = s.next_rand() as usize;
                    let w = 8 + (r1 % 48);
                    let x = r2 % fb_w.saturating_sub(w).max(1);
                    let dy = 1 + ((r1 >> 8) % (intensity * 3 + 2)) as isize;
                    bitblt(
                        &mut s.canvas,
                        &s.scratch,
                        stride,
                        fb_w,
                        fb_h,
                        x as isize,
                        HUD_H as isize + dy,
                        w,
                        fb_h - HUD_H,
                        x as isize,
                        HUD_H as isize,
                        rop,
                    );
                }
            }
            // 2. Classic MEMZ/GDI Infinite Tunnel (StretchBlt shrinking inward)
            1 => {
                let pad_x = (intensity * 6).min(fb_w / 4);
                let pad_y = (intensity * 4).min((fb_h - HUD_H) / 4);
                stretch_blt(
                    &mut s.canvas,
                    &s.scratch,
                    stride,
                    fb_w,
                    fb_h,
                    pad_x,
                    HUD_H + pad_y,
                    fb_w - pad_x * 2,
                    (fb_h - HUD_H) - pad_y * 2,
                    0,
                    HUD_H,
                    fb_w,
                    fb_h - HUD_H,
                    rop,
                );
            }
            // 3. XOR Tiles (PatBlt SRCINVERT animated rectangles)
            2 => {
                let count = intensity * 2;
                for _ in 0..count {
                    let r1 = s.next_rand() as usize;
                    let r2 = s.next_rand() as usize;
                    let w = 24 + (r1 % 160);
                    let h = 24 + ((r1 >> 10) % 120);
                    let x = r2 % fb_w.saturating_sub(w).max(1);
                    let y = HUD_H + ((r2 >> 12) % (fb_h - HUD_H).saturating_sub(h).max(1));
                    let col = (r1 as u32) & 0x00FF_FFFF;
                    patblt(&mut s.canvas, stride, fb_w, fb_h, x, y, w, h, col, rop);
                }
            }
            // 4. Sine Wave Scanline Shift (row BitBlt)
            3 => {
                let amp = (intensity as isize) * 3;
                let phase = (frame.wrapping_mul(4)) as u8;
                for y in HUD_H..fb_h {
                    let shift = (sin256(((y as u8).wrapping_mul(2)).wrapping_add(phase)) as isize * amp) >> 7;
                    bitblt(
                        &mut s.canvas,
                        &s.scratch,
                        stride,
                        fb_w,
                        fb_h,
                        shift,
                        y as isize,
                        fb_w,
                        1,
                        0,
                        y as isize,
                        rop,
                    );
                }
            }
            // 5. RGB Glitch & Block Swap (SRCAND + SRCPAINT)
            4 => {
                let blocks = intensity * 4;
                for _ in 0..blocks {
                    let r1 = s.next_rand() as usize;
                    let r2 = s.next_rand() as usize;
                    let w = 32 + (r1 % 180);
                    let h = 8 + ((r1 >> 9) % 40);
                    let sx = r2 % fb_w.saturating_sub(w).max(1);
                    let sy = HUD_H + ((r2 >> 11) % (fb_h - HUD_H).saturating_sub(h).max(1));
                    let dx = (sx as isize) + ((r1 & 31) as isize - 16);
                    let dy = (sy as isize) + (((r1 >> 5) & 15) as isize - 8);
                    bitblt(
                        &mut s.canvas,
                        &s.scratch,
                        stride,
                        fb_w,
                        fb_h,
                        dx,
                        dy,
                        w,
                        h,
                        sx as isize,
                        sy as isize,
                        rop,
                    );
                }
            }
            // 6. GDI Chaos (combines Tunnel + Melt + PatBlt DSTINVERT/SRCINVERT)
            _ => {
                if frame % 3 == 0 {
                    let pad = intensity * 4;
                    stretch_blt(
                        &mut s.canvas,
                        &s.scratch,
                        stride,
                        fb_w,
                        fb_h,
                        pad,
                        HUD_H + pad,
                        fb_w.saturating_sub(pad * 2),
                        (fb_h - HUD_H).saturating_sub(pad * 2),
                        0,
                        HUD_H,
                        fb_w,
                        fb_h - HUD_H,
                        Rop::SrcInvert,
                    );
                } else {
                    let r1 = s.next_rand() as usize;
                    let r2 = s.next_rand() as usize;
                    let w = 40 + (r1 % 220);
                    let h = 40 + ((r1 >> 10) % 160);
                    let x = r2 % fb_w.saturating_sub(w).max(1);
                    let y = HUD_H + ((r2 >> 12) % (fb_h - HUD_H).saturating_sub(h).max(1));
                    patblt(
                        &mut s.canvas,
                        stride,
                        fb_w,
                        fb_h,
                        x,
                        y,
                        w,
                        h,
                        (r1 as u32) & 0x00FF_FFFF,
                        if (frame & 1) == 0 { Rop::DstInvert } else { rop },
                    );
                }
            }
        }

        fb::with_fb(|f| {
            f.blit_u32_rows(HUD_H, &s.canvas);
            // Top HUD bar
            f.fill_rect(0, 0, fb_w, HUD_H, 16, 22, 36);
            f.fill_rect(0, HUD_H - 1, fb_w, 1, 255, 80, 180);
            let hud = format!(
                "ArnsRasterPlayground [{}] | ROP:{} (R) | Int:{} (+/-) | C:Reset/Pattern | 1-6/Space | Esc",
                s.effect_name(),
                s.rop.name(),
                s.intensity
            );
            f.draw_str_8x8(8, 8, &hud, 240, 245, 255, 1);
            fb::tick_and_draw_fps(f);
        });
    });
}

/// Parse a GDI ROP name for ArnsScript (`copy`, `xor`, `and`, `or`, `not`, `invert`, or Win32 names).
pub fn parse_rop(name: &str) -> Rop {
    match name.trim().to_ascii_lowercase().as_str() {
        "xor" | "srcinvert" => Rop::SrcInvert,
        "and" | "srcand" => Rop::SrcAnd,
        "or" | "paint" | "srcpaint" => Rop::SrcPaint,
        "not" | "notsrccopy" => Rop::NotSrcCopy,
        "invert" | "dstinvert" => Rop::DstInvert,
        _ => Rop::SrcCopy,
    }
}

/// ArnsScript `bitblt dx dy w h sx sy [rop]` directly on the live HD framebuffer.
pub fn script_bitblt(dx: isize, dy: isize, w: usize, h: usize, sx: isize, sy: isize, rop: Rop) {
    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let stride = f.stride();
        let src = f.snapshot_u32();
        if src.is_empty() {
            return;
        }
        let mut dst = src.clone();
        for row in 0..h as isize {
            let ty = dy + row;
            let fy = sy + row;
            if ty < 0 || ty >= fb_h as isize || fy < 0 || fy >= fb_h as isize {
                continue;
            }
            let d_row = (ty as usize) * stride;
            let s_row = (fy as usize) * stride;
            for col in 0..w as isize {
                let tx = dx + col;
                let fx = sx + col;
                if tx < 0 || tx >= fb_w as isize || fx < 0 || fx >= fb_w as isize {
                    continue;
                }
                let di = d_row + tx as usize;
                let si = s_row + fx as usize;
                if di < dst.len() && si < src.len() {
                    dst[di] = rop.apply(dst[di], src[si]);
                }
            }
        }
        f.blit_u32_rows(0, &dst);
    });
}

/// ArnsScript `patblt x y w h r g b [rop]` directly on the live HD framebuffer.
pub fn script_patblt(x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8, rop: Rop) {
    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let stride = f.stride();
        let col = f.pack_rgb(r, g, b);
        let mut dst = f.snapshot_u32();
        if dst.is_empty() {
            return;
        }
        let x1 = (x + w).min(fb_w);
        let y1 = (y + h).min(fb_h);
        for py in y..y1 {
            let row = py * stride;
            if rop == Rop::SrcCopy {
                dst[row + x..row + x1].fill(col);
            } else {
                for px in x..x1 {
                    let idx = row + px;
                    dst[idx] = rop.apply(dst[idx], col);
                }
            }
        }
        f.blit_u32_rows(0, &dst);
    });
}

/// ArnsScript `stretchblt dx dy dw dh sx sy sw sh [rop]` directly on the live HD framebuffer.
pub fn script_stretchblt(
    dx: usize,
    dy: usize,
    dw: usize,
    dh: usize,
    sx: usize,
    sy: usize,
    sw: usize,
    sh: usize,
    rop: Rop,
) {
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }
    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let stride = f.stride();
        let src = f.snapshot_u32();
        if src.is_empty() {
            return;
        }
        let mut dst = src.clone();
        let y_end = (dy + dh).min(fb_h);
        let x_end = (dx + dw).min(fb_w);
        for py in dy..y_end {
            let fy = sy + ((py - dy) * sh) / dh;
            if fy >= fb_h {
                continue;
            }
            let d_row = py * stride;
            let s_row = fy * stride;
            for px in dx..x_end {
                let fx = sx + ((px - dx) * sw) / dw;
                if fx >= fb_w {
                    continue;
                }
                let di = d_row + px;
                let si = s_row + fx;
                if di < dst.len() && si < src.len() {
                    dst[di] = rop.apply(dst[di], src[si]);
                }
            }
        }
        f.blit_u32_rows(0, &dst);
    });
}
