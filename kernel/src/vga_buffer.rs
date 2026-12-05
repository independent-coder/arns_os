use core::fmt;
use core::sync::atomic::{AtomicUsize, Ordering};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use spin::Mutex;
use x86_64::instructions::interrupts;

use crate::fb;

const MAX_ROWS: usize = 64;
const MAX_COLS: usize = 160;
const BASE_CELL_W: usize = 8;
const BASE_CELL_H: usize = 12;

// Stored in half-units: 2 = 1.0x (8x12), 3 = 1.5x (12x18), 4 = 2.0x (16x24)
static TEXT_SCALE_HALF: AtomicUsize = AtomicUsize::new(3);

pub fn get_scale_str() -> &'static str {
    match TEXT_SCALE_HALF.load(Ordering::Relaxed) {
        3 => "1.5",
        4 => "2",
        _ => "1",
    }
}

pub fn set_scale_half(half_units: usize) {
    let s = half_units.clamp(2, 4);
    TEXT_SCALE_HALF.store(s, Ordering::Relaxed);
    clear_screen();
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Color {
    Black = 0,
    Blue = 1,
    Green = 2,
    Cyan = 3,
    Red = 4,
    Magenta = 5,
    Brown = 6,
    LightGray = 7,
    DarkGray = 8,
    LightBlue = 9,
    LightGreen = 10,
    LightCyan = 11,
    LightRed = 12,
    Pink = 13,
    Yellow = 14,
    White = 15,
}

#[inline]
fn color_to_rgb(c: Color) -> (u8, u8, u8) {
    match c {
        Color::Black => (0, 0, 0),
        Color::Blue => (0, 0, 170),
        Color::Green => (0, 170, 0),
        Color::Cyan => (0, 170, 170),
        Color::Red => (170, 0, 0),
        Color::Magenta => (170, 0, 170),
        Color::Brown => (170, 85, 0),
        Color::LightGray => (170, 170, 170),
        Color::DarkGray => (85, 85, 85),
        Color::LightBlue => (85, 85, 255),
        Color::LightGreen => (85, 255, 85),
        Color::LightCyan => (85, 255, 255),
        Color::LightRed => (255, 85, 85),
        Color::Pink => (255, 85, 255),
        Color::Yellow => (255, 255, 85),
        Color::White => (255, 255, 255),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenChar {
    ascii_character: u8,
    fg: Color,
    bg: Color,
}

impl ScreenChar {
    const fn blank() -> Self {
        Self {
            ascii_character: b' ',
            fg: Color::White,
            bg: Color::Black,
        }
    }
}

#[inline]
pub fn dims() -> (usize, usize) {
    grid_dims()
}

#[inline]
fn grid_dims() -> (usize, usize) {
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return (80, 25);
    }
    let sh = TEXT_SCALE_HALF.load(Ordering::Relaxed);
    let cell_w = (BASE_CELL_W * sh) / 2;
    let cell_h = (BASE_CELL_H * sh) / 2;
    let cols = (fb_w / cell_w).clamp(40, MAX_COLS);
    let rows = (fb_h / cell_h).clamp(20, MAX_ROWS);
    (cols, rows)
}

fn render_cell(row: usize, col: usize, ch: ScreenChar, underline_cursor: bool) {
    let sh = TEXT_SCALE_HALF.load(Ordering::Relaxed);
    let cell_w = (BASE_CELL_W * sh) / 2;
    let cell_h = (BASE_CELL_H * sh) / 2;
    let px = col * cell_w;
    let py = row * cell_h;
    let (fr, fg, fb_c) = color_to_rgb(ch.fg);
    let (br, bg, bb) = color_to_rgb(ch.bg);
    let glyph = BASIC_FONTS.get(ch.ascii_character as char).unwrap_or([0; 8]);

    fb::with_fb_no_present(|f| {
        f.fill_rect(px, py, cell_w, cell_h, br, bg, bb);
        for gy in 0..8usize {
            let bits = glyph[gy];
            if bits == 0 {
                continue;
            }
            let y0 = py + ((gy + 2) * sh) / 2;
            let y1 = py + ((gy + 3) * sh) / 2;
            let gh = (y1 - y0).max(1);
            for gx in 0..8usize {
                if (bits & (1 << gx)) != 0 {
                    let x0 = px + (gx * sh) / 2;
                    let x1 = px + ((gx + 1) * sh) / 2;
                    let gw = (x1 - x0).max(1);
                    if gw == 1 && gh == 1 {
                        f.put_pixel(x0, y0, fr, fg, fb_c);
                    } else {
                        f.fill_rect(x0, y0, gw, gh, fr, fg, fb_c);
                    }
                }
            }
        }
        if underline_cursor {
            let ch_h = sh.max(2);
            f.fill_rect(px, py + cell_h - ch_h, cell_w, ch_h, 255, 255, 255);
        }
        f.present_rect(px, py, cell_w, cell_h);
    });
}
pub struct Writer {
    row: usize,
    col: usize,
    fg: Color,
    bg: Color,
    cursor_visible: bool,
    cursor_row: usize,
    cursor_col: usize,
    cells: [[ScreenChar; MAX_COLS]; MAX_ROWS],
}

impl Writer {
    pub fn set_color(&mut self, foreground: Color, background: Color) {
        self.fg = foreground;
        self.bg = background;
    }

    pub fn clear_screen(&mut self) {
        fb::clear(0, 0, 0);
        let (cols, rows) = grid_dims();
        let blank = ScreenChar {
            ascii_character: b' ',
            fg: self.fg,
            bg: self.bg,
        };
        for r in 0..rows {
            for c in 0..cols {
                self.cells[r][c] = blank;
            }
        }
        self.row = 0;
        self.col = 0;
        self.cursor_visible = true;
        self.cursor_row = 0;
        self.cursor_col = 0;
        render_cell(0, 0, blank, true);
    }

    fn erase_old_cursor(&mut self) {
        if self.cursor_visible {
            let (cols, rows) = grid_dims();
            let r = self.cursor_row.min(rows - 1);
            let c = self.cursor_col.min(cols - 1);
            render_cell(r, c, self.cells[r][c], false);
        }
    }

    fn update_cursor(&mut self) {
        let (cols, rows) = grid_dims();
        self.erase_old_cursor();
        self.cursor_visible = true;
        self.cursor_row = self.row.min(rows - 1);
        self.cursor_col = self.col.min(cols - 1);
        render_cell(
            self.cursor_row,
            self.cursor_col,
            self.cells[self.cursor_row][self.cursor_col],
            true,
        );
    }

    #[allow(dead_code)]
    pub fn write_byte(&mut self, byte: u8) {
        self.write_byte_no_cursor(byte);
        self.update_cursor();
    }

    fn write_byte_no_cursor(&mut self, byte: u8) {
        let (cols, _) = grid_dims();
        match byte {
            b'\n' => self.new_line_no_cursor(),
            b'\r' => self.col = 0,
            0x08 => self.backspace_no_cursor(),
            byte => {
                if self.col >= cols {
                    self.new_line_no_cursor();
                }
                let ch = ScreenChar {
                    ascii_character: byte,
                    fg: self.fg,
                    bg: self.bg,
                };
                self.cells[self.row][self.col] = ch;
                render_cell(self.row, self.col, ch, false);
                self.col += 1;
            }
        }
    }

    pub fn write_string(&mut self, s: &str) {
        self.erase_old_cursor();
        for byte in s.bytes() {
            match byte {
                0x20..=0x7e | b'\n' | b'\r' | 0x08 => self.write_byte_no_cursor(byte),
                _ => self.write_byte_no_cursor(0xfe),
            }
        }
        self.update_cursor();
    }

    fn new_line_no_cursor(&mut self) {
        let (cols, rows) = grid_dims();
        self.col = 0;
        if self.row < rows - 1 {
            self.row += 1;
        } else {
            for r in 1..rows {
                self.cells[r - 1] = self.cells[r];
            }
            let blank = ScreenChar {
                ascii_character: b' ',
                fg: self.fg,
                bg: self.bg,
            };
            self.cells[rows - 1] = [blank; MAX_COLS];
            for r in 0..rows {
                for c in 0..cols {
                    render_cell(r, c, self.cells[r][c], false);
                }
            }
        }
    }

    fn backspace_no_cursor(&mut self) {
        if self.col > 0 {
            self.col -= 1;
            let blank = ScreenChar {
                ascii_character: b' ',
                fg: self.fg,
                bg: self.bg,
            };
            self.cells[self.row][self.col] = blank;
            render_cell(self.row, self.col, blank, false);
        }
    }
}

impl fmt::Write for Writer {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_string(s);
        Ok(())
    }
}

pub static WRITER: Mutex<Writer> = Mutex::new(Writer {
    row: 0,
    col: 0,
    fg: Color::White,
    bg: Color::Black,
    cursor_visible: false,
    cursor_row: 0,
    cursor_col: 0,
    cells: [[ScreenChar::blank(); MAX_COLS]; MAX_ROWS],
});

pub fn clear_screen() {
    interrupts::without_interrupts(|| {
        WRITER.lock().clear_screen();
    });
}

pub fn set_color(fg: Color, bg: Color) {
    interrupts::without_interrupts(|| {
        WRITER.lock().set_color(fg, bg);
    });
}

pub fn clear_color() {
    interrupts::without_interrupts(|| {
        WRITER.lock().set_color(Color::White, Color::Black);
    });
}

/// Redraw the entire saved console text buffer onto the HD framebuffer without clearing history.
pub fn redraw_all() {
    let (cols, rows) = grid_dims();
    let sh = TEXT_SCALE_HALF.load(Ordering::Relaxed);
    let cell_w = (BASE_CELL_W * sh) / 2;
    let cell_h = (BASE_CELL_H * sh) / 2;
    interrupts::without_interrupts(|| {
        let w = WRITER.lock();
        fb::with_fb(|f| {
            f.clear(0, 0, 0);
            for r in 0..rows {
                for c in 0..cols {
                    let ch = w.cells[r][c];
                    let is_cur = w.cursor_visible && w.cursor_row == r && w.cursor_col == c;
                    if ch.ascii_character == b' ' && ch.bg == Color::Black && !is_cur {
                        continue;
                    }
                    let px = c * cell_w;
                    let py = r * cell_h;
                    let (fr, fg, fb_c) = color_to_rgb(ch.fg);
                    let (br, bg, bb) = color_to_rgb(ch.bg);
                    f.fill_rect(px, py, cell_w, cell_h, br, bg, bb);
                    let glyph = BASIC_FONTS.get(ch.ascii_character as char).unwrap_or([0; 8]);
                    for gy in 0..8usize {
                        let bits = glyph[gy];
                        if bits == 0 {
                            continue;
                        }
                        let y0 = py + ((gy + 2) * sh) / 2;
                        let y1 = py + ((gy + 3) * sh) / 2;
                        let gh = (y1 - y0).max(1);
                        for gx in 0..8usize {
                            if (bits & (1 << gx)) != 0 {
                                let x0 = px + (gx * sh) / 2;
                                let x1 = px + ((gx + 1) * sh) / 2;
                                let gw = (x1 - x0).max(1);
                                if gw == 1 && gh == 1 {
                                    f.put_pixel(x0, y0, fr, fg, fb_c);
                                } else {
                                    f.fill_rect(x0, y0, gw, gh, fr, fg, fb_c);
                                }
                            }
                        }
                    }
                    if is_cur {
                        let ch_h = sh.max(2);
                        f.fill_rect(px, py + cell_h - ch_h, cell_w, ch_h, 255, 255, 255);
                    }
                }
            }
            f.present();
        });
    });
}

pub fn write_char_at(row: usize, col: usize, byte: u8, fg: Color, bg: Color) {
    let (cols, rows) = grid_dims();
    if row >= rows || col >= cols {
        return;
    }
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        let ch = ScreenChar {
            ascii_character: byte,
            fg,
            bg,
        };
        w.cells[row][col] = ch;
        let is_cur = w.cursor_visible && w.cursor_row == row && w.cursor_col == col;
        render_cell(row, col, ch, is_cur);
    });
}

pub fn hide_cursor() {
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        w.erase_old_cursor();
        w.cursor_visible = false;
    });
}

pub fn set_cursor(row: usize, col: usize) {
    let (cols, rows) = grid_dims();
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        w.erase_old_cursor();
        w.cursor_visible = true;
        w.cursor_row = row.min(rows - 1);
        w.cursor_col = col.min(cols - 1);
        render_cell(
            w.cursor_row,
            w.cursor_col,
            w.cells[w.cursor_row][w.cursor_col],
            true,
        );
    });
}

pub fn redraw_input(start_col: usize, text: &[u8], cursor: usize, prev_len: usize) {
    let (cols, _) = grid_dims();
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        w.erase_old_cursor();
        let row = w.row;
        let fg = w.fg;
        let bg = w.bg;

        for (i, &b) in text.iter().enumerate() {
            if start_col + i < cols {
                let ch = ScreenChar {
                    ascii_character: b,
                    fg,
                    bg,
                };
                w.cells[row][start_col + i] = ch;
                render_cell(row, start_col + i, ch, false);
            }
        }

        for i in text.len()..prev_len {
            if start_col + i < cols {
                let blank = ScreenChar {
                    ascii_character: b' ',
                    fg,
                    bg,
                };
                w.cells[row][start_col + i] = blank;
                render_cell(row, start_col + i, blank, false);
            }
        }

        w.col = (start_col + cursor).min(cols - 1);
        w.update_cursor();
    });
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => ($crate::vga_buffer::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! println {
    () => ($crate::print!("\n"));
    ($($arg:tt)*) => ($crate::print!("{}\n", format_args!($($arg)*)));
}

#[doc(hidden)]
static CAPTURE: Mutex<Option<alloc::string::String>> = Mutex::new(None);

pub fn start_capture() {
    interrupts::without_interrupts(|| {
        *CAPTURE.lock() = Some(alloc::string::String::new());
    });
}

pub fn stop_capture() -> alloc::string::String {
    interrupts::without_interrupts(|| CAPTURE.lock().take().unwrap_or_default())
}

pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;
    interrupts::without_interrupts(|| {
        if let Some(buf) = CAPTURE.lock().as_mut() {
            let _ = buf.write_fmt(args);
            return;
        }
        WRITER.lock().write_fmt(args).unwrap();
    });
}
