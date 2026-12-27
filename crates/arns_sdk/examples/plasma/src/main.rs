//! ArnsOS Ring 3 ELF64 Graphical Demo (`plasma.elf`)
//!
//! Demonstrates `arns_sdk` ABI v2:
//! - Dynamic heap (`Vec<u32>` allocated via `SYS_MMAP`)
//! - Fast RGB32 framebuffer blitting (`fb_blit_centered`)
//! - CLI arguments (`args()`), raw scancode input (`read_scancode()`), and timers (`uptime_ms()`)

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;

arns_sdk::entry!(main);

fn main() -> i32 {
    let cli = arns_sdk::args();
    arns_sdk::println!(
        "[plasma.elf] Ring 3 PID={} | args='{}' | Press ESC to exit",
        arns_sdk::getpid(),
        cli
    );

    const W: usize = 320;
    const H: usize = 200;
    let mut fb = vec![0u32; W * H];
    let mut t: u32 = 0;

    // Startup chime
    arns_sdk::beep(660, 40);

    loop {
        // Poll raw PS/2 scancodes (0x01 = Esc pressed)
        loop {
            let sc = arns_sdk::read_scancode();
            if sc == 0 {
                break;
            }
            if sc == 0x01 {
                arns_sdk::println!("[plasma.elf] Clean exit after {} frames.", t);
                return 0;
            }
        }

        // Animated RGB32 plasma pattern
        for y in 0..H {
            let row = y * W;
            for x in 0..W {
                let r = ((x as u32).wrapping_add(t * 2)) & 0xFF;
                let g = ((y as u32).wrapping_add(t)) & 0xFF;
                let b = (((x ^ y) as u32).wrapping_add(t * 3)) & 0xFF;
                fb[row + x] = (r << 16) | (g << 8) | b;
            }
        }

        arns_sdk::fb_blit_centered(&fb, W, H);
        t = t.wrapping_add(1);
        arns_sdk::sleep_ms(16);
    }
}
