use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use x86_64::instructions::port::Port;

static MOUSE_X: AtomicI32 = AtomicI32::new(160);
static MOUSE_Y: AtomicI32 = AtomicI32::new(100);
static MOUSE_HD_X: AtomicI32 = AtomicI32::new(400);
static MOUSE_HD_Y: AtomicI32 = AtomicI32::new(300);
static MOUSE_BUTTONS: AtomicU8 = AtomicU8::new(0);
static MOUSE_SCROLL: AtomicI32 = AtomicI32::new(0);
static HAS_WHEEL: AtomicBool = AtomicBool::new(false);

static PACKET_CYCLE: AtomicU8 = AtomicU8::new(0);
static PACKET_B0: AtomicU8 = AtomicU8::new(0);
static PACKET_B1: AtomicU8 = AtomicU8::new(0);
static PACKET_B2: AtomicU8 = AtomicU8::new(0);

fn wait_write() {
    unsafe {
        let mut status = Port::<u8>::new(0x64);
        for _ in 0..100_000 {
            if (status.read() & 0x02) == 0 {
                return;
            }
            core::hint::spin_loop();
        }
    }
}

fn wait_read() {
    unsafe {
        let mut status = Port::<u8>::new(0x64);
        for _ in 0..100_000 {
            if (status.read() & 0x01) != 0 {
                return;
            }
            core::hint::spin_loop();
        }
    }
}

fn write_mouse(val: u8) {
    unsafe {
        wait_write();
        Port::<u8>::new(0x64).write(0xD4);
        wait_write();
        Port::<u8>::new(0x60).write(val);
    }
}

fn read_data() -> u8 {
    unsafe {
        wait_read();
        Port::<u8>::new(0x60).read()
    }
}

fn set_sample_rate(rate: u8) {
    write_mouse(0xF3);
    let _ = read_data(); // ACK
    write_mouse(rate);
    let _ = read_data(); // ACK
}

fn flush_output_buffer() {
    unsafe {
        let mut status = Port::<u8>::new(0x64);
        let mut data = Port::<u8>::new(0x60);
        for _ in 0..256 {
            if (status.read() & 0x01) == 0 {
                break;
            }
            let _ = data.read();
        }
    }
}

pub fn init() {
    unsafe {
        let mut cmd = Port::<u8>::new(0x64);
        let mut data = Port::<u8>::new(0x60);

        // Disable keyboard and mouse ports while configuring the 8042 controller
        wait_write();
        cmd.write(0xAD);
        wait_write();
        cmd.write(0xA7);

        // Flush any stale scancodes/bytes from port 0x60 so they cannot corrupt config reads
        flush_output_buffer();

        // Enable auxiliary mouse device
        wait_write();
        cmd.write(0xA8);

        // Enable IRQ 1 (keyboard) & IRQ 12 (mouse) and both clocks in 8042 config byte
        wait_write();
        cmd.write(0x20);
        let mut status = read_data();
        status |= 0x01 | 0x02;    // Enable IRQ 1 & IRQ 12
        status &= !(0x10 | 0x20); // Enable keyboard & mouse clocks
        wait_write();
        cmd.write(0x60);
        wait_write();
        data.write(status);

        // Use default settings
        write_mouse(0xF6);
        let _ = read_data(); // ACK

        // IntelliMouse magic knock sequence to enable 4-byte scroll wheel packets
        set_sample_rate(200);
        set_sample_rate(100);
        set_sample_rate(80);
        write_mouse(0xF2); // Get Device ID
        let _ = read_data(); // ACK
        let dev_id = read_data();
        if dev_id == 3 || dev_id == 4 {
            HAS_WHEEL.store(true, Ordering::Relaxed);
        }

        // Enable packet streaming
        write_mouse(0xF4);
        let _ = read_data(); // ACK

        // Flush any stray bytes and re-enable keyboard port
        flush_output_buffer();
        wait_write();
        cmd.write(0xAE);
    }
}

fn commit_packet(flags: u8, b1: u8, b2: u8, dz: i32) {
    // Ignore packets with overflow bits set
    if (flags & 0xC0) != 0 {
        return;
    }
    let dx = b1 as i8 as i32;
    let dy = b2 as i8 as i32;

    let x = (MOUSE_X.load(Ordering::Relaxed) + dx).clamp(0, 319);
    let y = (MOUSE_Y.load(Ordering::Relaxed) - dy).clamp(0, 199);

    let (fb_w, fb_h) = crate::fb::dimensions();
    let max_x = (fb_w as i32 - 1).max(319);
    let max_y = (fb_h as i32 - 1).max(199);
    let hx = (MOUSE_HD_X.load(Ordering::Relaxed) + dx).clamp(0, max_x);
    let hy = (MOUSE_HD_Y.load(Ordering::Relaxed) - dy).clamp(0, max_y);

    MOUSE_X.store(x, Ordering::Relaxed);
    MOUSE_Y.store(y, Ordering::Relaxed);
    MOUSE_HD_X.store(hx, Ordering::Relaxed);
    MOUSE_HD_Y.store(hy, Ordering::Relaxed);
    MOUSE_BUTTONS.store(flags & 0x07, Ordering::Relaxed);
    if dz != 0 {
        MOUSE_SCROLL.fetch_add(dz, Ordering::Relaxed);
    }
}

/// Called from IRQ 12 handler with each incoming byte from port 0x60.
pub fn handle_byte(byte: u8) {
    let cycle = PACKET_CYCLE.load(Ordering::Relaxed);
    match cycle {
        0 => {
            // Bit 3 is always 1 in a valid first byte of a PS/2 mouse packet
            if (byte & 0x08) != 0 {
                PACKET_B0.store(byte, Ordering::Relaxed);
                PACKET_CYCLE.store(1, Ordering::Relaxed);
            }
        }
        1 => {
            PACKET_B1.store(byte, Ordering::Relaxed);
            PACKET_CYCLE.store(2, Ordering::Relaxed);
        }
        2 => {
            if HAS_WHEEL.load(Ordering::Relaxed) {
                PACKET_B2.store(byte, Ordering::Relaxed);
                PACKET_CYCLE.store(3, Ordering::Relaxed);
            } else {
                PACKET_CYCLE.store(0, Ordering::Relaxed);
                commit_packet(
                    PACKET_B0.load(Ordering::Relaxed),
                    PACKET_B1.load(Ordering::Relaxed),
                    byte,
                    0,
                );
            }
        }
        _ => {
            PACKET_CYCLE.store(0, Ordering::Relaxed);
            // Signed 4-bit / 8-bit Z-axis scroll delta (positive = down, negative = up)
            let dz = (byte as i8) as i32;
            commit_packet(
                PACKET_B0.load(Ordering::Relaxed),
                PACKET_B1.load(Ordering::Relaxed),
                PACKET_B2.load(Ordering::Relaxed),
                dz,
            );
        }
    }
}

/// Inject a relative USB HID mouse movement/button/wheel event (from xHCI USB HID driver).
pub fn inject_hid_event(dx: i32, dy: i32, buttons: u8, wheel: i32) {
    let x = (MOUSE_X.load(Ordering::Relaxed) + dx / 2).clamp(0, 319);
    let y = (MOUSE_Y.load(Ordering::Relaxed) + dy / 2).clamp(0, 199);
    MOUSE_X.store(x, Ordering::Relaxed);
    MOUSE_Y.store(y, Ordering::Relaxed);

    let (fb_w, fb_h) = crate::fb::dimensions();
    let max_x = (fb_w as i32 - 1).max(319);
    let max_y = (fb_h as i32 - 1).max(199);
    let hx = (MOUSE_HD_X.load(Ordering::Relaxed) + dx).clamp(0, max_x);
    let hy = (MOUSE_HD_Y.load(Ordering::Relaxed) + dy).clamp(0, max_y);
    MOUSE_HD_X.store(hx, Ordering::Relaxed);
    MOUSE_HD_Y.store(hy, Ordering::Relaxed);
    MOUSE_BUTTONS.store(buttons & 0x07, Ordering::Relaxed);
    if wheel != 0 {
        MOUSE_SCROLL.fetch_add(wheel, Ordering::Relaxed);
    }
}

/// Returns `(x, y, buttons)` where `buttons` bit 0 = left, bit 1 = right, bit 2 = middle.
pub fn state() -> (i32, i32, u8) {
    crate::xhci::poll_hid();
    (
        MOUSE_X.load(Ordering::Relaxed),
        MOUSE_Y.load(Ordering::Relaxed),
        MOUSE_BUTTONS.load(Ordering::Relaxed),
    )
}

/// Returns `(x, y, buttons)` in native HD framebuffer pixel coordinates `(0..fb_w, 0..fb_h)`.
pub fn state_hd() -> (i32, i32, u8) {
    crate::xhci::poll_hid();
    (
        MOUSE_HD_X.load(Ordering::Relaxed),
        MOUSE_HD_Y.load(Ordering::Relaxed),
        MOUSE_BUTTONS.load(Ordering::Relaxed),
    )
}

/// Returns and clears accumulated scroll wheel delta since last call (+ = down, - = up).
pub fn take_scroll() -> i32 {
    MOUSE_SCROLL.swap(0, Ordering::Relaxed)
}
