use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;
use x86_64::instructions::port::Port;
use font8x8::{BASIC_FONTS, UnicodeFonts};

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 200;
pub const FB_SIZE: usize = WIDTH * HEIGHT;

const VGA_MEM: *mut u8 = 0xA0000 as *mut u8;
const FONT_SIZE: usize = 8192; // 256 glyphs * 32 bytes in VGA Plane 2

static IN_MODE_13H: AtomicBool = AtomicBool::new(false);
static BACKBUFFER: Mutex<[u8; FB_SIZE]> = Mutex::new([0; FB_SIZE]);

struct SavedTextState {
    saved: bool,
    font: [u8; FONT_SIZE],
    palette: [u8; 768],
}

static SAVED_TEXT: Mutex<SavedTextState> = Mutex::new(SavedTextState {
    saved: false,
    font: [0; FONT_SIZE],
    palette: [0; 768],
});

// Standard VGA register dumps (MISC: 1, SEQ: 5, CRTC: 25, GC: 9, AC: 21)
const MODE_80X25_TEXT: [u8; 61] = [
    // MISC
    0x67,
    // SEQ
    0x03, 0x00, 0x03, 0x00, 0x02,
    // CRTC
    0x5F, 0x4F, 0x50, 0x82, 0x55, 0x81, 0xBF, 0x1F,
    0x00, 0x4F, 0x0D, 0x0E, 0x00, 0x00, 0x00, 0x50,
    0x9C, 0x0E, 0x8F, 0x28, 0x1F, 0x96, 0xB9, 0xA3,
    0xFF,
    // GC
    0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x0E, 0x00, 0xFF,
    // AC
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x14, 0x07,
    0x38, 0x39, 0x3A, 0x3B, 0x3C, 0x3D, 0x3E, 0x3F,
    0x0C, 0x00, 0x0F, 0x08, 0x00,
];

const MODE_320X200X256: [u8; 61] = [
    // MISC
    0x63,
    // SEQ
    0x03, 0x01, 0x0F, 0x00, 0x0E,
    // CRTC
    0x5F, 0x4F, 0x50, 0x82, 0x54, 0x80, 0xBF, 0x1F,
    0x00, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x9C, 0x0E, 0x8F, 0x28, 0x40, 0x96, 0xB9, 0xA3,
    0xFF,
    // GC
    0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x05, 0x0F, 0xFF,
    // AC
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07,
    0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
    0x41, 0x00, 0x0F, 0x00, 0x00,
];

pub fn is_mode_13h() -> bool {
    IN_MODE_13H.load(Ordering::Relaxed)
}

fn write_regs(regs: &[u8; 61]) {
    unsafe {
        let mut idx = 0;

        // 1. Miscellaneous Output Register
        Port::<u8>::new(0x3C2).write(regs[idx]);
        idx += 1;

        // 2. Sequencer Registers
        let mut seq_idx = Port::<u8>::new(0x3C4);
        let mut seq_data = Port::<u8>::new(0x3C5);
        for i in 0..5u8 {
            seq_idx.write(i);
            seq_data.write(regs[idx]);
            idx += 1;
        }

        // 3. Unlock CRTC registers 0..7
        let mut crtc_idx = Port::<u8>::new(0x3D4);
        let mut crtc_data = Port::<u8>::new(0x3D5);
        crtc_idx.write(0x03);
        let v3 = crtc_data.read();
        crtc_data.write(v3 | 0x80);

        crtc_idx.write(0x11);
        let v11 = crtc_data.read();
        crtc_data.write(v11 & !0x80);

        // Write CRTC Registers
        for i in 0..25u8 {
            let mut val = regs[idx];
            if i == 0x03 {
                val |= 0x80;
            } else if i == 0x11 {
                val &= !0x80;
            }
            crtc_idx.write(i);
            crtc_data.write(val);
            idx += 1;
        }

        // 4. Graphics Controller Registers
        let mut gc_idx = Port::<u8>::new(0x3CE);
        let mut gc_data = Port::<u8>::new(0x3CF);
        for i in 0..9u8 {
            gc_idx.write(i);
            gc_data.write(regs[idx]);
            idx += 1;
        }

        // 5. Attribute Controller Registers
        let mut instat = Port::<u8>::new(0x3DA);
        let mut ac = Port::<u8>::new(0x3C0);
        for i in 0..21u8 {
            let _ = instat.read(); // Reset flip-flop to index mode
            ac.write(i);
            ac.write(regs[idx]);
            idx += 1;
        }

        // Unblank display (PAS bit)
        let _ = instat.read();
        ac.write(0x20);
    }
}

fn access_font_plane(buf: &mut [u8; FONT_SIZE], write_to_vga: bool) {
    unsafe {
        let mut seq_idx = Port::<u8>::new(0x3C4);
        let mut seq_data = Port::<u8>::new(0x3C5);
        let mut gc_idx = Port::<u8>::new(0x3CE);
        let mut gc_data = Port::<u8>::new(0x3CF);

        // Save current sequencer & graphics controller state
        seq_idx.write(2);
        let seq2 = seq_data.read();
        seq_idx.write(4);
        let seq4 = seq_data.read();

        gc_idx.write(4);
        let gc4 = gc_data.read();
        gc_idx.write(5);
        let gc5 = gc_data.read();
        gc_idx.write(6);
        let gc6 = gc_data.read();

        // Map Plane 2 linearly at 0xA0000
        seq_idx.write(2);
        seq_data.write(0x04); // Write plane 2
        seq_idx.write(4);
        seq_data.write(0x07); // Sequential addressing, no odd/even

        gc_idx.write(4);
        gc_data.write(0x02); // Read plane 2
        gc_idx.write(5);
        gc_data.write(0x00); // Read/write mode 0
        gc_idx.write(6);
        gc_data.write(0x04); // 0xA0000 - 0xAFFFF

        if write_to_vga {
            for (i, &byte) in buf.iter().enumerate() {
                VGA_MEM.add(i).write_volatile(byte);
            }
        } else {
            for (i, byte) in buf.iter_mut().enumerate() {
                *byte = VGA_MEM.add(i).read_volatile();
            }
        }

        // Restore registers
        seq_idx.write(2);
        seq_data.write(seq2);
        seq_idx.write(4);
        seq_data.write(seq4);

        gc_idx.write(4);
        gc_data.write(gc4);
        gc_idx.write(5);
        gc_data.write(gc5);
        gc_idx.write(6);
        gc_data.write(gc6);
    }
}

fn save_dac_palette(palette: &mut [u8; 768]) {
    unsafe {
        let mut read_idx = Port::<u8>::new(0x3C7);
        let mut data = Port::<u8>::new(0x3C9);
        read_idx.write(0);
        for slot in palette.iter_mut() {
            *slot = data.read();
        }
    }
}

fn restore_dac_palette(palette: &[u8; 768]) {
    unsafe {
        let mut write_idx = Port::<u8>::new(0x3C8);
        let mut data = Port::<u8>::new(0x3C9);
        write_idx.write(0);
        for &val in palette.iter() {
            data.write(val);
        }
    }
}

pub fn enter_mode_13h() {
    cpu_interrupts::without_interrupts(|| {
        if IN_MODE_13H.load(Ordering::Relaxed) {
            return;
        }
        {
            let mut saved = SAVED_TEXT.lock();
            if !saved.saved {
                save_dac_palette(&mut saved.palette);
                access_font_plane(&mut saved.font, false);
                saved.saved = true;
            }
        }
        write_regs(&MODE_320X200X256);
        clear(0);
        IN_MODE_13H.store(true, Ordering::Relaxed);
    });
}

pub fn exit_mode_13h() {
    cpu_interrupts::without_interrupts(|| {
        if !IN_MODE_13H.load(Ordering::Relaxed) {
            return;
        }
        write_regs(&MODE_80X25_TEXT);
        {
            let mut saved = SAVED_TEXT.lock();
            if saved.saved {
                access_font_plane(&mut saved.font, true);
                restore_dac_palette(&saved.palette);
            }
        }
        IN_MODE_13H.store(false, Ordering::Relaxed);
    });
    crate::vga_buffer::clear_screen();
}

/// Set one entry in the 256-color VGA DAC (r, g, b are 6-bit: 0..=63).
pub fn set_palette_color(index: u8, r: u8, g: u8, b: u8) {
    unsafe {
        let mut write_idx = Port::<u8>::new(0x3C8);
        let mut data = Port::<u8>::new(0x3C9);
        write_idx.write(index);
        data.write(r & 0x3F);
        data.write(g & 0x3F);
        data.write(b & 0x3F);
    }
}

/// Wait for VGA vertical retrace (tear-free updates).
pub fn wait_vsync() {
    unsafe {
        let mut status = Port::<u8>::new(0x3DA);
        while (status.read() & 0x08) != 0 {
            core::hint::spin_loop();
        }
        while (status.read() & 0x08) == 0 {
            core::hint::spin_loop();
        }
    }
}

pub fn clear(color: u8) {
    unsafe {
        core::ptr::write_bytes(VGA_MEM, color, FB_SIZE);
    }
}

pub fn blit(backbuffer: &[u8; FB_SIZE]) {
    unsafe {
        core::ptr::copy_nonoverlapping(backbuffer.as_ptr(), VGA_MEM, FB_SIZE);
    }
}

#[inline]
pub fn put_pixel(buf: &mut [u8; FB_SIZE], x: isize, y: isize, color: u8) {
    if x >= 0 && x < WIDTH as isize && y >= 0 && y < HEIGHT as isize {
        buf[(y as usize) * WIDTH + (x as usize)] = color;
    }
}

pub fn fill_rect(buf: &mut [u8; FB_SIZE], x: isize, y: isize, w: isize, h: isize, color: u8) {
    let x0 = x.max(0).min(WIDTH as isize) as usize;
    let y0 = y.max(0).min(HEIGHT as isize) as usize;
    let x1 = (x + w).max(0).min(WIDTH as isize) as usize;
    let y1 = (y + h).max(0).min(HEIGHT as isize) as usize;

    for py in y0..y1 {
        let row = py * WIDTH;
        buf[row + x0..row + x1].fill(color);
    }
}

pub fn draw_line(buf: &mut [u8; FB_SIZE], mut x0: isize, mut y0: isize, x1: isize, y1: isize, color: u8) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;

    loop {
        put_pixel(buf, x0, y0, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

pub fn draw_circle(buf: &mut [u8; FB_SIZE], cx: isize, cy: isize, radius: isize, color: u8) {
    let mut x = radius;
    let mut y = 0;
    let mut err = 1 - x;

    while x >= y {
        put_pixel(buf, cx + x, cy + y, color);
        put_pixel(buf, cx + y, cy + x, color);
        put_pixel(buf, cx - y, cy + x, color);
        put_pixel(buf, cx - x, cy + y, color);
        put_pixel(buf, cx - x, cy - y, color);
        put_pixel(buf, cx - y, cy - x, color);
        put_pixel(buf, cx + y, cy - x, color);
        put_pixel(buf, cx + x, cy - y, color);
        y += 1;
        if err < 0 {
            err += 2 * y + 1;
        } else {
            x -= 1;
            err += 2 * (y - x + 1);
        }
    }
}


#[inline]
fn draw_char_with_font(buf: &mut [u8; FB_SIZE], x: isize, y: isize, ch: u8, color: u8, font: &[u8; FONT_SIZE]) {
    let glyph_offset = (ch as usize) * 32;
    for row in 0..16usize {
        let bits = font[glyph_offset + row];
        for col in 0..8usize {
            if (bits & (0x80 >> col)) != 0 {
                put_pixel(buf, x + col as isize, y + row as isize, color);
            }
        }
    }
}

#[allow(dead_code)]
pub fn draw_char(buf: &mut [u8; FB_SIZE], x: isize, y: isize, ch: u8, color: u8) {
    let saved = SAVED_TEXT.lock();
    if !saved.saved {
        return;
    }
    draw_char_with_font(buf, x, y, ch, color, &saved.font);
}

pub fn draw_char_8x8(buf: &mut [u8; FB_SIZE], x: isize, y: isize, ch: u8, color: u8) {
    if let Some(glyph) = BASIC_FONTS.get(ch as char) {
        for (row, &bits) in glyph.iter().enumerate() {
            for col in 0..8usize {
                if (bits & (1 << col)) != 0 {
                    put_pixel(buf, x + col as isize, y + row as isize, color);
                }
            }
        }
    }
}

pub fn draw_str_8x8(buf: &mut [u8; FB_SIZE], mut x: isize, y: isize, s: &str, color: u8) {
    for &b in s.as_bytes() {
        draw_char_8x8(buf, x, y, b, color);
        x += 8;
    }
}

pub fn draw_str(buf: &mut [u8; FB_SIZE], mut x: isize, y: isize, s: &str, color: u8) {
    let saved = SAVED_TEXT.lock();
    if !saved.saved {
        return;
    }
    for &b in s.as_bytes() {
        draw_char_with_font(buf, x, y, b, color, &saved.font);
        x += 8;
    }
}

pub fn with_backbuffer<F, R>(f: F) -> R
where
    F: FnOnce(&mut [u8; FB_SIZE]) -> R,
{
    let mut buf = BACKBUFFER.lock();
    f(&mut buf)
}

/// Wait for VSync (with interrupts enabled) then blit the shared backbuffer.
pub fn present() {
    wait_vsync();
    cpu_interrupts::without_interrupts(|| {
        if is_mode_13h() {
            let buf = BACKBUFFER.lock();
            blit(&buf);
        }
    });
}