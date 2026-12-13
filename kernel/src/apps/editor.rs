//! ArnsEdit 2.0 — Modern HD True-Color Code Editor for ArnsOS.
//!
//! Features:
//! - Single-pass 32bpp HD framebuffer rendering (zero flicker, 60 FPS)
//! - Tokyo Night dark theme, line number gutter, current-line highlight, scrollbar
//! - Multi-language syntax highlighting: ArnsScript (.as), Rust (.rs), JSON (.json), HTML (.html)
//! - Mouse click-to-cursor + PS/2 mouse wheel scrolling
//! - Works on both ArnsFS and FAT32 / USB volumes
//! - Undo stack (F8), Incremental Find (F3), Goto Line (F4), Save & Run .as (F5),
//!   Duplicate Line (F6), Delete Line (F7), Auto-Indent on Enter

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::vga_buffer::{self, Color};

const TOP_BAR_H: usize = 28;
const BOT_BAR_H: usize = 24;
const CELL_W: usize = 9;
const CELL_H: usize = 16;
const GUTTER_COLS: usize = 6; // " 1234 "
const SCROLLBAR_W: usize = 10;
const MAX_UNDO: usize = 64;

// Tokyo Night inspired RGB palette
const BG_EDITOR: (u8, u8, u8) = (22, 24, 34);
const BG_GUTTER: (u8, u8, u8) = (17, 19, 28);
const BG_CUR_LINE: (u8, u8, u8) = (34, 38, 56);
const BG_TOP_BAR: (u8, u8, u8) = (16, 18, 28);
const BG_BOT_BAR: (u8, u8, u8) = (26, 30, 46);
const BG_MATCH: (u8, u8, u8) = (96, 76, 26);
const COL_BORDER: (u8, u8, u8) = (56, 66, 98);
const COL_ACCENT: (u8, u8, u8) = (122, 162, 247);
const COL_GUTTER_FG: (u8, u8, u8) = (86, 95, 137);
const COL_GUTTER_CUR: (u8, u8, u8) = (192, 202, 245);
const COL_TEXT: (u8, u8, u8) = (212, 220, 248);
const COL_KEYWORD: (u8, u8, u8) = (125, 207, 255);
const COL_STRING: (u8, u8, u8) = (224, 175, 104);
const COL_COMMENT: (u8, u8, u8) = (98, 152, 108);
const COL_NUMBER: (u8, u8, u8) = (247, 118, 142);
const COL_TYPE: (u8, u8, u8) = (187, 154, 247);
const COL_ESCAPE: (u8, u8, u8) = (255, 158, 100);
const COL_TILDE: (u8, u8, u8) = (60, 68, 96);

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    ArnsScript,
    Rust,
    Json,
    Html,
    Plain,
}

impl Lang {
    fn from_filename(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".as") {
            Lang::ArnsScript
        } else if lower.ends_with(".rs") {
            Lang::Rust
        } else if lower.ends_with(".json") {
            Lang::Json
        } else if lower.ends_with(".html") || lower.ends_with(".htm") {
            Lang::Html
        } else {
            Lang::Plain
        }
    }

    fn badge(&self) -> &'static str {
        match self {
            Lang::ArnsScript => "ArnsScript",
            Lang::Rust => "Rust",
            Lang::Json => "JSON",
            Lang::Html => "HTML",
            Lang::Plain => "Text",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PromptMode {
    None,
    Find,
    Goto,
}

struct UndoSnap {
    lines: Vec<String>,
    cx: usize,
    cy: usize,
}

struct EditorState {
    filename: String,
    fat_path: Option<String>,
    lang: Lang,
    lines: Vec<String>,
    cx: usize,
    cy: usize,
    scroll_x: usize,
    scroll_y: usize,
    modified: bool,
    confirm_quit: bool,
    status_msg: Option<String>,
    prompt: PromptMode,
    prompt_buf: String,
    search_query: String,
    undo: Vec<UndoSnap>,
    last_sec: u8,
    mouse_x: i32,
    mouse_y: i32,
    prev_mouse_left: bool,
    dirty: bool,
}

impl EditorState {
    fn layout(fb_w: usize, fb_h: usize) -> (usize, usize, usize, usize) {
        let text_x = GUTTER_COLS * CELL_W + 6;
        let text_w = fb_w.saturating_sub(text_x + SCROLLBAR_W + 4);
        let text_h = fb_h.saturating_sub(TOP_BAR_H + BOT_BAR_H + 4);
        let view_cols = (text_w / CELL_W).max(10);
        let view_rows = (text_h / CELL_H).max(4);
        (text_x, TOP_BAR_H + 2, view_cols, view_rows)
    }

    fn load(&mut self, filename: &str, fat_path: Option<String>) {
        self.filename = filename.to_string();
        self.fat_path = fat_path.clone();
        self.lang = Lang::from_filename(filename);
        self.lines.clear();
        self.undo.clear();

        let data_opt = if let Some(ref fp) = fat_path {
            crate::fat32::read_file(fp).ok()
        } else {
            crate::ramfs::read(filename)
        };

        if let Some(data) = data_opt {
            let text = core::str::from_utf8(&data).unwrap_or("");
            for line in text.split('\n') {
                let clean = line.strip_suffix('\r').unwrap_or(line);
                self.lines.push(clean.to_string());
            }
        }
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        self.cx = 0;
        self.cy = 0;
        self.scroll_x = 0;
        self.scroll_y = 0;
        self.modified = false;
        self.confirm_quit = false;
        self.status_msg = Some(format!(
            "Opened '{}' ({} lines)",
            self.filename,
            self.lines.len()
        ));
        self.prompt = PromptMode::None;
        self.prompt_buf.clear();
        self.search_query.clear();
        self.prev_mouse_left = false;
        self.dirty = true;
    }

    fn push_undo(&mut self) {
        if self.undo.len() >= MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(UndoSnap {
            lines: self.lines.clone(),
            cx: self.cx,
            cy: self.cy,
        });
    }

    fn do_undo(&mut self) {
        if let Some(snap) = self.undo.pop() {
            self.lines = snap.lines;
            if self.lines.is_empty() {
                self.lines.push(String::new());
            }
            self.cy = snap.cy.min(self.lines.len() - 1);
            self.cx = snap.cx.min(self.lines[self.cy].len());
            self.modified = true;
            self.status_msg = Some(format!("Undone ({} left)", self.undo.len()));
            self.dirty = true;
        } else {
            self.status_msg = Some(String::from("Nothing to undo"));
            self.dirty = true;
        }
    }

    fn save(&mut self) {
        let mut out = String::new();
        for (i, line) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        let bytes = out.as_bytes();
        if let Some(ref fp) = self.fat_path {
            match crate::fat32::write_file(fp, bytes) {
                Ok(()) => {
                    self.modified = false;
                    self.confirm_quit = false;
                    self.status_msg = Some(format!("Saved FAT32 '{}' ({} B)", fp, bytes.len()));
                }
                Err(e) => {
                    self.status_msg = Some(format!("FAT32 save error: {}", e));
                }
            }
        } else {
            crate::ramfs::write(&self.filename, bytes);
            self.modified = false;
            self.confirm_quit = false;
            self.status_msg = Some(format!("Saved '{}' ({} B)", self.filename, bytes.len()));
        }
        self.dirty = true;
    }

    fn find_next(&mut self, query: &str, from_next: bool) {
        if query.is_empty() {
            return;
        }
        let q_low = query.to_ascii_lowercase();
        let total = self.lines.len();
        let start_col = if from_next { self.cx + 1 } else { self.cx };

        for offset in 0..=total {
            let line_idx = (self.cy + offset) % total;
            let low = self.lines[line_idx].to_ascii_lowercase();
            let search_from = if offset == 0 {
                start_col.min(low.len())
            } else {
                0
            };
            if let Some(pos) = low[search_from..].find(&q_low) {
                self.cy = line_idx;
                self.cx = search_from + pos;
                self.status_msg = Some(format!("Found '{}' at Ln {}, Col {}", query, self.cy + 1, self.cx + 1));
                self.dirty = true;
                return;
            }
        }
        self.status_msg = Some(format!("Not found: '{}'", query));
        self.dirty = true;
    }

    fn adjust_scroll(&mut self, view_cols: usize, view_rows: usize) {
        if self.cy < self.scroll_y {
            self.scroll_y = self.cy;
        } else if self.cy >= self.scroll_y + view_rows {
            self.scroll_y = self.cy - view_rows + 1;
        }
        if self.cx < self.scroll_x {
            self.scroll_x = self.cx;
        } else if self.cx >= self.scroll_x + view_cols {
            self.scroll_x = self.cx - view_cols + 1;
        }
    }

    fn render(&mut self) {
        let (fb_w, fb_h) = fb::dimensions();
        if fb_w < 320 || fb_h < 200 {
            return;
        }
        let (text_x, text_y, view_cols, view_rows) = Self::layout(fb_w, fb_h);
        self.adjust_scroll(view_cols, view_rows);

        let dt = crate::rtc::read_datetime();
        self.last_sec = dt.second;

        fb::with_fb(|f| {
            // 1. Background & Gutter
            f.clear(BG_EDITOR.0, BG_EDITOR.1, BG_EDITOR.2);
            let gutter_w = text_x - 3;
            f.fill_rect(0, TOP_BAR_H, gutter_w, fb_h - TOP_BAR_H - BOT_BAR_H, BG_GUTTER.0, BG_GUTTER.1, BG_GUTTER.2);
            f.fill_rect(gutter_w, TOP_BAR_H, 1, fb_h - TOP_BAR_H - BOT_BAR_H, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);

            // 2. Top Bar
            f.fill_rect(0, 0, fb_w, TOP_BAR_H, BG_TOP_BAR.0, BG_TOP_BAR.1, BG_TOP_BAR.2);
            f.fill_rect(0, TOP_BAR_H - 1, fb_w, 1, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2);

            let fs_tag = if self.fat_path.is_some() { "FAT32" } else { "ArnsFS" };
            let mod_dot = if self.modified { " *" } else { "" };
            let title_left = format!(
                "ArnsEdit 2.0 | {} [{}]{}  ({})",
                self.filename,
                fs_tag,
                mod_dot,
                self.lang.badge()
            );
            f.draw_str_8x8(10, 10, &title_left, COL_TEXT.0, COL_TEXT.1, COL_TEXT.2, 1);

            let title_right = format!(
                "Ln {}, Col {} | {} lines | {:02}:{:02}:{:02}",
                self.cy + 1,
                self.cx + 1,
                self.lines.len(),
                dt.hour,
                dt.minute,
                dt.second
            );
            let rx = fb_w.saturating_sub(title_right.len() * 8 + 10);
            f.draw_str_8x8(rx, 10, &title_right, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2, 1);

            // 3. Document Lines
            let q_low = self.search_query.to_ascii_lowercase();
            for row in 0..view_rows {
                let line_idx = self.scroll_y + row;
                let py = text_y + row * CELL_H;
                let is_cur_line = line_idx == self.cy;

                if is_cur_line && line_idx < self.lines.len() {
                    f.fill_rect(
                        text_x - 2,
                        py,
                        fb_w.saturating_sub(text_x + SCROLLBAR_W),
                        CELL_H,
                        BG_CUR_LINE.0,
                        BG_CUR_LINE.1,
                        BG_CUR_LINE.2,
                    );
                }

                if line_idx < self.lines.len() {
                    // Gutter line number
                    let num_str = format!("{:>4}", line_idx + 1);
                    let gcol = if is_cur_line { COL_GUTTER_CUR } else { COL_GUTTER_FG };
                    f.draw_str_8x8(6, py + 4, &num_str, gcol.0, gcol.1, gcol.2, 1);

                    let line = &self.lines[line_idx];
                    let bytes = line.as_bytes();
                    let colors = highlight_line(line, self.lang);

                    // Highlight search matches on this line
                    if !q_low.is_empty() {
                        let low = line.to_ascii_lowercase();
                        let mut search_pos = 0;
                        while let Some(rel) = low[search_pos..].find(&q_low) {
                            let m_start = search_pos + rel;
                            let m_end = m_start + q_low.len();
                            for c_pos in m_start..m_end {
                                if c_pos >= self.scroll_x && c_pos < self.scroll_x + view_cols {
                                    let mx = text_x + (c_pos - self.scroll_x) * CELL_W;
                                    f.fill_rect(mx, py + 1, CELL_W, CELL_H - 2, BG_MATCH.0, BG_MATCH.1, BG_MATCH.2);
                                }
                            }
                            search_pos = m_start + 1;
                        }
                    }

                    // Render visible characters directly into backbuffer
                    let end_col = (self.scroll_x + view_cols).min(bytes.len());
                    for pos in self.scroll_x..end_col {
                        let ch = bytes[pos];
                        if ch == b' ' {
                            continue;
                        }
                        let fg = colors.get(pos).copied().unwrap_or(COL_TEXT);
                        let px = text_x + (pos - self.scroll_x) * CELL_W;
                        draw_glyph_8x8(f, px, py + 4, ch, fg);
                    }
                } else {
                    draw_glyph_8x8(f, text_x, py + 4, b'~', COL_TILDE);
                }
            }

            // 4. Crisp Vertical Cursor Bar
            if self.cy >= self.scroll_y && self.cy < self.scroll_y + view_rows {
                let cur_x = text_x + self.cx.saturating_sub(self.scroll_x) * CELL_W;
                let cur_y = text_y + (self.cy - self.scroll_y) * CELL_H;
                f.fill_rect(cur_x, cur_y + 1, 2, CELL_H - 2, 120, 220, 255);
            }

            // 5. Right Scrollbar
            let sb_x = fb_w.saturating_sub(SCROLLBAR_W);
            let sb_h = fb_h.saturating_sub(TOP_BAR_H + BOT_BAR_H);
            f.fill_rect(sb_x, TOP_BAR_H, SCROLLBAR_W, sb_h, BG_GUTTER.0, BG_GUTTER.1, BG_GUTTER.2);
            let total_lines = self.lines.len().max(1);
            let thumb_h = ((view_rows * sb_h) / total_lines).clamp(20, sb_h);
            let max_scroll = total_lines.saturating_sub(view_rows).max(1);
            let thumb_y = TOP_BAR_H + ((self.scroll_y.min(max_scroll) * (sb_h - thumb_h)) / max_scroll);
            f.fill_rect(sb_x + 2, thumb_y, SCROLLBAR_W - 4, thumb_h, 74, 88, 130);

            // 6. Bottom Status / Prompt Bar
            let by = fb_h - BOT_BAR_H;
            f.fill_rect(0, by, fb_w, BOT_BAR_H, BG_BOT_BAR.0, BG_BOT_BAR.1, BG_BOT_BAR.2);
            f.fill_rect(0, by, fb_w, 1, COL_BORDER.0, COL_BORDER.1, COL_BORDER.2);

            match self.prompt {
                PromptMode::Find => {
                    let s = format!(" Find: {}_  (Enter: next match, Esc: cancel)", self.prompt_buf);
                    f.draw_str_8x8(8, by + 8, &s, 255, 225, 110, 1);
                }
                PromptMode::Goto => {
                    let s = format!(" Goto line (1..{}): {}_  (Enter: jump, Esc: cancel)", self.lines.len(), self.prompt_buf);
                    f.draw_str_8x8(8, by + 8, &s, 120, 230, 255, 1);
                }
                PromptMode::None => {
                    let msg = if let Some(ref m) = self.status_msg {
                        m.as_str()
                    } else if self.lang == Lang::ArnsScript {
                        "F2:Save  F3:Find  F4:Goto  F5:Run .as  F6:Dup  F7:Del  F8:Undo  Esc:Quit"
                    } else {
                        "F2:Save  F3:Find  F4:Goto  F6:DupLine  F7:DelLine  F8:Undo  Esc:Quit"
                    };
                    let col = if self.confirm_quit {
                        (255, 110, 110)
                    } else if self.status_msg.is_some() {
                        (158, 206, 106)
                    } else {
                        (169, 177, 214)
                    };
                    f.draw_str_8x8(10, by + 8, msg, col.0, col.1, col.2, 1);
                }
            }

            // 7. Crisp HD Mouse Arrow Cursor
            draw_arrow_cursor(f, self.mouse_x, self.mouse_y);
        });

        self.dirty = false;
    }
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

#[inline]
fn draw_glyph_8x8(f: &mut Framebuffer, px: usize, py: usize, ch: u8, rgb: (u8, u8, u8)) {
    let glyph = BASIC_FONTS.get(ch as char).unwrap_or([0; 8]);
    for gy in 0..8usize {
        let bits = glyph[gy];
        if bits == 0 {
            continue;
        }
        for gx in 0..8usize {
            if (bits & (1 << gx)) != 0 {
                f.put_pixel(px + gx, py + gy, rgb.0, rgb.1, rgb.2);
            }
        }
    }
}

static STATE: Mutex<EditorState> = Mutex::new(EditorState {
    filename: String::new(),
    fat_path: None,
    lang: Lang::Plain,
    lines: Vec::new(),
    cx: 0,
    cy: 0,
    scroll_x: 0,
    scroll_y: 0,
    modified: false,
    confirm_quit: false,
    status_msg: None,
    prompt: PromptMode::None,
    prompt_buf: String::new(),
    search_query: String::new(),
    undo: Vec::new(),
    last_sec: 255,
    mouse_x: 400,
    mouse_y: 300,
    prev_mouse_left: false,
    dirty: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(filename: &str) {
    let mut state = STATE.lock();
    state.load(filename, None);
    state.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn start_in_fat32(display_name: &str, full_fat_path: &str) {
    let mut state = STATE.lock();
    state.load(display_name, Some(full_fat_path.to_string()));
    state.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let mut state = STATE.lock();
    let (fb_w, fb_h) = fb::dimensions();
    let (text_x, text_y, _view_cols, view_rows) = EditorState::layout(fb_w, fb_h);

    // Handle PS/2 mouse wheel scrolling
    let wheel = crate::mouse::take_scroll();
    if wheel != 0 {
        let max_scroll = state.lines.len().saturating_sub(view_rows);
        if wheel < 0 {
            state.scroll_y = state.scroll_y.saturating_sub((-wheel as usize) * 3);
        } else {
            state.scroll_y = (state.scroll_y + (wheel as usize) * 3).min(max_scroll);
        }
        state.cy = state.cy.clamp(state.scroll_y, (state.scroll_y + view_rows - 1).min(state.lines.len() - 1));
        state.cx = state.cx.min(state.lines[state.cy].len());
        state.dirty = true;
    }

    // Handle mouse click-to-position cursor + live HD cursor tracking
    let (mx, my, buttons) = crate::mouse::state_hd();
    if mx != state.mouse_x || my != state.mouse_y {
        state.mouse_x = mx;
        state.mouse_y = my;
        state.dirty = true;
    }
    let left = (buttons & 1) != 0;
    if left && !state.prev_mouse_left {
        let mx = mx as usize;
        let my = my as usize;
        if my >= text_y && my < fb_h.saturating_sub(BOT_BAR_H) && mx >= text_x {
            let click_row = (my - text_y) / CELL_H;
            let click_col = (mx - text_x) / CELL_W;
            let target_y = (state.scroll_y + click_row).min(state.lines.len().saturating_sub(1));
            let target_x = (state.scroll_x + click_col).min(state.lines[target_y].len());
            state.cy = target_y;
            state.cx = target_x;
            state.dirty = true;
        }
    }
    state.prev_mouse_left = left;

    // Refresh once per second for the live RTC clock in the top bar
    let dt = crate::rtc::read_datetime();
    if dt.second != state.last_sec {
        state.dirty = true;
    }

    if state.dirty {
        state.render();
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut state = STATE.lock();

    // Handle inline Find / Goto prompt mode first
    if state.prompt != PromptMode::None {
        match key {
            DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
                state.prompt = PromptMode::None;
                state.prompt_buf.clear();
                state.dirty = true;
            }
            DecodedKey::Unicode('\n') => {
                let mode = state.prompt;
                let buf = state.prompt_buf.clone();
                if mode == PromptMode::Find {
                    let same = !buf.is_empty() && buf == state.search_query;
                    state.search_query = buf.clone();
                    state.find_next(&buf, same);
                } else if mode == PromptMode::Goto {
                    if let Ok(line_num) = buf.trim().parse::<usize>() {
                        if line_num >= 1 {
                            state.cy = (line_num - 1).min(state.lines.len().saturating_sub(1));
                            state.cx = state.cx.min(state.lines[state.cy].len());
                            state.status_msg = Some(format!("Jumped to line {}", state.cy + 1));
                        }
                    }
                    state.prompt = PromptMode::None;
                    state.prompt_buf.clear();
                    state.dirty = true;
                }
            }
            DecodedKey::Unicode('\x08') => {
                state.prompt_buf.pop();
                if state.prompt == PromptMode::Find {
                    state.search_query = state.prompt_buf.clone();
                }
                state.dirty = true;
            }
            DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                if state.prompt == PromptMode::Goto && !c.is_ascii_digit() {
                    return;
                }
                if state.prompt_buf.len() < 48 {
                    state.prompt_buf.push(c);
                    if state.prompt == PromptMode::Find {
                        state.search_query = state.prompt_buf.clone();
                        let q = state.search_query.clone();
                        state.find_next(&q, false);
                    }
                    state.dirty = true;
                }
            }
            _ => {}
        }
        if state.dirty {
            state.render();
        }
        return;
    }

    state.status_msg = None;

    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
            if !state.search_query.is_empty() {
                state.search_query.clear();
                state.dirty = true;
                state.render();
                return;
            }
            if state.modified && !state.confirm_quit {
                state.confirm_quit = true;
                state.status_msg = Some(String::from(
                    "Unsaved changes! F2: Save | Esc again: Discard & Quit",
                ));
                state.render();
                return;
            }
            state.lines.clear();
            state.lines.shrink_to_fit();
            drop(state);
            vga_buffer::clear_screen();
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        _ => {
            state.confirm_quit = false;
        }
    }

    let (fb_w, fb_h) = fb::dimensions();
    let (_, _, _, view_rows) = EditorState::layout(fb_w, fb_h);

    match key {
        DecodedKey::RawKey(KeyCode::F2) => {
            state.save();
        }
        DecodedKey::RawKey(KeyCode::F3) => {
            state.prompt = PromptMode::Find;
            state.prompt_buf = state.search_query.clone();
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F4) => {
            state.prompt = PromptMode::Goto;
            state.prompt_buf.clear();
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F5) => {
            state.save();
            let fname = state.filename.clone();
            drop(state);
            vga_buffer::clear_screen();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            crate::println!("=== Running '{}' ===\n", fname);
            vga_buffer::clear_color();
            crate::script::run_file(&fname);
            if crate::viewer::is_active() {
                crate::interrupts::wait_any_key();
                crate::viewer::close_silent();
                vga_buffer::clear_screen();
            } else {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                crate::println!("\n--- Press any key to return to ArnsEdit 2.0 ---");
                vga_buffer::clear_color();
                crate::interrupts::wait_any_key();
            }
            let mut state = STATE.lock();
            state.status_msg = Some(format!("Ran '{}'", fname));
            state.render();
            return;
        }
        DecodedKey::RawKey(KeyCode::F6) => {
            // Duplicate current line
            state.push_undo();
            let cy = state.cy;
            let dup = state.lines[cy].clone();
            state.lines.insert(cy + 1, dup);
            state.cy += 1;
            state.modified = true;
            state.status_msg = Some(String::from("Duplicated line"));
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F7) => {
            // Delete current line
            state.push_undo();
            if state.lines.len() > 1 {
                let cy = state.cy;
                state.lines.remove(cy);
                if state.cy >= state.lines.len() {
                    state.cy = state.lines.len() - 1;
                }
            } else {
                state.lines[0].clear();
            }
            state.cx = state.cx.min(state.lines[state.cy].len());
            state.modified = true;
            state.status_msg = Some(String::from("Deleted line"));
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F8) => {
            state.do_undo();
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            if state.cy > 0 {
                state.cy -= 1;
                state.cx = state.cx.min(state.lines[state.cy].len());
                state.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            if state.cy + 1 < state.lines.len() {
                state.cy += 1;
                state.cx = state.cx.min(state.lines[state.cy].len());
                state.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            if state.cx > 0 {
                state.cx -= 1;
                state.dirty = true;
            } else if state.cy > 0 {
                state.cy -= 1;
                state.cx = state.lines[state.cy].len();
                state.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            let line_len = state.lines[state.cy].len();
            if state.cx < line_len {
                state.cx += 1;
                state.dirty = true;
            } else if state.cy + 1 < state.lines.len() {
                state.cy += 1;
                state.cx = 0;
                state.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::Home) => {
            // Smart Home: toggle between first non-space char and column 0
            let indent = state.lines[state.cy]
                .bytes()
                .take_while(|&b| b == b' ')
                .count();
            state.cx = if state.cx == indent { 0 } else { indent };
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::End) => {
            state.cx = state.lines[state.cy].len();
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            state.cy = state.cy.saturating_sub(view_rows);
            state.cx = state.cx.min(state.lines[state.cy].len());
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            state.cy = (state.cy + view_rows).min(state.lines.len().saturating_sub(1));
            state.cx = state.cx.min(state.lines[state.cy].len());
            state.dirty = true;
        }
        DecodedKey::Unicode('\n') => {
            state.push_undo();
            let cy = state.cy;
            let cx = state.cx;
            // Auto-indent: preserve leading spaces of the current line
            let indent_len = state.lines[cy]
                .bytes()
                .take_while(|&b| b == b' ')
                .count()
                .min(cx);
            let mut next_line = String::with_capacity(indent_len + 16);
            for _ in 0..indent_len {
                next_line.push(' ');
            }
            let rest = state.lines[cy].split_off(cx);
            next_line.push_str(&rest);
            state.lines.insert(cy + 1, next_line);
            state.cy += 1;
            state.cx = indent_len;
            state.modified = true;
            state.dirty = true;
        }
        DecodedKey::Unicode('\x08') => {
            if state.cx > 0 || state.cy > 0 {
                state.push_undo();
                if state.cx > 0 {
                    let cy = state.cy;
                    let cx = state.cx - 1;
                    state.lines[cy].remove(cx);
                    state.cx = cx;
                } else {
                    let cy = state.cy;
                    let current = state.lines.remove(cy);
                    let prev_cy = cy - 1;
                    state.cy = prev_cy;
                    state.cx = state.lines[prev_cy].len();
                    state.lines[prev_cy].push_str(&current);
                }
                state.modified = true;
                state.dirty = true;
            }
        }
        DecodedKey::Unicode('\x7f') | DecodedKey::RawKey(KeyCode::Delete) => {
            let cy = state.cy;
            let cx = state.cx;
            if cx < state.lines[cy].len() || cy + 1 < state.lines.len() {
                state.push_undo();
                if cx < state.lines[cy].len() {
                    state.lines[cy].remove(cx);
                } else {
                    let next = state.lines.remove(cy + 1);
                    state.lines[cy].push_str(&next);
                }
                state.modified = true;
                state.dirty = true;
            }
        }
        DecodedKey::Unicode('\t') => {
            state.push_undo();
            let cy = state.cy;
            let cx = state.cx;
            state.lines[cy].insert_str(cx, "    ");
            state.cx += 4;
            state.modified = true;
            state.dirty = true;
        }
        DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
            state.push_undo();
            let cy = state.cy;
            let cx = state.cx;
            state.lines[cy].insert(cx, c);
            state.cx += 1;
            state.modified = true;
            state.dirty = true;
        }
        _ => {}
    }

    if state.dirty {
        state.render();
    }
}

// --- Multi-Language Syntax Highlighting ---

fn is_as_keyword(word: &str) -> bool {
    matches!(
        word,
        "let" | "print" | "input" | "if" | "else" | "while" | "for" | "to"
            | "fn" | "call" | "end" | "beep" | "sleep" | "clear" | "rand"
            | "dhcp" | "dns" | "ping" | "fetch" | "download" | "read" | "write" | "view"
            | "bitblt" | "patblt" | "stretchblt" | "raster" | "table"
    )
}

fn is_rs_keyword(word: &str) -> bool {
    matches!(
        word,
        "fn" | "let" | "mut" | "pub" | "use" | "mod" | "struct" | "enum" | "impl" | "trait"
            | "for" | "while" | "loop" | "if" | "else" | "match" | "return" | "break" | "continue"
            | "const" | "static" | "unsafe" | "as" | "in" | "ref" | "where" | "true" | "false"
    )
}

fn is_rs_type(word: &str) -> bool {
    matches!(
        word,
        "u8" | "u16" | "u32" | "u64" | "usize" | "i8" | "i16" | "i32" | "i64" | "isize"
            | "f32" | "f64" | "bool" | "char" | "str" | "String" | "Vec" | "Option" | "Result"
            | "Self" | "Some" | "None" | "Ok" | "Err"
    )
}

fn highlight_line(line: &str, lang: Lang) -> Vec<(u8, u8, u8)> {
    let b = line.as_bytes();
    let mut cols = vec![COL_TEXT; b.len()];
    if lang == Lang::Plain {
        return cols;
    }

    if lang == Lang::Html {
        let mut i = 0;
        let mut in_tag = false;
        while i < b.len() {
            match b[i] {
                b'<' => {
                    in_tag = true;
                    cols[i] = COL_KEYWORD;
                }
                b'>' => {
                    cols[i] = COL_KEYWORD;
                    in_tag = false;
                }
                b'"' if in_tag => {
                    cols[i] = COL_STRING;
                    i += 1;
                    while i < b.len() {
                        cols[i] = COL_STRING;
                        if b[i] == b'"' {
                            break;
                        }
                        i += 1;
                    }
                }
                _ if in_tag => cols[i] = COL_KEYWORD,
                _ => {}
            }
            i += 1;
        }
        return cols;
    }

    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        // Comments
        if (lang == Lang::ArnsScript && c == b'#')
            || (lang == Lang::Rust && c == b'/' && i + 1 < b.len() && b[i + 1] == b'/')
        {
            for k in i..b.len() {
                cols[k] = COL_COMMENT;
            }
            break;
        }
        // Strings
        if c == b'"' {
            let start = i;
            cols[i] = COL_STRING;
            i += 1;
            while i < b.len() {
                cols[i] = COL_STRING;
                if b[i] == b'\\' && i + 1 < b.len() {
                    cols[i] = COL_ESCAPE;
                    cols[i + 1] = COL_ESCAPE;
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            // In JSON, keys followed by ':' are highlighted in cyan
            if lang == Lang::Json {
                let mut k = i;
                while k < b.len() && b[k] == b' ' {
                    k += 1;
                }
                if k < b.len() && b[k] == b':' {
                    for p in start..i {
                        cols[p] = COL_KEYWORD;
                    }
                }
            }
            continue;
        }
        // Numbers
        if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_hexdigit() || b[i] == b'.' || b[i] == b'x' || b[i] == b'_') {
                cols[i] = COL_NUMBER;
                i += 1;
            }
            continue;
        }
        // Identifiers / Keywords
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if let Ok(w) = core::str::from_utf8(&b[start..i]) {
                let col = match lang {
                    Lang::ArnsScript if is_as_keyword(w) => Some(COL_KEYWORD),
                    Lang::Rust if is_rs_keyword(w) => Some(COL_KEYWORD),
                    Lang::Rust if is_rs_type(w) => Some(COL_TYPE),
                    Lang::Json if matches!(w, "true" | "false" | "null") => Some(COL_NUMBER),
                    _ => None,
                };
                if let Some(rgb) = col {
                    for k in start..i {
                        cols[k] = rgb;
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    cols
}
