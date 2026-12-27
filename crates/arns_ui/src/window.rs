//! Windowing primitives for `arns_ui`:
//! - [`SubCanvas`]: clipped sub-rectangle `Canvas` so any widget renders safely inside a window
//! - [`draw_window_frame`]: modern Tokyo Night window chrome with soft alpha drop shadows,
//!   gradient title bar, traffic-light control circles, and resize grip
//! - [`draw_desktop_wallpaper`]: 3 selectable HD gradient wallpapers with subtle cyber dot grid
//! - [`draw_snap_preview`]: translucent cyan window-snapping ghost overlay

use crate::{Canvas, Rgb, Theme, gdi, trunc_str};

/// Clipped sub-region `Canvas` translating `(0..w, 0..h)` into `(ox..ox+w, oy..oy+h)`.
pub struct SubCanvas<'a, C: Canvas> {
    inner: &'a mut C,
    ox: usize,
    oy: usize,
    w: usize,
    h: usize,
}

impl<'a, C: Canvas> SubCanvas<'a, C> {
    #[inline]
    pub fn new(inner: &'a mut C, x: usize, y: usize, w: usize, h: usize) -> Self {
        let cw = inner.width();
        let ch = inner.height();
        let ox = x.min(cw);
        let oy = y.min(ch);
        let w = w.min(cw.saturating_sub(ox));
        let h = h.min(ch.saturating_sub(oy));
        Self { inner, ox, oy, w, h }
    }
}

impl<C: Canvas> Canvas for SubCanvas<'_, C> {
    #[inline]
    fn width(&self) -> usize {
        self.w
    }
    #[inline]
    fn height(&self) -> usize {
        self.h
    }
    #[inline]
    fn get_pixel(&self, x: usize, y: usize) -> Option<Rgb> {
        if x >= self.w || y >= self.h {
            return None;
        }
        self.inner.get_pixel(self.ox + x, self.oy + y)
    }
    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x < self.w && y < self.h {
            self.inner.put_pixel(self.ox + x, self.oy + y, r, g, b);
        }
    }
    #[inline]
    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        if x >= self.w || y >= self.h {
            return;
        }
        let cw = w.min(self.w - x);
        let ch = h.min(self.h - y);
        if cw > 0 && ch > 0 {
            self.inner.fill_rect(self.ox + x, self.oy + y, cw, ch, r, g, b);
        }
    }
    #[inline]
    fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, r, g, b);
        if h > 1 {
            self.fill_rect(x, y + h - 1, w, 1, r, g, b);
        }
        self.fill_rect(x, y, 1, h, r, g, b);
        if w > 1 {
            self.fill_rect(x + w - 1, y, 1, h, r, g, b);
        }
    }
    #[inline]
    fn draw_text(&mut self, x: usize, y: usize, s: &str, r: u8, g: u8, b: u8) {
        if x >= self.w || y + 8 > self.h {
            return;
        }
        let max_c = (self.w - x) / 8;
        if max_c > 0 {
            self.inner.draw_text(self.ox + x, self.oy + y, trunc_str(s, max_c), r, g, b);
        }
    }
}

/// Draw one of 3 built-in HD gradient wallpapers with subtle cyber dot grid.
pub fn draw_desktop_wallpaper<C: Canvas>(
    c: &mut C,
    top_h: usize,
    bot_h: usize,
    preset: u8,
) {
    let w = c.width();
    let h = c.height();
    let desk_h = h.saturating_sub(top_h + bot_h);
    if w == 0 || desk_h == 0 {
        return;
    }
    let (top_col, bot_col, dot_col) = match preset % 3 {
        1 => ((12, 10, 28), (36, 18, 56), (62, 42, 92)),     // Deep Space Nebula
        2 => ((8, 22, 22), (16, 48, 42), (38, 86, 78)),      // Cyber Emerald
        _ => ((11, 15, 28), (24, 34, 62), (44, 60, 96)),     // Tokyo Night Aurora
    };
    gdi::fill_gradient_v(c, 0, top_h, w, desk_h, top_col, bot_col);
    for gy in (top_h + 24..h.saturating_sub(bot_h)).step_by(32) {
        for gx in (24..w).step_by(32) {
            c.put_pixel(gx, gy, dot_col.0, dot_col.1, dot_col.2);
        }
    }
}

/// Draw modern ArnsWM 3.0 window chrome (soft alpha shadow, gradient titlebar, control dots, resize grip).
pub fn draw_window_frame<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title_h: usize,
    title: &str,
    focused: bool,
    theme: &Theme,
) {
    if w < 48 || h < title_h + 8 {
        return;
    }
    // 2-layer translucent soft drop shadow (only visible right & bottom strips, avoiding full-window overdraw)
    gdi::fill_rect_alpha(c, x + w, y + 6, 8, h.saturating_sub(6), (4, 6, 12), 90);
    gdi::fill_rect_alpha(c, x + 4, y + h, w + 4, 10, (4, 6, 12), 90);
    gdi::fill_rect_alpha(c, x + w, y + 3, 4, h.saturating_sub(3), (4, 6, 12), 110);
    gdi::fill_rect_alpha(c, x + 2, y + h, w + 2, 5, (4, 6, 12), 110);

    // Body
    c.fill_rect(x, y, w, h, theme.panel.0, theme.panel.1, theme.panel.2);

    // Titlebar gradient
    if focused {
        gdi::fill_gradient_v(c, x + 1, y + 1, w - 2, title_h - 1, (34, 58, 104), (24, 38, 72));
    } else {
        gdi::fill_gradient_v(c, x + 1, y + 1, w - 2, title_h - 1, (30, 34, 52), (24, 28, 44));
    }
    c.fill_rect(
        x + 1,
        y + title_h,
        w - 2,
        1,
        if focused { theme.border_focus.0 } else { theme.border.0 },
        if focused { theme.border_focus.1 } else { theme.border.1 },
        if focused { theme.border_focus.2 } else { theme.border.2 },
    );

    // Outer frame border
    let b = if focused { theme.border_focus } else { theme.border };
    c.draw_rect_outline(x, y, w, h, b.0, b.1, b.2);

    // Title text (clipped before buttons)
    let max_t = w.saturating_sub(76) / 8;
    let tc = if focused { (245, 248, 255) } else { theme.text_dim };
    c.draw_text(x + 10, y + (title_h.saturating_sub(8)) / 2, trunc_str(title, max_t), tc.0, tc.1, tc.2);

    // Control buttons: Minimize [_], Maximize [+], Close [X] (matches WM hit rects)
    let cy = (y + title_h / 2) as i32;
    gdi::fill_circle(c, (x + w - 50) as i32, cy, 6, theme.warn);
    gdi::fill_circle(c, (x + w - 31) as i32, cy, 6, theme.success);
    gdi::fill_circle(c, (x + w - 12) as i32, cy, 6, theme.err);

    // Resize grip dots in bottom-right corner
    let gc = if focused { theme.accent } else { theme.text_dim };
    for d in 0..3 {
        c.put_pixel(x + w - 4 - d * 3, y + h - 4, gc.0, gc.1, gc.2);
        c.put_pixel(x + w - 4, y + h - 4 - d * 3, gc.0, gc.1, gc.2);
    }
}

/// Draw a translucent cyan window-snapping preview rectangle while dragging near a screen edge.
pub fn draw_snap_preview<C: Canvas>(c: &mut C, x: usize, y: usize, w: usize, h: usize, theme: &Theme) {
    if w < 16 || h < 16 {
        return;
    }
    gdi::fill_rect_alpha(c, x, y, w, h, theme.border_focus, 52);
    c.draw_rect_outline(x, y, w, h, theme.accent.0, theme.accent.1, theme.accent.2);
}
