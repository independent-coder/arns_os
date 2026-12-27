//! **ArnsUI GDI** — 2D Graphics Device Interface primitives (`#![no_std]`).
//!
//! Provides Bresenham lines, midpoint circles, rounded rectangles, vertical/horizontal
//! gradients, true per-pixel alpha blending (`fill_rect_alpha`), and ROP blitting.

use crate::{Canvas, Rgb};

/// Raster Operation modes for 2D blitting (classic GDI ROPs).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rop {
    SrcCopy,
    Xor,
    And,
    Or,
    Invert,
}

/// Linearly blend `fg` over `bg` using `alpha` (`0` = fully transparent, `255` = opaque).
#[inline]
pub fn blend_rgb(bg: Rgb, fg: Rgb, alpha: u8) -> Rgb {
    let a = alpha as u16;
    let ia = 255 - a;
    let r = fg.0 as u16 * a + bg.0 as u16 * ia + 128;
    let g = fg.1 as u16 * a + bg.1 as u16 * ia + 128;
    let b = fg.2 as u16 * a + bg.2 as u16 * ia + 128;
    (
        ((r + (r >> 8)) >> 8) as u8,
        ((g + (g >> 8)) >> 8) as u8,
        ((b + (b >> 8)) >> 8) as u8,
    )
}

/// Draw a 1px Bresenham line from `(x0, y0)` to `(x1, y1)`.
pub fn draw_line<C: Canvas>(
    c: &mut C,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    color: Rgb,
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let cw = c.width() as i32;
    let ch = c.height() as i32;

    loop {
        if x0 >= 0 && y0 >= 0 && x0 < cw && y0 < ch {
            c.put_pixel(x0 as usize, y0 as usize, color.0, color.1, color.2);
        }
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

/// Draw a 1px circle outline using the midpoint circle algorithm.
pub fn draw_circle<C: Canvas>(c: &mut C, cx: i32, cy: i32, radius: i32, color: Rgb) {
    if radius <= 0 {
        return;
    }
    let cw = c.width() as i32;
    let ch = c.height() as i32;
    let mut plot = |px: i32, py: i32| {
        if px >= 0 && py >= 0 && px < cw && py < ch {
            c.put_pixel(px as usize, py as usize, color.0, color.1, color.2);
        }
    };
    let mut x = radius;
    let mut y = 0i32;
    let mut err = 1 - x;
    while x >= y {
        plot(cx + x, cy + y);
        plot(cx + y, cy + x);
        plot(cx - y, cy + x);
        plot(cx - x, cy + y);
        plot(cx - x, cy - y);
        plot(cx - y, cy - x);
        plot(cx + y, cy - x);
        plot(cx + x, cy - y);
        y += 1;
        if err < 0 {
            err += 2 * y + 1;
        } else {
            x -= 1;
            err += 2 * (y - x) + 1;
        }
    }
}

/// Fill a solid circle using horizontal scanlines.
pub fn fill_circle<C: Canvas>(c: &mut C, cx: i32, cy: i32, radius: i32, color: Rgb) {
    if radius <= 0 {
        return;
    }
    let cw = c.width() as i32;
    let ch = c.height() as i32;
    let r2 = radius * radius;
    for dy in -radius..=radius {
        let py = cy + dy;
        if py < 0 || py >= ch {
            continue;
        }
        let rem = r2 - dy * dy;
        // Integer sqrt
        let mut dx = 0i32;
        while (dx + 1) * (dx + 1) <= rem {
            dx += 1;
        }
        let x0 = (cx - dx).clamp(0, cw);
        let x1 = (cx + dx + 1).clamp(0, cw);
        if x1 > x0 {
            c.fill_rect(x0 as usize, py as usize, (x1 - x0) as usize, 1, color.0, color.1, color.2);
        }
    }
}

/// Fill a rectangle with rounded corners (`radius` clamped to `min(w, h) / 2`).
pub fn fill_rounded_rect<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    color: Rgb,
) {
    if w == 0 || h == 0 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2);
    if r <= 1 {
        c.fill_rect(x, y, w, h, color.0, color.1, color.2);
        return;
    }
    // Center solid band
    if h > 2 * r {
        c.fill_rect(x, y + r, w, h - 2 * r, color.0, color.1, color.2);
    }
    // Top and bottom rounded caps
    let r2 = (r * r) as i32;
    for dy in 0..r {
        let yd = (r - 1 - dy) as i32;
        let rem = (r2 - yd * yd).max(0);
        let mut dx = 0i32;
        while (dx + 1) * (dx + 1) <= rem {
            dx += 1;
        }
        let inset = r.saturating_sub(dx as usize + 1);
        let span = w.saturating_sub(inset * 2);
        if span > 0 {
            c.fill_rect(x + inset, y + dy, span, 1, color.0, color.1, color.2);
            c.fill_rect(x + inset, y + h - 1 - dy, span, 1, color.0, color.1, color.2);
        }
    }
}

/// Draw a 1px rounded rectangle outline.
pub fn draw_rounded_rect_outline<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    color: Rgb,
) {
    if w < 2 || h < 2 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2);
    if r <= 1 {
        c.draw_rect_outline(x, y, w, h, color.0, color.1, color.2);
        return;
    }
    // Straight edges
    if w > 2 * r {
        c.fill_rect(x + r, y, w - 2 * r, 1, color.0, color.1, color.2);
        c.fill_rect(x + r, y + h - 1, w - 2 * r, 1, color.0, color.1, color.2);
    }
    if h > 2 * r {
        c.fill_rect(x, y + r, 1, h - 2 * r, color.0, color.1, color.2);
        c.fill_rect(x + w - 1, y + r, 1, h - 2 * r, color.0, color.1, color.2);
    }
    // 4 corner arcs
    let r2 = (r * r) as i32;
    for dy in 0..r {
        let yd = (r - 1 - dy) as i32;
        let rem = (r2 - yd * yd).max(0);
        let mut dx = 0i32;
        while (dx + 1) * (dx + 1) <= rem {
            dx += 1;
        }
        let inset = r.saturating_sub(dx as usize + 1);
        let lx = x + inset;
        let rx = x + w - 1 - inset;
        let ty = y + dy;
        let by = y + h - 1 - dy;
        c.put_pixel(lx, ty, color.0, color.1, color.2);
        c.put_pixel(rx, ty, color.0, color.1, color.2);
        c.put_pixel(lx, by, color.0, color.1, color.2);
        c.put_pixel(rx, by, color.0, color.1, color.2);
    }
}

/// Fill a rectangle with a smooth vertical gradient from `top` to `bottom`.
pub fn fill_gradient_v<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    top: Rgb,
    bottom: Rgb,
) {
    if w == 0 || h == 0 {
        return;
    }
    let denom = h.saturating_sub(1).max(1) as i32;
    for dy in 0..h {
        let t = dy as i32;
        let r = (top.0 as i32 + ((bottom.0 as i32 - top.0 as i32) * t) / denom) as u8;
        let g = (top.1 as i32 + ((bottom.1 as i32 - top.1 as i32) * t) / denom) as u8;
        let b = (top.2 as i32 + ((bottom.2 as i32 - top.2 as i32) * t) / denom) as u8;
        c.fill_rect(x, y + dy, w, 1, r, g, b);
    }
}

/// Fill a rectangle with true per-pixel alpha blending over the existing canvas contents!
pub fn fill_rect_alpha<C: Canvas>(
    c: &mut C,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    color: Rgb,
    alpha: u8,
) {
    if alpha == 0 || w == 0 || h == 0 {
        return;
    }
    if alpha == 255 {
        c.fill_rect(x, y, w, h, color.0, color.1, color.2);
        return;
    }
    let x1 = (x + w).min(c.width());
    let y1 = (y + h).min(c.height());
    for py in y..y1 {
        for px in x..x1 {
            if let Some(bg) = c.get_pixel(px, py) {
                let (r, g, b) = blend_rgb(bg, color, alpha);
                c.put_pixel(px, py, r, g, b);
            }
        }
    }
}

/// Blit an RGB24 buffer onto the canvas using a classic GDI Raster Operation (`Rop`).
#[allow(clippy::too_many_arguments)]
pub fn blit_rop<C: Canvas>(
    c: &mut C,
    dst_x: usize,
    dst_y: usize,
    src_w: usize,
    src_h: usize,
    rgb24: &[u8],
    rop: Rop,
) {
    if rgb24.len() < src_w.saturating_mul(src_h).saturating_mul(3) {
        return;
    }
    let cw = c.width();
    let ch = c.height();
    for sy in 0..src_h {
        let py = dst_y + sy;
        if py >= ch {
            break;
        }
        for sx in 0..src_w {
            let px = dst_x + sx;
            if px >= cw {
                break;
            }
            let off = (sy * src_w + sx) * 3;
            let s = (rgb24[off], rgb24[off + 1], rgb24[off + 2]);
            let out = match rop {
                Rop::SrcCopy => s,
                Rop::Invert => (255 - s.0, 255 - s.1, 255 - s.2),
                Rop::Xor => {
                    let d = c.get_pixel(px, py).unwrap_or((0, 0, 0));
                    (d.0 ^ s.0, d.1 ^ s.1, d.2 ^ s.2)
                }
                Rop::And => {
                    let d = c.get_pixel(px, py).unwrap_or((0, 0, 0));
                    (d.0 & s.0, d.1 & s.1, d.2 & s.2)
                }
                Rop::Or => {
                    let d = c.get_pixel(px, py).unwrap_or((0, 0, 0));
                    (d.0 | s.0, d.1 | s.1, d.2 | s.2)
                }
            };
            c.put_pixel(px, py, out.0, out.1, out.2);
        }
    }
}
