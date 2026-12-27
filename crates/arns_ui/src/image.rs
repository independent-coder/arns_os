//! **ArnsUI ImageView** — Reusable HD image widget (`#![no_std]`).
//!
//! Supports `RGB24` and `RGBA32` (alpha-composited) images with `Contain` (letterbox),
//! `Cover` (center-crop), and `Stretch` fit modes, optional bilinear interpolation,
//! transparency checkerboard backdrop, and framed thumbnail cards.

use crate::gdi::blend_rgb;
use crate::{Canvas, Theme, trunc_str};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ImageFit {
    /// Preserve aspect ratio and fit completely inside the target rectangle (centered).
    Contain,
    /// Preserve aspect ratio and fill the entire target rectangle (center-cropped).
    Cover,
    /// Stretch to fill the exact target rectangle.
    Stretch,
}

pub struct ImageView;

impl ImageView {
    /// Compute destination `(x, y, w, h)` and source crop `(sx0, sy0, sw, sh)` for `fit`.
    fn compute_rects(
        dst_x: usize,
        dst_y: usize,
        dst_w: usize,
        dst_h: usize,
        src_w: usize,
        src_h: usize,
        fit: ImageFit,
    ) -> (usize, usize, usize, usize, usize, usize, usize, usize) {
        match fit {
            ImageFit::Stretch => (dst_x, dst_y, dst_w, dst_h, 0, 0, src_w, src_h),
            ImageFit::Contain => {
                // Compare src_w / src_h vs dst_w / dst_h without floats
                let (rw, rh) = if (src_w as u64) * (dst_h as u64) >= (dst_w as u64) * (src_h as u64) {
                    let w = dst_w;
                    let h = ((dst_w as u64 * src_h as u64) / src_w.max(1) as u64).max(1) as usize;
                    (w, h.min(dst_h))
                } else {
                    let h = dst_h;
                    let w = ((dst_h as u64 * src_w as u64) / src_h.max(1) as u64).max(1) as usize;
                    (w.min(dst_w), h)
                };
                let ox = dst_x + (dst_w - rw) / 2;
                let oy = dst_y + (dst_h - rh) / 2;
                (ox, oy, rw, rh, 0, 0, src_w, src_h)
            }
            ImageFit::Cover => {
                let (sw, sh) = if (src_w as u64) * (dst_h as u64) >= (dst_w as u64) * (src_h as u64) {
                    // Source is wider -> crop horizontally
                    let crop_w = ((src_h as u64 * dst_w as u64) / dst_h.max(1) as u64)
                        .clamp(1, src_w as u64) as usize;
                    (crop_w, src_h)
                } else {
                    // Source is taller -> crop vertically
                    let crop_h = ((src_w as u64 * dst_h as u64) / dst_w.max(1) as u64)
                        .clamp(1, src_h as u64) as usize;
                    (src_w, crop_h)
                };
                let sx0 = (src_w - sw) / 2;
                let sy0 = (src_h - sh) / 2;
                (dst_x, dst_y, dst_w, dst_h, sx0, sy0, sw, sh)
            }
        }
    }

    /// Draw a checkerboard transparency backdrop inside `(x, y, w, h)`.
    pub fn draw_checkerboard<C: Canvas>(c: &mut C, x: usize, y: usize, w: usize, h: usize, cell: usize) {
        let cell = cell.max(4);
        let mut cy = 0usize;
        while cy < h {
            let bh = cell.min(h - cy);
            let mut cx = 0usize;
            while cx < w {
                let bw = cell.min(w - cx);
                let light = ((cx / cell) + (cy / cell)) % 2 == 0;
                let v = if light { 54u8 } else { 36u8 };
                c.fill_rect(x + cx, y + cy, bw, bh, v, v, v + 6);
                cx += cell;
            }
            cy += cell;
        }
    }

    /// Render an `RGB24` image into `(dst_x, dst_y, dst_w, dst_h)` with `fit` and optional bilinear filter.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgb24<C: Canvas>(
        c: &mut C,
        dst_x: usize,
        dst_y: usize,
        dst_w: usize,
        dst_h: usize,
        src_w: usize,
        src_h: usize,
        rgb24: &[u8],
        fit: ImageFit,
        bilinear: bool,
    ) {
        if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
            return;
        }
        if rgb24.len() < src_w.saturating_mul(src_h).saturating_mul(3) {
            return;
        }
        let (ox, oy, rw, rh, sx0, sy0, sw, sh) =
            Self::compute_rects(dst_x, dst_y, dst_w, dst_h, src_w, src_h, fit);
        let cw = c.width();
        let ch = c.height();

        if !bilinear || (rw == sw && rh == sh) {
            let step_x = ((sw as u64) << 16) / rw.max(1) as u64;
            let max_x = src_w - 1;
            let max_dx = rw.min(cw.saturating_sub(ox));
            for dy in 0..rh {
                let py = oy + dy;
                if py >= ch {
                    break;
                }
                let sy = sy0 + ((dy as u64 * sh as u64) / rh.max(1) as u64) as usize;
                let row_off = sy.min(src_h - 1) * src_w * 3;
                let mut fx = (sx0 as u64) << 16;
                for dx in 0..max_dx {
                    let sx = (fx >> 16) as usize;
                    let off = row_off + sx.min(max_x) * 3;
                    c.put_pixel(ox + dx, py, rgb24[off], rgb24[off + 1], rgb24[off + 2]);
                    fx += step_x;
                }
            }
        } else {
            // Fixed-point 8-bit bilinear interpolation for crisp thumbnails & previews
            let max_sx = (src_w - 1) as u64;
            let max_sy = (src_h - 1) as u64;
            let step_x = ((sw.saturating_sub(1) as u64) << 16) / rw.saturating_sub(1).max(1) as u64;
            let max_dx = rw.min(cw.saturating_sub(ox));
            for dy in 0..rh {
                let py = oy + dy;
                if py >= ch {
                    break;
                }
                let fy = ((dy as u64) * (sh.saturating_sub(1) as u64) * 256) / rh.saturating_sub(1).max(1) as u64;
                let sy_i = ((sy0 as u64) + (fy >> 8)).min(max_sy) as usize;
                let sy_n = (sy_i + 1).min(src_h - 1);
                let wy = (fy & 0xFF) as u32;
                let iwy = 256 - wy;

                let mut fx16 = 0u64;
                for dx in 0..max_dx {
                    let fx = fx16 >> 8;
                    let sx_i = ((sx0 as u64) + (fx >> 8)).min(max_sx) as usize;
                    let sx_n = (sx_i + 1).min(src_w - 1);
                    let wx = (fx & 0xFF) as u32;
                    let iwx = 256 - wx;
                    fx16 += step_x;

                    let o00 = (sy_i * src_w + sx_i) * 3;
                    let o10 = (sy_i * src_w + sx_n) * 3;
                    let o01 = (sy_n * src_w + sx_i) * 3;
                    let o11 = (sy_n * src_w + sx_n) * 3;

                    let bilerp = |ch_i: usize| -> u8 {
                        let top = rgb24[o00 + ch_i] as u32 * iwx + rgb24[o10 + ch_i] as u32 * wx;
                        let bot = rgb24[o01 + ch_i] as u32 * iwx + rgb24[o11 + ch_i] as u32 * wx;
                        ((top * iwy + bot * wy + 32768) >> 16) as u8
                    };
                    let px = ox + dx;
                    c.put_pixel(px, py, bilerp(0), bilerp(1), bilerp(2));
                }
            }
        }
    }

    /// Render an `RGBA32` image with true alpha compositing over existing canvas pixels!
    #[allow(clippy::too_many_arguments)]
    pub fn draw_rgba32<C: Canvas>(
        c: &mut C,
        dst_x: usize,
        dst_y: usize,
        dst_w: usize,
        dst_h: usize,
        src_w: usize,
        src_h: usize,
        rgba32: &[u8],
        fit: ImageFit,
    ) {
        if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
            return;
        }
        if rgba32.len() < src_w.saturating_mul(src_h).saturating_mul(4) {
            return;
        }
        let (ox, oy, rw, rh, sx0, sy0, sw, sh) =
            Self::compute_rects(dst_x, dst_y, dst_w, dst_h, src_w, src_h, fit);
        let cw = c.width();
        let ch = c.height();

        for dy in 0..rh {
            let py = oy + dy;
            if py >= ch {
                break;
            }
            let sy = sy0 + ((dy as u64 * sh as u64) / rh.max(1) as u64) as usize;
            let row_off = sy.min(src_h - 1) * src_w * 4;
            for dx in 0..rw {
                let px = ox + dx;
                if px >= cw {
                    break;
                }
                let sx = sx0 + ((dx as u64 * sw as u64) / rw.max(1) as u64) as usize;
                let off = row_off + sx.min(src_w - 1) * 4;
                let a = rgba32[off + 3];
                if a == 0 {
                    continue;
                }
                let fg = (rgba32[off], rgba32[off + 1], rgba32[off + 2]);
                if a == 255 {
                    c.put_pixel(px, py, fg.0, fg.1, fg.2);
                } else if let Some(bg) = c.get_pixel(px, py) {
                    let (r, g, b) = blend_rgb(bg, fg, a);
                    c.put_pixel(px, py, r, g, b);
                }
            }
        }
    }

    /// Draw a framed thumbnail card with optional caption (ideal for Explorer / Browser / Viewer).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_card_rgb24<C: Canvas>(
        c: &mut C,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        src_w: usize,
        src_h: usize,
        rgb24: &[u8],
        caption: Option<&str>,
        theme: &Theme,
    ) {
        if w < 12 || h < 12 {
            return;
        }
        c.fill_rect(x, y, w, h, theme.panel.0, theme.panel.1, theme.panel.2);
        c.draw_rect_outline(x, y, w, h, theme.border.0, theme.border.1, theme.border.2);
        let cap_h = if caption.is_some() { 16usize } else { 0 };
        let iw = w.saturating_sub(6);
        let ih = h.saturating_sub(6 + cap_h);
        Self::draw_rgb24(c, x + 3, y + 3, iw, ih, src_w, src_h, rgb24, ImageFit::Contain, true);
        if let Some(cap) = caption {
            let max_c = w.saturating_sub(10) / 8;
            c.draw_text(
                x + 5,
                y + h.saturating_sub(13),
                trunc_str(cap, max_c),
                theme.text_dim.0,
                theme.text_dim.1,
                theme.text_dim.2,
            );
        }
    }
}
