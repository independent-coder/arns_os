use core::fmt;
use font8x8::{BASIC_FONTS, UnicodeFonts};
use spin::Mutex;
use x86_64::instructions::interrupts;

use crate::fb;

const BUFFER_HEIGHT: usize = 25;
const BUFFER_WIDTH: usize = 80;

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

fn render_cell(row: usize, col: usize, ch: ScreenChar, underline_cursor: bool) {
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let scale_x = (fb_w / (BUFFER_WIDTH * 8)).max(1);
    let scale_y = (fb_h / (BUFFER_HEIGHT * 12)).max(1);
    let scale = scale_x.min(scale_y);
    let cell_w = 8 * scale;
    let cell_h = 12 * scale;
    let ox = (fb_w.saturating_sub(BUFFER_WIDTH * cell_w)) / 2;
    let oy = 8;

    let px = ox + col * cell_w;
    let py = oy + row * cell_h;
    let (fr, fg, fb_c) = color_to_rgb(ch.fg);
    let (br, bg, bb) = color_to_rgb(ch.bg);
    let glyph = BASIC_FONTS.get(ch.ascii_character as char).unwrap_or([0; 8]);

    fb::with_fb(|f| {
        // Fill cell background
        f.fill_rect(px, py, cell_w, cell_h, br, bg, bb);
        // Draw 8x8 glyph with 1:1 square pixels, vertically centered in cell
        for gy in 0..8usize {
            let bits = glyph[gy];
            if bits == 0 {
                continue;
            }
            let y0 = py + (gy + 2) * scale;
            for gx in 0..8usize {
                if (bits & (1 << gx)) != 0 {
                    f.fill_rect(px + gx * scale, y0, scale, scale, fr, fg, fb_c);
                }
            }
        }
        if underline_cursor {
            let ch_h = scale.max(2).min(cell_h);
            f.fill_rect(px, py + cell_h - ch_h, cell_w, ch_h, 255, 255, 255);
        }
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
    cells: [[ScreenChar; BUFFER_WIDTH]; BUFFER_HEIGHT],
}

impl Writer {
    pub fn set_color(&mut self, foreground: Color, background: Color) {
        self.fg = foreground;
        self.bg = background;
    }

    pub fn clear_screen(&mut self) {
        fb::clear(0, 0, 0);
        let blank = ScreenChar {
            ascii_character: b' ',
            fg: self.fg,
            bg: self.bg,
        };
        for r in 0..BUFFER_HEIGHT {
            for c in 0..BUFFER_WIDTH {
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
            let r = self.cursor_row.min(BUFFER_HEIGHT - 1);
            let c = self.cursor_col.min(BUFFER_WIDTH - 1);
            render_cell(r, c, self.cells[r][c], false);
        }
    }

    fn update_cursor(&mut self) {
        self.erase_old_cursor();
        self.cursor_visible = true;
        self.cursor_row = self.row.min(BUFFER_HEIGHT - 1);
        self.cursor_col = self.col.min(BUFFER_WIDTH - 1);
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
        match byte {
            b'\n' => self.new_line_no_cursor(),
            0x08 => self.backspace_no_cursor(),
            byte => {
                if self.col >= BUFFER_WIDTH {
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
                0x20..=0x7e | b'\n' | 0x08 => self.write_byte_no_cursor(byte),
                _ => self.write_byte_no_cursor(0xfe),
            }
        }
        self.update_cursor();
    }

    fn new_line_no_cursor(&mut self) {
        self.col = 0;
        if self.row < BUFFER_HEIGHT - 1 {
            self.row += 1;
        } else {
            for r in 1..BUFFER_HEIGHT {
                self.cells[r - 1] = self.cells[r];
            }
            let blank = ScreenChar {
                ascii_character: b' ',
                fg: self.fg,
                bg: self.bg,
            };
            self.cells[BUFFER_HEIGHT - 1] = [blank; BUFFER_WIDTH];
            // Redraw all cells after scroll
            for r in 0..BUFFER_HEIGHT {
                for c in 0..BUFFER_WIDTH {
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
    cells: [[ScreenChar::blank(); BUFFER_WIDTH]; BUFFER_HEIGHT],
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

pub fn write_char_at(row: usize, col: usize, byte: u8, fg: Color, bg: Color) {
    if row >= BUFFER_HEIGHT || col >= BUFFER_WIDTH {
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
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        w.erase_old_cursor();
        w.cursor_visible = true;
        w.cursor_row = row.min(BUFFER_HEIGHT - 1);
        w.cursor_col = col.min(BUFFER_WIDTH - 1);
        render_cell(
            w.cursor_row,
            w.cursor_col,
            w.cells[w.cursor_row][w.cursor_col],
            true,
        );
    });
}

pub fn redraw_input(start_col: usize, text: &[u8], cursor: usize, prev_len: usize) {
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        w.erase_old_cursor();
        let row = w.row;
        let fg = w.fg;
        let bg = w.bg;

        for (i, &b) in text.iter().enumerate() {
            if start_col + i < BUFFER_WIDTH {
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
            if start_col + i < BUFFER_WIDTH {
                let blank = ScreenChar {
                    ascii_character: b' ',
                    fg,
                    bg,
                };
                w.cells[row][start_col + i] = blank;
                render_cell(row, start_col + i, blank, false);
            }
        }

        w.col = (start_col + cursor).min(BUFFER_WIDTH - 1);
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
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;
    interrupts::without_interrupts(|| {
        WRITER.lock().write_fmt(args).unwrap();
    });
}
