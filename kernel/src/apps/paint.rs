use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{arnszip, mouse, ramfs};

const HUD_H: usize = 32;
const CANVAS_W: usize = 320;
const CANVAS_H: usize = 180;
const IAZ_MAGIC: &[u8; 4] = b"IAZ1";

static ACTIVE: AtomicBool = AtomicBool::new(false);

const PALETTE: [(u8, u8, u8); 16] = [
    (0, 0, 0),       // 0 Black
    (255, 255, 255), // 1 White
    (235, 52, 64),   // 2 Red
    (248, 148, 44),  // 3 Orange
    (250, 226, 60),  // 4 Yellow
    (72, 220, 108),  // 5 Green
    (52, 212, 248),  // 6 Cyan
    (56, 116, 240),  // 7 Blue
    (168, 88, 248),  // 8 Purple
    (248, 92, 196),  // 9 Pink
    (138, 82, 42),   // 10 Brown
    (128, 136, 152), // 11 Gray
    (48, 56, 72),    // 12 Dark Slate
    (180, 248, 120), // 13 Lime
    (255, 192, 148), // 14 Peach
    (18, 42, 92),    // 15 Navy
];

struct PaintState {
    filename: String,
    pixels: Vec<u8>, // CANVAS_W * CANVAS_H * 3 (RGB)
    color_idx: usize,
    brush: i32,
    status: String,
    prev_mx: i32,
    prev_my: i32,
    prev_draw: bool,
    dirty: bool,
}

impl PaintState {
    fn clear(&mut self) {
        self.pixels.fill(16);
        self.dirty = true;
    }

    fn set_px(&mut self, x: i32, y: i32, rgb: (u8, u8, u8)) {
        if x < 0 || y < 0 || x >= CANVAS_W as i32 || y >= CANVAS_H as i32 {
            return;
        }
        let off = ((y as usize) * CANVAS_W + (x as usize)) * 3;
        self.pixels[off] = rgb.0;
        self.pixels[off + 1] = rgb.1;
        self.pixels[off + 2] = rgb.2;
    }

    fn draw_brush(&mut self, cx: i32, cy: i32, rgb: (u8, u8, u8)) {
        let r = self.brush;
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

    fn draw_stroke(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: (u8, u8, u8)) {
        let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
        for i in 0..=steps {
            let x = x0 + ((x1 - x0) * i) / steps;
            let y = y0 + ((y1 - y0) * i) / steps;
            self.draw_brush(x, y, rgb);
        }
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
        self.status = format!("Saved {} ({} B)", name, size);
        self.dirty = true;
    }

    fn export_bmp(&mut self) {
        let base = self
            .filename
            .strip_suffix(".iaz")
            .or_else(|| self.filename.strip_suffix(".bmp"))
            .unwrap_or(&self.filename);
        let name = format!("{}.bmp", base);

        // Standard 24-bit uncompressed Windows BMP (bottom-up BGR, 4-byte row padding)
        let row_bytes = CANVAS_W * 3;
        let pad = (4 - (row_bytes % 4)) % 4;
        let stride = row_bytes + pad;
        let img_size = (stride * CANVAS_H) as u32;
        let file_size = 54 + img_size;

        let mut bmp = Vec::with_capacity(file_size as usize);
        // BITMAPFILEHEADER (14 bytes)
        bmp.extend_from_slice(b"BM");
        bmp.extend_from_slice(&file_size.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&54u32.to_le_bytes());
        // BITMAPINFOHEADER (40 bytes)
        bmp.extend_from_slice(&40u32.to_le_bytes());
        bmp.extend_from_slice(&(CANVAS_W as i32).to_le_bytes());
        bmp.extend_from_slice(&(CANVAS_H as i32).to_le_bytes());
        bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
        bmp.extend_from_slice(&24u16.to_le_bytes()); // bpp
        bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        bmp.extend_from_slice(&img_size.to_le_bytes());
        bmp.extend_from_slice(&2835i32.to_le_bytes());
        bmp.extend_from_slice(&2835i32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());
        bmp.extend_from_slice(&0u32.to_le_bytes());

        for y in (0..CANVAS_H).rev() {
            let row = y * CANVAS_W * 3;
            for x in 0..CANVAS_W {
                let off = row + x * 3;
                bmp.push(self.pixels[off + 2]); // B
                bmp.push(self.pixels[off + 1]); // G
                bmp.push(self.pixels[off]);     // R
            }
            for _ in 0..pad {
                bmp.push(0);
            }
        }

        let size = bmp.len();
        ramfs::write(&name, &bmp);
        self.status = format!("Exported {} ({} B)", name, size);
        self.dirty = true;
    }

    fn load_file(&mut self, name: &str) {
        self.filename = name.to_string();
        self.pixels = vec![16u8; CANVAS_W * CANVAS_H * 3];
        self.status = format!("Canvas: {}", name);
        let Some(data) = ramfs::read(name) else {
            return;
        };

        if data.len() >= 8 && &data[0..4] == IAZ_MAGIC {
            let w = u16::from_le_bytes([data[4], data[5]]) as usize;
            let h = u16::from_le_bytes([data[6], data[7]]) as usize;
            if w == CANVAS_W && h == CANVAS_H {
                if let Ok(raw) = arnszip::decompress(&data[8..]) {
                    if raw.len() == self.pixels.len() {
                        self.pixels = raw;
                        self.status = format!("Loaded {} ({} B .iaz)", name, data.len());
                    }
                }
            }
        } else if data.len() >= 54 && &data[0..2] == b"BM" {
            let off = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
            let w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]) as usize;
            let h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]) as usize;
            let bpp = u16::from_le_bytes([data[28], data[29]]);
            if bpp == 24 && w == CANVAS_W && h == CANVAS_H {
                let row_bytes = w * 3;
                let stride = row_bytes + ((4 - (row_bytes % 4)) % 4);
                if off + stride * h <= data.len() {
                    for y in 0..h {
                        let src_row = off + (h - 1 - y) * stride;
                        let dst_row = y * w * 3;
                        for x in 0..w {
                            self.pixels[dst_row + x * 3] = data[src_row + x * 3 + 2];
                            self.pixels[dst_row + x * 3 + 1] = data[src_row + x * 3 + 1];
                            self.pixels[dst_row + x * 3 + 2] = data[src_row + x * 3];
                        }
                    }
                    self.status = format!("Loaded {} (.bmp)", name);
                }
            }
        }
    }
}

static STATE: Mutex<PaintState> = Mutex::new(PaintState {
    filename: String::new(),
    pixels: Vec::new(),
    color_idx: 1,
    brush: 2,
    status: String::new(),
    prev_mx: -1,
    prev_my: -1,
    prev_draw: false,
    dirty: true,
});

fn canvas_layout(fb_w: usize, fb_h: usize) -> (usize, usize, usize) {
    let scale = (fb_w / CANVAS_W)
        .min(fb_h.saturating_sub(HUD_H + 16) / CANVAS_H)
        .max(1);
    let ox = (fb_w.saturating_sub(CANVAS_W * scale)) / 2;
    let oy = HUD_H + (fb_h.saturating_sub(HUD_H + CANVAS_H * scale)) / 2;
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
        s.color_idx = 6; // Cyan default
        s.brush = 2;
        s.prev_draw = false;
        s.dirty = true;
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let (ox, oy, scale) = canvas_layout(fb_w, fb_h);
    let (raw_x, raw_y, buttons) = mouse::state();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;
    let right = (buttons & 0x02) != 0;

    let mut s = STATE.lock();
    if left && my < HUD_H as i32 {
        // Palette click (16 swatches starting at x=8, each 20px)
        if mx >= 8 && mx < 8 + 16 * 20 {
            s.color_idx = ((mx - 8) / 20) as usize;
            s.dirty = true;
        }
        s.prev_draw = false;
    } else if left || right {
        let cx = (mx - ox as i32) / scale as i32;
        let cy = (my - oy as i32) / scale as i32;
        let rgb = if right { (16, 16, 16) } else { PALETTE[s.color_idx] };
        if s.prev_draw {
            let px = (s.prev_mx - ox as i32) / scale as i32;
            let py = (s.prev_my - oy as i32) / scale as i32;
            s.draw_stroke(px, py, cx, cy, rgb);
        } else {
            s.draw_brush(cx, cy, rgb);
        }
        s.prev_draw = true;
    } else {
        s.prev_draw = false;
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

fn render(
    s: &PaintState,
    f: &mut Framebuffer,
    fb_w: usize,
    _fb_h: usize,
    ox: usize,
    oy: usize,
    scale: usize,
    mx: i32,
    my: i32,
) {
    f.clear(10, 14, 22);

    // Top HUD bar
    f.fill_rect(0, 0, fb_w, HUD_H, 20, 28, 46);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);

    // 16 color swatches
    for (i, &(r, g, b)) in PALETTE.iter().enumerate() {
        let sx = 8 + i * 20;
        f.fill_rect(sx, 6, 16, 18, r, g, b);
        if i == s.color_idx {
            f.draw_rect_outline(sx - 1, 5, 18, 20, 255, 255, 255);
        }
    }

    let hud = format!(
        "Br:{} (+-) | F2:Save .iaz | F3:Export .bmp | C:Clr | Q:Quit | {}",
        s.brush, s.status
    );
    f.draw_str_8x8(8 + 16 * 20 + 10, 11, &hud, 220, 240, 255, 1);

    // Canvas border & pixels
    f.draw_rect_outline(
        ox.saturating_sub(1),
        oy.saturating_sub(1),
        CANVAS_W * scale + 2,
        CANVAS_H * scale + 2,
        70,
        110,
        160,
    );
    for y in 0..CANVAS_H {
        let py = oy + y * scale;
        let row = y * CANVAS_W * 3;
        for x in 0..CANVAS_W {
            let off = row + x * 3;
            f.fill_rect(
                ox + x * scale,
                py,
                scale,
                scale,
                s.pixels[off],
                s.pixels[off + 1],
                s.pixels[off + 2],
            );
        }
    }

    // Crosshair cursor
    let cx = mx.max(0) as usize;
    let cy = my.max(0) as usize;
    for d in 0..=8usize {
        if cx + d >= 4 {
            f.put_pixel(cx + d - 4, cy, 255, 255, 255);
        }
        if cy + d >= 4 {
            f.put_pixel(cx, cy + d - 4, 255, 255, 255);
        }
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    match key {
        DecodedKey::Unicode('\x1b' | 'q' | 'Q') | DecodedKey::RawKey(KeyCode::Escape) => {
            ACTIVE.store(false, Ordering::Relaxed);
            s.pixels = Vec::new();
        }
        DecodedKey::RawKey(KeyCode::F2) => s.save_iaz(),
        DecodedKey::RawKey(KeyCode::F3) => s.export_bmp(),
        DecodedKey::Unicode('c' | 'C') => s.clear(),
        DecodedKey::Unicode('+' | '=' | ']') => {
            s.brush = (s.brush + 1).min(12);
            s.dirty = true;
        }
        DecodedKey::Unicode('-' | '[') => {
            s.brush = (s.brush - 1).max(1);
            s.dirty = true;
        }
        DecodedKey::Unicode(d @ '1'..='9') => {
            s.color_idx = (d as u8 - b'1') as usize;
            s.dirty = true;
        }
        _ => {}
    }
}
