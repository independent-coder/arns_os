use core::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use x86_64::instructions::port::Port;

static MOUSE_X: AtomicI32 = AtomicI32::new(160);
static MOUSE_Y: AtomicI32 = AtomicI32::new(100);
static MOUSE_BUTTONS: AtomicU8 = AtomicU8::new(0);

static PACKET_CYCLE: AtomicU8 = AtomicU8::new(0);
static PACKET_B0: AtomicU8 = AtomicU8::new(0);
static PACKET_B1: AtomicU8 = AtomicU8::new(0);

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

pub fn init() {
    unsafe {
        let mut cmd = Port::<u8>::new(0x64);
        let mut data = Port::<u8>::new(0x60);

        // Enable auxiliary mouse device
        wait_write();
        cmd.write(0xA8);

        // Enable IRQ 12 in PS/2 controller configuration byte
        wait_write();
        cmd.write(0x20);
        let mut status = read_data();
        status |= 0x02;  // Enable IRQ 12
        status &= !0x20; // Enable mouse clock
        wait_write();
        cmd.write(0x60);
        wait_write();
        data.write(status);

        // Use default settings
        write_mouse(0xF6);
        let _ = read_data(); // ACK

        // Enable packet streaming
        write_mouse(0xF4);
        let _ = read_data(); // ACK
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
        _ => {
            PACKET_CYCLE.store(0, Ordering::Relaxed);
            let flags = PACKET_B0.load(Ordering::Relaxed);
            // Ignore packets with overflow bits set
            if (flags & 0xC0) != 0 {
                return;
            }
            let dx = PACKET_B1.load(Ordering::Relaxed) as i8 as i32;
            let dy = byte as i8 as i32;

            let x = (MOUSE_X.load(Ordering::Relaxed) + dx).clamp(0, 319);
            let y = (MOUSE_Y.load(Ordering::Relaxed) - dy).clamp(0, 199);

            MOUSE_X.store(x, Ordering::Relaxed);
            MOUSE_Y.store(y, Ordering::Relaxed);
            MOUSE_BUTTONS.store(flags & 0x07, Ordering::Relaxed);
        }
    }
}

/// Returns `(x, y, buttons)` where `buttons` bit 0 = left, bit 1 = right, bit 2 = middle.
pub fn state() -> (i32, i32, u8) {
    (
        MOUSE_X.load(Ordering::Relaxed),
        MOUSE_Y.load(Ordering::Relaxed),
        MOUSE_BUTTONS.load(Ordering::Relaxed),
    )
}
