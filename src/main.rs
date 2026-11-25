#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
use bootloader as _;

mod interrupts;
mod shell;
mod vga_buffer;
mod matrix;
mod fire;
mod snake;
mod sound;
mod piano;

use core::panic::PanicInfo;
use vga_buffer::Color;

const SPLASH: &str = r#"
    ___                    ____  _____
   /   |  _________  _____/ __ \/ ___/
  / /| | / ___/ __ \/ ___/ / / /\__ \ 
 / ___ |/ /  / / / (__  ) /_/ /___/ / 
/_/  |_/_/  /_/ /_/____/\____//____/  
"#;

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    vga_buffer::clear_screen();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("{}", SPLASH);

    vga_buffer::set_color(Color::White, Color::Black);
    println!("Welcome to ArnsOS v0.2 (x86_64 Rust Kernel)");
    println!("Type 'help' for a list of commands.\n");

    interrupts::init_idt();
    unsafe { interrupts::PICS.lock().initialize() };
    interrupts::init_pit(interrupts::TIMER_HZ as u32);
    x86_64::instructions::interrupts::enable();
    sound::play_boot_chime();
    shell::print_prompt();

    hlt_loop();
}

pub fn hlt_loop() -> ! {
    let mut last_tick = 0;
    let mut was_active = false;

    loop {
        x86_64::instructions::hlt();

        let now = interrupts::ticks();
        if now != last_tick {
            last_tick = now;
            sound::tick();

            let matrix_on = matrix::is_active();
            let fire_on = fire::is_active();
            let snake_on = snake::is_active();
            let piano_on = piano::is_active();

            if matrix_on || fire_on || snake_on || piano_on {
                was_active = true;
                if matrix_on {
                    if now % 3 == 0 {
                        matrix::update();
                    }
                } else if fire_on {
                    fire::update();
                } else if snake_on {
                    snake::update();
                }
            } else if was_active {
                was_active = false;
                vga_buffer::clear_screen();
                shell::print_prompt();
            }
        }
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    vga_buffer::set_color(Color::LightRed, Color::Black);
    println!("\nKERNEL PANIC: {}", info);
    hlt_loop();
}