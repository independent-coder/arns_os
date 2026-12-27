//! **ArnsUI** — Shared `#![no_std]` HD GUI Widget Toolkit for ArnsOS.
//!
//! Provides a unified `Canvas` trait, `Theme` palette (Tokyo Night & Light),
//! `Splitter` (resizable split panels), `Button`, `ProgressBar`, `Panel`,
//! `TopBar` / `StatusBar`, crisp outlined `Cursor`, and UTF-8 safe `trunc_str`.

#![no_std]

extern crate alloc;

pub mod gdi;
pub mod hud;
pub mod image;
pub mod video;
pub mod window;

pub use gdi::Rop;
pub use hud::{PerfHudMetrics, draw_perf_hud};
pub use image::{ImageFit, ImageView};
pub use video::{VideoTransportState, VideoViewport};
pub use window::{SubCanvas, draw_desktop_wallpaper, draw_snap_preview, draw_window_frame};

pub type Rgb = (u8, u8, u8);

/// Minimal drawing surface trait implemented by the kernel `Framebuffer`.
pub trait Canvas {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn get_pixel(&self, x: usize, y: usize) -> Option<Rgb>;
    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8);
    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8);
    fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8);
    fn draw_text(&mut self, x: usize, y: usize, s: &str, r: u8, g: u8, b: u8);
}

/// Centralized OS UI theme palette.
#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Rgb,
    pub panel: Rgb,
    pub panel_alt: Rgb,
    pub header: Rgb,
    pub bar: Rgb,
    pub border: Rgb,
    pub border_focus: Rgb,
    pub selection: Rgb,
    pub accent: Rgb,
    pub success: Rgb,
    pub warn: Rgb,
    pub err: Rgb,
    pub text: Rgb,
    pub text_dim: Rgb,
}

pub const TOKYO_NIGHT: Theme = Theme {
    bg: (16, 18, 28),
    panel: (20, 23, 36),
    panel_alt: (22, 26, 40),
    header: (28, 33, 52),
    bar: (24, 28, 44),
    border: (48, 56, 84),
    border_focus: (88, 166, 255),
    selection: (42, 54, 86),
    accent: (122, 162, 247),
    success: (158, 206, 106),
    warn: (224, 175, 104),
    err: (247, 118, 142),
    text: (218, 224, 244),
    text_dim: (148, 160, 192),
};

/// UTF-8 safe string truncation by character count (never panics on multibyte chars!).
#[inline]
pub fn trunc_str(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

/// Draw a standard top application bar with left title and optional right badge.
pub fn draw_top_bar<C: Canvas>(
    c: &mut C,
    h: usize,
    title: &str,
    right_badge: Option<&str>,
    theme: &Theme,
) {
    let w = c.width();
    c.fill_rect(0, 0, w, h, theme.bar.0, theme.bar.1, theme.bar.2);
    c.fill_rect(0, h.saturating_sub(1), w, 1, theme.border.0, theme.border.1, theme.border.2);
    let ty = h.saturating_sub(8) / 2;
    let max_t = w.saturating_sub(20) / 8;
    c.draw_text(10, ty, trunc_str(title, max_t), theme.accent.0, theme.accent.1, theme.accent.2);
    if let Some(badge) = right_badge {
        let bx = w.saturating_sub(badge.len() * 8 + 12);
        c.draw_text(bx, ty, badge, theme.success.0, theme.success.1, theme.success.2);
    }
}

/// Draw a standard bottom status bar.
pub fn draw_status_bar<C: Canvas>(c: &mut C, h: usize, msg: &str, theme: &Theme) {
    let w = c.width();
    let y = c.height().saturating_sub(h);
    c.fill_rect(0, y, w, h, theme.bar.0, theme.bar.1, theme.bar.2);
    c.fill_rect(0, y, w, 1, theme.border.0, theme.border.1, theme.border.2);
    let ty = y + h.saturating_sub(8) / 2;
    let max_c = w.saturating_sub(20) / 8;
    c.draw_text(10, ty, trunc_str(msg, max_c), theme.text.0, theme.text.1, theme.text.2);
}

/// Draw a framed panel with optional header strip (`header_h > 0`).
pub fn draw_panel<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    header_h: usize,
    focused: bool,
    theme: &Theme,
) {
    if w < 4 || h < 4 {
        return;
    }
    c.fill_rect(x, y, w, h, theme.panel.0, theme.panel.1, theme.panel.2);
    let b = if focused { theme.border_focus } else { theme.border };
    c.draw_rect_outline(x, y, w, h, b.0, b.1, b.2);
    if header_h > 0 && h > header_h + 2 {
        c.fill_rect(x + 1, y + 1, w.saturating_sub(2), header_h, theme.header.0, theme.header.1, theme.header.2);
    }
}

/// Draw a sleek framed progress / usage bar (`pct` in `0..=100`).
pub fn draw_progress_bar<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    pct: usize,
    fill_color: Rgb,
    theme: &Theme,
) {
    if w < 4 || h < 2 {
        return;
    }
    c.fill_rect(x, y, w, h, theme.bg.0, theme.bg.1, theme.bg.2);
    let fill_w = (pct.min(100) * w) / 100;
    if fill_w > 0 {
        c.fill_rect(x, y, fill_w, h, fill_color.0, fill_color.1, fill_color.2);
    }
}

/// Simple clickable rectangular button widget.
#[derive(Clone, Copy)]
pub struct Button {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Button {
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub fn hit(&self, mx: i32, my: i32) -> bool {
        mx >= self.x as i32
            && mx < (self.x + self.w) as i32
            && my >= self.y as i32
            && my < (self.y + self.h) as i32
    }

    pub fn draw<C: Canvas>(&self, c: &mut C, label: &str, hovered: bool, bg: Rgb, theme: &Theme) {
        let col = if hovered {
            (bg.0.saturating_add(18), bg.1.saturating_add(22), bg.2.saturating_add(30))
        } else {
            bg
        };
        gdi::fill_rounded_rect(c, self.x, self.y, self.w, self.h, 4, col);
        let bc = if hovered { theme.accent } else { theme.border };
        gdi::draw_rounded_rect_outline(c, self.x, self.y, self.w, self.h, 4, bc);
        let tx = self.x + self.w.saturating_sub(label.len() * 8) / 2;
        let ty = self.y + self.h.saturating_sub(8) / 2;
        c.draw_text(tx, ty, label, theme.text.0, theme.text.1, theme.text.2);
    }
}

/// Draw a crisp outlined arrow cursor (readable over both dark and bright pixels).
pub fn draw_cursor<C: Canvas>(c: &mut C, mx: i32, my: i32) {
    const ARROW: [&str; 12] = [
        "X........",
        "XX.......",
        "X#X......",
        "X##X.....",
        "X###X....",
        "X####X...",
        "X#####X..",
        "X######X.",
        "X#######X",
        "X###XXXXX",
        "X##X.....",
        "XX.......",
    ];
    for (dy, row) in ARROW.iter().enumerate() {
        for (dx, ch) in row.bytes().enumerate() {
            let px = mx + dx as i32;
            let py = my + dy as i32;
            if px < 0 || py < 0 {
                continue;
            }
            match ch {
                b'X' => c.put_pixel(px as usize, py as usize, 10, 12, 18),
                b'#' => c.put_pixel(px as usize, py as usize, 250, 252, 255),
                _ => {}
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SplitAxis {
    /// Vertical divider separating Left & Right panes (drags horizontally along X).
    Vertical,
    /// Horizontal divider separating Top & Bottom panes (drags vertically along Y).
    Horizontal,
}

/// Draggable resizable split-panel sash with hover glow, grip dots, and double-click reset.
#[derive(Clone, Copy)]
pub struct Splitter {
    pub axis: SplitAxis,
    pub ratio_permille: usize,
    pub default_permille: usize,
    pub min_permille: usize,
    pub max_permille: usize,
    pub dragging: bool,
    pub hovered: bool,
    last_click_tick: u64,
}

impl Splitter {
    pub const fn new(
        axis: SplitAxis,
        default_permille: usize,
        min_permille: usize,
        max_permille: usize,
    ) -> Self {
        Self {
            axis,
            ratio_permille: default_permille,
            default_permille,
            min_permille,
            max_permille,
            dragging: false,
            hovered: false,
            last_click_tick: 0,
        }
    }

    #[inline]
    pub fn pos(&self, start: usize, span: usize) -> usize {
        start + (span.saturating_mul(self.ratio_permille)) / 1000
    }

    #[inline]
    pub fn is_captured(&self) -> bool {
        self.dragging || self.hovered
    }

    /// Update mouse hover / drag / double-click-reset state.
    /// Pass `now_tick` and `dbl_click_ticks` (e.g. `TIMER_HZ / 3`) from the OS timer.
    /// Returns `(visual_changed, ratio_changed)`.
    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        mx: i32,
        my: i32,
        left: bool,
        prev_left: bool,
        start: usize,
        span: usize,
        cross_start: usize,
        cross_end: usize,
        now_tick: u64,
        dbl_click_ticks: u64,
    ) -> (bool, bool) {
        if span < 32 {
            self.dragging = false;
            self.hovered = false;
            return (false, false);
        }

        let sash_pos = self.pos(start, span) as i32;
        let (prim, cross) = match self.axis {
            SplitAxis::Vertical => (mx, my),
            SplitAxis::Horizontal => (my, mx),
        };

        let in_hit = (prim - sash_pos).abs() <= 5
            && cross >= (cross_start as i32)
            && cross <= (cross_end as i32);

        let prev_hov = self.hovered;
        let prev_ratio = self.ratio_permille;
        let clicked = left && !prev_left;

        if clicked && in_hit {
            if self.last_click_tick > 0 && now_tick.wrapping_sub(self.last_click_tick) <= dbl_click_ticks {
                self.ratio_permille = self.default_permille;
                self.dragging = false;
                self.last_click_tick = 0;
            } else {
                self.dragging = true;
                self.last_click_tick = now_tick;
            }
        } else if !left {
            self.dragging = false;
        }

        if self.dragging {
            let rel = (prim - start as i32).clamp(0, span as i32) as usize;
            let next_pm = ((rel * 1000) / span.max(1)).clamp(self.min_permille, self.max_permille);
            self.ratio_permille = next_pm;
        }

        self.hovered = in_hit || self.dragging;
        let ratio_changed = self.ratio_permille != prev_ratio;
        let visual_changed = ratio_changed || self.hovered != prev_hov;
        (visual_changed, ratio_changed)
    }

    pub fn draw<C: Canvas>(
        &self,
        c: &mut C,
        start: usize,
        span: usize,
        cross_start: usize,
        cross_end: usize,
    ) {
        if cross_end <= cross_start + 4 {
            return;
        }
        let p = self.pos(start, span);
        let (sr, sg, sb) = if self.dragging {
            (158, 206, 106)
        } else if self.hovered {
            (122, 162, 247)
        } else {
            (48, 56, 84)
        };
        let (dr, dg, db) = if self.dragging || self.hovered {
            (245, 248, 255)
        } else {
            (110, 124, 162)
        };

        let clen = cross_end - cross_start;
        let mid = cross_start + clen / 2;

        match self.axis {
            SplitAxis::Vertical => {
                let x = p.saturating_sub(2);
                c.fill_rect(x, cross_start, 4, clen, sr, sg, sb);
                for off in [-8isize, 0, 8] {
                    let gy = (mid as isize + off).max(cross_start as isize) as usize;
                    if gy + 2 <= cross_end {
                        c.fill_rect(x + 1, gy, 2, 2, dr, dg, db);
                    }
                }
            }
            SplitAxis::Horizontal => {
                let y = p.saturating_sub(2);
                c.fill_rect(cross_start, y, clen, 4, sr, sg, sb);
                for off in [-8isize, 0, 8] {
                    let gx = (mid as isize + off).max(cross_start as isize) as usize;
                    if gx + 2 <= cross_end {
                        c.fill_rect(gx, y + 1, 2, 2, dr, dg, db);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    struct MemCanvas {
        w: usize,
        h: usize,
        px: Vec<Rgb>,
    }

    impl MemCanvas {
        fn new(w: usize, h: usize) -> Self {
            Self { w, h, px: vec![(0, 0, 0); w * h] }
        }
    }

    impl Canvas for MemCanvas {
        fn width(&self) -> usize { self.w }
        fn height(&self) -> usize { self.h }
        fn get_pixel(&self, x: usize, y: usize) -> Option<Rgb> {
            if x < self.w && y < self.h { Some(self.px[y * self.w + x]) } else { None }
        }
        fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
            if x < self.w && y < self.h { self.px[y * self.w + x] = (r, g, b); }
        }
        fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
            for py in y..(y + h).min(self.h) {
                for px in x..(x + w).min(self.w) {
                    self.px[py * self.w + px] = (r, g, b);
                }
            }
        }
        fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
            if w == 0 || h == 0 { return; }
            self.fill_rect(x, y, w, 1, r, g, b);
            self.fill_rect(x, y + h - 1, w, 1, r, g, b);
            self.fill_rect(x, y, 1, h, r, g, b);
            self.fill_rect(x + w - 1, y, 1, h, r, g, b);
        }
        fn draw_text(&mut self, _x: usize, _y: usize, _s: &str, _r: u8, _g: u8, _b: u8) {}
    }

    #[test]
    fn blend_rgb_matches_exact_div_255() {
        for alpha in [0u8, 1, 64, 127, 128, 200, 254, 255] {
            for bg in [0u8, 37, 128, 255] {
                for fg in [0u8, 91, 180, 255] {
                    let got = gdi::blend_rgb((bg, bg, bg), (fg, fg, fg), alpha).0;
                    let a = alpha as u16;
                    let ia = 255 - a;
                    let exact = ((fg as u16 * a + bg as u16 * ia + 127) / 255) as u8;
                    assert!((got as i16 - exact as i16).abs() <= 1);
                }
            }
        }
        assert_eq!(gdi::blend_rgb((10, 20, 30), (200, 150, 100), 0), (10, 20, 30));
        assert_eq!(gdi::blend_rgb((10, 20, 30), (200, 150, 100), 255), (200, 150, 100));
    }

    #[test]
    fn draw_rgb24_nearest_and_bilinear_clip_safely() {
        let mut c = MemCanvas::new(16, 16);
        let src = vec![200u8, 100, 50, 200, 100, 50, 200, 100, 50, 200, 100, 50];
        ImageView::draw_rgb24(&mut c, 2, 2, 8, 8, 2, 2, &src, ImageFit::Stretch, false);
        assert_eq!(c.get_pixel(5, 5), Some((200, 100, 50)));
        ImageView::draw_rgb24(&mut c, 2, 2, 8, 8, 2, 2, &src, ImageFit::Stretch, true);
        assert_eq!(c.get_pixel(5, 5), Some((200, 100, 50)));
    }

    #[test]
    fn window_frame_draws_shadow_only_outside_body() {
        let mut c = MemCanvas::new(120, 100);
        c.fill_rect(0, 0, 120, 100, 100, 100, 100);
        draw_window_frame(&mut c, 10, 10, 60, 50, 20, "Test", true, &TOKYO_NIGHT);
        // Inside body matches panel color
        assert_eq!(c.get_pixel(20, 40), Some(TOKYO_NIGHT.panel));
        // Shadow strip to the right is darkened vs background (100, 100, 100)
        let sh = c.get_pixel(72, 30).unwrap();
        assert!(sh.0 < 100 && sh.1 < 100 && sh.2 < 100);
        // Pixel far away is untouched
        assert_eq!(c.get_pixel(115, 95), Some((100, 100, 100)));
    }
}
