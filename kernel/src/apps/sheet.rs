//! ArnsSheet — Native HD True-Color Spreadsheet (Mini-Excel) for ArnsOS.
//!
//! Features:
//! - 26 columns (A..Z) x 100 rows (1..100) sparse grid (minimal RAM)
//! - Live Excel formula engine: =A1+B2*3, =(A1+A2)/2, =SUM(A1:A10), =AVG/AVERAGE, =MIN, =MAX, =COUNT
//! - Cycle detection (#CYCLE) & divide-by-zero protection (#DIV/0!)
//! - Single-pass 32bpp HD Tokyo Night rendering (zero flicker)
//! - Mouse click-to-select + PS/2 mouse wheel scroll + full keyboard navigation
//! - CSV import & export on both ArnsFS and FAT32 / USB

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb;
use crate::vga_buffer;

const MAX_COLS: usize = 26; // A..Z
const MAX_ROWS: usize = 100; // 1..100

const TOP_BAR_H: usize = 26;
const FX_BAR_H: usize = 26;
const HDR_H: usize = 22;
const BOT_BAR_H: usize = 22;
const ROW_NUM_W: usize = 44;
const COL_W: usize = 104;
const ROW_H: usize = 20;

// Tokyo Night Spreadsheet Palette
const BG_GRID: (u8, u8, u8) = (20, 22, 32);
const BG_TOP: (u8, u8, u8) = (15, 17, 26);
const BG_FX: (u8, u8, u8) = (24, 28, 42);
const BG_HDR: (u8, u8, u8) = (28, 32, 48);
const BG_HDR_ACT: (u8, u8, u8) = (44, 58, 96);
const BG_SEL: (u8, u8, u8) = (32, 42, 70);
const BG_EDIT: (u8, u8, u8) = (36, 52, 76);
const COL_GRID_LINE: (u8, u8, u8) = (40, 46, 68);
const COL_ACCENT: (u8, u8, u8) = (122, 162, 247);
const COL_GREEN: (u8, u8, u8) = (158, 206, 106);
const COL_TEXT: (u8, u8, u8) = (218, 226, 250);
const COL_NUM: (u8, u8, u8) = (125, 207, 255);
const COL_FORMULA_VAL: (u8, u8, u8) = (158, 206, 106);
const COL_ERR: (u8, u8, u8) = (247, 118, 142);
const COL_MUTED: (u8, u8, u8) = (130, 140, 178);

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
enum EvalVal {
    Empty,
    Num(f64),
    Text(String),
    Err(&'static str),
}

struct SheetState {
    filename: String,
    fat_path: Option<String>,
    /// Sparse cell storage: `(row, col)` -> raw input string (e.g. `"42"`, `"=SUM(B2:B5)"`, `"CPU"`)
    cells: BTreeMap<(usize, usize), String>,
    cur_r: usize,
    cur_c: usize,
    scroll_r: usize,
    scroll_c: usize,
    editing: bool,
    edit_buf: String,
    modified: bool,
    confirm_quit: bool,
    status_msg: Option<String>,
    last_sec: u8,
    mouse_x: i32,
    mouse_y: i32,
    prev_mouse_left: bool,
    dirty: bool,
}

impl SheetState {
    const fn new_const() -> Self {
        Self {
            filename: String::new(),
            fat_path: None,
            cells: BTreeMap::new(),
            cur_r: 0,
            cur_c: 0,
            scroll_r: 0,
            scroll_c: 0,
            editing: false,
            edit_buf: String::new(),
            modified: false,
            confirm_quit: false,
            status_msg: None,
            last_sec: 255,
            mouse_x: 400,
            mouse_y: 300,
            prev_mouse_left: false,
            dirty: false,
        }
    }

    fn grid_origin() -> (usize, usize) {
        (ROW_NUM_W, TOP_BAR_H + FX_BAR_H + HDR_H)
    }

    fn visible_dims(fb_w: usize, fb_h: usize) -> (usize, usize) {
        let (gx, gy) = Self::grid_origin();
        let vis_cols = (fb_w.saturating_sub(gx) / COL_W).max(1);
        let vis_rows = (fb_h.saturating_sub(gy + BOT_BAR_H) / ROW_H).max(1);
        (vis_cols, vis_rows)
    }

    fn load(&mut self, filename: &str, fat_path: Option<String>) {
        self.filename = if filename.is_empty() {
            String::from("sheet.csv")
        } else {
            filename.to_string()
        };
        self.fat_path = fat_path.clone();
        self.cells.clear();
        self.cur_r = 0;
        self.cur_c = 0;
        self.scroll_r = 0;
        self.scroll_c = 0;
        self.editing = false;
        self.edit_buf.clear();
        self.modified = false;
        self.confirm_quit = false;
        self.prev_mouse_left = false;

        let data_opt = if let Some(ref fp) = fat_path {
            crate::fat32::read_file(fp).ok()
        } else if !filename.is_empty() {
            crate::ramfs::read(&self.filename)
        } else {
            None
        };

        if let Some(data) = data_opt {
            let text = core::str::from_utf8(&data).unwrap_or("");
            for (r, line) in text.lines().enumerate() {
                if r >= MAX_ROWS {
                    break;
                }
                for (c, field) in parse_csv_line(line).into_iter().enumerate() {
                    if c >= MAX_COLS {
                        break;
                    }
                    let trimmed = field.trim();
                    if !trimmed.is_empty() {
                        self.cells.insert((r, c), trimmed.to_string());
                    }
                }
            }
            self.status_msg = Some(format!("Loaded '{}' ({} cells)", self.filename, self.cells.len()));
        } else if filename.is_empty() {
            self.load_demo();
            self.modified = false;
            self.status_msg = Some(String::from("ArnsSheet Demo loaded! Edit cells or press F3 to save CSV."));
        } else {
            self.status_msg = Some(format!("New spreadsheet '{}' (F5: load demo)", self.filename));
        }
        self.dirty = true;
    }

    fn load_demo(&mut self) {
        self.cells.clear();
        let demo: &[(usize, usize, &str)] = &[
            (0, 0, "Item"),
            (0, 1, "Qty"),
            (0, 2, "Unit $"),
            (0, 3, "Total $"),
            (1, 0, "CPU Phenom"),
            (1, 1, "1"),
            (1, 2, "120"),
            (1, 3, "=B2*C2"),
            (2, 0, "RAM 4GB"),
            (2, 1, "2"),
            (2, 2, "35.5"),
            (2, 3, "=B3*C3"),
            (3, 0, "SSD AHCI"),
            (3, 1, "1"),
            (3, 2, "64.99"),
            (3, 3, "=B4*C4"),
            (4, 0, "USB Flash"),
            (4, 1, "3"),
            (4, 2, "9.5"),
            (4, 3, "=B5*C5"),
            (6, 0, "TOTAL"),
            (6, 1, "=SUM(B2:B5)"),
            (6, 3, "=SUM(D2:D5)"),
            (7, 0, "AVERAGE"),
            (7, 3, "=AVG(D2:D5)"),
            (8, 0, "MAX ITEM"),
            (8, 3, "=MAX(D2:D5)"),
            (9, 0, "COUNT"),
            (9, 3, "=COUNT(D2:D5)"),
        ];
        for &(r, c, val) in demo {
            self.cells.insert((r, c), val.to_string());
        }
        self.cur_r = 6;
        self.cur_c = 3;
        self.modified = true;
        self.status_msg = Some(String::from("Loaded demo sheet with live formulas!"));
        self.dirty = true;
    }

    fn save_csv(&mut self) {
        let mut max_r = 0usize;
        let mut max_c = 0usize;
        for &(r, c) in self.cells.keys() {
            if r > max_r {
                max_r = r;
            }
            if c > max_c {
                max_c = c;
            }
        }
        let mut out = String::new();
        if !self.cells.is_empty() {
            for r in 0..=max_r {
                if r > 0 {
                    out.push('\n');
                }
                for c in 0..=max_c {
                    if c > 0 {
                        out.push(',');
                    }
                    if let Some(val) = self.cells.get(&(r, c)) {
                        if val.contains(',') || val.contains('"') {
                            out.push('"');
                            for ch in val.chars() {
                                if ch == '"' {
                                    out.push('"');
                                }
                                out.push(ch);
                            }
                            out.push('"');
                        } else {
                            out.push_str(val);
                        }
                    }
                }
            }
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

    fn commit_edit(&mut self) {
        if !self.editing {
            return;
        }
        let trimmed = self.edit_buf.trim().to_string();
        if trimmed.is_empty() {
            self.cells.remove(&(self.cur_r, self.cur_c));
        } else {
            self.cells.insert((self.cur_r, self.cur_c), trimmed);
        }
        self.editing = false;
        self.edit_buf.clear();
        self.modified = true;
        self.dirty = true;
    }

    fn eval_cell(&self, r: usize, c: usize, depth: usize) -> EvalVal {
        if depth > 16 {
            return EvalVal::Err("#CYCLE");
        }
        let Some(raw) = self.cells.get(&(r, c)) else {
            return EvalVal::Empty;
        };
        if let Some(expr) = raw.strip_prefix('=') {
            match eval_formula(self, expr.trim(), depth + 1) {
                Ok(n) => EvalVal::Num(n),
                Err(e) => EvalVal::Err(e),
            }
        } else if let Ok(n) = raw.parse::<f64>() {
            EvalVal::Num(n)
        } else {
            EvalVal::Text(raw.clone())
        }
    }

    fn adjust_scroll(&mut self, vis_cols: usize, vis_rows: usize) {
        if self.cur_r < self.scroll_r {
            self.scroll_r = self.cur_r;
        } else if self.cur_r >= self.scroll_r + vis_rows {
            self.scroll_r = self.cur_r - vis_rows + 1;
        }
        if self.cur_c < self.scroll_c {
            self.scroll_c = self.cur_c;
        } else if self.cur_c >= self.scroll_c + vis_cols {
            self.scroll_c = self.cur_c - vis_cols + 1;
        }
    }

    fn render(&mut self) {
        let (fb_w, fb_h) = fb::dimensions();
        if fb_w < 320 || fb_h < 200 {
            return;
        }
        let (gx, gy) = Self::grid_origin();
        let (vis_cols, vis_rows) = Self::visible_dims(fb_w, fb_h);
        self.adjust_scroll(vis_cols, vis_rows);

        let dt = crate::rtc::read_datetime();
        self.last_sec = dt.second;

        fb::with_fb(|f| {
            f.clear(BG_GRID.0, BG_GRID.1, BG_GRID.2);

            // 1. Top Title Bar
            f.fill_rect(0, 0, fb_w, TOP_BAR_H, BG_TOP.0, BG_TOP.1, BG_TOP.2);
            f.fill_rect(0, TOP_BAR_H - 1, fb_w, 1, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2);
            let fs_tag = if self.fat_path.is_some() { "FAT32" } else { "ArnsFS" };
            let mod_dot = if self.modified { " *" } else { "" };
            let title_l = format!("ArnsSheet | {} [{}]{}", self.filename, fs_tag, mod_dot);
            f.draw_str_8x8(10, 9, &title_l, COL_TEXT.0, COL_TEXT.1, COL_TEXT.2, 1);

            let title_r = format!(
                "{} cells | {:02}:{:02}:{:02}",
                self.cells.len(),
                dt.hour,
                dt.minute,
                dt.second
            );
            let rx = fb_w.saturating_sub(title_r.len() * 8 + 10);
            f.draw_str_8x8(rx, 9, &title_r, COL_ACCENT.0, COL_ACCENT.1, COL_ACCENT.2, 1);

            // 2. Formula Bar (fx)
            let fy = TOP_BAR_H;
            f.fill_rect(0, fy, fb_w, FX_BAR_H, BG_FX.0, BG_FX.1, BG_FX.2);
            f.fill_rect(0, fy + FX_BAR_H - 1, fb_w, 1, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);

            let cell_name = format!("{}{}", (b'A' + self.cur_c as u8) as char, self.cur_r + 1);
            f.fill_rect(6, fy + 4, 52, FX_BAR_H - 8, BG_HDR_ACT.0, BG_HDR_ACT.1, BG_HDR_ACT.2);
            f.draw_str_8x8(14, fy + 9, &cell_name, 255, 255, 255, 1);
            f.draw_str_8x8(68, fy + 9, "fx", COL_GREEN.0, COL_GREEN.1, COL_GREEN.2, 1);
            f.fill_rect(90, fy + 4, 1, FX_BAR_H - 8, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);

            let fx_text = if self.editing {
                format!("{}_", self.edit_buf)
            } else {
                self.cells.get(&(self.cur_r, self.cur_c)).cloned().unwrap_or_default()
            };
            let fx_col = if self.editing {
                (255, 235, 130)
            } else if fx_text.starts_with('=') {
                COL_GREEN
            } else {
                COL_TEXT
            };
            let max_fx_chars = fb_w.saturating_sub(110) / 8;
            let fx_disp = if fx_text.len() > max_fx_chars {
                &fx_text[fx_text.len() - max_fx_chars..]
            } else {
                fx_text.as_str()
            };
            f.draw_str_8x8(100, fy + 9, fx_disp, fx_col.0, fx_col.1, fx_col.2, 1);

            // 3. Column Headers (A..Z) & Corner Box
            let hy = TOP_BAR_H + FX_BAR_H;
            f.fill_rect(0, hy, ROW_NUM_W, HDR_H, BG_HDR.0, BG_HDR.1, BG_HDR.2);
            f.draw_rect_outline(0, hy, ROW_NUM_W, HDR_H, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);

            for vc in 0..vis_cols {
                let c = self.scroll_c + vc;
                if c >= MAX_COLS {
                    break;
                }
                let x = gx + vc * COL_W;
                let bg = if c == self.cur_c { BG_HDR_ACT } else { BG_HDR };
                let fg = if c == self.cur_c { (255, 255, 255) } else { COL_MUTED };
                f.fill_rect(x, hy, COL_W, HDR_H, bg.0, bg.1, bg.2);
                f.draw_rect_outline(x, hy, COL_W, HDR_H, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);
                let col_ch = [(b'A' + c as u8)];
                let col_s = core::str::from_utf8(&col_ch).unwrap_or("?");
                f.draw_str_8x8(x + COL_W / 2 - 4, hy + 7, col_s, fg.0, fg.1, fg.2, 1);
            }

            // 4. Rows & Cells
            for vr in 0..vis_rows {
                let r = self.scroll_r + vr;
                if r >= MAX_ROWS {
                    break;
                }
                let y = gy + vr * ROW_H;

                // Row Number Header
                let rbg = if r == self.cur_r { BG_HDR_ACT } else { BG_HDR };
                let rfg = if r == self.cur_r { (255, 255, 255) } else { COL_MUTED };
                f.fill_rect(0, y, ROW_NUM_W, ROW_H, rbg.0, rbg.1, rbg.2);
                f.draw_rect_outline(0, y, ROW_NUM_W, ROW_H, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);
                let rnum = format!("{:>3}", r + 1);
                f.draw_str_8x8(10, y + 6, &rnum, rfg.0, rfg.1, rfg.2, 1);

                // Cells in this row
                for vc in 0..vis_cols {
                    let c = self.scroll_c + vc;
                    if c >= MAX_COLS {
                        break;
                    }
                    let x = gx + vc * COL_W;
                    let is_sel = r == self.cur_r && c == self.cur_c;

                    if is_sel {
                        let bg = if self.editing { BG_EDIT } else { BG_SEL };
                        f.fill_rect(x, y, COL_W, ROW_H, bg.0, bg.1, bg.2);
                    }
                    f.draw_rect_outline(x, y, COL_W, ROW_H, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);

                    let max_chars = (COL_W - 10) / 8;
                    if is_sel && self.editing {
                        let txt = format!("{}_", self.edit_buf);
                        let disp = if txt.len() > max_chars {
                            &txt[txt.len() - max_chars..]
                        } else {
                            txt.as_str()
                        };
                        f.draw_str_8x8(x + 5, y + 6, disp, 255, 235, 130, 1);
                    } else {
                        let is_formula = self.cells.get(&(r, c)).map(|s| s.starts_with('=')).unwrap_or(false);
                        match self.eval_cell(r, c, 0) {
                            EvalVal::Empty => {}
                            EvalVal::Num(n) => {
                                let s = format_num(n);
                                let disp = if s.len() > max_chars { &s[..max_chars] } else { s.as_str() };
                                // Right-align numbers like Excel
                                let tx = x + COL_W - 5 - disp.len() * 8;
                                let col = if is_formula { COL_FORMULA_VAL } else { COL_NUM };
                                f.draw_str_8x8(tx, y + 6, disp, col.0, col.1, col.2, 1);
                            }
                            EvalVal::Text(s) => {
                                let disp = if s.len() > max_chars { &s[..max_chars] } else { s.as_str() };
                                let col = if r == 0 { (240, 210, 130) } else { COL_TEXT };
                                f.draw_str_8x8(x + 5, y + 6, disp, col.0, col.1, col.2, 1);
                            }
                            EvalVal::Err(e) => {
                                f.draw_str_8x8(x + 5, y + 6, e, COL_ERR.0, COL_ERR.1, COL_ERR.2, 1);
                            }
                        }
                    }

                    // Crisp 2px selection border on active cell
                    if is_sel {
                        let bcol = if self.editing { (255, 210, 90) } else { COL_ACCENT };
                        f.draw_rect_outline(x, y, COL_W, ROW_H, bcol.0, bcol.1, bcol.2);
                        f.draw_rect_outline(x + 1, y + 1, COL_W - 2, ROW_H - 2, bcol.0, bcol.1, bcol.2);
                    }
                }
            }

            // 5. Bottom Status Bar
            let by = fb_h - BOT_BAR_H;
            f.fill_rect(0, by, fb_w, BOT_BAR_H, BG_FX.0, BG_FX.1, BG_FX.2);
            f.fill_rect(0, by, fb_w, 1, COL_GRID_LINE.0, COL_GRID_LINE.1, COL_GRID_LINE.2);
            let msg = if self.editing {
                "EDITING | Enter:Confirm  Tab:Next Cell  Esc:Cancel  (=SUM(A1:A5), =AVG, =MIN, =MAX)"
            } else if let Some(ref m) = self.status_msg {
                m.as_str()
            } else {
                "Type/F2:Edit  F3:Save CSV  F4:Clear  F5:Demo  Arrows/Tab/Click/Wheel:Nav  Esc:Quit"
            };
            let mcol = if self.confirm_quit {
                COL_ERR
            } else if self.editing {
                (255, 235, 130)
            } else if self.status_msg.is_some() {
                COL_GREEN
            } else {
                COL_MUTED
            };
            f.draw_str_8x8(10, by + 7, msg, mcol.0, mcol.1, mcol.2, 1);

            // 6. Crisp HD Mouse Arrow Cursor
            draw_arrow_cursor(f, self.mouse_x, self.mouse_y);
        });

        self.dirty = false;
    }
}

// --- Excel Formula Evaluator ---

fn parse_cell_ref(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    if b.len() < 2 {
        return None;
    }
    let col_b = b[0].to_ascii_uppercase();
    if !(b'A'..=b'Z').contains(&col_b) {
        return None;
    }
    let col = (col_b - b'A') as usize;
    let row_num = core::str::from_utf8(&b[1..]).ok()?.parse::<usize>().ok()?;
    if row_num < 1 || row_num > MAX_ROWS {
        return None;
    }
    Some((row_num - 1, col))
}

struct FormulaParser<'a> {
    sheet: &'a SheetState,
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> FormulaParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.bytes.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Result<f64, &'static str> {
        let mut lhs = self.parse_term()?;
        loop {
            match self.peek() {
                Some(b'+') => {
                    self.pos += 1;
                    lhs += self.parse_term()?;
                }
                Some(b'-') => {
                    self.pos += 1;
                    lhs -= self.parse_term()?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<f64, &'static str> {
        let mut lhs = self.parse_factor()?;
        loop {
            match self.peek() {
                Some(b'*') => {
                    self.pos += 1;
                    lhs *= self.parse_factor()?;
                }
                Some(b'/') => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    if rhs == 0.0 {
                        return Err("#DIV/0!");
                    }
                    lhs /= rhs;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_factor(&mut self) -> Result<f64, &'static str> {
        self.skip_ws();
        match self.peek() {
            Some(b'-') => {
                self.pos += 1;
                Ok(-self.parse_factor()?)
            }
            Some(b'+') => {
                self.pos += 1;
                self.parse_factor()
            }
            Some(b'(') => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if self.peek() != Some(b')') {
                    return Err("#SYNTAX");
                }
                self.pos += 1;
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() || c == b'.' => {
                let start = self.pos;
                while self.pos < self.bytes.len()
                    && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'.')
                {
                    self.pos += 1;
                }
                let s = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "#ERR")?;
                s.parse::<f64>().map_err(|_| "#NUM!")
            }
            Some(c) if c.is_ascii_alphabetic() => {
                let start = self.pos;
                while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_alphanumeric() {
                    self.pos += 1;
                }
                let ident = core::str::from_utf8(&self.bytes[start..self.pos]).map_err(|_| "#ERR")?;
                if self.peek() == Some(b'(') {
                    self.pos += 1;
                    let vals = self.parse_arg_list()?;
                    let upper = ident.to_ascii_uppercase();
                    match upper.as_str() {
                        "SUM" => Ok(vals.iter().sum()),
                        "AVG" | "AVERAGE" => {
                            if vals.is_empty() {
                                Ok(0.0)
                            } else {
                                Ok(vals.iter().sum::<f64>() / vals.len() as f64)
                            }
                        }
                        "MIN" => Ok(vals.iter().copied().fold(f64::INFINITY, |a, b| if b < a { b } else { a })),
                        "MAX" => Ok(vals.iter().copied().fold(f64::NEG_INFINITY, |a, b| if b > a { b } else { a })),
                        "COUNT" => Ok(vals.len() as f64),
                        _ => Err("#NAME?"),
                    }
                } else {
                    let (r, col) = parse_cell_ref(ident).ok_or("#REF!")?;
                    match self.sheet.eval_cell(r, col, self.depth) {
                        EvalVal::Num(n) => Ok(n),
                        EvalVal::Empty => Ok(0.0),
                        EvalVal::Text(_) => Ok(0.0),
                        EvalVal::Err(e) => Err(e),
                    }
                }
            }
            _ => Err("#SYNTAX"),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<f64>, &'static str> {
        let mut vals = Vec::new();
        loop {
            if self.peek() == Some(b')') {
                self.pos += 1;
                break;
            }
            self.skip_ws();
            // Check for range like A1:B5
            let save = self.pos;
            let mut end = save;
            while end < self.bytes.len() && self.bytes[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end < self.bytes.len() && self.bytes[end] == b':' {
                let s1 = core::str::from_utf8(&self.bytes[save..end]).map_err(|_| "#REF!")?;
                let mut end2 = end + 1;
                while end2 < self.bytes.len() && self.bytes[end2].is_ascii_alphanumeric() {
                    end2 += 1;
                }
                let s2 = core::str::from_utf8(&self.bytes[end + 1..end2]).map_err(|_| "#REF!")?;
                let (r1, c1) = parse_cell_ref(s1).ok_or("#REF!")?;
                let (r2, c2) = parse_cell_ref(s2).ok_or("#REF!")?;
                let (r_lo, r_hi) = if r1 <= r2 { (r1, r2) } else { (r2, r1) };
                let (c_lo, c_hi) = if c1 <= c2 { (c1, c2) } else { (c2, c1) };
                for r in r_lo..=r_hi {
                    for c in c_lo..=c_hi {
                        match self.sheet.eval_cell(r, c, self.depth) {
                            EvalVal::Num(n) => vals.push(n),
                            EvalVal::Err(e) => return Err(e),
                            _ => {}
                        }
                    }
                }
                self.pos = end2;
            } else {
                vals.push(self.parse_expr()?);
            }
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b')') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err("#SYNTAX"),
            }
        }
        Ok(vals)
    }
}

fn eval_formula(sheet: &SheetState, expr: &str, depth: usize) -> Result<f64, &'static str> {
    if expr.is_empty() {
        return Ok(0.0);
    }
    let mut p = FormulaParser {
        sheet,
        bytes: expr.as_bytes(),
        pos: 0,
        depth,
    };
    let v = p.parse_expr()?;
    if v.is_infinite() || v.is_nan() {
        return Err("#NUM!");
    }
    Ok(v)
}

fn format_num(n: f64) -> String {
    if n.is_nan() || n.is_infinite() {
        return String::from("#NUM!");
    }
    let neg = n < 0.0;
    let abs = if neg { -n } else { n };
    let scaled = (abs * 100.0 + 0.5) as u64;
    let int_part = scaled / 100;
    let frac = scaled % 100;
    let sign = if neg && scaled > 0 { "-" } else { "" };
    if frac == 0 {
        format!("{}{}", sign, int_part)
    } else if frac % 10 == 0 {
        format!("{}{}.{}", sign, int_part, frac / 10)
    } else {
        format!("{}{}.{:02}", sign, int_part, frac)
    }
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_quotes = true;
        } else if c == ',' {
            fields.push(core::mem::take(&mut cur));
        } else if c != '\r' {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

fn draw_arrow_cursor(f: &mut crate::fb::Framebuffer, mx: i32, my: i32) {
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

static STATE: Mutex<SheetState> = Mutex::new(SheetState::new_const());

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(filename: &str) {
    let mut st = STATE.lock();
    st.load(filename, None);
    st.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn start_in_fat32(display_name: &str, full_fat_path: &str) {
    let mut st = STATE.lock();
    st.load(display_name, Some(full_fat_path.to_string()));
    st.render();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let mut st = STATE.lock();
    let (fb_w, fb_h) = fb::dimensions();
    let (gx, gy) = SheetState::grid_origin();
    let (vis_cols, vis_rows) = SheetState::visible_dims(fb_w, fb_h);

    // Mouse wheel vertical scroll
    let wheel = crate::mouse::take_scroll();
    if wheel != 0 {
        let max_sr = MAX_ROWS.saturating_sub(vis_rows);
        if wheel < 0 {
            st.scroll_r = st.scroll_r.saturating_sub((-wheel as usize) * 3);
        } else {
            st.scroll_r = (st.scroll_r + (wheel as usize) * 3).min(max_sr);
        }
        st.cur_r = st.cur_r.clamp(st.scroll_r, (st.scroll_r + vis_rows - 1).min(MAX_ROWS - 1));
        st.dirty = true;
    }

    // Mouse click-to-select cell + live HD cursor tracking
    let (mx, my, buttons) = crate::mouse::state_hd();
    if mx != st.mouse_x || my != st.mouse_y {
        st.mouse_x = mx;
        st.mouse_y = my;
        st.dirty = true;
    }
    let left = (buttons & 1) != 0;
    if left && !st.prev_mouse_left {
        let mx = mx as usize;
        let my = my as usize;
        if mx >= gx && my >= gy && my < fb_h.saturating_sub(BOT_BAR_H) {
            if st.editing {
                st.commit_edit();
            }
            let c = (st.scroll_c + (mx - gx) / COL_W).min(MAX_COLS - 1);
            let r = (st.scroll_r + (my - gy) / ROW_H).min(MAX_ROWS - 1);
            if c < st.scroll_c + vis_cols && r < st.scroll_r + vis_rows {
                st.cur_c = c;
                st.cur_r = r;
                st.dirty = true;
            }
        }
    }
    st.prev_mouse_left = left;

    // Live RTC clock tick
    let dt = crate::rtc::read_datetime();
    if dt.second != st.last_sec {
        st.dirty = true;
    }

    if st.dirty {
        st.render();
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut st = STATE.lock();

    if st.editing {
        match key {
            DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
                st.editing = false;
                st.edit_buf.clear();
                st.dirty = true;
            }
            DecodedKey::Unicode('\n') => {
                st.commit_edit();
                if st.cur_r + 1 < MAX_ROWS {
                    st.cur_r += 1;
                }
                st.dirty = true;
            }
            DecodedKey::Unicode('\t') => {
                st.commit_edit();
                if st.cur_c + 1 < MAX_COLS {
                    st.cur_c += 1;
                }
                st.dirty = true;
            }
            DecodedKey::Unicode('\x08') => {
                st.edit_buf.pop();
                st.dirty = true;
            }
            DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                if st.edit_buf.len() < 80 {
                    st.edit_buf.push(c);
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

    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
            if st.modified && !st.confirm_quit {
                st.confirm_quit = true;
                st.status_msg = Some(String::from("Unsaved changes! F3: Save CSV | Esc again: Discard & Quit"));
                st.render();
                return;
            }
            drop(st);
            vga_buffer::clear_screen();
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        _ => {
            st.confirm_quit = false;
        }
    }

    match key {
        DecodedKey::RawKey(KeyCode::F2) | DecodedKey::Unicode('\n') => {
            st.editing = true;
            st.edit_buf = st.cells.get(&(st.cur_r, st.cur_c)).cloned().unwrap_or_default();
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F3) => {
            st.save_csv();
        }
        DecodedKey::RawKey(KeyCode::F4)
        | DecodedKey::RawKey(KeyCode::Delete)
        | DecodedKey::Unicode('\x7f')
        | DecodedKey::Unicode('\x08') => {
            let key_rc = (st.cur_r, st.cur_c);
            if st.cells.remove(&key_rc).is_some() {
                st.modified = true;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::F5) => {
            st.load_demo();
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            if st.cur_r > 0 {
                st.cur_r -= 1;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            if st.cur_r + 1 < MAX_ROWS {
                st.cur_r += 1;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            if st.cur_c > 0 {
                st.cur_c -= 1;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('\t') => {
            if st.cur_c + 1 < MAX_COLS {
                st.cur_c += 1;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::Home) => {
            st.cur_c = 0;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            st.cur_r = st.cur_r.saturating_sub(15);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            st.cur_r = (st.cur_r + 15).min(MAX_ROWS - 1);
            st.dirty = true;
        }
        DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
            // Start typing directly into the selected cell (just like Excel!)
            st.editing = true;
            st.edit_buf.clear();
            st.edit_buf.push(c);
            st.dirty = true;
        }
        _ => {}
    }

    if st.dirty {
        st.render();
    }
}
