use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use bootloader_api::info::{FrameBuffer, PixelFormat};
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use spin::Mutex;

pub struct Framebuffer {
    vram: *mut u8,
    back: Vec<u8>,
    width: usize,
    height: usize,
    stride: usize,
    bpp: usize,
    format: PixelFormat,
}

unsafe impl Send for Framebuffer {}

impl Framebuffer {
    #[inline]
    fn write_pixel_raw(&mut self, offset: usize, r: u8, g: u8, b: u8) {
        let ptr = self.back.as_mut_ptr();
        unsafe {
            match self.format {
                PixelFormat::Rgb => {
                    *ptr.add(offset) = r;
                    *ptr.add(offset + 1) = g;
                    *ptr.add(offset + 2) = b;
                }
                PixelFormat::Bgr => {
                    *ptr.add(offset) = b;
                    *ptr.add(offset + 1) = g;
                    *ptr.add(offset + 2) = r;
                }
                PixelFormat::U8 => {
                    let gray = ((r as u16 * 77 + g as u16 * 150 + b as u16 * 29) >> 8) as u8;
                    *ptr.add(offset) = gray;
                }
                _ => {
                    *ptr.add(offset) = b;
                    *ptr.add(offset + 1) = g;
                    *ptr.add(offset + 2) = r;
                }
            }
        }
    }

    pub fn present(&self) {
        if !self.back.is_empty() {
            unsafe {
                core::ptr::copy_nonoverlapping(self.back.as_ptr(), self.vram, self.back.len());
            }
        }
    }

    pub fn present_rect(&self, x: usize, y: usize, w: usize, h: usize) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        let row_bytes = x1.saturating_sub(x) * self.bpp;
        if row_bytes == 0 {
            return;
        }
        unsafe {
            for py in y..y1 {
                let off = (py * self.stride + x) * self.bpp;
                core::ptr::copy_nonoverlapping(
                    self.back.as_ptr().add(off),
                    self.vram.add(off),
                    row_bytes,
                );
            }
        }
    }

    #[inline]
    pub fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x < self.width && y < self.height {
            let offset = (y * self.stride + x) * self.bpp;
            self.write_pixel_raw(offset, r, g, b);
        }
    }

    #[inline]
    pub fn invert_pixel(&mut self, x: usize, y: usize) {
        if x < self.width && y < self.height {
            let offset = (y * self.stride + x) * self.bpp;
            let ptr = self.back.as_mut_ptr();
            unsafe {
                let p0 = ptr.add(offset);
                *p0 = !*p0;
                if self.bpp >= 3 {
                    let p1 = ptr.add(offset + 1);
                    let p2 = ptr.add(offset + 2);
                    *p1 = !*p1;
                    *p2 = !*p2;
                }
            }
        }
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        for py in y..y1 {
            let row = py * self.stride;
            for px in x..x1 {
                let offset = (row + px) * self.bpp;
                self.write_pixel_raw(offset, r, g, b);
            }
        }
    }

    pub fn clear(&mut self, r: u8, g: u8, b: u8) {
        self.fill_rect(0, 0, self.width, self.height, r, g, b);
    }

    pub fn draw_rect_outline(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: u8,
        g: u8,
        b: u8,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, r, g, b);
        self.fill_rect(x, y + h - 1, w, 1, r, g, b);
        self.fill_rect(x, y, 1, h, r, g, b);
        self.fill_rect(x + w - 1, y, 1, h, r, g, b);
    }

    pub fn draw_char_8x8(
        &mut self,
        x: usize,
        y: usize,
        ch: u8,
        r: u8,
        g: u8,
        b: u8,
        scale: usize,
    ) {
        let glyph = BASIC_FONTS.get(ch as char).unwrap_or([0; 8]);
        for gy in 0..8usize {
            let bits = glyph[gy];
            if bits == 0 {
                continue;
            }
            for gx in 0..8usize {
                if (bits & (1 << gx)) != 0 {
                    self.fill_rect(x + gx * scale, y + gy * scale, scale, scale, r, g, b);
                }
            }
        }
    }

    pub fn draw_str_8x8(
        &mut self,
        mut x: usize,
        y: usize,
        s: &str,
        r: u8,
        g: u8,
        b: u8,
        scale: usize,
    ) {
        let step = 8 * scale;
        for &byte in s.as_bytes() {
            self.draw_char_8x8(x, y, byte, r, g, b, scale);
            x += step;
        }
    }

    pub fn blit_indexed_scaled(
        &mut self,
        src: &[u8; 320 * 200],
        palette: &[(u8, u8, u8); 256],
    ) {
        let scale = (self.width / 320).min(self.height / 200).max(1);
        let out_w = 320 * scale;
        let out_h = 200 * scale;
        let ox = (self.width.saturating_sub(out_w)) / 2;
        let oy = (self.height.saturating_sub(out_h)) / 2;

        if self.bpp == 4 && matches!(self.format, PixelFormat::Bgr | PixelFormat::Rgb) {
            let is_bgr = matches!(self.format, PixelFormat::Bgr);
            let mut pal32 = [0u32; 256];
            for i in 0..256 {
                let (r, g, b) = palette[i];
                pal32[i] = if is_bgr {
                    (b as u32) | ((g as u32) << 8) | ((r as u32) << 16)
                } else {
                    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
                };
            }

            let dst32 = self.back.as_mut_ptr() as *mut u32;
            for sy in 0..200 {
                let srow = sy * 320;
                let base_y = oy + sy * scale;
                for dy in 0..scale {
                    let drow = (base_y + dy) * self.stride + ox;
                    for sx in 0..320 {
                        let px = pal32[src[srow + sx] as usize];
                        let dcol = drow + sx * scale;
                        unsafe {
                            for dx in 0..scale {
                                *dst32.add(dcol + dx) = px;
                            }
                        }
                    }
                }
            }
        } else {
            for sy in 0..200 {
                let srow = sy * 320;
                let base_y = oy + sy * scale;
                for sx in 0..320 {
                    let (r, g, b) = palette[src[srow + sx] as usize];
                    let base_x = ox + sx * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            self.put_pixel(base_x + dx, base_y + dy, r, g, b);
                        }
                    }
                }
            }
        }
    }
}

static FB: Mutex<Option<Framebuffer>> = Mutex::new(None);

pub fn init(fb: &'static mut FrameBuffer) {
    let info = fb.info();
    let vram = fb.buffer_mut().as_mut_ptr();
    let buf_len = info.stride * info.height * info.bytes_per_pixel;
    let back = vec![0u8; buf_len];
    let mut guard = FB.lock();
    *guard = Some(Framebuffer {
        vram,
        back,
        width: info.width,
        height: info.height,
        stride: info.stride,
        bpp: info.bytes_per_pixel,
        format: info.pixel_format,
    });
    if let Some(f) = guard.as_mut() {
        f.clear(0, 0, 0);
        f.present();
    }
}

/// Draw into the RAM backbuffer and automatically blit to VRAM (flicker-free!).
pub fn with_fb<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut Framebuffer) -> R,
{
    let mut guard = FB.lock();
    guard.as_mut().map(|fb| {
        let res = f(fb);
        fb.present();
        res
    })
}

/// Draw into the RAM backbuffer without full-screen present (caller calls `present_rect`).
pub fn with_fb_no_present<F, R>(f: F) -> Option<R>
where
    F: FnOnce(&mut Framebuffer) -> R,
{
    let mut guard = FB.lock();
    guard.as_mut().map(f)
}

pub fn dimensions() -> (usize, usize) {
    let guard = FB.lock();
    match guard.as_ref() {
        Some(f) => (f.width, f.height),
        None => (0, 0),
    }
}

pub fn clear(r: u8, g: u8, b: u8) {
    with_fb(|f| f.clear(r, g, b));
}

pub fn blit_indexed_scaled(src: &[u8; 320 * 200], palette: &[(u8, u8, u8); 256]) {
    with_fb(|f| f.blit_indexed_scaled(src, palette));
}

static HD_FPS_FRAMES: AtomicU32 = AtomicU32::new(0);
static HD_FPS_LAST_TICK: AtomicU64 = AtomicU64::new(0);
static HD_FPS_CURRENT: AtomicU32 = AtomicU32::new(0);

/// Call once per frame in native HD apps to update & draw the FPS badge if enabled.
pub fn tick_and_draw_fps(f: &mut Framebuffer) {
    let now = crate::interrupts::ticks();
    let frames = HD_FPS_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    let last = HD_FPS_LAST_TICK.load(Ordering::Relaxed);
    let elapsed = now.wrapping_sub(last);
    if elapsed >= crate::interrupts::TIMER_HZ / 2 {
        let fps = (frames as u64 * crate::interrupts::TIMER_HZ) / elapsed.max(1);
        HD_FPS_CURRENT.store(fps as u32, Ordering::Relaxed);
        HD_FPS_FRAMES.store(0, Ordering::Relaxed);
        HD_FPS_LAST_TICK.store(now, Ordering::Relaxed);
    }
    if crate::vga_gfx::show_fps() {
        let fps = HD_FPS_CURRENT.load(Ordering::Relaxed);
        let label = format!("FPS:{:>2}", fps);
        let bw = label.len() * 8 + 8;
        let bx = f.width.saturating_sub(bw + 4);
        f.fill_rect(bx, 4, bw, 16, 12, 16, 26);
        f.draw_str_8x8(bx + 4, 8, &label, 120, 255, 140, 1);
    }
}
