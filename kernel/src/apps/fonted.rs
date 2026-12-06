//! ArnsFont Studio — Native HD Interactive 8x8 Font Editor for ArnsOS.
//!
//! Features:
//! - Huge interactive 8x8 pixel grid (Left-click/drag = draw, Right-click/drag = erase)
//! - Clickable 95-char ASCII map (0x20..=0x7E) rendered in the edited font
//! - Live Preview card (1x & 2x sample text updated in real time on every pixel!)
//! - Instant glyph tools: Clear, Invert, Flip H, Flip V, Shift (Arrows), Boldify, Italicize, Reset
//! - Built-in presets (Default, Bold, Cyber, Retro, Thin)
//! - One-click `Apply to OS` (switches entire OS font live!) & `Save (.afnt)` to ArnsFS

use alloc::format;
use alloc::string::{String, ToString};
use pc_keyboard::{DecodedKey, HandleControl, KeyCode, Keyboard, ScancodeSet1, layouts};

use crate::{fb, font, interrupts, mouse, println, ramfs, vga_buffer};

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn contains(&self, px: usize, py: usize) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

fn draw_custom_glyph(
    f: &mut fb::Framebuffer,
    x: usize,
    y: usize,
    glyph: [u8; 8],
    r: u8,
    g: u8,
    b: u8,
    scale: usize,
) {
    let sc = scale.max(1);
    for gy in 0..8usize {
        let bits = glyph[gy];
        if bits == 0 {
            continue;
        }
        for gx in 0..8usize {
            if (bits & (1 << gx)) != 0 {
                f.fill_rect(x + gx * sc, y + gy * sc, sc, sc, r, g, b);
            }
        }
    }
}

fn draw_custom_str(
    f: &mut fb::Framebuffer,
    table: &[[u8; 8]; 128],
    x: usize,
    y: usize,
    s: &str,
    r: u8,
    g: u8,
    b: u8,
    scale: usize,
) {
    let adv = 8 * scale.max(1);
    let mut cx = x;
    for ch in s.chars() {
        let code = ch as usize;
        let glyph = if code < 128 {
            table[code]
        } else {
            font::get_glyph(ch)
        };
        draw_custom_glyph(f, cx, y, glyph, r, g, b, scale);
        cx += adv;
    }
}

fn draw_cursor(f: &mut fb::Framebuffer, mx: usize, my: usize) {
    // Crisp white arrow cursor with dark outline
    const SHAPE: [&str; 12] = [
        "X...........",
        "XX..........",
        "X#X.........",
        "X##X........",
        "X###X.......",
        "X####X......",
        "X#####X.....",
        "X######X....",
        "X###XXXXX...",
        "X##X........",
        "X#X.........",
        "XX..........",
    ];
    for (dy, row) in SHAPE.iter().enumerate() {
        for (dx, ch) in row.bytes().enumerate() {
            match ch {
                b'X' => f.fill_rect(mx + dx, my + dy, 1, 1, 10, 12, 20),
                b'#' => f.fill_rect(mx + dx, my + dy, 1, 1, 240, 245, 255),
                _ => {}
            }
        }
    }
}

fn draw_btn(f: &mut fb::Framebuffer, r: Rect, label: &str, bg: (u8, u8, u8), border: (u8, u8, u8), hover: bool) {
    let (br, bgc, bb) = if hover {
        (bg.0.saturating_add(24), bg.1.saturating_add(24), bg.2.saturating_add(28))
    } else {
        bg
    };
    f.fill_rect(r.x, r.y, r.w, r.h, br, bgc, bb);
    f.draw_rect_outline(r.x, r.y, r.w, r.h, border.0, border.1, border.2);
    let tw = label.len() * 8;
    let tx = r.x + r.w.saturating_sub(tw) / 2;
    let ty = r.y + r.h.saturating_sub(8) / 2;
    f.draw_str_8x8(tx, ty, label, 232, 238, 252, 1);
}

pub fn run(filename: Option<&str>) {
    let save_name: String = match filename {
        Some(n) if !n.trim().is_empty() => {
            let t = n.trim();
            if t.ends_with(".afnt") {
                t.to_string()
            } else {
                format!("{}.afnt", t)
            }
        }
        _ => "custom.afnt".to_string(),
    };

    let mut table = if let Some(data) = ramfs::read(&save_name) {
        font::decode_font_bytes(&data).unwrap_or_else(|_| font::snapshot_table())
    } else {
        font::snapshot_table()
    };

    let mut selected: usize = b'A' as usize;
    let mut status = format!("Editing '{}' | Left-click: Draw | Right-click: Erase | Type any char to select", save_name);
    let mut dirty = true;
    let mut last_mx: i32 = -1;
    let mut last_my: i32 = -1;
    let mut prev_btns: u8 = 0;

    let mut kb = Keyboard::new(ScancodeSet1::new(), layouts::Us104Key, HandleControl::Ignore);

    loop {
        let (w, h) = fb::dimensions();
        if w < 640 || h < 420 {
            println!("ArnsFont Studio requires at least 640x420 framebuffer.");
            return;
        }

        // Dynamic responsive layout (scales smoothly from 720p to 1080p / 1440p / 4K!)
        let cell = ((h.saturating_sub(260)) / 8).clamp(28, 56);
        let grid_px = cell * 8;
        let grid_x = 32usize;
        let grid_y = 86usize;

        // Top action bar buttons
        let btn_apply = Rect { x: 20, y: 42, w: 124, h: 28 };
        let btn_save = Rect { x: 154, y: 42, w: 112, h: 28 };
        let btn_def = Rect { x: 282, y: 42, w: 86, h: 28 };
        let btn_bold = Rect { x: 376, y: 42, w: 72, h: 28 };
        let btn_cyber = Rect { x: 456, y: 42, w: 78, h: 28 };
        let btn_retro = Rect { x: 542, y: 42, w: 78, h: 28 };
        let btn_thin = Rect { x: 628, y: 42, w: 72, h: 28 };

        // Glyph tool buttons below the 8x8 grid
        let ty1 = grid_y + grid_px + 18;
        let ty2 = ty1 + 36;
        let bw = (grid_px.saturating_sub(18)) / 4;
        let t_clear = Rect { x: grid_x, y: ty1, w: bw, h: 28 };
        let t_inv = Rect { x: grid_x + (bw + 6), y: ty1, w: bw, h: 28 };
        let t_fh = Rect { x: grid_x + 2 * (bw + 6), y: ty1, w: bw, h: 28 };
        let t_fv = Rect { x: grid_x + 3 * (bw + 6), y: ty1, w: bw, h: 28 };

        let t_bold = Rect { x: grid_x, y: ty2, w: bw, h: 28 };
        let t_ital = Rect { x: grid_x + (bw + 6), y: ty2, w: bw, h: 28 };
        let t_rst = Rect { x: grid_x + 2 * (bw + 6), y: ty2, w: bw, h: 28 };
        let t_all_b = Rect { x: grid_x + 3 * (bw + 6), y: ty2, w: bw, h: 28 };

        // Right panel: ASCII palette + live preview
        let rx = grid_x + grid_px + 36;
        let rw = w.saturating_sub(rx + 24).max(320);
        let pal_cols = 16usize;
        let pal_cell = (rw / pal_cols).clamp(24, 42);
        let pal_x = rx;
        let pal_y = 86usize;
        let pal_rows = 6usize; // 95 chars (0x20..=0x7E) -> 6 rows x 16 cols
        let prev_y = pal_y + pal_rows * pal_cell + 26;
        let prev_h = h.saturating_sub(prev_y + 40).max(120);

        // Handle keyboard input
        let mut quit = false;
        while let Some(sc) = interrupts::pop_scancode() {
            if let Ok(Some(ev)) = kb.add_byte(sc) {
                if let Some(key) = kb.process_keyevent(ev) {
                    match key {
                        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
                            quit = true;
                        }
                        DecodedKey::RawKey(KeyCode::ArrowUp) => {
                            let g = &mut table[selected];
                            let first = g[0];
                            for r in 0..7 { g[r] = g[r + 1]; }
                            g[7] = first;
                            dirty = true;
                        }
                        DecodedKey::RawKey(KeyCode::ArrowDown) => {
                            let g = &mut table[selected];
                            let last = g[7];
                            for r in (1..8).rev() { g[r] = g[r - 1]; }
                            g[0] = last;
                            dirty = true;
                        }
                        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                            for row in table[selected].iter_mut() {
                                *row = row.rotate_right(1);
                            }
                            dirty = true;
                        }
                        DecodedKey::RawKey(KeyCode::ArrowRight) => {
                            for row in table[selected].iter_mut() {
                                *row = row.rotate_left(1);
                            }
                            dirty = true;
                        }
                        DecodedKey::Unicode(c) if (c as u32) >= 0x20 && (c as u32) <= 0x7E => {
                            selected = c as usize;
                            status = format!("Selected '{}' (ASCII 0x{:02X} / {})", c, selected, selected);
                            dirty = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        if quit {
            break;
        }

        // Handle mouse input
        let (mx_i, my_i, btns) = mouse::state_hd();
        let mx = mx_i.clamp(0, w as i32 - 1) as usize;
        let my = my_i.clamp(0, h as i32 - 1) as usize;
        let l_down = (btns & 1) != 0;
        let r_down = (btns & 2) != 0;
        let l_click = l_down && (prev_btns & 1) == 0;

        if mx_i != last_mx || my_i != last_my || btns != prev_btns {
            last_mx = mx_i;
            last_my = my_i;
            dirty = true;
        }

        // Draw / erase on 8x8 pixel grid (supports dragging!)
        if (l_down || r_down) && mx >= grid_x && mx < grid_x + grid_px && my >= grid_y && my < grid_y + grid_px {
            let gx = (mx - grid_x) / cell;
            let gy = (my - grid_y) / cell;
            if gx < 8 && gy < 8 {
                if l_down {
                    table[selected][gy] |= 1 << gx;
                } else {
                    table[selected][gy] &= !(1 << gx);
                }
                dirty = true;
            }
        }

        if l_click {
            // Click ASCII palette
            if mx >= pal_x && mx < pal_x + pal_cols * pal_cell && my >= pal_y && my < pal_y + pal_rows * pal_cell {
                let col = (mx - pal_x) / pal_cell;
                let row = (my - pal_y) / pal_cell;
                let code = 0x20 + row * pal_cols + col;
                if code <= 0x7E {
                    selected = code;
                    status = format!("Selected '{}' (ASCII 0x{:02X} / {})", code as u8 as char, code, code);
                    dirty = true;
                }
            } else if btn_apply.contains(mx, my) {
                font::apply_table(&table, Some(&save_name));
                status = format!("Applied '{}' live to entire ArnsOS!", save_name);
                dirty = true;
            } else if btn_save.contains(mx, my) {
                let bytes = font::encode_afnt(&table);
                ramfs::write(&save_name, &bytes);
                font::apply_table(&table, Some(&save_name));
                status = format!("Saved '{}' ({} B) to ArnsFS & applied live!", save_name, bytes.len());
                dirty = true;
            } else if btn_def.contains(mx, my) {
                if let Some(p) = font::build_preset("default") { table = p; status = "Loaded preset: default".to_string(); dirty = true; }
            } else if btn_bold.contains(mx, my) {
                if let Some(p) = font::build_preset("bold") { table = p; status = "Loaded preset: bold".to_string(); dirty = true; }
            } else if btn_cyber.contains(mx, my) {
                if let Some(p) = font::build_preset("cyber") { table = p; status = "Loaded preset: cyber (italic)".to_string(); dirty = true; }
            } else if btn_retro.contains(mx, my) {
                if let Some(p) = font::build_preset("retro") { table = p; status = "Loaded preset: retro".to_string(); dirty = true; }
            } else if btn_thin.contains(mx, my) {
                if let Some(p) = font::build_preset("thin") { table = p; status = "Loaded preset: thin".to_string(); dirty = true; }
            } else if t_clear.contains(mx, my) {
                table[selected] = [0u8; 8];
                status = "Cleared glyph".to_string();
                dirty = true;
            } else if t_inv.contains(mx, my) {
                for row in table[selected].iter_mut() { *row = !*row; }
                status = "Inverted glyph".to_string();
                dirty = true;
            } else if t_fh.contains(mx, my) {
                for row in table[selected].iter_mut() { *row = row.reverse_bits(); }
                status = "Flipped glyph horizontally".to_string();
                dirty = true;
            } else if t_fv.contains(mx, my) {
                table[selected].reverse();
                status = "Flipped glyph vertically".to_string();
                dirty = true;
            } else if t_bold.contains(mx, my) {
                for row in table[selected].iter_mut() { *row |= (*row << 1) & 0xFE; }
                status = "Boldified glyph".to_string();
                dirty = true;
            } else if t_ital.contains(mx, my) {
                let g = &mut table[selected];
                g[0] = g[0].wrapping_shl(1);
                g[1] = g[1].wrapping_shl(1);
                g[2] = g[2].wrapping_shl(1);
                g[5] >>= 1;
                g[6] >>= 1;
                g[7] >>= 1;
                status = "Italicized glyph".to_string();
                dirty = true;
            } else if t_rst.contains(mx, my) {
                if let Some(def) = font::build_preset("default") {
                    table[selected] = def[selected];
                    status = "Reset glyph to default".to_string();
                    dirty = true;
                }
            } else if t_all_b.contains(mx, my) {
                for g in table.iter_mut().skip(33) {
                    for row in g.iter_mut() { *row |= (*row << 1) & 0xFE; }
                }
                status = "Boldified entire font!".to_string();
                dirty = true;
            }
        }
        prev_btns = btns;

        if dirty {
            dirty = false;
            fb::with_fb_no_present(|f| {
                // Background & header
                f.fill_rect(0, 0, w, h, 18, 20, 30);
                f.fill_rect(0, 0, w, 32, 28, 34, 52);
                let hdr = format!("ArnsFont Studio | File: {} | Active OS Font: {} | Esc: Quit", save_name, font::current_name());
                f.draw_str_8x8(14, 12, &hdr, 122, 162, 247, 1);

                // Action toolbar
                draw_btn(f, btn_apply, "Apply to OS", (38, 92, 68), (115, 218, 202), btn_apply.contains(mx, my));
                draw_btn(f, btn_save, "Save .afnt", (44, 72, 120), (122, 162, 247), btn_save.contains(mx, my));
                draw_btn(f, btn_def, "Default", (36, 40, 58), (86, 98, 134), btn_def.contains(mx, my));
                draw_btn(f, btn_bold, "Bold", (36, 40, 58), (86, 98, 134), btn_bold.contains(mx, my));
                draw_btn(f, btn_cyber, "Cyber", (36, 40, 58), (86, 98, 134), btn_cyber.contains(mx, my));
                draw_btn(f, btn_retro, "Retro", (36, 40, 58), (86, 98, 134), btn_retro.contains(mx, my));
                draw_btn(f, btn_thin, "Thin", (36, 40, 58), (86, 98, 134), btn_thin.contains(mx, my));

                // 8x8 Pixel Grid
                let g_label = format!("Glyph '{}' (0x{:02X}) — Arrows shift pixels:", selected as u8 as char, selected);
                f.draw_str_8x8(grid_x, grid_y - 14, &g_label, 192, 202, 245, 1);
                f.fill_rect(grid_x - 2, grid_y - 2, grid_px + 4, grid_px + 4, 58, 70, 102);

                let glyph = table[selected];
                for gy in 0..8usize {
                    for gx in 0..8usize {
                        let on = (glyph[gy] & (1 << gx)) != 0;
                        let px = grid_x + gx * cell;
                        let py = grid_y + gy * cell;
                        let hovered = mx >= px && mx < px + cell && my >= py && my < py + cell;
                        let (r, g, b) = if on {
                            if hovered { (155, 242, 224) } else { (115, 218, 202) }
                        } else if hovered {
                            (50, 58, 84)
                        } else {
                            (26, 30, 44)
                        };
                        f.fill_rect(px + 1, py + 1, cell - 2, cell - 2, r, g, b);
                    }
                }

                // Tool buttons under grid
                draw_btn(f, t_clear, "Clear", (64, 34, 44), (247, 118, 142), t_clear.contains(mx, my));
                draw_btn(f, t_inv, "Invert", (36, 40, 58), (86, 98, 134), t_inv.contains(mx, my));
                draw_btn(f, t_fh, "Flip H", (36, 40, 58), (86, 98, 134), t_fh.contains(mx, my));
                draw_btn(f, t_fv, "Flip V", (36, 40, 58), (86, 98, 134), t_fv.contains(mx, my));
                draw_btn(f, t_bold, "Bold", (36, 40, 58), (86, 98, 134), t_bold.contains(mx, my));
                draw_btn(f, t_ital, "Italic", (36, 40, 58), (86, 98, 134), t_ital.contains(mx, my));
                draw_btn(f, t_rst, "Reset", (36, 40, 58), (86, 98, 134), t_rst.contains(mx, my));
                draw_btn(f, t_all_b, "AllBold", (46, 52, 76), (122, 162, 247), t_all_b.contains(mx, my));

                // ASCII Character Map (right top)
                f.draw_str_8x8(pal_x, pal_y - 14, "ASCII Map (Click or type any character):", 192, 202, 245, 1);
                let sc = if pal_cell >= 32 { 2 } else { 1 };
                for code in 0x20..=0x7Eusize {
                    let idx = code - 0x20;
                    let cx = pal_x + (idx % pal_cols) * pal_cell;
                    let cy = pal_y + (idx / pal_cols) * pal_cell;
                    let is_sel = code == selected;
                    let is_hov = mx >= cx && mx < cx + pal_cell && my >= cy && my < cy + pal_cell;
                    let (br, bgc, bb) = if is_sel {
                        (52, 84, 138)
                    } else if is_hov {
                        (42, 48, 70)
                    } else {
                        (24, 28, 42)
                    };
                    f.fill_rect(cx + 1, cy + 1, pal_cell - 2, pal_cell - 2, br, bgc, bb);
                    if is_sel {
                        f.draw_rect_outline(cx + 1, cy + 1, pal_cell - 2, pal_cell - 2, 125, 207, 255);
                    }
                    let gx = cx + pal_cell.saturating_sub(8 * sc) / 2;
                    let gy = cy + pal_cell.saturating_sub(8 * sc) / 2;
                    draw_custom_glyph(f, gx, gy, table[code], 225, 232, 252, sc);
                }

                // Live Preview Card (right bottom)
                f.draw_str_8x8(pal_x, prev_y - 14, "Live Preview (rendered with your edited font):", 192, 202, 245, 1);
                f.fill_rect(pal_x, prev_y, pal_cols * pal_cell, prev_h, 22, 25, 38);
                f.draw_rect_outline(pal_x, prev_y, pal_cols * pal_cell, prev_h, 65, 78, 112);

                draw_custom_str(f, &table, pal_x + 14, prev_y + 16, "ArnsOS v1.1 - Custom Font!", 125, 207, 255, 2);
                draw_custom_str(f, &table, pal_x + 14, prev_y + 46, "The quick brown fox jumps over 0123456789!", 158, 206, 106, 1);
                draw_custom_str(f, &table, pal_x + 14, prev_y + 66, "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz", 220, 228, 250, 1);
                draw_custom_str(f, &table, pal_x + 14, prev_y + 86, "arns> res 1080p && font load custom.afnt  [OK]", 224, 175, 104, 1);

                // Footer status bar
                f.fill_rect(0, h - 28, w, 28, 24, 28, 42);
                f.draw_str_8x8(14, h - 18, &status, 165, 180, 215, 1);

                draw_cursor(f, mx, my);
                f.present();
            });
        } else {
            x86_64::instructions::hlt();
        }
    }

    vga_buffer::clear_screen();
}
