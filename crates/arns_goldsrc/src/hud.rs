//! **GoldSrc HEV Suit HUD** — Powered 100% by `arns_ui` (`Canvas`, `draw_panel`, `draw_progress_bar`)
//! with an iconic Half-Life amber/orange HEV Suit color palette.

use alloc::format;
use arns_ui::{Canvas, Rgb, Theme, draw_panel, draw_progress_bar};

use crate::raster::Hud3D;

pub const HEV_THEME: Theme = Theme {
    bg: (14, 15, 18),
    panel: (20, 22, 26),
    panel_alt: (24, 26, 32),
    header: (32, 34, 40),
    bar: (18, 20, 24),
    border: (92, 62, 22),
    border_focus: (255, 168, 32),
    selection: (68, 46, 18),
    accent: (255, 168, 32),  // HEV Amber
    success: (140, 220, 120),
    warn: (255, 205, 64),
    err: (245, 72, 64),
    text: (255, 196, 88),
    text_dim: (168, 130, 72),
};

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
    fn width(&self) -> usize { self.w }

    #[inline]
    fn height(&self) -> usize { self.h }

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

pub fn draw_hev_hud(fb: &mut [u32], w: usize, h: usize, play_h: usize, hud: &Hud3D<'_>) {
    let mut c = FbCanvas::new(fb, w, h);
    let ts = c.text_scale;
    let theme = &HEV_THEME;
    let bar_h = h.saturating_sub(play_h);
    if bar_h < 18 {
        return;
    }

    // Top-left HEV badge
    let mode_lbl = if hud.noclip { "NOCLIP" } else { "WALK" };
    let fl_lbl = if hud.flashlight { "LIGHT:ON" } else { "LIGHT:OFF" };
    let top_txt = format!("GOLDSRC 3D | {} | {}", mode_lbl, fl_lbl);
    let top_w = (top_txt.len() * 6 * ts + 12 * ts).min(w.saturating_sub(8));
    draw_panel(&mut c, 4 * ts, 4 * ts, top_w, 13 * ts, 0, true, theme);
    c.draw_text(9 * ts, 7 * ts, &top_txt, theme.accent.0, theme.accent.1, theme.accent.2);

    // Optional action toast (e.g. DOOR OPENING, BUTTON ACTIVATED, CRATE BROKEN, LEVEL CHANGE)
    if !hud.msg.is_empty() {
        let mw = (hud.msg.len() * 6 * ts + 14 * ts).min(w.saturating_sub(8));
        let mx = (w.saturating_sub(mw)) / 2;
        let my = play_h.saturating_sub(22 * ts);
        draw_panel(&mut c, mx, my, mw, 13 * ts, 0, true, theme);
        c.draw_text(mx + 7 * ts, my + 3 * ts, hud.msg, theme.warn.0, theme.warn.1, theme.warn.2);
    }

    // Death overlay via arns_ui
    if hud.dead {
        let mw = (w * 64 / 100).clamp(200 * ts, 380 * ts).min(w.saturating_sub(8));
        let mh = 42 * ts;
        let mx = (w.saturating_sub(mw)) / 2;
        let my = (play_h.saturating_sub(mh)) / 2;
        draw_panel(&mut c, mx, my, mw, mh, 14 * ts, true, theme);
        let t = "CRITICAL DAMAGE";
        let tx = mx + mw.saturating_sub(t.len() * 6 * ts) / 2;
        c.draw_text(tx, my + 4 * ts, t, theme.err.0, theme.err.1, theme.err.2);
        let sub = "PRESS R TO RESPAWN";
        let sx = mx + mw.saturating_sub(sub.len() * 6 * ts) / 2;
        c.draw_text(sx, my + 22 * ts, sub, theme.text.0, theme.text.1, theme.text.2);
    }

    // Bottom HEV status bar (5 cards: Health | HEV Suit | Weapon/Ammo | Map/Kills | FPS/Res)
    draw_panel(&mut c, 0, play_h, w, bar_h, 0, false, theme);
    c.fill_rect(0, play_h, w, 1, theme.accent.0, theme.accent.1, theme.accent.2);

    let pad = 4 * ts;
    let inner_y = play_h + 3 * ts;
    let inner_h = bar_h.saturating_sub(6 * ts);
    let card_w = (w.saturating_sub(pad * 6)) / 5;
    let r1 = inner_y + 4 * ts;
    let r2 = inner_y + 14 * ts;
    let pb_h = (5 * ts).min(inner_h.saturating_sub(4));

    // Card 1: HEALTH
    let x0 = pad;
    draw_panel(&mut c, x0, inner_y, card_w, inner_h, 0, false, theme);
    let hp_col = if hud.health <= 25 { theme.err } else { theme.accent };
    let hp_s = format!("HP {}", hud.health);
    c.draw_text(x0 + 4 * ts, r1, &hp_s, hp_col.0, hp_col.1, hp_col.2);
    draw_progress_bar(
        &mut c,
        x0 + 4 * ts,
        inner_y + inner_h.saturating_sub(pb_h + 4 * ts),
        card_w.saturating_sub(8 * ts),
        pb_h,
        hud.health.clamp(0, 100) as usize,
        hp_col,
        theme,
    );

    // Card 2: HEV SUIT
    let x1 = x0 + card_w + pad;
    draw_panel(&mut c, x1, inner_y, card_w, inner_h, 0, false, theme);
    let suit_s = format!("HEV {}", hud.suit);
    c.draw_text(x1 + 4 * ts, r1, &suit_s, theme.warn.0, theme.warn.1, theme.warn.2);
    draw_progress_bar(
        &mut c,
        x1 + 4 * ts,
        inner_y + inner_h.saturating_sub(pb_h + 4 * ts),
        card_w.saturating_sub(8 * ts),
        pb_h,
        hud.suit.clamp(0, 100) as usize,
        theme.warn,
        theme,
    );

    // Card 3: WEAPON & AMMO
    let x2 = x1 + card_w + pad;
    draw_panel(&mut c, x2, inner_y, card_w, inner_h, 0, false, theme);
    c.draw_text(x2 + 4 * ts, r1, hud.weapon_name, theme.accent.0, theme.accent.1, theme.accent.2);
    let ammo_s = if hud.ammo < 0 { format!("MELEE") } else { format!("AMMO {}", hud.ammo) };
    c.draw_text(x2 + 4 * ts, r2, &ammo_s, theme.text.0, theme.text.1, theme.text.2);

    // Card 4: MAP, KILLS & POLYS
    let x3 = x2 + card_w + pad;
    draw_panel(&mut c, x3, inner_y, card_w, inner_h, 0, false, theme);
    c.draw_text(x3 + 4 * ts, r1, hud.map_name, theme.text.0, theme.text.1, theme.text.2);
    let poly_s = format!("K:{} F:{}", hud.kills, hud.faces_drawn);
    c.draw_text(x3 + 4 * ts, r2, &poly_s, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2);

    // Card 5: FPS, RES & POS
    let x4 = x3 + card_w + pad;
    let rem_w = w.saturating_sub(x4 + pad);
    draw_panel(&mut c, x4, inner_y, rem_w, inner_h, 0, false, theme);
    let fps_s = format!("{} FPS", hud.fps);
    c.draw_text(x4 + 4 * ts, r1, &fps_s, theme.success.0, theme.success.1, theme.success.2);
    let res_s = format!("{}x{}", w, h);
    c.draw_text(x4 + 4 * ts, r2, &res_s, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2);
}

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
        b'_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        b'/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        b':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        b',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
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
