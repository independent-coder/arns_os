use core::fmt;
use spin::Mutex;
use x86_64::instructions::interrupts;
use x86_64::instructions::port::Port;

const BUFFER_HEIGHT: usize = 25;
const BUFFER_WIDTH: usize = 80;
const VGA_BUFFER: *mut ScreenChar = 0xb8000 as *mut ScreenChar;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(transparent)]
struct ColorCode(u8);

impl ColorCode {
    const fn new(foreground: Color, background: Color) -> ColorCode {
        ColorCode((background as u8) << 4 | (foreground as u8))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
struct ScreenChar {
    ascii_character: u8,
    color_code: ColorCode,
}

pub struct Writer {
    row: usize,
    col: usize,
    color_code: ColorCode,
}

impl Writer {
    pub fn set_color(&mut self, foreground: Color, background: Color) {
        self.color_code = ColorCode::new(foreground, background);
    }

    pub fn clear_screen(&mut self) {
        for row in 0..BUFFER_HEIGHT {
            self.clear_row(row);
        }
        self.row = 0;
        self.col = 0;
        self.update_cursor();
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

                self.write_char(
                    self.row,
                    self.col,
                    ScreenChar {
                        ascii_character: byte,
                        color_code: self.color_code,
                    },
                );
                self.col += 1;
            }
        }
    }

    pub fn write_string(&mut self, s: &str) {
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
            for row in 1..BUFFER_HEIGHT {
                for col in 0..BUFFER_WIDTH {
                    let ch = self.read_char(row, col);
                    self.write_char(row - 1, col, ch);
                }
            }
            self.clear_row(BUFFER_HEIGHT - 1);
        }
    }

    fn backspace_no_cursor(&mut self) {
        if self.col > 0 {
            self.col -= 1;
            let blank = ScreenChar {
                ascii_character: b' ',
                color_code: self.color_code,
            };
            self.write_char(self.row, self.col, blank);
        }
    }

    fn clear_row(&mut self, row: usize) {
        let blank = ScreenChar {
            ascii_character: b' ',
            color_code: self.color_code,
        };
        for col in 0..BUFFER_WIDTH {
            self.write_char(row, col, blank);
        }
    }

    fn write_char(&mut self, row: usize, col: usize, ch: ScreenChar) {
        unsafe {
            VGA_BUFFER.add(row * BUFFER_WIDTH + col).write_volatile(ch);
        }
    }

    fn read_char(&self, row: usize, col: usize) -> ScreenChar {
        unsafe { VGA_BUFFER.add(row * BUFFER_WIDTH + col).read_volatile() }
    }

    fn update_cursor(&self) {
        let pos = (self.row * BUFFER_WIDTH + self.col) as u16;
        unsafe {
            let mut cmd = Port::<u8>::new(0x3D4);
            let mut data = Port::<u8>::new(0x3D5);

            cmd.write(0x0F);
            data.write((pos & 0xFF) as u8);

            cmd.write(0x0E);
            data.write(((pos >> 8) & 0xFF) as u8);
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
    color_code: ColorCode::new(Color::LightCyan, Color::Black),
});

pub fn clear_screen() {
    interrupts::without_interrupts(|| {
        WRITER.lock().clear_screen();
    });
}

pub fn set_color(foreground: Color, background: Color) {
    interrupts::without_interrupts(|| {
        WRITER.lock().set_color(foreground, background);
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
        let ch = ScreenChar {
            ascii_character: byte,
            color_code: ColorCode::new(fg, bg),
        };
        unsafe {
            VGA_BUFFER.add(row * BUFFER_WIDTH + col).write_volatile(ch);
        }
    });
}

pub fn hide_cursor() {
    interrupts::without_interrupts(|| unsafe {
        let mut cmd = Port::<u8>::new(0x3D4);
        let mut data = Port::<u8>::new(0x3D5);
        // Move cursor past cell 1999 (off-screen)
        let pos: u16 = (BUFFER_HEIGHT * BUFFER_WIDTH) as u16;
        cmd.write(0x0F);
        data.write((pos & 0xFF) as u8);
        cmd.write(0x0E);
        data.write(((pos >> 8) & 0xFF) as u8);
    });
}

pub fn set_cursor(row: usize, col: usize) {
    let r = row.min(BUFFER_HEIGHT - 1);
    let c = col.min(BUFFER_WIDTH - 1);
    interrupts::without_interrupts(|| unsafe {
        let mut cmd = Port::<u8>::new(0x3D4);
        let mut data = Port::<u8>::new(0x3D5);
        let pos: u16 = (r * BUFFER_WIDTH + c) as u16;
        cmd.write(0x0F);
        data.write((pos & 0xFF) as u8);
        cmd.write(0x0E);
        data.write(((pos >> 8) & 0xFF) as u8);
    });
}

pub fn redraw_input(start_col: usize, text: &[u8], cursor: usize, prev_len: usize) {
    interrupts::without_interrupts(|| {
        let mut w = WRITER.lock();
        let row = w.row;
        let color = w.color_code;

        for (i, &b) in text.iter().enumerate() {
            if start_col + i < BUFFER_WIDTH {
                w.write_char(
                    row,
                    start_col + i,
                    ScreenChar {
                        ascii_character: b,
                        color_code: color,
                    },
                );
            }
        }

        // Efface les caractères restants si la nouvelle ligne est plus courte
        for i in text.len()..prev_len {
            if start_col + i < BUFFER_WIDTH {
                w.write_char(
                    row,
                    start_col + i,
                    ScreenChar {
                        ascii_character: b' ',
                        color_code: color,
                    },
                );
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