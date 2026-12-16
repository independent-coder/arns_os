//! Global live Performance HUD overlay (`F11`) — MangoHud / mini-htop style.
//!
//! Renders directly into an off-screen scratch buffer and blits straight to VRAM
//! on top of any active application (shell, blackhole, mandelbulb, pathtrace,
//! fluid, video, browser, explorer) without ever dirtying the app's backbuffer.
//! Screenshots (`F12`) stay 100% clean, and toggling `F11` off restores the
//! exact pixels underneath instantaneously.

use alloc::vec::Vec;
use arns_ui::hud::{HIST_LEN, HUD_W, PerfHudMetrics, compute_hud_height, draw_perf_hud};
use bootloader_api::info::PixelFormat;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;

use crate::drivers::fb::Framebuffer;
use crate::{allocator, font, interrupts, smp};

const HUD_MARGIN: usize = 10;

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEEDS_RESTORE: AtomicBool = AtomicBool::new(false);

struct HudState {
    buf: Vec<u8>,
    buf_h: usize,
    buf_bpp: usize,
    last_x: usize,
    last_y: usize,
    last_w: usize,
    last_h: usize,
    cpu_hist: [u16; HIST_LEN],
    hist_idx: usize,
    last_sample_tick: u64,
    last_frame_tick: u64,
    frame_count_win: u32,
    fps_x10: u32,
    frame_ms_x10: u32,
    last_avg_cpu_pm: u64,
    dirty: bool,
}

impl HudState {
    const fn new() -> Self {
        Self {
            buf: Vec::new(),
            buf_h: 0,
            buf_bpp: 0,
            last_x: 0,
            last_y: 0,
            last_w: 0,
            last_h: 0,
            cpu_hist: [0; HIST_LEN],
            hist_idx: 0,
            last_sample_tick: 0,
            last_frame_tick: 0,
            frame_count_win: 0,
            fps_x10: 0,
            frame_ms_x10: 0,
            last_avg_cpu_pm: 0,
            dirty: true,
        }
    }
}

static STATE: Mutex<HudState> = Mutex::new(HudState::new());

/// Returns true if the live `F11` Performance HUD is currently visible.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// IRQ-safe toggle called when `F11` is pressed.
pub fn toggle() {
    let was = ENABLED.fetch_xor(true, Ordering::SeqCst);
    if was {
        // Turning OFF: schedule a clean backbuffer restore of the HUD rect.
        NEEDS_RESTORE.store(true, Ordering::SeqCst);
    } else {
        // Turning ON: force immediate redraw on next tick / present.
        NEEDS_RESTORE.store(false, Ordering::SeqCst);
        if let Some(mut st) = STATE.try_lock() {
            st.dirty = true;
            st.last_sample_tick = 0;
        }
    }
}

/// Called periodically from `hlt_loop()` (~60 Hz); rate-limited internally to 4 Hz
/// so we never hammer uncached PCIe VRAM or cause scanline tearing.
pub fn tick() {
    if NEEDS_RESTORE.swap(false, Ordering::SeqCst) {
        let rect = STATE.try_lock().map(|st| (st.last_x, st.last_y, st.last_w, st.last_h));
        if let Some((x, y, w, h)) = rect {
            if w > 0 && h > 0 {
                crate::fb::with_fb_no_present(|f| f.present_rect_raw(x, y, w, h));
            }
        }
        return;
    }
    if !is_enabled() {
        return;
    }
    // Check 4 Hz interval BEFORE taking FB lock or touching VRAM
    let now = interrupts::ticks();
    let hz = interrupts::TIMER_HZ.max(1);
    let sample_interval = (hz / 4).max(1);
    let should_draw = STATE
        .try_lock()
        .map(|st| st.dirty || st.last_sample_tick == 0 || now.saturating_sub(st.last_sample_tick) >= sample_interval)
        .unwrap_or(false);
    if !should_draw {
        return;
    }
    crate::fb::with_fb_no_present(|f| {
        refresh_and_blit(f, false);
    });
}

/// Tear-free, single-pass VRAM present compositing `back` + `ArnsHUD`.
/// Returns `true` if it performed the full VRAM copy (so `Framebuffer::present` skips its own copy).
pub fn present_composited(fb: &Framebuffer, back_ptr: *const u8) -> bool {
    if !is_enabled() {
        return false;
    }
    let (vram, fb_w, fb_h, stride, bpp, format) = fb.vram_info();
    if vram.is_null() || fb_w < HUD_W + HUD_MARGIN * 2 || fb_h < 120 || (bpp != 3 && bpp != 4) {
        return false;
    }
    let Some(mut st) = STATE.try_lock() else {
        return false;
    };

    ensure_updated(&mut st, fb_w, fb_h, bpp, format, true);
    let hud_x = st.last_x;
    let hud_y = st.last_y;
    let hud_h = st.last_h;
    let row_stride = stride * bpp;
    let hud_row_bytes = HUD_W * bpp;
    let left_bytes = hud_x * bpp;
    let right_off = (hud_x + HUD_W) * bpp;
    let right_bytes = row_stride.saturating_sub(right_off);

    unsafe {
        // 1. Rows above the HUD (single bulk copy)
        if hud_y > 0 {
            core::ptr::copy_nonoverlapping(back_ptr, vram, hud_y * row_stride);
        }
        // 2. HUD band rows: left back + HUD scratch + right back (each pixel written ONCE -> zero flicker!)
        for py in 0..hud_h {
            let dst_row = (hud_y + py) * row_stride;
            if left_bytes > 0 {
                core::ptr::copy_nonoverlapping(back_ptr.add(dst_row), vram.add(dst_row), left_bytes);
            }
            core::ptr::copy_nonoverlapping(
                st.buf.as_ptr().add(py * hud_row_bytes),
                vram.add(dst_row + left_bytes),
                hud_row_bytes,
            );
            if right_bytes > 0 {
                core::ptr::copy_nonoverlapping(
                    back_ptr.add(dst_row + right_off),
                    vram.add(dst_row + right_off),
                    right_bytes,
                );
            }
        }
        // 3. Rows below the HUD (single bulk copy)
        let after_y = hud_y + hud_h;
        if after_y < fb_h {
            let off = after_y * row_stride;
            let rem = (fb_h - after_y) * row_stride;
            core::ptr::copy_nonoverlapping(back_ptr.add(off), vram.add(off), rem);
        }
    }
    true
}

/// Called from `Framebuffer::present_rect()` right after partial VRAM update.
#[inline]
pub fn on_present_rect(fb: &Framebuffer, x: usize, y: usize, w: usize, h: usize) {
    if !is_enabled() {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    if fb_w < HUD_W + HUD_MARGIN * 2 || fb_h < 120 {
        return;
    }
    let hx = fb_w - HUD_W - HUD_MARGIN;
    let hy = HUD_MARGIN;
    let hh = compute_hud_height(smp::online_cpus());
    // Only re-blit if the updated rect intersects the HUD box.
    if x < hx + HUD_W && x + w > hx && y < hy + hh && y + h > hy {
        refresh_and_blit(fb, false);
    }
}

fn ensure_updated(
    st: &mut HudState,
    fb_w: usize,
    fb_h: usize,
    bpp: usize,
    format: PixelFormat,
    is_frame: bool,
) {
    let now = interrupts::ticks();
    let hz = interrupts::TIMER_HZ.max(1);

    if is_frame {
        st.frame_count_win = st.frame_count_win.saturating_add(1);
        if st.last_frame_tick == 0 {
            st.last_frame_tick = now;
        }
    }

    // Refresh metrics at ~4 Hz (every 250ms) or immediately when dirty
    let sample_interval = (hz / 4).max(1);
    let need_redraw = st.dirty
        || st.last_sample_tick == 0
        || now.saturating_sub(st.last_sample_tick) >= sample_interval;

    let n_cpus = smp::online_cpus().max(1);
    let hud_h = compute_hud_height(n_cpus).min(fb_h.saturating_sub(HUD_MARGIN * 2));
    let hud_x = fb_w - HUD_W - HUD_MARGIN;
    let hud_y = HUD_MARGIN;

    if need_redraw || st.buf_h != hud_h || st.buf_bpp != bpp {
        // Refresh SMP AP load counters even during heavy renders (when hlt_loop isn't running!)
        if now.saturating_sub(st.last_sample_tick) >= sample_interval {
            let tsc = unsafe { core::arch::x86_64::_rdtsc() };
            smp::sample_ap_loads(tsc);

            // Compute FPS / frame ms over the sampling window
            let dt_ticks = now.saturating_sub(st.last_frame_tick);
            if dt_ticks >= sample_interval {
                if st.frame_count_win > 0 {
                    let dt_ms = (dt_ticks * 1000) / hz;
                    if dt_ms > 0 {
                        st.fps_x10 = ((st.frame_count_win as u64 * 10_000) / dt_ms) as u32;
                        st.frame_ms_x10 = ((dt_ms * 10) / st.frame_count_win as u64) as u32;
                    }
                } else {
                    st.fps_x10 = 0;
                    st.frame_ms_x10 = 0;
                }
                st.frame_count_win = 0;
                st.last_frame_tick = now;
            }

            // Average CPU load across all online cores
            let mut sum_pm = 0u64;
            for i in 0..n_cpus {
                sum_pm += smp::cpu_load_permille(i);
            }
            let avg_pm = (sum_pm / n_cpus as u64).min(1000);
            st.last_avg_cpu_pm = avg_pm;
            let idx = st.hist_idx;
            st.cpu_hist[idx] = avg_pm as u16;
            st.hist_idx = (idx + 1) % HIST_LEN;
            st.last_sample_tick = now;
        }

        // Resize scratch buffer if needed
        let need_bytes = HUD_W * hud_h * bpp;
        if st.buf.len() != need_bytes {
            st.buf.resize(need_bytes, 0);
        }
        st.buf_h = hud_h;
        st.buf_bpp = bpp;
        st.last_x = hud_x;
        st.last_y = hud_y;
        st.last_w = HUD_W;
        st.last_h = hud_h;
        st.dirty = false;

        // Render HUD into RAM scratch buffer
        render_hud_buffer(st, fb_w, fb_h, n_cpus, hud_h, bpp, format, now, hz);
    }
}

fn refresh_and_blit(fb: &Framebuffer, is_frame: bool) {
    let (vram, fb_w, fb_h, stride, bpp, format) = fb.vram_info();
    if vram.is_null() || fb_w < HUD_W + HUD_MARGIN * 2 || fb_h < 120 || (bpp != 3 && bpp != 4) {
        return;
    }

    let Some(mut st) = STATE.try_lock() else {
        return;
    };

    ensure_updated(&mut st, fb_w, fb_h, bpp, format, is_frame);
    let hud_x = st.last_x;
    let hud_y = st.last_y;
    let hud_h = st.last_h;

    // Fast scanline blit from RAM scratch buffer straight to VRAM
    let row_bytes = HUD_W * bpp;
    unsafe {
        for py in 0..hud_h {
            let dst_off = ((hud_y + py) * stride + hud_x) * bpp;
            let src_off = py * row_bytes;
            core::ptr::copy_nonoverlapping(
                st.buf.as_ptr().add(src_off),
                vram.add(dst_off),
                row_bytes,
            );
        }
    }
}

struct Scratch<'a> {
    buf: &'a mut [u8],
    w: usize,
    h: usize,
    bpp: usize,
    is_rgb: bool,
}

impl<'a> Scratch<'a> {
    #[inline]
    fn put(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x >= self.w || y >= self.h {
            return;
        }
        let off = (y * self.w + x) * self.bpp;
        if self.is_rgb {
            self.buf[off] = r;
            self.buf[off + 1] = g;
            self.buf[off + 2] = b;
        } else {
            self.buf[off] = b;
            self.buf[off + 1] = g;
            self.buf[off + 2] = r;
        }
        if self.bpp == 4 {
            self.buf[off + 3] = 0;
        }
    }
}

impl arns_ui::Canvas for Scratch<'_> {
    #[inline]
    fn width(&self) -> usize {
        self.w
    }
    #[inline]
    fn height(&self) -> usize {
        self.h
    }
    #[inline]
    fn get_pixel(&self, x: usize, y: usize) -> Option<(u8, u8, u8)> {
        if x >= self.w || y >= self.h {
            return None;
        }
        let off = (y * self.w + x) * self.bpp;
        if self.is_rgb {
            Some((self.buf[off], self.buf[off + 1], self.buf[off + 2]))
        } else {
            Some((self.buf[off + 2], self.buf[off + 1], self.buf[off]))
        }
    }
    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        self.put(x, y, r, g, b);
    }
    #[inline]
    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        for py in y..y1 {
            for px in x..x1 {
                self.put(px, py, r, g, b);
            }
        }
    }
    #[inline]
    fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, r, g, b);
        self.fill_rect(x, y + h - 1, w, 1, r, g, b);
        self.fill_rect(x, y, 1, h, r, g, b);
        self.fill_rect(x + w - 1, y, 1, h, r, g, b);
    }
    #[inline]
    fn draw_text(&mut self, mut x: usize, y: usize, s: &str, r: u8, g: u8, b: u8) {
        for &byte in s.as_bytes() {
            let glyph = font::get_glyph(byte as char);
            for gy in 0..8usize {
                let bits = glyph[gy];
                if bits == 0 {
                    continue;
                }
                for gx in 0..8usize {
                    if (bits & (1 << gx)) != 0 {
                        self.put(x + gx, y + gy, r, g, b);
                    }
                }
            }
            x += 8;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_hud_buffer(
    st: &mut HudState,
    fb_w: usize,
    fb_h: usize,
    n_cpus: usize,
    hud_h: usize,
    bpp: usize,
    format: PixelFormat,
    now: u64,
    hz: u64,
) {
    let mut core_pct = [0u8; 32];
    for ci in 0..n_cpus.min(32) {
        core_pct[ci] = ((smp::cpu_load_permille(ci) / 10).min(100)) as u8;
    }
    let (heap_used, _, heap_total) = allocator::stats();
    let metrics = PerfHudMetrics {
        fb_w,
        fb_h,
        n_cpus,
        fps_x10: st.fps_x10 as u64,
        frame_ms_x10: st.frame_ms_x10 as u64,
        uptime_secs: now / hz,
        avg_cpu_pm: st.last_avg_cpu_pm,
        core_pct,
        cpu_hist: st.cpu_hist,
        hist_idx: st.hist_idx,
        heap_used,
        heap_total,
        phys_ram: allocator::phys_ram_bytes() as usize,
    };

    let mut sc = Scratch {
        buf: &mut st.buf,
        w: HUD_W,
        h: hud_h,
        bpp,
        is_rgb: matches!(format, PixelFormat::Rgb),
    };
    draw_perf_hud(&mut sc, &metrics);
}
