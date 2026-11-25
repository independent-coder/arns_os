use spin::Mutex;
use x86_64::instructions::port::Port;
use crate::interrupts;
use crate::vga_buffer::{self, Color};
use crate::{print, println};

const BUFFER_SIZE: usize = 128;

struct Shell {
    buffer: [u8; BUFFER_SIZE],
    len: usize,
    text_color: Color,
}

static SHELL: Mutex<Shell> = Mutex::new(Shell {
    buffer: [0; BUFFER_SIZE],
    len: 0,
    text_color: Color::White,
});

pub fn print_prompt() {
    let text_color = SHELL.lock().text_color;
    vga_buffer::set_color(Color::LightGreen, Color::Black);
    print!("arns> ");
    vga_buffer::set_color(text_color, Color::Black);
}

pub fn handle_char(c: char) {
    match c {
        '\n' => {
            println!();
            let mut cmd_buf = [0u8; BUFFER_SIZE];
            let cmd_len;
            {
                let mut shell = SHELL.lock();
                cmd_len = shell.len;
                cmd_buf[..cmd_len].copy_from_slice(&shell.buffer[..cmd_len]);
                shell.len = 0;
            }
            if let Ok(line) = core::str::from_utf8(&cmd_buf[..cmd_len]) {
                execute(line.trim());
            }
            if !crate::matrix::is_active()
                && !crate::fire::is_active()
                && !crate::snake::is_active()
                && !crate::piano::is_active()
            {
                print_prompt();
            }
        }
        '\x08' => {
            let deleted = {
                let mut shell = SHELL.lock();
                if shell.len > 0 {
                    shell.len -= 1;
                    true
                } else {
                    false
                }
            };
            if deleted {
                print!("\x08");
            }
        }
        c if c.is_ascii() && !c.is_ascii_control() => {
            let pushed = {
                let mut shell = SHELL.lock();
                if shell.len < BUFFER_SIZE {
                    let idx = shell.len;
                    shell.buffer[idx] = c as u8;
                    shell.len += 1;
                    true
                } else {
                    false
                }
            };
            if pushed {
                print!("{}", c);
            }
        }
        _ => {}
    }
}

fn execute(line: &str) {
    if line.is_empty() {
        return;
    }

    let (cmd, arg) = match line.split_once(' ') {
        Some((c, a)) => (c, a.trim()),
        None => (line, ""),
    };

    match cmd {
        "help" => {
            println!("Available commands:");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- SYSTEM ---");
            vga_buffer::clear_color();
            println!("  reboot        - Reboot the system");
            println!("  help          - Show this message");
            println!("  about         - System info");
            println!("  clear         - Clear the screen");
            println!("  uptime        - Show time since boot");
            println!("  beep <freq> <ms> - Play a beep sound (default: 440Hz, 150ms)");
            println!("  sound <on|off> - Enable or disable sound");
            println!("  mute          - Toggle sound mute");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- SHELL ---");
            vga_buffer::clear_color();
            println!("  echo <text>   - Print text back");
            println!("  color <name>  - Change text color (white, cyan, green, yellow, red, pink)");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- ANIMATIONS ---");
            vga_buffer::clear_color();
            println!("  matrix        - Start the Matrix effect");
            println!("  fire          - Start the fire animation, based on the classic DOOM fire effect");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- GAMES ---");
            vga_buffer::clear_color();
            println!("  snake         - Start the Snake game");
            println!("  piano         - Start the Piano game");
        }
        "about" => {
            println!("ArnsOS v0.2 - 64-bit freestanding Rust kernel");
            println!("Arch: x86_64 | Video: VGA 80x25 Text | Input: PS/2 IRQ 1");
        }
        "clear" => {
            vga_buffer::clear_screen();
        }
        "uptime" => {
            let ticks = interrupts::ticks();
            let seconds = ticks / interrupts::TIMER_HZ;
            let tenths = ((ticks % interrupts::TIMER_HZ) * 10) / interrupts::TIMER_HZ;
            println!("Uptime: {}.{}s ({} ticks @ {}Hz)", seconds, tenths, ticks, interrupts::TIMER_HZ);
        }
        "echo" => {
            println!("{}", arg);
        }
        "color" => {
            let new_color = match arg {
                "white" => Some(Color::White),
                "cyan" => Some(Color::LightCyan),
                "green" => Some(Color::LightGreen),
                "yellow" => Some(Color::Yellow),
                "red" => Some(Color::LightRed),
                "pink" => Some(Color::Pink),
                _ => None,
            };
            if let Some(color) = new_color {
                SHELL.lock().text_color = color;
                vga_buffer::set_color(color, Color::Black);
                println!("Color updated.");
            } else {
                println!("Usage: color <white|cyan|green|yellow|red|pink>");
            }
        }
        "beep" => {
            let mut parts = arg.split_whitespace();
            let freq = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(440);
            let ms = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(150);
            crate::sound::play_tone(freq, ms);
            println!("Beep: {} Hz for {} ms", freq, ms);
        }
        "sound" => match arg {
            "on" => {
                crate::sound::set_muted(false);
                println!("Sound enabled.");
            }
            "off" => {
                crate::sound::set_muted(true);
                println!("Sound muted.");
            }
            _ => {
                let status = if crate::sound::is_muted() { "OFF" } else { "ON" };
                println!("Sound is currently {} (usage: sound <on|off>)", status);
            }
        },
        "mute" => {
            let next = !crate::sound::is_muted();
            crate::sound::set_muted(next);
            println!("Sound {}.", if next { "muted" } else { "unmuted" });
        }
        "matrix" => {
        crate::matrix::start();
        }
        "snake" => {
            crate::snake::start();
        }
        "fire" => {
        crate::fire::start();
        }
        "piano" => {
        crate::piano::start();
        }
        "reboot" => {
            println!("Rebooting...");
            unsafe {
                let mut port = Port::<u8>::new(0x64);
                port.write(0xFE);
            }
        }
        _ => {
            println!("Unknown command: '{}' (type 'help')", cmd);
        }
    }
}