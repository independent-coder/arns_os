use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use bootloader_api::info::{FrameBuffer, PixelFormat};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use spin::Mutex;

pub struct Framebuffer {
    vram: *mut u8,
    back: Vec<u32>,
    buf_len: usize,
    width: usize,
    height: usize,
    stride: usize,
    bpp: usize,
    format: PixelFormat,
}

unsafe impl Send for Framebuffer {}

impl Framebuffer {
    #[inline]
    pub fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub fn stride(&self) -> usize {
        self.stride
    }

    #[inline]
    pub(crate) fn vram_info(&self) -> (*mut u8, usize, usize, usize, usize, PixelFormat) {
        (self.vram, self.width, self.height, self.stride, self.bpp, self.format)
    }

    #[inline]
    pub fn is_u32_fb(&self) -> bool {
        self.bpp == 4 && !matches!(self.format, PixelFormat::U8)
    }

    #[inline]
    pub fn pack_rgb(&self, r: u8, g: u8, b: u8) -> u32 {
        match self.format {
            PixelFormat::Rgb => (r as u32) | ((g as u32) << 8) | ((b as u32) << 16),
            _ => (b as u32) | ((g as u32) << 8) | ((r as u32) << 16),
        }
    }

    #[inline]
    pub fn backbuffer_u32_mut(&mut self) -> Option<&mut [u32]> {
        if self.is_u32_fb() {
            Some(&mut self.back)
        } else {
            None
        }
    }

    /// Raw byte access to the backbuffer along with `(bpp, is_rgb)` for fast 24-bit / 32-bit SMP blits.
    pub fn backbuffer_bytes_mut(&mut self) -> (&mut [u8], usize, bool) {
        let len = self.stride * self.height * self.bpp;
        let ptr = self.back.as_mut_ptr() as *mut u8;
        let is_rgb = matches!(self.format, PixelFormat::Rgb);
        let slice = unsafe { core::slice::from_raw_parts_mut(ptr, len) };
        (slice, self.bpp, is_rgb)
    }

    pub fn snapshot_u32(&self) -> Vec<u32> {
        if self.is_u32_fb() {
            return self.back.clone();
        }
        if self.bpp == 3 {
            let total = self.stride * self.height;
            let mut out = vec![0u32; total];
            let ptr = self.back.as_ptr() as *const u8;
            for i in 0..total {
                let off = i * 3;
                if off + 2 < self.buf_len {
                    unsafe {
                        let b0 = *ptr.add(off) as u32;
                        let b1 = *ptr.add(off + 1) as u32;
                        let b2 = *ptr.add(off + 2) as u32;
                        out[i] = b0 | (b1 << 8) | (b2 << 16);
                    }
                }
            }
            return out;
        }
        Vec::new()
    }

    pub fn blit_u32_rows(&mut self, start_y: usize, src: &[u32]) {
        let start_px = start_y * self.stride;
        if self.is_u32_fb() {
            if start_px < self.back.len() && start_px < src.len() {
                let copy_len = (self.back.len() - start_px).min(src.len() - start_px);
                self.back[start_px..start_px + copy_len]
                    .copy_from_slice(&src[start_px..start_px + copy_len]);
            }
            return;
        }
        if self.bpp == 3 {
            let total = (self.stride * self.height).min(src.len());
            let ptr = self.back.as_mut_ptr() as *mut u8;
            for i in start_px..total {
                let off = i * 3;
                if off + 2 < self.buf_len {
                    let px = src[i];
                    unsafe {
                        *ptr.add(off) = px as u8;
                        *ptr.add(off + 1) = (px >> 8) as u8;
                        *ptr.add(off + 2) = (px >> 16) as u8;
                    }
                }
            }
        }
    }

    pub fn save_rect_bytes(&self, x: usize, y: usize, w: usize, h: usize, dst: &mut [u8]) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        let row_bytes = x1.saturating_sub(x) * self.bpp;
        if row_bytes == 0 || y >= y1 {
            return;
        }
        let mut dst_off = 0usize;
        for py in y..y1 {
            if dst_off + row_bytes > dst.len() {
                break;
            }
            let src_off = (py * self.stride + x) * self.bpp;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (self.back.as_ptr() as *const u8).add(src_off),
                    dst.as_mut_ptr().add(dst_off),
                    row_bytes,
                );
            }
            dst_off += row_bytes;
        }
    }

    pub fn restore_rect_bytes(&mut self, x: usize, y: usize, w: usize, h: usize, src: &[u8]) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        let row_bytes = x1.saturating_sub(x) * self.bpp;
        if row_bytes == 0 || y >= y1 {
            return;
        }
        let mut src_off = 0usize;
        for py in y..y1 {
            if src_off + row_bytes > src.len() {
                break;
            }
            let dst_off = (py * self.stride + x) * self.bpp;
            unsafe {
                core::ptr::copy_nonoverlapping(
                    src.as_ptr().add(src_off),
                    (self.back.as_mut_ptr() as *mut u8).add(dst_off),
                    row_bytes,
                );
            }
            src_off += row_bytes;
        }
    }

    #[inline]
    fn write_pixel_raw(&mut self, offset: usize, r: u8, g: u8, b: u8) {
        let ptr = self.back.as_mut_ptr() as *mut u8;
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

    /// High-throughput 128-bit SSE2 non-temporal streaming copy to PCIe VRAM (`MOVNTDQ`),
    /// bypassing L1/L2 cache pollution and cutting 1080p60 tearing & frame drops on real GPUs.
    #[inline]
    unsafe fn copy_to_vram_fast(src: *const u8, dst: *mut u8, len: usize) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_sfence, _mm_stream_si128};
            let mut off = 0usize;
            // Align `dst` to 16 bytes for MOVNTDQ
            let mis = (dst as usize) & 15;
            if mis != 0 {
                let head = (16 - mis).min(len);
                core::ptr::copy_nonoverlapping(src, dst, head);
                off = head;
            }
            while off + 64 <= len {
                let v0 = _mm_loadu_si128(src.add(off) as *const __m128i);
                let v1 = _mm_loadu_si128(src.add(off + 16) as *const __m128i);
                let v2 = _mm_loadu_si128(src.add(off + 32) as *const __m128i);
                let v3 = _mm_loadu_si128(src.add(off + 48) as *const __m128i);
                _mm_stream_si128(dst.add(off) as *mut __m128i, v0);
                _mm_stream_si128(dst.add(off + 16) as *mut __m128i, v1);
                _mm_stream_si128(dst.add(off + 32) as *mut __m128i, v2);
                _mm_stream_si128(dst.add(off + 48) as *mut __m128i, v3);
                off += 64;
            }
            if off < len {
                core::ptr::copy_nonoverlapping(src.add(off), dst.add(off), len - off);
            }
            _mm_sfence();
        }
        #[cfg(not(target_arch = "x86_64"))]
        unsafe {
            core::ptr::copy_nonoverlapping(src, dst, len);
        }
    }

    pub fn present(&self) {
        if self.buf_len > 0 {
            if crate::perf_hud::present_composited(self, self.back.as_ptr() as *const u8) {
                return;
            }
            unsafe {
                Self::copy_to_vram_fast(self.back.as_ptr() as *const u8, self.vram, self.buf_len);
            }
        }
    }

    pub(crate) fn present_rect_raw(&self, x: usize, y: usize, w: usize, h: usize) {
        let x1 = (x + w).min(self.width);
        let y1 = (y + h).min(self.height);
        let row_bytes = x1.saturating_sub(x) * self.bpp;
        if row_bytes == 0 {
            return;
        }
        unsafe {
            let src_base = self.back.as_ptr() as *const u8;
            if row_bytes >= 64 {
                for py in y..y1 {
                    let off = (py * self.stride + x) * self.bpp;
                    Self::copy_to_vram_fast(src_base.add(off), self.vram.add(off), row_bytes);
                }
            } else {
                for py in y..y1 {
                    let off = (py * self.stride + x) * self.bpp;
                    core::ptr::copy_nonoverlapping(src_base.add(off), self.vram.add(off), row_bytes);
                }
            }
        }
    }

    pub fn present_rect(&self, x: usize, y: usize, w: usize, h: usize) {
        self.present_rect_raw(x, y, w, h);
        crate::perf_hud::on_present_rect(self, x, y, w, h);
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
            let ptr = self.back.as_mut_ptr() as *mut u8;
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
        if x >= x1 || y >= y1 {
            return;
        }
        let rw = x1 - x;
        if self.is_u32_fb() {
            let px = self.pack_rgb(r, g, b);
            let stride = self.stride;
            for py in y..y1 {
                let start = py * stride + x;
                self.back[start..start + rw].fill(px);
            }
            return;
        }
        for py in y..y1 {
            let row = py * self.stride;
            for px in x..x1 {
                let offset = (row + px) * self.bpp;
                self.write_pixel_raw(offset, r, g, b);
            }
        }
    }

    pub fn clear(&mut self, r: u8, g: u8, b: u8) {
        if self.is_u32_fb() {
            let px = self.pack_rgb(r, g, b);
            self.back.fill(px);
            return;
        }
        self.fill_rect(0, 0, self.width, self.height, r, g, b);
    }

    /// Scroll the entire backbuffer up by `dy` pixels using a single RAM memmove,
    /// and fill the bottom `dy` rows with `(r, g, b)`.
    pub fn scroll_up_pixels(&mut self, dy: usize, r: u8, g: u8, b: u8) {
        if dy == 0 {
            return;
        }
        if dy >= self.height {
            self.clear(r, g, b);
            return;
        }
        let row_bytes = self.stride * self.bpp;
        let shift_bytes = dy * row_bytes;
        let keep_bytes = (self.height - dy) * row_bytes;
        if shift_bytes + keep_bytes <= self.buf_len {
            let ptr = self.back.as_mut_ptr() as *mut u8;
            unsafe {
                core::ptr::copy(ptr.add(shift_bytes), ptr, keep_bytes);
            }
        }
        self.fill_rect(0, self.height - dy, self.width, dy, r, g, b);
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

    pub fn draw_unicode_8x8(
        &mut self,
        x: usize,
        y: usize,
        ch: char,
        r: u8,
        g: u8,
        b: u8,
        scale: usize,
    ) {
        let glyph = crate::font::get_glyph(ch);
        if scale == 1 && self.is_u32_fb() {
            if x >= self.width || y >= self.height {
                return;
            }
            let px = self.pack_rgb(r, g, b);
            let max_gy = 8.min(self.height - y);
            let max_gx = 8.min(self.width - x);
            let stride = self.stride;
            for gy in 0..max_gy {
                let bits = glyph[gy];
                if bits == 0 {
                    continue;
                }
                let row_base = (y + gy) * stride + x;
                for gx in 0..max_gx {
                    if (bits & (1 << gx)) != 0 {
                        self.back[row_base + gx] = px;
                    }
                }
            }
            return;
        }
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
        self.draw_unicode_8x8(x, y, ch as char, r, g, b, scale);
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
        for ch in s.chars() {
            self.draw_unicode_8x8(x, y, ch, r, g, b, scale);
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

pub fn is_locked() -> bool {
    FB.is_locked()
}

pub fn init(fb: &'static mut FrameBuffer) {
    let info = fb.info();
    let vram = fb.buffer_mut().as_mut_ptr();
    let buf_len = info.stride * info.height * info.bytes_per_pixel;
    crate::memory::set_write_combining(vram as u64, buf_len);
    let back = vec![0u32; (buf_len + 3) / 4];
    let mut guard = FB.lock();
    *guard = Some(Framebuffer {
        vram,
        back,
        buf_len,
        width: info.width,
        height: info.height,
        stride: info.stride,
        bpp: info.bytes_per_pixel,
        format: info.pixel_format,
    });
    FB_WIDTH.store(info.width, Ordering::Relaxed);
    FB_HEIGHT.store(info.height, Ordering::Relaxed);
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

static FB_WIDTH: AtomicUsize = AtomicUsize::new(0);
static FB_HEIGHT: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub fn dimensions() -> (usize, usize) {
    (
        FB_WIDTH.load(Ordering::Relaxed),
        FB_HEIGHT.load(Ordering::Relaxed),
    )
}

#[allow(dead_code)]
fn _dimensions_legacy() -> (usize, usize) {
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

static SHOW_FPS: AtomicBool = AtomicBool::new(false);

pub fn toggle_fps() -> bool {
    !SHOW_FPS.fetch_xor(true, Ordering::Relaxed)
}

pub fn show_fps() -> bool {
    SHOW_FPS.load(Ordering::Relaxed)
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
    if show_fps() {
        let fps = HD_FPS_CURRENT.load(Ordering::Relaxed);
        let mut buf = [b' '; 16];
        buf[0..4].copy_from_slice(b"FPS:");
        let mut n = fps;
        let len = if n >= 100 {
            buf[4] = b'0' + ((n / 100) % 10) as u8;
            buf[5] = b'0' + ((n / 10) % 10) as u8;
            buf[6] = b'0' + (n % 10) as u8;
            7
        } else {
            if n >= 10 {
                buf[4] = b'0' + (n / 10) as u8;
                n %= 10;
            }
            buf[5] = b'0' + n as u8;
            6
        };
        let label = unsafe { core::str::from_utf8_unchecked(&buf[..len]) };
        let bw = len * 8 + 8;
        let bx = f.width.saturating_sub(bw + 4);
        f.fill_rect(bx, 4, bw, 16, 12, 16, 26);
        f.draw_str_8x8(bx + 4, 8, label, 120, 255, 140, 1);
    }
}

// ============================= BOCHS / QEMU VBE LIVE RESOLUTION SWITCHING =============================

const VBE_DISPI_IOPORT_INDEX: u16 = 0x01CE;
const VBE_DISPI_IOPORT_DATA: u16 = 0x01CF;
const VBE_DISPI_INDEX_ID: u16 = 0;
const VBE_DISPI_INDEX_XRES: u16 = 1;
const VBE_DISPI_INDEX_YRES: u16 = 2;
const VBE_DISPI_INDEX_BPP: u16 = 3;
const VBE_DISPI_INDEX_ENABLE: u16 = 4;
const VBE_DISPI_INDEX_VIRT_WIDTH: u16 = 6;
const VBE_DISPI_INDEX_VIRT_HEIGHT: u16 = 7;
const VBE_DISPI_INDEX_X_OFFSET: u16 = 8;
const VBE_DISPI_INDEX_Y_OFFSET: u16 = 9;
const VBE_DISPI_INDEX_VIDEO_MEMORY_64K: u16 = 10;

unsafe fn bga_write(index: u16, value: u16) {
    use x86_64::instructions::port::Port;
    unsafe {
        Port::<u16>::new(VBE_DISPI_IOPORT_INDEX).write(index);
        Port::<u16>::new(VBE_DISPI_IOPORT_DATA).write(value);
    }
}

unsafe fn bga_read(index: u16) -> u16 {
    use x86_64::instructions::port::Port;
    unsafe {
        Port::<u16>::new(VBE_DISPI_IOPORT_INDEX).write(index);
        Port::<u16>::new(VBE_DISPI_IOPORT_DATA).read()
    }
}

/// Returns total Bochs/QEMU VBE adapter VRAM in bytes if present.
pub fn bga_vram_bytes() -> Option<usize> {
    let id = unsafe { bga_read(VBE_DISPI_INDEX_ID) };
    if !(0xB0C0..=0xB0C5).contains(&id) {
        return None;
    }
    let blocks_64k = unsafe { bga_read(VBE_DISPI_INDEX_VIDEO_MEMORY_64K) } as usize;
    if blocks_64k == 0 {
        Some(16 * 1024 * 1024)
    } else {
        Some(blocks_64k * 65536)
    }
}

/// Live-switch the linear framebuffer resolution via Bochs/QEMU VBE Display Interface (BGA).
/// Works at runtime in QEMU (`-vga std` / `-device VGA`) and VirtualBox without rebooting.
pub fn set_resolution(width: usize, height: usize) -> Result<(), &'static str> {
    if width < 640 || height < 400 || width > 3840 || height > 2160 {
        return Err("Resolution out of range (allowed: 640x400 .. 3840x2160)");
    }
    if (width & 7) != 0 {
        return Err("Width must be a multiple of 8");
    }

    let Some(vram_total) = bga_vram_bytes() else {
        return Err("Bochs/QEMU VBE adapter not detected (bare-metal GOP/VBE mode is fixed at boot)");
    };

    let new_bytes = width.checked_mul(height).and_then(|n| n.checked_mul(4))
        .ok_or("Resolution overflow")?;
    if new_bytes > vram_total {
        return Err("Requested resolution exceeds adapter VRAM");
    }

    // Locate physical LFB address from existing framebuffer mapping
    let cur_vram_virt = {
        let guard = FB.lock();
        guard.as_ref().map(|f| f.vram as u64)
    }
    .ok_or("Framebuffer not initialized")?;

    let lfb_phys = crate::memory::virt_to_phys(cur_vram_virt)
        .ok_or("Failed to resolve framebuffer physical address")?;

    // Map full new VRAM region & enable PAT Write-Combining
    let new_vram_ptr = crate::memory::map_mmio(lfb_phys, new_bytes)
        .ok_or("Failed to map expanded framebuffer VRAM")?;
    let _ = crate::memory::set_write_combining(new_vram_ptr as u64, new_bytes);

    let new_back = vec![0u32; width * height];

    unsafe {
        bga_write(VBE_DISPI_INDEX_ENABLE, 0x0000);
        bga_write(VBE_DISPI_INDEX_XRES, width as u16);
        bga_write(VBE_DISPI_INDEX_YRES, height as u16);
        bga_write(VBE_DISPI_INDEX_BPP, 32);
        bga_write(VBE_DISPI_INDEX_VIRT_WIDTH, width as u16);
        bga_write(VBE_DISPI_INDEX_VIRT_HEIGHT, height as u16);
        bga_write(VBE_DISPI_INDEX_X_OFFSET, 0);
        bga_write(VBE_DISPI_INDEX_Y_OFFSET, 0);
        // Bit 0 = ENABLED, Bit 6 = LFB_ENABLED (0x41)
        bga_write(VBE_DISPI_INDEX_ENABLE, 0x0041);
    }

    {
        let mut guard = FB.lock();
        if let Some(f) = guard.as_mut() {
            f.vram = new_vram_ptr;
            f.back = new_back;
            f.buf_len = new_bytes;
            f.width = width;
            f.height = height;
            f.stride = width;
            f.bpp = 4;
            f.format = PixelFormat::Bgr;
            f.present();
        }
    }

    FB_WIDTH.store(width, Ordering::Relaxed);
    FB_HEIGHT.store(height, Ordering::Relaxed);

    Ok(())
}

// ============================= SUPER-HD SCREENSHOT ENGINE (PNG / JPEG / IAZ / BMP) =============================

const SS_FMT_FILE: &str = ".arns_ssfmt";
static SS_DEFAULT_FMT: AtomicU8 = AtomicU8::new(0); // 0=Png, 1=Bmp, 2=Iaz, 3=Jpeg
static SS_SEQ: AtomicU32 = AtomicU32::new(1);

pub fn set_screenshot_default(fmt: ScreenshotFormat, persist: bool) {
    let code = match fmt {
        ScreenshotFormat::Png => 0,
        ScreenshotFormat::Bmp => 1,
        ScreenshotFormat::Iaz => 2,
        ScreenshotFormat::Jpeg => 3,
    };
    SS_DEFAULT_FMT.store(code, Ordering::Relaxed);
    if persist {
        crate::ramfs::write(SS_FMT_FILE, fmt.ext().as_bytes());
    }
}

pub fn screenshot_default_format() -> ScreenshotFormat {
    match SS_DEFAULT_FMT.load(Ordering::Relaxed) {
        1 => ScreenshotFormat::Bmp,
        2 => ScreenshotFormat::Iaz,
        3 => ScreenshotFormat::Jpeg,
        _ => ScreenshotFormat::Png,
    }
}

pub fn load_saved_screenshot_format() {
    if let Some(bytes) = crate::ramfs::read(SS_FMT_FILE) {
        if let Ok(s) = core::str::from_utf8(&bytes) {
            let fmt = match s.trim().to_ascii_lowercase().as_str() {
                "bmp" | "raw" => ScreenshotFormat::Bmp,
                "iaz" => ScreenshotFormat::Iaz,
                "jpg" | "jpeg" => ScreenshotFormat::Jpeg,
                _ => ScreenshotFormat::Png,
            };
            set_screenshot_default(fmt, false);
        }
    }
}

/// Capture the full native HD framebuffer into a tightly packed RGB888 buffer `(width, height, rgb)`.
pub fn capture_rgb888() -> Option<(usize, usize, Vec<u8>)> {
    let guard = FB.lock();
    let f = guard.as_ref()?;
    let w = f.width;
    let h = f.height;
    if w == 0 || h == 0 {
        return None;
    }
    let mut rgb = vec![0u8; w * h * 3];
    let is_rgb = matches!(f.format, PixelFormat::Rgb);
    if f.is_u32_fb() {
        for y in 0..h {
            let src_row = y * f.stride;
            let dst_row = y * w * 3;
            for x in 0..w {
                let px = f.back[src_row + x];
                let d = dst_row + x * 3;
                if is_rgb {
                    rgb[d] = (px & 0xFF) as u8;
                    rgb[d + 1] = ((px >> 8) & 0xFF) as u8;
                    rgb[d + 2] = ((px >> 16) & 0xFF) as u8;
                } else {
                    rgb[d] = ((px >> 16) & 0xFF) as u8;
                    rgb[d + 1] = ((px >> 8) & 0xFF) as u8;
                    rgb[d + 2] = (px & 0xFF) as u8;
                }
            }
        }
    } else if f.bpp == 3 {
        let ptr = f.back.as_ptr() as *const u8;
        for y in 0..h {
            let src_row = y * f.stride * 3;
            let dst_row = y * w * 3;
            for x in 0..w {
                let s = src_row + x * 3;
                let d = dst_row + x * 3;
                if s + 2 < f.buf_len {
                    unsafe {
                        let b0 = *ptr.add(s);
                        let b1 = *ptr.add(s + 1);
                        let b2 = *ptr.add(s + 2);
                        if is_rgb {
                            rgb[d] = b0;
                            rgb[d + 1] = b1;
                            rgb[d + 2] = b2;
                        } else {
                            rgb[d] = b2;
                            rgb[d + 1] = b1;
                            rgb[d + 2] = b0;
                        }
                    }
                }
            }
        }
    } else {
        return None;
    }
    Some((w, h, rgb))
}

fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(tag, data).to_be_bytes());
}

/// Heap-allocated, zero-stack-overflow RFC 1950/1951 zlib Fixed-Huffman LZ77 compressor.
/// Uses < 1 KiB of kernel stack (safe on 64 KiB bare-metal kernel stacks!) while compressing HD PNGs ~5-15x.
fn zlib_compress_fixed_lz77(input: &[u8]) -> Vec<u8> {
    struct BitWriter {
        out: Vec<u8>,
        acc: u64,
        bits: u32,
    }
    impl BitWriter {
        #[inline(always)]
        fn put_lsb(&mut self, val: u32, n: u32) {
            self.acc |= (val as u64) << self.bits;
            self.bits += n;
            while self.bits >= 8 {
                self.out.push((self.acc & 0xFF) as u8);
                self.acc >>= 8;
                self.bits -= 8;
            }
        }
        #[inline(always)]
        fn put_msb(&mut self, code: u32, n: u32) {
            // Bit-reverse `n`-bit Huffman code into LSB-first DEFLATE stream
            let rev = code.reverse_bits() >> (32 - n);
            self.put_lsb(rev, n);
        }
        #[inline(always)]
        fn put_lit_len(&mut self, sym: u32) {
            if sym <= 143 {
                self.put_msb(0x30 + sym, 8);
            } else if sym <= 255 {
                self.put_msb(0x190 + (sym - 144), 9);
            } else if sym <= 279 {
                self.put_msb(sym - 256, 7);
            } else {
                self.put_msb(0xC0 + (sym - 280), 8);
            }
        }
        fn finish(mut self, adler: u32) -> Vec<u8> {
            self.put_lit_len(256); // End-of-block
            if self.bits > 0 {
                self.out.push((self.acc & 0xFF) as u8);
            }
            self.out.extend_from_slice(&adler.to_be_bytes());
            self.out
        }
    }

    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
        35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
        3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
        257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
        7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
    ];

    // Compute Adler-32 checksum
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in input {
        s1 += b as u32;
        if s1 >= 65521 { s1 -= 65521; }
        s2 += s1;
        if s2 >= 65521 { s2 -= 65521; }
    }
    let adler = (s2 << 16) | s1;

    let mut bw = BitWriter {
        out: Vec::with_capacity(input.len() / 2 + 64),
        acc: 0,
        bits: 0,
    };
    // Zlib header: CMF=0x78 (DEFLATE, 32K window), FLG=0x01 (checksum valid)
    bw.out.push(0x78);
    bw.out.push(0x01);
    // DEFLATE block header: BFINAL=1, BTYPE=01 (Fixed Huffman) -> 0b011
    bw.put_lsb(0b011, 3);

    // 16K-entry hash table on the HEAP (64 KiB, zero stack usage!)
    const HASH_BITS: usize = 14;
    const HASH_MASK: usize = (1 << HASH_BITS) - 1;
    let mut head = vec![u32::MAX; 1 << HASH_BITS];

    let n = input.len();
    let mut pos = 0usize;
    while pos < n {
        if pos + 3 <= n {
            let h = (((input[pos] as usize) << 10)
                ^ ((input[pos + 1] as usize) << 5)
                ^ (input[pos + 2] as usize))
                & HASH_MASK;
            let prev = head[h];
            head[h] = pos as u32;

            if prev != u32::MAX {
                let p = prev as usize;
                let dist = pos - p;
                if dist >= 1 && dist <= 32768 && input[p] == input[pos] && input[p + 1] == input[pos + 1] && input[p + 2] == input[pos + 2] {
                    let max_len = (n - pos).min(258);
                    let mut mlen = 3usize;
                    while mlen < max_len && input[p + mlen] == input[pos + mlen] {
                        mlen += 1;
                    }
                    // Emit length symbol
                    let mut li = 0usize;
                    while li + 1 < 29 && (LEN_BASE[li + 1] as usize) <= mlen {
                        li += 1;
                    }
                    bw.put_lit_len(257 + li as u32);
                    if LEN_EXTRA[li] > 0 {
                        bw.put_lsb((mlen - LEN_BASE[li] as usize) as u32, LEN_EXTRA[li] as u32);
                    }
                    // Emit distance symbol
                    let mut di = 0usize;
                    while di + 1 < 30 && (DIST_BASE[di + 1] as usize) <= dist {
                        di += 1;
                    }
                    bw.put_msb(di as u32, 5);
                    if DIST_EXTRA[di] > 0 {
                        bw.put_lsb((dist - DIST_BASE[di] as usize) as u32, DIST_EXTRA[di] as u32);
                    }
                    pos += mlen;
                    continue;
                }
            }
        }
        bw.put_lit_len(input[pos] as u32);
        pos += 1;
    }

    bw.finish(adler)
}

/// Pure-Rust lossless PNG encoder (RGB888, Sub row filter + zero-stack-overflow zlib DEFLATE).
pub fn encode_png_rgb888(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let row_bytes = w * 3;
    let mut filtered = Vec::with_capacity((row_bytes + 1) * h);
    for y in 0..h {
        filtered.push(1u8); // PNG Filter Type 1 (Sub): great compression on UI/screenshots!
        let row = &rgb[y * row_bytes..(y + 1) * row_bytes];
        for i in 0..row_bytes {
            let left = if i >= 3 { row[i - 3] } else { 0 };
            filtered.push(row[i].wrapping_sub(left));
        }
    }
    let idat = zlib_compress_fixed_lz77(&filtered);
    drop(filtered);

    let mut png = Vec::with_capacity(64 + idat.len());
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(h as u32).to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 2; // Truecolor RGB
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &idat);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

/// Pure-Rust uncompressed lossless 24-bit BMP encoder (top-down RGB888 -> BGR).
pub fn encode_bmp_rgb888(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let stride = (w * 3 + 3) & !3;
    let pixel_bytes = stride * h;
    let file_size = 54 + pixel_bytes;
    let mut out = vec![0u8; file_size];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(w as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(-(h as i32)).to_le_bytes());
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    out[34..38].copy_from_slice(&(pixel_bytes as u32).to_le_bytes());
    for y in 0..h {
        let src_row = y * w * 3;
        let dst_row = 54 + y * stride;
        for x in 0..w {
            let s = src_row + x * 3;
            let d = dst_row + x * 3;
            out[d] = rgb[s + 2];
            out[d + 1] = rgb[s + 1];
            out[d + 2] = rgb[s];
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotFormat {
    Png,  // Lossless compressed PNG (universal)
    Bmp,  // Uncompressed raw 24-bit BMP
    Iaz,  // Lossless ArnsZip IAZ1
    Jpeg, // High-quality JPEG (Q92, tiny files for 4K renders)
}

impl ScreenshotFormat {
    pub fn ext(self) -> &'static str {
        match self {
            ScreenshotFormat::Png => "png",
            ScreenshotFormat::Bmp => "bmp",
            ScreenshotFormat::Iaz => "iaz",
            ScreenshotFormat::Jpeg => "jpg",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ScreenshotFormat::Png => "PNG lossless",
            ScreenshotFormat::Bmp => "BMP raw uncompressed",
            ScreenshotFormat::Iaz => "IAZ ArnsZip lossless",
            ScreenshotFormat::Jpeg => "JPEG Q92",
        }
    }
}

/// Capture the entire live native HD framebuffer and save it to ArnsFS.
/// Returns `(saved_path, width, height, file_bytes)`.
pub fn capture_screenshot(
    fmt: ScreenshotFormat,
    custom_path: Option<&str>,
) -> Result<(alloc::string::String, usize, usize, usize), &'static str> {
    let (w, h, rgb) = capture_rgb888().ok_or("Framebuffer unavailable")?;
    let bytes = match fmt {
        ScreenshotFormat::Png => encode_png_rgb888(w, h, &rgb),
        ScreenshotFormat::Bmp => encode_bmp_rgb888(w, h, &rgb),
        ScreenshotFormat::Iaz => {
            let comp = crate::arnszip::compress(&rgb);
            let mut out = Vec::with_capacity(8 + comp.len());
            out.extend_from_slice(b"IAZ1");
            out.extend_from_slice(&(w as u16).to_le_bytes());
            out.extend_from_slice(&(h as u16).to_le_bytes());
            out.extend_from_slice(&comp);
            out
        }
        ScreenshotFormat::Jpeg => crate::arnsmpeg::encode_jpeg(w, h, &rgb, 92)?,
    };
    let ext = fmt.ext();
    let path = if let Some(p) = custom_path {
        alloc::string::String::from(p)
    } else {
        let dt = crate::rtc::read_datetime();
        let seq = SS_SEQ.fetch_add(1, Ordering::Relaxed);
        crate::ramfs::mkdir("pics");
        format!(
            "pics/ss_{:04}{:02}{:02}_{:02}{:02}{:02}_{}.{}",
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, seq, ext
        )
    };
    let len = bytes.len();
    crate::ramfs::write(&path, &bytes);
    Ok((path, w, h, len))
}

impl arns_ui::Canvas for Framebuffer {
    #[inline]
    fn width(&self) -> usize {
        self.width
    }
    #[inline]
    fn height(&self) -> usize {
        self.height
    }
    #[inline]
    fn get_pixel(&self, x: usize, y: usize) -> Option<(u8, u8, u8)> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let off = (y * self.stride + x) * self.bpp;
        if off + 2 >= self.buf_len {
            return None;
        }
        let ptr = self.back.as_ptr() as *const u8;
        unsafe {
            match self.format {
                PixelFormat::Rgb => Some((*ptr.add(off), *ptr.add(off + 1), *ptr.add(off + 2))),
                PixelFormat::U8 => {
                    let g = *ptr.add(off);
                    Some((g, g, g))
                }
                _ => Some((*ptr.add(off + 2), *ptr.add(off + 1), *ptr.add(off))),
            }
        }
    }
    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        Framebuffer::put_pixel(self, x, y, r, g, b);
    }
    #[inline]
    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        Framebuffer::fill_rect(self, x, y, w, h, r, g, b);
    }
    #[inline]
    fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        Framebuffer::draw_rect_outline(self, x, y, w, h, r, g, b);
    }
    #[inline]
    fn draw_text(&mut self, x: usize, y: usize, s: &str, r: u8, g: u8, b: u8) {
        Framebuffer::draw_str_8x8(self, x, y, s, r, g, b, 1);
    }
}

/// Flash a crisp non-destructive Tokyo Night confirmation badge in the top-right corner of the HD screen.
pub fn flash_screenshot_badge(msg: &str) {
    with_fb(|f| {
        let bw = (msg.len() * 8 + 20).min(f.width().saturating_sub(16));
        let bx = f.width().saturating_sub(bw + 12);
        let by = 10usize;
        f.fill_rect(bx, by, bw, 24, 18, 42, 34);
        f.draw_rect_outline(bx, by, bw, 24, 158, 206, 106);
        f.draw_str_8x8(bx + 10, by + 8, msg, 220, 255, 225, 1);
    });
}

/// Flash a sleek Tokyo Night multimedia / volume OSD pill at the top-center of the screen.
pub fn flash_media_osd(label: &str, vol_pct: Option<u8>, muted: bool) {
    with_fb(|f| {
        let fw = f.width();
        let bw = 236usize.min(fw.saturating_sub(16));
        let bh = if vol_pct.is_some() { 38usize } else { 26usize };
        let bx = (fw.saturating_sub(bw)) / 2;
        let by = 10usize;
        let border = if muted {
            (247, 118, 142)
        } else {
            (122, 162, 247)
        };
        f.fill_rect(bx, by, bw, bh, 18, 22, 36);
        f.draw_rect_outline(bx, by, bw, bh, border.0, border.1, border.2);
        let text_col = if muted { (255, 190, 200) } else { (224, 232, 252) };
        let tx = bx + (bw.saturating_sub(label.len() * 8)) / 2;
        f.draw_str_8x8(tx, by + 8, label, text_col.0, text_col.1, text_col.2, 1);
        if let Some(pct) = vol_pct {
            let bar_x = bx + 14;
            let bar_y = by + 23;
            let bar_w = bw.saturating_sub(28);
            f.fill_rect(bar_x, bar_y, bar_w, 7, 30, 36, 56);
            let fill = ((pct.min(100) as usize) * bar_w) / 100;
            if fill > 0 {
                let fc = if muted { (247, 118, 142) } else { (125, 207, 255) };
                f.fill_rect(bar_x, bar_y, fill, 7, fc.0, fc.1, fc.2);
            }
        }
    });
}
