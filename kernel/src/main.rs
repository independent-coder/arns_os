#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
extern crate alloc;

use bootloader_api::{BootInfo, BootloaderConfig, entry_point};

mod allocator;
mod breakout;
mod editor;
mod fb;
mod interrupts;
mod mandel;
mod mouse;
mod ramfs;
mod rtc;
mod sand;
mod wm;
mod shell;
mod vga_buffer;
mod matrix;
mod fire;
mod snake;
mod sound;
mod piano;
mod vga_gfx;
mod gfx_demo;
mod grapher;
mod sysinfo;
mod crunch;
mod raycast;

use core::panic::PanicInfo;
use vga_buffer::Color;

use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};

pub fn enable_fpu_sse() {
    unsafe {
        // CR0 : désactiver l'émulation FPU (EM) et activer Monitor Coprocessor (MP)
        let mut cr0 = Cr0::read();
        cr0.remove(Cr0Flags::EMULATE_COPROCESSOR);
        cr0.insert(Cr0Flags::MONITOR_COPROCESSOR);
        Cr0::write(cr0);

        // CR4 : activer OSFXSR (SSE + FXSAVE/FXRSTOR) et les exceptions SIMD
        let mut cr4 = Cr4::read();
        cr4.insert(Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE);
        Cr4::write(cr4);

        // Initialiser le FPU x87
        core::arch::asm!("fninit", options(nomem, nostack));
    }
}

fn wait_ticks(ticks: u64) {
    let start = interrupts::ticks();
    let mut last = start;
    while interrupts::ticks().wrapping_sub(start) < ticks {
        x86_64::instructions::hlt();
        let now = interrupts::ticks();
        if now != last {
            last = now;
            sound::tick();
        }
    }
}

const LOGO_LINES: [&str; 5] = [
    r"    ___                    ____  _____",
    r"   /   |  _________  _____/ __ \/ ___/",
    r"  / /| | / ___/ __ \/ ___/ / / /\__ \ ",
    r" / ___ |/ /  / / / (__  ) /_/ /___/ / ",
    r"/_/  |_/_/  /_/ /_/____/\____//____/  ",
];

fn boot_splash_anim() {

    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

    let (cols, rows) = vga_buffer::dims();
    let start_row = rows.saturating_sub(7) / 2;
    let start_col = cols.saturating_sub(LOGO_LINES[0].len()) / 2;

    for (i, line) in LOGO_LINES.iter().enumerate() {
        let row = start_row + i;

        // Flash blanc rapide sur la ligne qui arrive...
        for (x, &b) in line.as_bytes().iter().enumerate() {
            vga_buffer::write_char_at(row, start_col + x, b, Color::White, Color::Black);
        }
        wait_ticks(2);

        // ...puis elle se pose en LightCyan
        for (x, &b) in line.as_bytes().iter().enumerate() {
            vga_buffer::write_char_at(row, start_col + x, b, Color::LightCyan, Color::Black);
        }
        wait_ticks(2);
    }

    let sub = "x86_64 Rust Kernel  |  v0.3";
    let sub_col = cols.saturating_sub(sub.len()) / 2;
    for (x, &b) in sub.as_bytes().iter().enumerate() {
        vga_buffer::write_char_at(start_row + 6, sub_col + x, b, Color::DarkGray, Color::Black);
    }

    wait_ticks(18);
}

pub fn print_splash() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!();
    for line in LOGO_LINES {
        println!("{}", line);
    }
    println!();
}
pub static BOOTLOADER_CONFIG: BootloaderConfig = BootloaderConfig::new_default();

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    enable_fpu_sse();
    allocator::init();
    if let Some(framebuffer) = boot_info.framebuffer.as_mut() {
        fb::init(framebuffer);
    }
    ramfs::init();

    interrupts::init_idt();
    unsafe {
        let mut pics = interrupts::PICS.lock();
        pics.initialize();
        // Enable only IRQ 0 (Timer), IRQ 1 (Keyboard), IRQ 2 (PIC2 cascade), and IRQ 12 (Mouse)
        pics.write_masks(0b1111_1000, 0b1110_1111);
    }
    interrupts::init_pit(interrupts::TIMER_HZ as u32);
    mouse::init();
    x86_64::instructions::interrupts::enable();

    sound::play_boot_chime();
    boot_splash_anim();

    vga_buffer::clear_screen();
    print_splash();
    vga_buffer::set_color(Color::White, Color::Black);
    let (fb_w, fb_h) = fb::dimensions();
    println!("Welcome to ArnsOS v0.3 (x86_64 Rust Kernel | HD {}x{})", fb_w, fb_h);
    println!("Type 'help' for a list of commands.\n");
    shell::print_prompt();

    hlt_loop();
}

pub fn hlt_loop() -> ! {
    let mut last_tick = 0;
    let mut was_active = false;

    loop {
        x86_64::instructions::hlt();

        interrupts::process_keyboard_events();

        let now = interrupts::ticks();
        if now != last_tick {
            last_tick = now;
            sound::tick();

            let matrix_on = matrix::is_active();
            let fire_on = fire::is_active();
            let snake_on = snake::is_active();
            let piano_on = piano::is_active();
            let gfx_on = gfx_demo::is_active();
            let raycast_on = raycast::is_active();
            let grapher_on = grapher::is_active();
            let editor_on = editor::is_active();
            let sand_on = sand::is_active();
            let wm_on = wm::is_active();
            let mandel_on = mandel::is_active();
            let breakout_on = breakout::is_active();

            if matrix_on || fire_on || snake_on || piano_on || gfx_on || raycast_on || grapher_on || editor_on || sand_on || wm_on || mandel_on || breakout_on {
                was_active = true;
                if matrix_on {
                    matrix::update();
                } else if fire_on {
                    fire::update();
                } else if snake_on {
                    snake::update();
                } else if piano_on {
                    piano::update();
                } else if gfx_on {
                    gfx_demo::update();
                } else if raycast_on {
                    raycast::update();
                } else if grapher_on {
                    grapher::update();
                } else if editor_on {
                    editor::update();
                } else if sand_on {
                    sand::update();
                } else if wm_on {
                    wm::update();
                } else if mandel_on {
                    mandel::update();
                } else if breakout_on {
                    breakout::update();
                }
            } else if was_active {
                was_active = false;
                if vga_gfx::is_mode_13h() {
                    vga_gfx::exit_mode_13h();
                } else {
                    vga_buffer::clear_screen();
                }
                shell::print_prompt();
            }
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    if vga_gfx::is_mode_13h() {
        vga_gfx::exit_mode_13h();
    }
    vga_buffer::set_color(Color::LightRed, Color::Black);
    println!("\nKERNEL PANIC: {}", info);
    hlt_loop();
}