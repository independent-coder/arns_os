//! **ArnsDoom HUD** — Powered 100% by `arns_ui` (`Canvas`, `draw_panel`, `draw_progress_bar`, `gdi::draw_line`, `TOKYO_NIGHT`).

use alloc::format;
use arns_ui::{Canvas, Rgb, TOKYO_NIGHT, Theme, draw_panel, draw_progress_bar, gdi};
use libm::{cosf, sinf};

use crate::map::DoomMap;
use crate::render::{Camera, HudInfo};

/// Lightweight `arns_ui::Canvas` wrapper over an `0x00RRGGBB` framebuffer slice.
pub struct FbCanvas<'a> {
    pub fb: &'a mut [u32],
    pub w: usize,
    pub h: usize,
    pub text_scale: usize,
}

impl<'a> FbCanvas<'a> {
    #[inline]
    pub fn new(fb: &'a mut [u32], w: usize, h: usize) -> Self {
        let text_scale = (w / 480).clamp(1, 4);
        Self { fb, w, h, text_scale }
    }
}

impl<'a> Canvas for FbCanvas<'a> {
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
        if x < self.w && y < self.h {
            let p = self.fb[y * self.w + x];
            Some((((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8))
        } else {
            None
        }
    }

    #[inline]
    fn put_pixel(&mut self, x: usize, y: usize, r: u8, g: u8, b: u8) {
        if x < self.w && y < self.h {
            self.fb[y * self.w + x] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        }
    }

    fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        let col = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x >= x1 {
            return;
        }
        for py in y..y1 {
            let row = py * self.w;
            self.fb[row + x..row + x1].fill(col);
        }
    }

    fn draw_rect_outline(&mut self, x: usize, y: usize, w: usize, h: usize, r: u8, g: u8, b: u8) {
        if w == 0 || h == 0 {
            return;
        }
        self.fill_rect(x, y, w, 1, r, g, b);
        self.fill_rect(x, y + h - 1, w, 1, r, g, b);
        self.fill_rect(x, y, 1, h, r, g, b);
        self.fill_rect(x + w - 1, y, 1, h, r, g, b);
    }

    fn draw_text(&mut self, x: usize, y: usize, s: &str, r: u8, g: u8, b: u8) {
        let ts = self.text_scale;
        let mut cx = x;
        for ch in s.bytes() {
            draw_glyph_5x7(self, cx, y, ts, ch, r, g, b);
            cx += 6 * ts;
        }
    }
}

/// Render the entire ArnsDoom HUD (message banner, automap, status bar, death/win modal) via `arns_ui`.
pub fn draw_doom_hud(
    fb: &mut [u32],
    w: usize,
    h: usize,
    play_h: usize,
    map: &DoomMap,
    cam: &Camera,
    hud: &HudInfo<'_>,
) {
    let mut c = FbCanvas::new(fb, w, h);
    let ts = c.text_scale;
    let theme = &TOKYO_NIGHT;

    // 1. Top pickup / status message banner
    if !hud.msg.is_empty() {
        let bw = (hud.msg.len() * 6 * ts + 16 * ts).min(w.saturating_sub(8));
        let bh = 13 * ts + 4;
        draw_panel(&mut c, 4, 4, bw, bh, 0, true, theme);
        c.draw_text(4 + 6 * ts, 4 + 3 * ts, hud.msg, theme.warn.0, theme.warn.1, theme.warn.2);
    }

    // 2. Automap panel via arns_ui
    if hud.automap {
        draw_automap_ui(&mut c, play_h, map, cam, theme);
    }

    // 3. Bottom Status Bar via arns_ui
    draw_status_bar_ui(&mut c, play_h, hud, theme);

    // 4. Death / Level Complete modal overlay via arns_ui
    if hud.dead || hud.level_complete {
        let mw = (w * 68 / 100).clamp(190 * ts, 360 * ts).min(w.saturating_sub(8));
        let mh = 44 * ts;
        let mx = (w.saturating_sub(mw)) / 2;
        let my = (play_h.saturating_sub(mh)) / 2;
        draw_panel(&mut c, mx, my, mw, mh, 14 * ts, true, theme);
        let (title, title_col) = if hud.dead {
            ("YOU DIED", theme.err)
        } else {
            ("LEVEL COMPLETE!", theme.success)
        };
        let tx = mx + mw.saturating_sub(title.len() * 6 * ts) / 2;
        c.draw_text(tx, my + 4 * ts, title, title_col.0, title_col.1, title_col.2);
        let sub = format!("KILLS {}/{}  |  PRESS R TO RETRY", hud.kills, hud.total_kills);
        let sx = mx + mw.saturating_sub(sub.len() * 6 * ts) / 2;
        c.draw_text(sx, my + 24 * ts, &sub, theme.text.0, theme.text.1, theme.text.2);
    }
}

fn draw_automap_ui(c: &mut FbCanvas<'_>, play_h: usize, map: &DoomMap, cam: &Camera, theme: &Theme) {
    let w = c.width();
    let ts = c.text_scale;
    let mw = (w * 28 / 100).max(80);
    let mh = (play_h * 42 / 100).max(56);
    let ox = w.saturating_sub(mw + 6);
    let oy = 6usize;
    let hdr_h = 11 * ts;

    draw_panel(c, ox, oy, mw, mh, hdr_h, false, theme);
    c.draw_text(ox + 5 * ts, oy + 2 * ts, "AUTOMAP", theme.accent.0, theme.accent.1, theme.accent.2);

    let inner_x0 = (ox + 2) as i32;
    let inner_y0 = (oy + hdr_h + 2) as i32;
    let inner_x1 = (ox + mw - 3) as i32;
    let inner_y1 = (oy + mh - 3) as i32;
    if inner_x1 <= inner_x0 || inner_y1 <= inner_y0 {
        return;
    }

    let scale = 0.085f32 * (w as f32 / 320.0);
    let cx = (inner_x0 + inner_x1) / 2;
    let cy = (inner_y0 + inner_y1) / 2;

    for ld in &map.linedefs {
        let a = map.vertices[ld.v1];
        let b = map.vertices[ld.v2];
        let x0 = cx + ((a.x - cam.x) * scale) as i32;
        let y0 = cy - ((a.y - cam.y) * scale) as i32;
        let x1 = cx + ((b.x - cam.x) * scale) as i32;
        let y1 = cy - ((b.y - cam.y) * scale) as i32;
        let col = if ld.special != 0 {
            theme.accent
        } else if ld.back.is_none() {
            theme.err
        } else {
            theme.warn
        };
        draw_clipped_line(c, x0, y0, x1, y1, inner_x0, inner_y0, inner_x1, inner_y1, col);
    }

    // Player direction arrow
    let dx = (cosf(cam.angle) * 6.0) as i32;
    let dy = (-sinf(cam.angle) * 6.0) as i32;
    draw_clipped_line(c, cx, cy, cx + dx, cy + dy, inner_x0, inner_y0, inner_x1, inner_y1, theme.success);
    c.fill_rect((cx - 1).max(0) as usize, (cy - 1).max(0) as usize, 3, 3, theme.success.0, theme.success.1, theme.success.2);
}

fn draw_status_bar_ui(c: &mut FbCanvas<'_>, play_h: usize, hud: &HudInfo<'_>, theme: &Theme) {
    let w = c.width();
    let h = c.height();
    let ts = c.text_scale;
    let bar_h = h.saturating_sub(play_h);
    if bar_h < 18 {
        return;
    }

    // Outer arns_ui status bar panel
    draw_panel(c, 0, play_h, w, bar_h, 0, false, theme);
    c.fill_rect(0, play_h, w, 1, theme.border_focus.0, theme.border_focus.1, theme.border_focus.2);

    let pad = 4 * ts;
    let inner_y = play_h + 3 * ts;
    let inner_h = bar_h.saturating_sub(6 * ts);
    let card_w = (w.saturating_sub(pad * 6)) / 5;
    let row1_y = inner_y + 4 * ts;
    let row2_y = inner_y + 14 * ts;
    let pb_h = (5 * ts).min(inner_h.saturating_sub(4));

    // Card 1: AMMO & WEAPON
    let x0 = pad;
    draw_panel(c, x0, inner_y, card_w, inner_h, 0, false, theme);
    c.draw_text(x0 + 4 * ts, row1_y, hud.weapon_name, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2);
    let ammo_s = if hud.ammo < 0 {
        format!("INF")
    } else {
        format!("{}", hud.ammo)
    };
    c.draw_text(x0 + 4 * ts, row2_y, &ammo_s, theme.warn.0, theme.warn.1, theme.warn.2);

    // Card 2: HEALTH + arns_ui ProgressBar
    let x1 = x0 + card_w + pad;
    draw_panel(c, x1, inner_y, card_w, inner_h, 0, false, theme);
    let hp_col = if hud.health <= 25 { theme.err } else if hud.health <= 60 { theme.warn } else { theme.success };
    let hp_s = format!("HP {}%", hud.health.max(0));
    c.draw_text(x1 + 4 * ts, row1_y, &hp_s, hp_col.0, hp_col.1, hp_col.2);
    draw_progress_bar(
        c,
        x1 + 4 * ts,
        inner_y + inner_h.saturating_sub(pb_h + 4 * ts),
        card_w.saturating_sub(8 * ts),
        pb_h,
        hud.health.clamp(0, 100) as usize,
        hp_col,
        theme,
    );

    // Card 3: ARMOR + arns_ui ProgressBar
    let x2 = x1 + card_w + pad;
    draw_panel(c, x2, inner_y, card_w, inner_h, 0, false, theme);
    let arm_s = format!("ARM {}%", hud.armor.max(0));
    c.draw_text(x2 + 4 * ts, row1_y, &arm_s, theme.accent.0, theme.accent.1, theme.accent.2);
    draw_progress_bar(
        c,
        x2 + 4 * ts,
        inner_y + inner_h.saturating_sub(pb_h + 4 * ts),
        card_w.saturating_sub(8 * ts),
        pb_h,
        hud.armor.clamp(0, 100) as usize,
        theme.accent,
        theme,
    );

    // Card 4: MAP, KILLS & KEYS
    let x3 = x2 + card_w + pad;
    draw_panel(c, x3, inner_y, card_w, inner_h, 0, false, theme);
    c.draw_text(x3 + 4 * ts, row1_y, hud.map_name, theme.accent.0, theme.accent.1, theme.accent.2);
    let k_s = format!("K {}/{}", hud.kills, hud.total_kills);
    c.draw_text(x3 + 4 * ts, row2_y, &k_s, theme.success.0, theme.success.1, theme.success.2);
    // Keycard pills (Blue, Yellow, Red)
    let key_cols: [Rgb; 3] = [(70, 140, 255), (240, 210, 60), (245, 80, 90)];
    let kx_base = x3 + card_w.saturating_sub(24 * ts);
    for i in 0..3 {
        let kc = if hud.keys[i] { key_cols[i] } else { theme.border };
        gdi::fill_rounded_rect(c, kx_base + i * 7 * ts, row1_y, 5 * ts, 7 * ts, 1, kc);
    }

    // Card 5: FPS & RES
    let x4 = x3 + card_w + pad;
    let rem_w = w.saturating_sub(x4 + pad);
    draw_panel(c, x4, inner_y, rem_w, inner_h, 0, false, theme);
    let fps_s = format!("{} FPS", hud.fps);
    c.draw_text(x4 + 4 * ts, row1_y, &fps_s, theme.success.0, theme.success.1, theme.success.2);
    let res_s = format!("{}x{}", w, h);
    c.draw_text(x4 + 4 * ts, row2_y, &res_s, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2);
}

#[allow(clippy::too_many_arguments)]
fn draw_clipped_line(
    c: &mut FbCanvas<'_>,
    mut x0: i32,
    mut y0: i32,
    mut x1: i32,
    mut y1: i32,
    xmin: i32,
    ymin: i32,
    xmax: i32,
    ymax: i32,
    col: Rgb,
) {
    // Cohen-Sutherland clip then delegate to arns_ui::gdi::draw_line
    let outcode = |x: i32, y: i32| -> u8 {
        let mut code = 0u8;
        if x < xmin { code |= 1; } else if x > xmax { code |= 2; }
        if y < ymin { code |= 4; } else if y > ymax { code |= 8; }
        code
    };
    let mut c0 = outcode(x0, y0);
    let mut c1 = outcode(x1, y1);
    for _ in 0..8 {
        if (c0 | c1) == 0 {
            gdi::draw_line(c, x0, y0, x1, y1, col);
            return;
        }
        if (c0 & c1) != 0 {
            return;
        }
        let co = if c0 != 0 { c0 } else { c1 };
        let (x, y);
        if (co & 8) != 0 {
            x = x0 + (x1 - x0) * (ymax - y0) / (y1 - y0).max(1);
            y = ymax;
        } else if (co & 4) != 0 {
            x = x0 + (x1 - x0) * (ymin - y0) / (y1 - y0).min(-1);
            y = ymin;
        } else if (co & 2) != 0 {
            y = y0 + (y1 - y0) * (xmax - x0) / (x1 - x0).max(1);
            x = xmax;
        } else {
            y = y0 + (y1 - y0) * (xmin - x0) / (x1 - x0).min(-1);
            x = xmin;
        }
        if co == c0 {
            x0 = x;
            y0 = y;
            c0 = outcode(x0, y0);
        } else {
            x1 = x;
            y1 = y;
            c1 = outcode(x1, y1);
        }
    }
}

/// Crisp scaled 5x7 ASCII bitmap font used by `FbCanvas::draw_text` for `arns_ui`.
fn draw_glyph_5x7(c: &mut FbCanvas<'_>, x: usize, y: usize, scale: usize, ch: u8, r: u8, g: u8, b: u8) {
    let rows: [u8; 7] = match ch.to_ascii_uppercase() {
        b'0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        b'1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        b'3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        b'4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        b'5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        b'6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        b'7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        b'8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        b'9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        b'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        b'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        b'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        b'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        b'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        b'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        b'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        b'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        b'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        b'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        b'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        b'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        b'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        b'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        b'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        b'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        b'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        b'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        b'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        b'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        b'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        b'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        b'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        b'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        b'-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        b'/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        b'%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
        b'!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        b'.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        b':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        b'|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        _ => return,
    };
    for (dy, &bits) in rows.iter().enumerate() {
        for dx in 0..5 {
            if (bits & (1 << (4 - dx))) != 0 {
                if scale == 1 {
                    c.put_pixel(x + dx, y + dy, r, g, b);
                } else {
                    c.fill_rect(x + dx * scale, y + dy * scale, scale, scale, r, g, b);
                }
            }
        }
    }
}
