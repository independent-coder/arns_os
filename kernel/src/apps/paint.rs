use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{ac97, arnszip, mouse, ramfs};

const TOP_H: usize = 52;
const SIDE_W: usize = 92;
const BOT_H: usize = 24;
const CANVAS_W: usize = 480;
const CANVAS_H: usize = 270;
const MAX_UNDO: usize = 12;
const IAZ_MAGIC: &[u8; 4] = b"IAZ1";

static ACTIVE: AtomicBool = AtomicBool::new(false);

const PALETTE: [(u8, u8, u8); 32] = [
    // Row 1: Classics & Vibrant
    (12, 14, 20),    (255, 255, 255), (235, 52, 64),   (248, 148, 44),
    (250, 226, 60),  (72, 220, 108),  (52, 212, 248),  (56, 116, 240),
    (168, 88, 248),  (248, 92, 196),  (138, 82, 42),   (128, 136, 152),
    (48, 56, 72),    (180, 248, 120), (255, 192, 148), (18, 42, 92),
    // Row 2: Pastels, Dark Shades & Earth
    (0, 0, 0),       (210, 216, 226), (140, 24, 38),   (168, 76, 18),
    (176, 142, 24),  (24, 112, 56),   (18, 116, 148),  (28, 58, 148),
    (92, 36, 148),   (156, 36, 108),  (82, 46, 22),    (84, 92, 108),
    (255, 156, 168), (255, 224, 168), (168, 240, 255), (216, 180, 254),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Brush,
    Eraser,
    Fill,
    Line,
    Rect,
    Circle,
    Spray,
    Pipette,
}

impl Tool {
    const ALL: [Tool; 8] = [
        Tool::Brush,
        Tool::Eraser,
        Tool::Fill,
        Tool::Line,
        Tool::Rect,
        Tool::Circle,
        Tool::Spray,
        Tool::Pipette,
    ];

    fn label(self) -> &'static str {
        match self {
            Tool::Brush => "B Brush",
            Tool::Eraser => "E Erase",
            Tool::Fill => "G Fill",
            Tool::Line => "L Line",
            Tool::Rect => "R Rect",
            Tool::Circle => "C Circ",
            Tool::Spray => "A Spray",
            Tool::Pipette => "I Pick",
        }
    }
}

struct PaintState {
    filename: String,
    pixels: Vec<u8>, // CANVAS_W * CANVAS_H * 3 (RGB)
    undo_stack: Vec<Vec<u8>>,
    redo_stack: Vec<Vec<u8>>,
    primary: (u8, u8, u8),
    secondary: (u8, u8, u8),
    tool: Tool,
    brush: i32,
    filled: bool,
    mirror_x: bool,
    show_grid: bool,
    status: String,
    dragging: bool,
    drag_btn_right: bool,
    drag_start: (i32, i32),
    drag_curr: (i32, i32),
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    rng: u64,
    dirty: bool,
}

impl PaintState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0x9A17_BEEF_1337_55AA;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn push_undo(&mut self) {
        if self.undo_stack.len() >= MAX_UNDO {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.pixels.clone());
        self.redo_stack.clear();
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo_stack.pop() {
            if self.redo_stack.len() >= MAX_UNDO {
                self.redo_stack.remove(0);
            }
            self.redo_stack.push(self.pixels.clone());
            self.pixels = prev;
            self.status = format!("Undo ({} restants)", self.undo_stack.len());
            self.dirty = true;
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(self.pixels.clone());
            self.pixels = next;
            self.status = format!("Redo ({} restants)", self.redo_stack.len());
            self.dirty = true;
        }
    }

    fn clear_canvas(&mut self) {
        self.push_undo();
        let bg = self.secondary;
        for chunk in self.pixels.chunks_exact_mut(3) {
            chunk[0] = bg.0;
            chunk[1] = bg.1;
            chunk[2] = bg.2;
        }
        self.status = String::from("Canvas efface.");
        self.dirty = true;
    }

    #[inline]
    fn get_px(&self, x: i32, y: i32) -> (u8, u8, u8) {
        if x < 0 || y < 0 || x >= CANVAS_W as i32 || y >= CANVAS_H as i32 {
            return (0, 0, 0);
        }
        let off = ((y as usize) * CANVAS_W + (x as usize)) * 3;
        (self.pixels[off], self.pixels[off + 1], self.pixels[off + 2])
    }

    #[inline]
    fn set_px_raw(&mut self, x: i32, y: i32, rgb: (u8, u8, u8)) {
        if x < 0 || y < 0 || x >= CANVAS_W as i32 || y >= CANVAS_H as i32 {
            return;
        }
        let off = ((y as usize) * CANVAS_W + (x as usize)) * 3;
        self.pixels[off] = rgb.0;
        self.pixels[off + 1] = rgb.1;
        self.pixels[off + 2] = rgb.2;
    }

    #[inline]
    fn set_px(&mut self, x: i32, y: i32, rgb: (u8, u8, u8)) {
        self.set_px_raw(x, y, rgb);
        if self.mirror_x {
            let mx = (CANVAS_W as i32 - 1) - x;
            self.set_px_raw(mx, y, rgb);
        }
    }

    fn draw_disc(&mut self, cx: i32, cy: i32, r: i32, rgb: (u8, u8, u8)) {
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    self.set_px(cx + dx, cy + dy, rgb);
                }
            }
        }
        self.dirty = true;
    }

    fn draw_stroke(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, r: i32, rgb: (u8, u8, u8)) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for i in 0..=steps {
            let x = x0 + ((x1 - x0) * i) / steps;
            let y = y0 + ((y1 - y0) * i) / steps;
            self.draw_disc(x, y, r, rgb);
        }
    }

    fn draw_spray(&mut self, cx: i32, cy: i32, rgb: (u8, u8, u8)) {
        let rad = (self.brush * 3).max(6);
        let r2 = rad * rad;
        let dots = (rad * 2).clamp(12, 60);
        for _ in 0..dots {
            let dx = ((self.next_rand() % (rad as u64 * 2 + 1)) as i32) - rad;
            let dy = ((self.next_rand() % (rad as u64 * 2 + 1)) as i32) - rad;
            if dx * dx + dy * dy <= r2 {
                self.set_px(cx + dx, cy + dy, rgb);
            }
        }
        self.dirty = true;
    }

    fn draw_rect_shape(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: (u8, u8, u8)) {
        let lx = x0.min(x1);
        let rx = x0.max(x1);
        let ty = y0.min(y1);
        let by = y0.max(y1);
        if self.filled {
            for y in ty..=by {
                for x in lx..=rx {
                    self.set_px(x, y, rgb);
                }
            }
        } else {
            let r = (self.brush / 2).max(0);
            self.draw_stroke(lx, ty, rx, ty, r, rgb);
            self.draw_stroke(lx, by, rx, by, r, rgb);
            self.draw_stroke(lx, ty, lx, by, r, rgb);
            self.draw_stroke(rx, ty, rx, by, r, rgb);
        }
        self.dirty = true;
    }

    fn draw_circle_shape(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: (u8, u8, u8)) {
        let cx = (x0 + x1) / 2;
        let cy = (y0 + y1) / 2;
        let rx = ((x1 - x0).abs() / 2).max(1);
        let ry = ((y1 - y0).abs() / 2).max(1);
        let rx2 = (rx as i64) * (rx as i64);
        let ry2 = (ry as i64) * (ry as i64);
        let rhs = rx2 * ry2;
        if self.filled {
            for dy in -ry..=ry {
                for dx in -rx..=rx {
                    let lhs = (dx as i64) * (dx as i64) * ry2 + (dy as i64) * (dy as i64) * rx2;
                    if lhs <= rhs {
                        self.set_px(cx + dx, cy + dy, rgb);
                    }
                }
            }
        } else {
            let thick = (self.brush as i64).max(1);
            let inner_rx = (rx as i64 - thick).max(0);
            let inner_ry = (ry as i64 - thick).max(0);
            let irx2 = inner_rx * inner_rx;
            let iry2 = inner_ry * inner_ry;
            let irhs = irx2 * iry2;
            for dy in -ry..=ry {
                for dx in -rx..=rx {
                    let d2x = (dx as i64) * (dx as i64);
                    let d2y = (dy as i64) * (dy as i64);
                    let out = d2x * ry2 + d2y * rx2 <= rhs;
                    let inn = inner_rx > 0 && inner_ry > 0 && (d2x * iry2 + d2y * irx2 < irhs);
                    if out && !inn {
                        self.set_px(cx + dx, cy + dy, rgb);
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn flood_fill(&mut self, sx: i32, sy: i32, fill_rgb: (u8, u8, u8)) {
        if sx < 0 || sy < 0 || sx >= CANVAS_W as i32 || sy >= CANVAS_H as i32 {
            return;
        }
        let target = self.get_px(sx, sy);
        if target == fill_rgb {
            return;
        }
        self.push_undo();
        let mut stack: Vec<(i32, i32)> = Vec::with_capacity(1024);
        stack.push((sx, sy));
        while let Some((x, y)) = stack.pop() {
            if x < 0 || y < 0 || x >= CANVAS_W as i32 || y >= CANVAS_H as i32 {
                continue;
            }
            if self.get_px(x, y) != target {
                continue;
            }
            let mut lx = x;
            while lx > 0 && self.get_px(lx - 1, y) == target {
                lx -= 1;
            }
            let mut rx = x;
            while rx + 1 < CANVAS_W as i32 && self.get_px(rx + 1, y) == target {
                rx += 1;
            }
            let mut span_above = false;
            let mut span_below = false;
            for cx in lx..=rx {
                self.set_px_raw(cx, y, fill_rgb);
                if y > 0 {
                    let m = self.get_px(cx, y - 1) == target;
                    if !span_above && m {
                        stack.push((cx, y - 1));
                        span_above = true;
                    } else if span_above && !m {
                        span_above = false;
                    }
                }
                if y + 1 < CANVAS_H as i32 {
                    let m = self.get_px(cx, y + 1) == target;
                    if !span_below && m {
                        stack.push((cx, y + 1));
                        span_below = true;
                    } else if span_below && !m {
                        span_below = false;
                    }
                }
            }
        }
        self.dirty = true;
    }

    fn save_iaz(&mut self) {
        let name = if self.filename.ends_with(".iaz") {
            self.filename.clone()
        } else {
            let base = self.filename.strip_suffix(".bmp").unwrap_or(&self.filename);
            format!("{}.iaz", base)
        };
        let comp = arnszip::compress(&self.pixels);
        let mut out = Vec::with_capacity(8 + comp.len());
        out.extend_from_slice(IAZ_MAGIC);
        out.extend_from_slice(&(CANVAS_W as u16).to_le_bytes());
        out.extend_from_slice(&(CANVAS_H as u16).to_le_bytes());
        out.extend_from_slice(&comp);
        let size = out.len();
        ramfs::write(&name, &out);
        self.status = format!("Sauve {} ({} B)", name, size);
        self.dirty = true;
    }

    fn export_bmp(&mut self) {
        let base = self
            .filename
            .strip_suffix(".iaz")
            .or_else(|| self.filename.strip_suffix(".bmp"))
            .unwrap_or(&self.filename);
        let name = format!("{}.bmp", base);

        let row_bytes = CANVAS_W * 3;
        let pad = (4 - (row_bytes % 4)) % 4;
        let stride = row_bytes + pad;
        let img_size = (stride * CANVAS_H) as u32;
        let file_size = 54 + img_size;

        let mut out = Vec::with_capacity(file_size as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&file_size.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(CANVAS_W as i32).to_le_bytes());
        out.extend_from_slice(&(CANVAS_H as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&img_size.to_le_bytes());
        out.extend_from_slice(&2835u32.to_le_bytes());
        out.extend_from_slice(&2835u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());

        for y in (0..CANVAS_H).rev() {
            let row = y * CANVAS_W * 3;
            for x in 0..CANVAS_W {
                let off = row + x * 3;
                out.push(self.pixels[off + 2]);
                out.push(self.pixels[off + 1]);
                out.push(self.pixels[off]);
            }
            for _ in 0..pad {
                out.push(0);
            }
        }
        ramfs::write(&name, &out);
        self.status = format!("Exporte {} ({} B)", name, out.len());
        self.dirty = true;
    }

    fn load_file(&mut self, name: &str) {
        self.filename = name.to_string();
        self.pixels = vec![16u8; CANVAS_W * CANVAS_H * 3];
        self.undo_stack.clear();
        self.redo_stack.clear();

        if let Some(data) = ramfs::read(name) {
            if data.len() >= 8 && &data[0..4] == IAZ_MAGIC {
                let w = u16::from_le_bytes([data[4], data[5]]) as usize;
                let h = u16::from_le_bytes([data[6], data[7]]) as usize;
                if let Ok(raw) = arnszip::decompress(&data[8..]) {
                    if raw.len() == w * h * 3 && w > 0 && h > 0 {
                        // Copy (or nearest-neighbor scale if old 320x180 .iaz)
                        for y in 0..CANVAS_H {
                            let sy = (y * h) / CANVAS_H;
                            for x in 0..CANVAS_W {
                                let sx = (x * w) / CANVAS_W;
                                let src = (sy * w + sx) * 3;
                                let dst = (y * CANVAS_W + x) * 3;
                                self.pixels[dst..dst + 3].copy_from_slice(&raw[src..src + 3]);
                            }
                        }
                        self.status = format!("Ouvert {} ({}x{})", name, w, h);
                        self.dirty = true;
                        return;
                    }
                }
            } else if data.len() >= 54 && &data[0..2] == b"BM" {
                let off_px = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
                let w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]).unsigned_abs() as usize;
                let h_raw = i32::from_le_bytes([data[22], data[23], data[24], data[25]]);
                let h = h_raw.unsigned_abs() as usize;
                let bpp = u16::from_le_bytes([data[28], data[29]]);
                if bpp == 24 && w > 0 && h > 0 {
                    let stride = (w * 3 + 3) & !3;
                    if off_px + stride * h <= data.len() {
                        for y in 0..CANVAS_H {
                            let sy = (y * h) / CANVAS_H;
                            let row_y = if h_raw > 0 { h - 1 - sy } else { sy };
                            for x in 0..CANVAS_W {
                                let sx = (x * w) / CANVAS_W;
                                let src = off_px + row_y * stride + sx * 3;
                                let dst = (y * CANVAS_W + x) * 3;
                                self.pixels[dst] = data[src + 2];
                                self.pixels[dst + 1] = data[src + 1];
                                self.pixels[dst + 2] = data[src];
                            }
                        }
                        self.status = format!("Ouvert BMP {} ({}x{})", name, w, h);
                        self.dirty = true;
                        return;
                    }
                }
            }
        }
        self.status = format!("Nouveau canvas HD ({}x{}) - {}", CANVAS_W, CANVAS_H, name);
        self.dirty = true;
    }
}

static STATE: Mutex<PaintState> = Mutex::new(PaintState {
    filename: String::new(),
    pixels: Vec::new(),
    undo_stack: Vec::new(),
    redo_stack: Vec::new(),
    primary: (52, 212, 248),
    secondary: (12, 14, 20),
    tool: Tool::Brush,
    brush: 3,
    filled: false,
    mirror_x: false,
    show_grid: false,
    status: String::new(),
    dragging: false,
    drag_btn_right: false,
    drag_start: (0, 0),
    drag_curr: (0, 0),
    prev_mx: 0,
    prev_my: 0,
    prev_left: false,
    rng: 0x9A17_0804,
    dirty: true,
});

fn canvas_layout(fb_w: usize, fb_h: usize) -> (usize, usize, usize) {
    let avail_w = fb_w.saturating_sub(SIDE_W + 16);
    let avail_h = fb_h.saturating_sub(TOP_H + BOT_H + 16);
    let scale = (avail_w / CANVAS_W).min(avail_h / CANVAS_H).max(1);
    let cw = CANVAS_W * scale;
    let ch = CANVAS_H * scale;
    let ox = SIDE_W + (avail_w.saturating_sub(cw)) / 2 + 8;
    let oy = TOP_H + (avail_h.saturating_sub(ch)) / 2 + 8;
    (ox, oy, scale)
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(arg: &str) {
    let name = if arg.is_empty() { "art.iaz" } else { arg };
    {
        let mut s = STATE.lock();
        s.load_file(name);
        s.primary = (52, 212, 248);
        s.secondary = (12, 14, 20);
        s.tool = Tool::Brush;
        s.brush = 3;
        s.filled = false;
        s.mirror_x = false;
        s.show_grid = false;
        s.dragging = false;
        s.prev_left = (mouse::state_hd().2 & 1) != 0;
        s.dirty = true;
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    match key {
        DecodedKey::Unicode('\x1b' | 'q' | 'Q') | DecodedKey::RawKey(KeyCode::Escape) => {
            s.pixels.clear();
            s.pixels.shrink_to_fit();
            s.undo_stack.clear();
            s.undo_stack.shrink_to_fit();
            s.redo_stack.clear();
            s.redo_stack.shrink_to_fit();
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('b' | 'B') => { s.tool = Tool::Brush; s.dirty = true; }
        DecodedKey::Unicode('e' | 'E') => { s.tool = Tool::Eraser; s.dirty = true; }
        DecodedKey::Unicode('g' | 'G') => { s.tool = Tool::Fill; s.dirty = true; }
        DecodedKey::Unicode('l' | 'L') => { s.tool = Tool::Line; s.dirty = true; }
        DecodedKey::Unicode('r' | 'R') => { s.tool = Tool::Rect; s.dirty = true; }
        DecodedKey::Unicode('c' | 'C') => { s.tool = Tool::Circle; s.dirty = true; }
        DecodedKey::Unicode('a' | 'A') => { s.tool = Tool::Spray; s.dirty = true; }
        DecodedKey::Unicode('i' | 'I') => { s.tool = Tool::Pipette; s.dirty = true; }
        DecodedKey::Unicode('f' | 'F') => { s.filled = !s.filled; s.dirty = true; }
        DecodedKey::Unicode('m' | 'M') => { s.mirror_x = !s.mirror_x; s.dirty = true; }
        DecodedKey::Unicode('t' | 'T' | '#') => { s.show_grid = !s.show_grid; s.dirty = true; }
        DecodedKey::Unicode('\t') => {
            let tmp = s.primary;
            s.primary = s.secondary;
            s.secondary = tmp;
            s.dirty = true;
        }
        DecodedKey::Unicode('[' | '-') => { s.brush = (s.brush - 1).max(1); s.dirty = true; }
        DecodedKey::Unicode(']' | '+' | '=') => { s.brush = (s.brush + 1).min(20); s.dirty = true; }
        DecodedKey::Unicode('z' | 'Z') => s.undo(),
        DecodedKey::Unicode('y' | 'Y') => s.redo(),
        DecodedKey::Unicode('k' | 'K') => s.clear_canvas(),
        DecodedKey::Unicode('s' | 'S') => s.save_iaz(),
        DecodedKey::Unicode('x' | 'X') => s.export_bmp(),
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w < 320 || fb_h < 200 {
        return;
    }
    let (ox, oy, scale) = canvas_layout(fb_w, fb_h);
    let (mx, my, btn) = mouse::state_hd();
    let wheel = mouse::take_scroll();
    let left = (btn & 1) != 0;
    let right = (btn & 2) != 0;

    let mut saved_sfx = false;
    {
        let mut s = STATE.lock();
        let clicked = left && !s.prev_left;
        s.prev_left = left;

        if wheel != 0 {
            s.brush = (s.brush + wheel as i32).clamp(1, 20);
            s.dirty = true;
        }

        // 1. Top palette bar click (32 swatches in 2 rows of 16)
        if (clicked || right) && my >= 4 && my < TOP_H as i32 && mx >= SIDE_W as i32 + 8 {
            let rel_x = (mx - SIDE_W as i32 - 8) as usize;
            let rel_y = (my - 4) as usize;
            let col = rel_x / 22;
            let row = rel_y / 22;
            if col < 16 && row < 2 {
                let idx = row * 16 + col;
                if right {
                    s.secondary = PALETTE[idx];
                } else {
                    s.primary = PALETTE[idx];
                }
                s.dirty = true;
            }
            s.dragging = false;
        } else if clicked && mx < SIDE_W as i32 && my >= TOP_H as i32 {
            // 2. Left sidebar tool & action buttons
            let rel_y = (my - TOP_H as i32 - 8) as usize;
            let slot = rel_y / 26;
            if slot < Tool::ALL.len() {
                s.tool = Tool::ALL[slot];
            } else {
                match slot - Tool::ALL.len() {
                    0 => s.filled = !s.filled,
                    1 => s.mirror_x = !s.mirror_x,
                    2 => s.show_grid = !s.show_grid,
                    3 => s.undo(),
                    4 => s.redo(),
                    5 => { s.save_iaz(); saved_sfx = true; }
                    6 => { s.export_bmp(); saved_sfx = true; }
                    7 => s.clear_canvas(),
                    _ => {}
                }
            }
            s.dirty = true;
            s.dragging = false;
        } else {
            // 3. Canvas interaction
            let cx = (mx - ox as i32) / scale as i32;
            let cy = (my - oy as i32) / scale as i32;
            let in_canvas = cx >= 0 && cy >= 0 && cx < CANVAS_W as i32 && cy < CANVAS_H as i32;
            let down = left || right;

            if down && in_canvas {
                let rgb = if right || s.tool == Tool::Eraser {
                    s.secondary
                } else {
                    s.primary
                };
                if !s.dragging {
                    s.dragging = true;
                    s.drag_btn_right = right;
                    s.drag_start = (cx, cy);
                    s.drag_curr = (cx, cy);
                    match s.tool {
                        Tool::Brush | Tool::Eraser => {
                            s.push_undo();
                            let r = s.brush;
                            s.draw_disc(cx, cy, r, rgb);
                        }
                        Tool::Spray => {
                            s.push_undo();
                            s.draw_spray(cx, cy, rgb);
                        }
                        Tool::Fill => {
                            s.flood_fill(cx, cy, rgb);
                        }
                        Tool::Pipette => {
                            let picked = s.get_px(cx, cy);
                            if right {
                                s.secondary = picked;
                            } else {
                                s.primary = picked;
                            }
                            s.status = format!("Pipette RGB({},{},{})", picked.0, picked.1, picked.2);
                            s.dirty = true;
                        }
                        Tool::Line | Tool::Rect | Tool::Circle => {
                            s.dirty = true;
                        }
                    }
                } else {
                    let prev = s.drag_curr;
                    s.drag_curr = (cx, cy);
                    match s.tool {
                        Tool::Brush | Tool::Eraser => {
                            let r = s.brush;
                            s.draw_stroke(prev.0, prev.1, cx, cy, r, rgb);
                        }
                        Tool::Spray => {
                            s.draw_spray(cx, cy, rgb);
                        }
                        Tool::Line | Tool::Rect | Tool::Circle => {
                            if prev != (cx, cy) {
                                s.dirty = true;
                            }
                        }
                        _ => {}
                    }
                }
            } else if !down && s.dragging {
                // Commit shape on release
                let rgb = if s.drag_btn_right { s.secondary } else { s.primary };
                let (x0, y0) = s.drag_start;
                let (x1, y1) = s.drag_curr;
                match s.tool {
                    Tool::Line => {
                        s.push_undo();
                        let r = (s.brush / 2).max(0);
                        s.draw_stroke(x0, y0, x1, y1, r, rgb);
                    }
                    Tool::Rect => {
                        s.push_undo();
                        s.draw_rect_shape(x0, y0, x1, y1, rgb);
                    }
                    Tool::Circle => {
                        s.push_undo();
                        s.draw_circle_shape(x0, y0, x1, y1, rgb);
                    }
                    _ => {}
                }
                s.dragging = false;
                s.dirty = true;
            }
        }

        if mx != s.prev_mx || my != s.prev_my {
            s.prev_mx = mx;
            s.prev_my = my;
            s.dirty = true;
        }

        if s.dirty {
            s.dirty = false;
            fb::with_fb(|f| render(&s, f, fb_w, fb_h, ox, oy, scale, mx, my));
        }
    }

    if saved_sfx {
        ac97::play_sfx(523, 784, 90, 0);
    }
}

fn render(
    s: &PaintState,
    f: &mut Framebuffer,
    fb_w: usize,
    fb_h: usize,
    ox: usize,
    oy: usize,
    scale: usize,
    mx: i32,
    my: i32,
) {
    f.clear(14, 18, 28);

    // Top Studio Header + 32-color palette
    f.fill_rect(0, 0, fb_w, TOP_H, 20, 26, 40);
    f.fill_rect(0, TOP_H - 1, fb_w, 1, 56, 189, 248);

    // Primary / Secondary color swatches (top-left)
    f.fill_rect(12, 8, 34, 24, s.primary.0, s.primary.1, s.primary.2);
    f.draw_rect_outline(12, 8, 34, 24, 255, 255, 255);
    f.fill_rect(50, 16, 26, 20, s.secondary.0, s.secondary.1, s.secondary.2);
    f.draw_rect_outline(50, 16, 26, 20, 160, 175, 200);
    f.draw_str_8x8(10, 38, "TAB:Swap", 145, 170, 200, 1);

    // 32 palette swatches
    for (i, &(r, g, b)) in PALETTE.iter().enumerate() {
        let row = i / 16;
        let col = i % 16;
        let sx = SIDE_W + 8 + col * 22;
        let sy = 4 + row * 22;
        f.fill_rect(sx, sy, 19, 19, r, g, b);
        if s.primary == (r, g, b) {
            f.draw_rect_outline(sx, sy, 19, 19, 255, 255, 255);
        } else {
            f.draw_rect_outline(sx, sy, 19, 19, 44, 54, 76);
        }
    }

    // Brush size & title on top-right
    let info_x = SIDE_W + 8 + 16 * 22 + 16;
    if info_x + 120 < fb_w {
        f.draw_str_8x8(info_x, 8, "ARNSPAINT STUDIO HD 2.0", 86, 224, 255, 1);
        let btxt = format!("Brush:{}px  Undo:{}  File:{}", s.brush, s.undo_stack.len(), s.filename);
        f.draw_str_8x8(info_x, 26, &btxt, 210, 224, 244, 1);
    }

    // Left Sidebar
    f.fill_rect(0, TOP_H, SIDE_W, fb_h.saturating_sub(TOP_H + BOT_H), 18, 24, 38);
    f.fill_rect(SIDE_W - 1, TOP_H, 1, fb_h.saturating_sub(TOP_H + BOT_H), 44, 62, 92);

    let mut y = TOP_H + 8;
    for &t in &Tool::ALL {
        let sel = s.tool == t;
        let bg = if sel { (42, 78, 128) } else { (26, 34, 52) };
        let bd = if sel { (96, 224, 255) } else { (56, 70, 96) };
        f.fill_rect(6, y, SIDE_W - 12, 22, bg.0, bg.1, bg.2);
        f.draw_rect_outline(6, y, SIDE_W - 12, 22, bd.0, bd.1, bd.2);
        f.draw_str_8x8(12, y + 7, t.label(), 235, 244, 255, 1);
        y += 26;
    }

    let actions: [(&str, bool); 8] = [
        ("F Fill", s.filled),
        ("M Mirr", s.mirror_x),
        ("T Grid", s.show_grid),
        ("Z Undo", false),
        ("Y Redo", false),
        ("S .IAZ", false),
        ("X .BMP", false),
        ("K Clr", false),
    ];
    for (lbl, active) in actions {
        if y + 22 > fb_h.saturating_sub(BOT_H) {
            break;
        }
        let bg = if active { (36, 98, 72) } else { (24, 30, 46) };
        let bd = if active { (74, 244, 160) } else { (52, 64, 88) };
        f.fill_rect(6, y, SIDE_W - 12, 22, bg.0, bg.1, bg.2);
        f.draw_rect_outline(6, y, SIDE_W - 12, 22, bd.0, bd.1, bd.2);
        f.draw_str_8x8(12, y + 7, lbl, 220, 232, 248, 1);
        y += 26;
    }

    // Canvas border + pixels
    let cw = CANVAS_W * scale;
    let ch = CANVAS_H * scale;
    f.draw_rect_outline(ox.saturating_sub(1), oy.saturating_sub(1), cw + 2, ch + 2, 72, 102, 148);
    for cy in 0..CANVAS_H {
        let py = oy + cy * scale;
        let row = cy * CANVAS_W * 3;
        for cx in 0..CANVAS_W {
            let off = row + cx * 3;
            f.fill_rect(ox + cx * scale, py, scale, scale, s.pixels[off], s.pixels[off + 1], s.pixels[off + 2]);
        }
    }

    // Optional grid & symmetry guide
    if s.show_grid {
        let step = 16 * scale;
        let mut gx = ox + step;
        while gx < ox + cw {
            f.fill_rect(gx, oy, 1, ch, 46, 56, 76);
            gx += step;
        }
        let mut gy = oy + step;
        while gy < oy + ch {
            f.fill_rect(ox, gy, cw, 1, 46, 56, 76);
            gy += step;
        }
    }
    if s.mirror_x {
        f.fill_rect(ox + cw / 2, oy, 1, ch, 56, 220, 248);
    }

    // Live shape preview while dragging Line / Rect / Circle
    if s.dragging && matches!(s.tool, Tool::Line | Tool::Rect | Tool::Circle) {
        let (x0, y0) = s.drag_start;
        let (x1, y1) = s.drag_curr;
        let sx0 = ox + (x0.clamp(0, CANVAS_W as i32 - 1) as usize) * scale;
        let sy0 = oy + (y0.clamp(0, CANVAS_H as i32 - 1) as usize) * scale;
        let sx1 = ox + (x1.clamp(0, CANVAS_W as i32 - 1) as usize) * scale;
        let sy1 = oy + (y1.clamp(0, CANVAS_H as i32 - 1) as usize) * scale;
        let lx = sx0.min(sx1);
        let ty = sy0.min(sy1);
        let rw = sx0.abs_diff(sx1).max(scale);
        let rh = sy0.abs_diff(sy1).max(scale);
        f.draw_rect_outline(lx, ty, rw, rh, 255, 255, 120);
    }

    // Bottom Status Bar
    let by = fb_h.saturating_sub(BOT_H);
    f.fill_rect(0, by, fb_w, BOT_H, 16, 22, 34);
    f.draw_str_8x8(10, by + 8, &s.status, 180, 215, 250, 1);
    f.draw_str_8x8(
        fb_w.saturating_sub(340),
        by + 8,
        "Molette/[]: Taille | Clic droit: 2e coul | ESC: Quitter",
        130,
        155,
        185,
        1,
    );

    // Cursor (brush outline on canvas, pointer on UI)
    let cx = mx.clamp(0, fb_w as i32 - 1) as usize;
    let cy = my.clamp(0, fb_h as i32 - 1) as usize;
    if cx >= ox && cx < ox + cw && cy >= oy && cy < oy + ch {
        let rad = (s.brush as usize * scale).max(3);
        f.draw_rect_outline(cx.saturating_sub(rad), cy.saturating_sub(rad), rad * 2, rad * 2, 255, 255, 255);
    } else {
        f.fill_rect(cx, cy, 2, 12, 255, 255, 255);
        f.fill_rect(cx, cy, 12, 2, 255, 255, 255);
    }
}
