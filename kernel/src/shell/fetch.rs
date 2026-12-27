//! Neofetch-style system summary (`fetch`) and CPUID brand string reader.

use alloc::string::{String, ToString};

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println};

pub(super) fn read_cpu_brand() -> String {
    let mut bytes = [0u8; 48];
    let max_ext = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0004 {
        for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
            let r = core::arch::x86_64::__cpuid(*leaf);
            let off = i * 16;
            bytes[off..off + 4].copy_from_slice(&r.eax.to_le_bytes());
            bytes[off + 4..off + 8].copy_from_slice(&r.ebx.to_le_bytes());
            bytes[off + 8..off + 12].copy_from_slice(&r.ecx.to_le_bytes());
            bytes[off + 12..off + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
        let s = core::str::from_utf8(&bytes).unwrap_or("x86_64 CPU");
        return s.trim_matches('\0').trim().to_string();
    }
    String::from("x86_64 CPU")
}

pub(super) fn print_fetch() {
    let logo: [&str; 6] = [
        r"    ___                    ____  _____ ",
        r"   /   |  _________  _____/ __ \/ ___/ ",
        r"  / /| | / ___/ __ \/ ___/ / / /\__ \  ",
        r" / ___ |/ /  / / / (__  ) /_/ /___/ /  ",
        r"/_/  |_/_/  /_/ /_/____/\____//____/   ",
        r"                                       ",
    ];
    let (fb_w, fb_h) = crate::fb::dimensions();
    let (used, _, total) = crate::allocator::stats();
    let secs = interrupts::ticks() / interrupts::TIMER_HZ;
    let dt = crate::rtc::read_datetime();
    let cpu = read_cpu_brand();
    let files = crate::ramfs::list().len();

    let info: [(&str, String); 6] = [
        ("OS     ", alloc::format!("ArnsOS v{} (x86_64 Rust)", env!("CARGO_PKG_VERSION"))),
        ("CPU    ", cpu),
        ("Video  ", alloc::format!("HD {}x{} 32bpp (Double-Buffered)", fb_w, fb_h)),
        ("Memory ", alloc::format!(
            "{} / {} MiB Dynamic Heap ({} MiB Phys RAM)",
            used / (1024 * 1024),
            total / (1024 * 1024),
            crate::allocator::phys_ram_bytes() / (1024 * 1024)
        )),
        ("Uptime ", alloc::format!(
            "{}s | RTC {:02}:{:02}:{:02} {}",
            secs, dt.hour, dt.minute, dt.second, crate::rtc::tz_label()
        )),
        ("Disk   ", alloc::format!("{} files ({})", files, crate::ramfs::backend_name())),
    ];

    println!();
    for i in 0..6 {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        print!("{}  ", logo[i]);
        vga_buffer::set_color(Color::Yellow, Color::Black);
        print!("{}: ", info[i].0);
        vga_buffer::set_color(Color::White, Color::Black);
        println!("{}", info[i].1);
    }

    print!("                                         ");
    let swatches = [
        Color::Red,
        Color::LightRed,
        Color::Yellow,
        Color::LightGreen,
        Color::LightCyan,
        Color::LightBlue,
        Color::Pink,
        Color::White,
    ];
    for c in swatches {
        vga_buffer::set_color(c, c);
        print!("   ");
    }
    vga_buffer::clear_color();
    println!("\n");
}
