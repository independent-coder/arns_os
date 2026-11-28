use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::vga_buffer::{self, Color};

#[inline]
fn screen_dims() -> (usize, usize, usize) {
    let (cols, rows) = vga_buffer::dims();
    let view_rows = rows.saturating_sub(2).max(1);
    (cols, rows, view_rows)
}

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct EditorState {
    filename: String,
    lines: Vec<String>,
    cx: usize,
    cy: usize,
    scroll_x: usize,
    scroll_y: usize,
    modified: bool,
    confirm_quit: bool,
    status_msg: Option<String>,
    dirty: bool,
}

impl EditorState {
    fn load(&mut self, filename: &str) {
        self.filename = filename.to_string();
        self.lines.clear();
        if let Some(data) = crate::ramfs::read(filename) {
            let text = core::str::from_utf8(&data).unwrap_or("");
            for line in text.split('\n') {
                self.lines.push(line.to_string());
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
        self.status_msg = None;
        self.dirty = true;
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
        crate::ramfs::write(&self.filename, bytes);
        self.modified = false;
        self.confirm_quit = false;
        self.status_msg = Some(format!("Saved '{}' ({} bytes)", self.filename, bytes.len()));
        self.dirty = true;
    }

    fn adjust_scroll(&mut self) {
        let (cols, _, view_rows) = screen_dims();
        if self.cy < self.scroll_y {
            self.scroll_y = self.cy;
        } else if self.cy >= self.scroll_y + view_rows {
            self.scroll_y = self.cy - view_rows + 1;
        }

        if self.cx < self.scroll_x {
            self.scroll_x = self.cx;
        } else if self.cx >= self.scroll_x + cols {
            self.scroll_x = self.cx - cols + 1;
        }
    }

    fn render(&mut self) {
        self.adjust_scroll();
        let (cols, rows, view_rows) = screen_dims();

        // Row 0: Header bar
        let mod_tag = if self.modified { " [MODIFIED]" } else { "" };
        let header_left = format!(" ArnsEdit | {}{}", self.filename, mod_tag);
        let header_right = format!("Ln {}, Col {} ", self.cy + 1, self.cx + 1);
        draw_bar(0, cols, &header_left, &header_right, Color::White, Color::Blue);

        // Document lines
        let is_as = self.filename.ends_with(".as");
        for row in 0..view_rows {
            let line_idx = self.scroll_y + row;
            let screen_row = row + 1;
            if line_idx < self.lines.len() {
                let line = &self.lines[line_idx];
                let bytes = line.as_bytes();
                let colors = if is_as {
                    Some(highlight_as_line(line))
                } else {
                    None
                };
                for col in 0..cols {
                    let pos = self.scroll_x + col;
                    let ch = bytes.get(pos).copied().unwrap_or(b' ');
                    let fg = colors
                        .as_ref()
                        .and_then(|c| c.get(pos).copied())
                        .unwrap_or(Color::White);
                    vga_buffer::write_char_at(screen_row, col, ch, fg, Color::Black);
                }
            } else {
                vga_buffer::write_char_at(screen_row, 0, b'~', Color::DarkGray, Color::Black);
                for col in 1..cols {
                    vga_buffer::write_char_at(screen_row, col, b' ', Color::DarkGray, Color::Black);
                }
            }
        }

        // Bottom status bar
        let status_row = rows.saturating_sub(1);
        let default_help = if self.filename.ends_with(".as") {
            " F2: Save | F5: Run .as | Esc: Quit | Arrows/Home/End/PgUp/PgDn"
        } else {
            " F2: Save | Esc: Quit | Arrows/Home/End/PgUp/PgDn"
        };
        let status_left = self.status_msg.as_deref().unwrap_or(default_help);
        let dt = crate::rtc::read_datetime();
        let status_right = format!("{:02}:{:02}:{:02} ", dt.hour, dt.minute, dt.second);
        draw_bar(status_row, cols, status_left, &status_right, Color::Black, Color::LightGray);

        // Hardware cursor
        let screen_y = 1 + (self.cy - self.scroll_y);
        let screen_x = self.cx - self.scroll_x;
        vga_buffer::set_cursor(screen_y, screen_x);
        self.dirty = false;
    }
}

fn draw_bar(row: usize, cols: usize, left: &str, right: &str, fg: Color, bg: Color) {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    let right_start = cols.saturating_sub(right_bytes.len());

    for col in 0..cols {
        let ch = if col >= right_start {
            right_bytes[col - right_start]
        } else if col < left_bytes.len() {
            left_bytes[col]
        } else {
            b' '
        };
        vga_buffer::write_char_at(row, col, ch, fg, bg);
    }
}

static STATE: Mutex<EditorState> = Mutex::new(EditorState {
    filename: String::new(),
    lines: Vec::new(),
    cx: 0,
    cy: 0,
    scroll_x: 0,
    scroll_y: 0,
    modified: false,
    confirm_quit: false,
    status_msg: None,
    dirty: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(filename: &str) {
    let mut state = STATE.lock();
    state.load(filename);
    state.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let mut state = STATE.lock();
    if state.dirty {
        state.render();
    } else {
        // Keep the clock in the bottom-right status bar ticking
        let (cols, rows, _) = screen_dims();
        let status_row = rows.saturating_sub(1);
        let dt = crate::rtc::read_datetime();
        let time_str = format!("{:02}:{:02}:{:02} ", dt.hour, dt.minute, dt.second);
        let bytes = time_str.as_bytes();
        let start = cols.saturating_sub(bytes.len());
        for (i, &b) in bytes.iter().enumerate() {
            vga_buffer::write_char_at(status_row, start + i, b, Color::Black, Color::LightGray);
        }
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut state = STATE.lock();
    state.status_msg = None;

    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
            if state.modified && !state.confirm_quit {
                state.confirm_quit = true;
                state.status_msg = Some(String::from(
                    "Unsaved changes! F2: Save | Esc again: Discard & Quit",
                ));
                state.render();
                return;
            }
            drop(state);
            vga_buffer::clear_screen();
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        _ => {
            state.confirm_quit = false;
        }
    }

    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => return,
        DecodedKey::RawKey(KeyCode::F2) => {
            state.save();
            return;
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
                crate::println!("\n--- Press any key to return to ArnsEdit ---");
                vga_buffer::clear_color();
                crate::interrupts::wait_any_key();
            }
            let mut state = STATE.lock();
            state.status_msg = Some(format!("Ran '{}'", fname));
            state.render();
            return;
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            if state.cy > 0 {
                state.cy -= 1;
                let line_len = state.lines[state.cy].len();
                state.cx = state.cx.min(line_len);
                state.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            if state.cy + 1 < state.lines.len() {
                state.cy += 1;
                let line_len = state.lines[state.cy].len();
                state.cx = state.cx.min(line_len);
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
            state.cx = 0;
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::End) => {
            state.cx = state.lines[state.cy].len();
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            let (_, _, view_rows) = screen_dims();
            state.cy = state.cy.saturating_sub(view_rows);
            let line_len = state.lines[state.cy].len();
            state.cx = state.cx.min(line_len);
            state.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            let (_, _, view_rows) = screen_dims();
            state.cy = (state.cy + view_rows).min(state.lines.len().saturating_sub(1));
            let line_len = state.lines[state.cy].len();
            state.cx = state.cx.min(line_len);
            state.dirty = true;
        }
        DecodedKey::Unicode('\n') => {
            let cy = state.cy;
            let cx = state.cx;
            let rest = state.lines[cy].split_off(cx);
            state.lines.insert(cy + 1, rest);
            state.cy += 1;
            state.cx = 0;
            state.modified = true;
            state.dirty = true;
        }
        DecodedKey::Unicode('\x08') => {
            if state.cx > 0 {
                let cy = state.cy;
                let cx = state.cx - 1;
                state.lines[cy].remove(cx);
                state.cx = cx;
                state.modified = true;
                state.dirty = true;
            } else if state.cy > 0 {
                let cy = state.cy;
                let current = state.lines.remove(cy);
                let prev_cy = cy - 1;
                state.cy = prev_cy;
                state.cx = state.lines[prev_cy].len();
                state.lines[prev_cy].push_str(&current);
                state.modified = true;
                state.dirty = true;
            }
        }
        DecodedKey::Unicode('\x7f') | DecodedKey::RawKey(KeyCode::Delete) => {
            let cy = state.cy;
            let cx = state.cx;
            if cx < state.lines[cy].len() {
                state.lines[cy].remove(cx);
                state.modified = true;
                state.dirty = true;
            } else if cy + 1 < state.lines.len() {
                let next = state.lines.remove(cy + 1);
                state.lines[cy].push_str(&next);
                state.modified = true;
                state.dirty = true;
            }
        }
        DecodedKey::Unicode('\t') => {
            let cy = state.cy;
            let cx = state.cx;
            state.lines[cy].insert_str(cx, "    ");
            state.cx += 4;
            state.modified = true;
            state.dirty = true;
        }
        DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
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

fn is_as_keyword(word: &str) -> bool {
    matches!(
        word,
        "let" | "print" | "input" | "if" | "else" | "while" | "for" | "to"
            | "fn" | "call" | "end" | "beep" | "sleep" | "clear"
            | "dhcp" | "dns" | "ping" | "fetch" | "download" | "read" | "write" | "view"
    )
}

fn highlight_as_line(line: &str) -> Vec<Color> {
    let b = line.as_bytes();
    let mut cols = alloc::vec![Color::White; b.len()];
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'#' {
            for k in i..b.len() {
                cols[k] = Color::Green;
            }
            break;
        }
        if c == b'"' {
            cols[i] = Color::Yellow;
            i += 1;
            while i < b.len() {
                cols[i] = Color::Yellow;
                if b[i] == b'\\' && i + 1 < b.len() {
                    cols[i] = Color::LightRed;
                    cols[i + 1] = Color::LightRed;
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                cols[i] = Color::Pink;
                i += 1;
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if let Ok(w) = core::str::from_utf8(&b[start..i]) {
                if is_as_keyword(w) {
                    for k in start..i {
                        cols[k] = Color::LightCyan;
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    cols
}
