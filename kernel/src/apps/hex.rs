//! ArnsHex — Native HD True-Color Hex Viewer & Binary Inspector for ArnsOS.
//!
//! Features:
//! - 3-pane Tokyo Night HD layout: Offset | 16 Hex Bytes (8+8) | ASCII Preview + Scrollbar
//! - Color-coded byte classes (NULL, control, printable ASCII, high binary)
//! - Live Data Inspector bar: u8, i8, u16 LE, u32 LE, binary bits at cursor
//! - Instant O(1) rendering on multi-megabyte files (ArnsFS & FAT32/USB)
//! - Full keyboard navigation + Goto Offset (G) + ASCII/Hex Find (F/N) + Mouse click & wheel

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::vga_buffer;

const TOP_BAR_H: usize = 28;
const HDR_BAR_H: usize = 22;
const INSP_BAR_H: usize = 24;
const BOT_BAR_H: usize = 22;
const ROW_H: usize = 16;
const SCROLLBAR_W: usize = 10;
const BYTES_PER_ROW: usize = 16;

// Tokyo Night Palette
const BG_MAIN: (u8, u8, u8) = (20, 22, 32);
const BG_TOP: (u8, u8, u8) = (15, 17, 26);
const BG_HDR: (u8, u8, u8) = (26, 30, 46);
const BG_CUR_ROW: (u8, u8, u8) = (30, 35, 54);
const BG_SEL: (u8, u8, u8) = (64, 96, 168);
const BG_INSP: (u8, u8, u8) = (22, 26, 40);
const COL_BORDER: (u8, u8, u8) = (48, 56, 82);
const COL_ACCENT: (u8, u8, u8) = (122, 162, 247);
const COL_OFF: (u8, u8, u8) = (100, 112, 155);
const COL_OFF_CUR: (u8, u8, u8) = (195, 208, 250);
const COL_NULL: (u8, u8, u8) = (70, 78, 108);
const COL_ASCII: (u8, u8, u8) = (125, 207, 255);
const COL_CTRL: (u8, u8, u8) = (224, 175, 104);
const COL_HIGH: (u8, u8, u8) = (187, 154, 247);
const COL_TEXT: (u8, u8, u8) = (218, 226, 250);
const COL_GREEN: (u8, u8, u8) = (158, 206, 106);

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptMode {
    None,
    Goto,
    Find,
}

struct HexState {
    filename: String,
    storage: &'static str,
    data: Vec<u8>,
    cursor: usize,
    scroll_row: usize,
    prompt: PromptMode,
    prompt_buf: String,
    last_search: Vec<u8>,
    status_msg: Option<String>,
    mouse_x: i32,
    mouse_y: i32,
    prev_mouse_left: bool,
    dirty: bool,
}

impl HexState {
    const fn new_const() -> Self {
        Self {
            filename: String::new(),
            storage: "ArnsFS",
            data: Vec::new(),
            cursor: 0,
            scroll_row: 0,
            prompt: PromptMode::None,
            prompt_buf: String::new(),
            last_search: Vec::new(),
            status_msg: None,
            mouse_x: 400,
            mouse_y: 300,
            prev_mouse_left: false,
            dirty: false,
        }
    }

    fn total_rows(&self) -> usize {
        if self.data.is_empty() {
            1
        } else {
            (self.data.len() + BYTES_PER_ROW - 1) / BYTES_PER_ROW
        }
    }

    fn view_rows(fb_h: usize) -> usize {
        fb_h.saturating_sub(TOP_BAR_H + HDR_BAR_H + INSP_BAR_H + BOT_BAR_H + 4) / ROW_H
    }

    fn load(&mut self, filename: &str, storage: &'static str, data: Vec<u8>) {
        self.filename = filename.to_string();
        self.storage = storage;
        self.data = data;
        self.cursor = 0;
        self.scroll_row = 0;
        self.prompt = PromptMode::None;
        self.prompt_buf.clear();
        self.last_search.clear();
        self.status_msg = Some(format!(
            "Opened '{}' ({} B | 0x{:X} bytes)",
            self.filename,
            self.data.len(),
            self.data.len()
        ));
        self.prev_mouse_left = false;
        self.dirty = true;
    }

    fn adjust_scroll(&mut self, vis_rows: usize) {
        let cur_row = self.cursor / BYTES_PER_ROW;
        if cur_row < self.scroll_row {
            self.scroll_row = cur_row;
        } else if cur_row >= self.scroll_row + vis_rows {
            self.scroll_row = cur_row - vis_rows + 1;
        }
    }

    fn find_next(&mut self, needle: &[u8], from_next: bool) {
        if needle.is_empty() || self.data.len() < needle.len() {
            self.status_msg = Some(String::from("Not found"));
            self.dirty = true;
            return;
        }
        let start = if from_next {
            (self.cursor + 1).min(self.data.len())
        } else {
            self.cursor
        };
        // Search from `start` to end, then wrap around from 0
        if let Some(rel) = find_bytes(&self.data[start..], needle) {
            self.cursor = start + rel;
            self.status_msg = Some(format!("Found at 0x{:08X}", self.cursor));
            self.dirty = true;
            return;
        }
        if start > 0 {
            let wrap_end = (start + needle.len()).min(self.data.len());
            if let Some(pos) = find_bytes(&self.data[..wrap_end], needle) {
                self.cursor = pos;
                self.status_msg = Some(format!("Found (wrapped) at 0x{:08X}", self.cursor));
                self.dirty = true;
                return;
            }
        }
        self.status_msg = Some(String::from("Pattern not found"));
        self.dirty = true;
    }

    fn render(&mut self) {
        let (fb_w, fb_h) = fb::dimensions();
        if fb_w < 320 || fb_h < 200 {
            return;
        }
        let vis_rows = Self::view_rows(fb_h).max(1);
        self.adjust_scroll(vis_rows);

        // Column pixel X positions
        let off_x = 12usize;
        let hex_x = 100usize;
        let asc_x = hex_x + 16 * 24 + 22;
        let grid_y = TOP_BAR_H + HDR_BAR_H + 2;

        fb::with_fb(|f| {
            f.clear(BG_MAIN.0, BG_MAIN.1, BG_MAIN.2);

            // 1. Top Title Bar
            f.fill_rect(0, 0, fb_w, TOP_BAR_H, BG_TOP.0, BG_TOP.1, BG_TOP.2);
            f.fill_rect(0, TOP_BAR_H - 1, fb_w, 1, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2);
            let title_l = format!(
                "ArnsHex | {} [{}] | {} B ({} KiB)",
                self.filename,
                self.storage,
                self.data.len(),
                self.data.len() / 1024
            );
            f.draw_str_8x8(10, 10, &title_l, COL_TEXT.0, COL_TEXT.1, COL_TEXT.2, 1);

            let pct = if self.data.is_empty() {
                100
            } else {
                ((self.cursor as u64 * 100) / self.data.len() as u64).min(100)
            };
            let title_r = format!("Offset 0x{:08X} ({}%)", self.cursor, pct);
            let rx = fb_w.saturating_sub(title_r.len() * 8 + 10);
            f.draw_str_8x8(rx, 10, &title_r, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2, 1);

            // 2. Column Header Bar
            let hy = TOP_BAR_H;
            f.fill_rect(0, hy, fb_w, HDR_BAR_H, BG_HDR.0, BG_HDR.1, BG_HDR.2);
            f.fill_rect(0, hy + HDR_BAR_H - 1, fb_w, 1, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);
            f.draw_str_8x8(off_x, hy + 7, "OFFSET", COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2, 1);
            for col in 0..16usize {
                let bx = hex_x + col * 24 + if col >= 8 { 12 } else { 0 };
                let lbl = format!("{:02X}", col);
                let is_cur_col = !self.data.is_empty() && (self.cursor % 16) == col;
                let col_rgb = if is_cur_col { (255, 235, 130) } else { COL_OFF };
                f.draw_str_8x8(bx, hy + 7, &lbl, col_rgb.0, col_rgb.1, col_rgb.2, 1);
            }
            if asc_x + 128 < fb_w {
                f.draw_str_8x8(asc_x, hy + 7, "ASCII", COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2, 1);
            }

            // Vertical separators
            let body_h = fb_h.saturating_sub(TOP_BAR_H + HDR_BAR_H + INSP_BAR_H + BOT_BAR_H);
            f.fill_rect(hex_x - 10, TOP_BAR_H, 1, HDR_BAR_H + body_h, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);
            if asc_x + 128 < fb_w {
                f.fill_rect(asc_x - 10, TOP_BAR_H, 1, HDR_BAR_H + body_h, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);
            }

            // 3. Hex + ASCII Rows
            let total_rows = self.total_rows();
            let cur_row = self.cursor / BYTES_PER_ROW;
            for vr in 0..vis_rows {
                let row = self.scroll_row + vr;
                if row >= total_rows {
                    break;
                }
                let py = grid_y + vr * ROW_H;
                let base_off = row * BYTES_PER_ROW;
                let is_cur_row = row == cur_row && !self.data.is_empty();

                if is_cur_row {
                    f.fill_rect(0, py, fb_w.saturating_sub(SCROLLBAR_W), ROW_H, BG_CUR_ROW.0, BG_CUR_ROW.1, BG_CUR_ROW.2);
                }

                // Offset column
                let off_s = format!("{:08X}", base_off);
                let ocol = if is_cur_row { COL_OFF_CUR } else { COL_OFF };
                f.draw_str_8x8(off_x, py + 4, &off_s, ocol.0, ocol.1, ocol.2, 1);

                // 16 Hex bytes + ASCII chars
                for col in 0..BYTES_PER_ROW {
                    let idx = base_off + col;
                    if idx >= self.data.len() {
                        break;
                    }
                    let b = self.data[idx];
                    let is_sel = idx == self.cursor;
                    let bx = hex_x + col * 24 + if col >= 8 { 12 } else { 0 };

                    let bcol = if is_sel {
                        (255, 255, 255)
                    } else if b == 0 {
                        COL_NULL
                    } else if (0x20..=0x7E).contains(&b) {
                        COL_ASCII
                    } else if b < 0x20 || b == 0x7F {
                        COL_CTRL
                    } else {
                        COL_HIGH
                    };

                    if is_sel {
                        f.fill_rect(bx - 2, py + 1, 20, ROW_H - 2, BG_SEL.0, BG_SEL.1, BG_SEL.2);
                    }
                    let hex_s = format!("{:02X}", b);
                    f.draw_str_8x8(bx, py + 4, &hex_s, bcol.0, bcol.1, bcol.2, 1);

                    // ASCII pane
                    if asc_x + 128 < fb_w {
                        let ax = asc_x + col * 8;
                        if is_sel {
                            f.fill_rect(ax, py + 1, 8, ROW_H - 2, BG_SEL.0, BG_SEL.1, BG_SEL.2);
                        }
                        let ch_b = if (0x20..=0x7E).contains(&b) { b } else { b'.' };
                        let ch_arr = [ch_b];
                        let ch_s = core::str::from_utf8(&ch_arr).unwrap_or(".");
                        let acol = if is_sel {
                            (255, 255, 255)
                        } else if (0x20..=0x7E).contains(&b) {
                            COL_TEXT
                        } else {
                            COL_NULL
                        };
                        f.draw_str_8x8(ax, py + 4, ch_s, acol.0, acol.1, acol.2, 1);
                    }
                }
            }

            // 4. Right Scrollbar
            let sb_x = fb_w.saturating_sub(SCROLLBAR_W);
            let sb_y = TOP_BAR_H + HDR_BAR_H;
            f.fill_rect(sb_x, sb_y, SCROLLBAR_W, body_h, BG_TOP.0, BG_TOP.1, BG_TOP.2);
            let thumb_h = ((vis_rows * body_h) / total_rows.max(1)).clamp(20, body_h.max(20));
            let max_sr = total_rows.saturating_sub(vis_rows).max(1);
            let thumb_y = sb_y + ((self.scroll_row.min(max_sr) * body_h.saturating_sub(thumb_h)) / max_sr);
            f.fill_rect(sb_x + 2, thumb_y, SCROLLBAR_W - 4, thumb_h, 74, 88, 130);

            // 5. Live Data Inspector Bar
            let iy = fb_h - BOT_BAR_H - INSP_BAR_H;
            f.fill_rect(0, iy, fb_w, INSP_BAR_H, BG_INSP.0, BG_INSP.1, BG_INSP.2);
            f.fill_rect(0, iy, fb_w, 1, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);
            if !self.data.is_empty() && self.cursor < self.data.len() {
                let b0 = self.data[self.cursor];
                let u16_le = if self.cursor + 2 <= self.data.len() {
                    format!("0x{:04X} ({})", u16::from_le_bytes([b0, self.data[self.cursor + 1]]), u16::from_le_bytes([b0, self.data[self.cursor + 1]]))
                } else {
                    String::from("-")
                };
                let u32_le = if self.cursor + 4 <= self.data.len() {
                    let v = u32::from_le_bytes([
                        b0,
                        self.data[self.cursor + 1],
                        self.data[self.cursor + 2],
                        self.data[self.cursor + 3],
                    ]);
                    format!("0x{:08X} ({})", v, v)
                } else {
                    String::from("-")
                };
                let insp = format!(
                    "u8: {} (0x{:02X}) | i8: {} | bin: {:08b} | u16 LE: {} | u32 LE: {}",
                    b0, b0, b0 as i8, b0, u16_le, u32_le
                );
                let max_c = fb_w.saturating_sub(20) / 8;
                let disp = if insp.len() > max_c { &insp[..max_c] } else { insp.as_str() };
                f.draw_str_8x8(10, iy + 8, disp, COL_GREEN.0, COL_GREEN.1, COL_GREEN.2, 1);
            } else {
                f.draw_str_8x8(10, iy + 8, "(empty file)", COL_OFF.0, COL_OFF.1, COL_OFF.2, 1);
            }

            // 6. Bottom Status / Prompt Bar
            let by = fb_h - BOT_BAR_H;
            f.fill_rect(0, by, fb_w, BOT_BAR_H, BG_TOP.0, BG_TOP.1, BG_TOP.2);
            f.fill_rect(0, by, fb_w, 1, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);
            match self.prompt {
                PromptMode::Goto => {
                    let s = format!(" Goto offset (hex 0x... or dec): {}_  (Enter: jump, Esc: cancel)", self.prompt_buf);
                    f.draw_str_8x8(8, by + 7, &s, 125, 207, 255, 1);
                }
                PromptMode::Find => {
                    let s = format!(" Find (ASCII or 0xHEX like 0xFFD8): {}_  (Enter: search, Esc: cancel)", self.prompt_buf);
                    f.draw_str_8x8(8, by + 7, &s, 255, 225, 110, 1);
                }
                PromptMode::None => {
                    let msg = self.status_msg.as_deref().unwrap_or(
                        "Arrows/PgUp/PgDn/Home/End/Wheel:Nav  G:Goto  F:Find  N:Next  Click:Select  Esc/Q:Quit"
                    );
                    let mcol = if self.status_msg.is_some() { COL_GREEN } else { COL_OFF_CUR };
                    f.draw_str_8x8(10, by + 7, msg, mcol.0, mcol.1, mcol.2, 1);
                }
            }

            // 7. Crisp HD Mouse Arrow Cursor
            draw_arrow_cursor(f, self.mouse_x, self.mouse_y);
        });

        self.dirty = false;
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_search_pattern(s: &str) -> Vec<u8> {
    let t = s.trim();
    if let Some(hex_raw) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        let clean: Vec<u8> = hex_raw.bytes().filter(|b| b.is_ascii_hexdigit()).collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i + 1 < clean.len() {
            if let Ok(h) = core::str::from_utf8(&clean[i..i + 2]) {
                if let Ok(val) = u8::from_str_radix(h, 16) {
                    out.push(val);
                }
            }
            i += 2;
        }
        return out;
    }
    t.as_bytes().to_vec()
}

fn draw_arrow_cursor(f: &mut Framebuffer, mx: i32, my: i32) {
    const SHAPE: [&[u8]; 14] = [
        b"X",
        b"XX",
        b"X.X",
        b"X..X",
        b"X...X",
        b"X....X",
        b"X.....X",
        b"X......X",
        b"X.......X",
        b"X.....XXXX",
        b"X..X..X",
        b"X.X X..X",
        b"XX   X..X",
        b"X     XX",
    ];
    let bx = mx.max(0) as usize;
    let by = my.max(0) as usize;
    for (dy, row) in SHAPE.iter().enumerate() {
        for (dx, &c) in row.iter().enumerate() {
            match c {
                b'X' => f.put_pixel(bx + dx, by + dy, 0, 0, 0),
                b'.' => f.put_pixel(bx + dx, by + dy, 255, 255, 255),
                _ => {}
            }
        }
    }
}

static STATE: Mutex<HexState> = Mutex::new(HexState::new_const());

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Format a byte slice as a classic 16-byte/row hex + ASCII dump string.
pub fn dump_to_string(data: &[u8], max_bytes: Option<usize>) -> String {
    use core::fmt::Write;
    let cap = max_bytes.unwrap_or(256 * 1024).min(data.len());
    let slice = &data[..cap];
    let mut out = String::with_capacity((cap / 16 + 2) * 80);
    for (row, chunk) in slice.chunks(16).enumerate() {
        let _ = write!(out, "{:08X}  ", row * 16);
        for i in 0..16 {
            if i == 8 {
                out.push(' ');
            }
            if i < chunk.len() {
                let _ = write!(out, "{:02X} ", chunk[i]);
            } else {
                out.push_str("   ");
            }
        }
        out.push_str(" |");
        for &b in chunk {
            out.push(if (0x20..=0x7E).contains(&b) { b as char } else { '.' });
        }
        out.push_str("|\n");
    }
    if cap < data.len() {
        let _ = writeln!(
            out,
            "... (truncated at {} / {} bytes; use 'hex -n <bytes> <file> > <out>' for more)",
            cap,
            data.len()
        );
    }
    out
}

pub fn start(filename: &str) {
    let Some(data) = crate::ramfs::read(filename) else {
        crate::println!("File not found: '{}'", filename);
        return;
    };
    let mut st = STATE.lock();
    st.load(filename, "ArnsFS", data);
    st.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn start_in_fat32(display_name: &str, full_fat_path: &str) {
    match crate::fat32::read_file(full_fat_path) {
        Ok(data) => {
            let mut st = STATE.lock();
            st.load(display_name, "FAT32", data);
            st.render();
            ACTIVE.store(true, Ordering::Relaxed);
        }
        Err(e) => crate::println!("ArnsHex FAT32 error: {}", e),
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let mut st = STATE.lock();
    let (_, fb_h) = fb::dimensions();
    let vis_rows = HexState::view_rows(fb_h).max(1);
    let total_rows = st.total_rows();

    let wheel = crate::mouse::take_scroll();
    if wheel != 0 {
        let max_sr = total_rows.saturating_sub(vis_rows);
        if wheel < 0 {
            st.scroll_row = st.scroll_row.saturating_sub((-wheel as usize) * 4);
        } else {
            st.scroll_row = (st.scroll_row + (wheel as usize) * 4).min(max_sr);
        }
        let min_c = st.scroll_row * BYTES_PER_ROW;
        let max_c = ((st.scroll_row + vis_rows) * BYTES_PER_ROW)
            .saturating_sub(1)
            .min(st.data.len().saturating_sub(1));
        if !st.data.is_empty() {
            st.cursor = st.cursor.clamp(min_c.min(max_c), max_c);
        }
        st.dirty = true;
    }

    let (mx, my, buttons) = crate::mouse::state_hd();
    if mx != st.mouse_x || my != st.mouse_y {
        st.mouse_x = mx;
        st.mouse_y = my;
        st.dirty = true;
    }
    let left = (buttons & 1) != 0;
    if left && !st.prev_mouse_left && !st.data.is_empty() {
        let ux = mx.max(0) as usize;
        let uy = my.max(0) as usize;
        let grid_y = TOP_BAR_H + HDR_BAR_H + 2;
        let grid_end_y = fb_h.saturating_sub(INSP_BAR_H + BOT_BAR_H);
        if uy >= grid_y && uy < grid_end_y {
            let row = st.scroll_row + (uy - grid_y) / ROW_H;
            let hex_x = 100usize;
            let asc_x = hex_x + 16 * 24 + 22;
            let col_opt = if ux >= hex_x && ux < asc_x - 10 {
                let rel = ux - hex_x;
                let adj = if rel >= 8 * 24 + 12 { rel - 12 } else { rel };
                let c = adj / 24;
                if c < 16 { Some(c) } else { None }
            } else if ux >= asc_x && ux < asc_x + 16 * 8 {
                Some((ux - asc_x) / 8)
            } else {
                None
            };
            if let Some(col) = col_opt {
                let idx = row * BYTES_PER_ROW + col;
                if idx < st.data.len() {
                    st.cursor = idx;
                    st.dirty = true;
                }
            }
        }
    }
    st.prev_mouse_left = left;

    if st.dirty {
        st.render();
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut st = STATE.lock();

    if st.prompt != PromptMode::None {
        match key {
            DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
                st.prompt = PromptMode::None;
                st.prompt_buf.clear();
                st.dirty = true;
            }
            DecodedKey::Unicode('\n') => {
                let mode = st.prompt;
                let buf = st.prompt_buf.clone();
                st.prompt = PromptMode::None;
                st.prompt_buf.clear();
                if mode == PromptMode::Goto {
                    let t = buf.trim();
                    let parsed = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                        usize::from_str_radix(h, 16).ok()
                    } else {
                        t.parse::<usize>().ok()
                    };
                    if let Some(off) = parsed {
                        if !st.data.is_empty() {
                            st.cursor = off.min(st.data.len() - 1);
                            st.status_msg = Some(format!("Jumped to 0x{:08X}", st.cursor));
                        }
                    } else {
                        st.status_msg = Some(String::from("Invalid offset"));
                    }
                    st.dirty = true;
                } else if mode == PromptMode::Find {
                    let pat = parse_search_pattern(&buf);
                    st.last_search = pat.clone();
                    st.find_next(&pat, false);
                }
            }
            DecodedKey::Unicode('\x08') => {
                st.prompt_buf.pop();
                st.dirty = true;
            }
            DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                if st.prompt_buf.len() < 48 {
                    st.prompt_buf.push(c);
                    st.dirty = true;
                }
            }
            _ => {}
        }
        if st.dirty {
            st.render();
        }
        return;
    }

    st.status_msg = None;
    let max_idx = st.data.len().saturating_sub(1);
    let (_, fb_h) = fb::dimensions();
    let vis_rows = HexState::view_rows(fb_h).max(1);

    match key {
        DecodedKey::Unicode('\x1b')
        | DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            st.data.clear();
            st.data.shrink_to_fit();
            drop(st);
            vga_buffer::clear_screen();
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        DecodedKey::Unicode('g') | DecodedKey::Unicode('G') => {
            st.prompt = PromptMode::Goto;
            st.prompt_buf.clear();
            st.dirty = true;
        }
        DecodedKey::Unicode('f') | DecodedKey::Unicode('F') => {
            st.prompt = PromptMode::Find;
            st.prompt_buf.clear();
            st.dirty = true;
        }
        DecodedKey::Unicode('n') | DecodedKey::Unicode('N') => {
            let pat = st.last_search.clone();
            st.find_next(&pat, true);
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            st.cursor = st.cursor.saturating_sub(1);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            if st.cursor < max_idx {
                st.cursor += 1;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            st.cursor = st.cursor.saturating_sub(BYTES_PER_ROW);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            st.cursor = (st.cursor + BYTES_PER_ROW).min(max_idx);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            st.cursor = st.cursor.saturating_sub(vis_rows * BYTES_PER_ROW);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            st.cursor = (st.cursor + vis_rows * BYTES_PER_ROW).min(max_idx);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::Home) => {
            st.cursor = 0;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::End) => {
            st.cursor = max_idx;
            st.dirty = true;
        }
        _ => {}
    }

    if st.dirty {
        st.render();
    }
}
