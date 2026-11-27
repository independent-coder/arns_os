use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::port::Port;

use crate::interrupts;
use crate::vga_buffer::{self, Color};
use crate::{print, println};

const PROMPT_LEN: usize = 6;   // "arns> "
const BUFFER_SIZE: usize = 73; // 6 + 73 = 79 (reste toujours sur 1 ligne VGA)
const HISTORY_SIZE: usize = 16;

use core::sync::atomic::{AtomicBool, Ordering};

static READY: AtomicBool = AtomicBool::new(false);

struct Shell {
    buffer: [u8; BUFFER_SIZE],
    len: usize,
    cursor: usize,
    text_color: Color,
    history: [[u8; BUFFER_SIZE]; HISTORY_SIZE],
    history_lens: [usize; HISTORY_SIZE],
    history_count: usize,
    history_head: usize,
    history_nav: Option<usize>,
}

impl Shell {
    fn push_history(&mut self, cmd: &[u8]) {
        if cmd.is_empty() {
            return;
        }
        // Évite les doublons consécutifs
        if self.history_count > 0 {
            let last = (self.history_head + HISTORY_SIZE - 1) % HISTORY_SIZE;
            let last_len = self.history_lens[last];
            if last_len == cmd.len() && &self.history[last][..last_len] == cmd {
                return;
            }
        }
        let slot = self.history_head;
        self.history[slot][..cmd.len()].copy_from_slice(cmd);
        self.history_lens[slot] = cmd.len();
        self.history_head = (self.history_head + 1) % HISTORY_SIZE;
        if self.history_count < HISTORY_SIZE {
            self.history_count += 1;
        }
    }

    fn load_history(&mut self, steps_back: usize) {
        let idx = (self.history_head + HISTORY_SIZE - 1 - steps_back) % HISTORY_SIZE;
        let h_len = self.history_lens[idx];
        self.buffer[..h_len].copy_from_slice(&self.history[idx][..h_len]);
        self.len = h_len;
        self.cursor = h_len;
    }
}

static SHELL: Mutex<Shell> = Mutex::new(Shell {
    buffer: [0; BUFFER_SIZE],
    len: 0,
    cursor: 0,
    text_color: Color::White,
    history: [[0; BUFFER_SIZE]; HISTORY_SIZE],
    history_lens: [0; HISTORY_SIZE],
    history_count: 0,
    history_head: 0,
    history_nav: None,
});

pub fn print_prompt() {
    READY.store(true, Ordering::Relaxed);
    let text_color = SHELL.lock().text_color;
    vga_buffer::set_color(Color::LightGreen, Color::Black);
    print!("arns> ");
    vga_buffer::set_color(text_color, Color::Black);
}

pub fn handle_key(key: DecodedKey) {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    match key {
        DecodedKey::Unicode('\n') => {
            println!();
            let mut cmd_buf = [0u8; BUFFER_SIZE];
            let cmd_len;
            {
                let mut shell = SHELL.lock();
                cmd_len = shell.len;
                cmd_buf[..cmd_len].copy_from_slice(&shell.buffer[..cmd_len]);
                shell.push_history(&cmd_buf[..cmd_len]);
                shell.len = 0;
                shell.cursor = 0;
                shell.history_nav = None;
            }
            if let Ok(line) = core::str::from_utf8(&cmd_buf[..cmd_len]) {
                execute(line.trim());
            }
            if !crate::matrix::is_active()
                && !crate::fire::is_active()
                && !crate::snake::is_active()
                && !crate::piano::is_active()
                && !crate::gfx_demo::is_active()
                && !crate::grapher::is_active()
            {
                print_prompt();
            }
        }
        DecodedKey::Unicode('\x08') => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.cursor > 0 {
                    let prev_len = shell.len;
                    let c = shell.cursor;
                    shell.buffer.copy_within(c..prev_len, c - 1);
                    shell.len -= 1;
                    shell.cursor -= 1;
                    shell.history_nav = None;
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor, prev_len));
                }
            }
            if let Some((len, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, prev_len);
            }
        }
        DecodedKey::Unicode('\x7f') | DecodedKey::RawKey(KeyCode::Delete) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.cursor < shell.len {
                    let prev_len = shell.len;
                    let c = shell.cursor;
                    shell.buffer.copy_within(c + 1..prev_len, c);
                    shell.len -= 1;
                    shell.history_nav = None;
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor, prev_len));
                }
            }
            if let Some((len, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, prev_len);
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.cursor > 0 {
                    shell.cursor -= 1;
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor));
                }
            }
            if let Some((len, cursor)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, len);
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.cursor < shell.len {
                    shell.cursor += 1;
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor));
                }
            }
            if let Some((len, cursor)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, len);
            }
        }
        DecodedKey::RawKey(KeyCode::Home) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let (len, cursor) = {
                let mut shell = SHELL.lock();
                shell.cursor = 0;
                snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                (shell.len, shell.cursor)
            };
            vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, len);
        }
        DecodedKey::RawKey(KeyCode::End) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let (len, cursor) = {
                let mut shell = SHELL.lock();
                shell.cursor = shell.len;
                snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                (shell.len, shell.cursor)
            };
            vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, len);
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.history_count > 0 {
                    let prev_len = shell.len;
                    let next = match shell.history_nav {
                        None => 0,
                        Some(n) => (n + 1).min(shell.history_count - 1),
                    };
                    shell.history_nav = Some(next);
                    shell.load_history(next);
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor, prev_len));
                }
            }
            if let Some((len, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, prev_len);
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if let Some(n) = shell.history_nav {
                    let prev_len = shell.len;
                    if n == 0 {
                        shell.history_nav = None;
                        shell.len = 0;
                        shell.cursor = 0;
                    } else {
                        let next = n - 1;
                        shell.history_nav = Some(next);
                        shell.load_history(next);
                    }
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor, prev_len));
                }
            }
            if let Some((len, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, prev_len);
            }
        }
        DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
            let mut snapshot = [0u8; BUFFER_SIZE];
            let mut redraw = None;
            {
                let mut shell = SHELL.lock();
                if shell.len < BUFFER_SIZE {
                    let prev_len = shell.len;
                    let cur = shell.cursor;
                    shell.buffer.copy_within(cur..prev_len, cur + 1);
                    shell.buffer[cur] = c as u8;
                    shell.len += 1;
                    shell.cursor += 1;
                    shell.history_nav = None;
                    snapshot[..shell.len].copy_from_slice(&shell.buffer[..shell.len]);
                    redraw = Some((shell.len, shell.cursor, prev_len));
                }
            }
            if let Some((len, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input(PROMPT_LEN, &snapshot[..len], cursor, prev_len);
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
            println!("  cpuid         - Show CPU vendor, brand & features");
            println!("  bench         - Run CPU & RAM cycle benchmarks");
            println!("  about         - System info");
            println!("  clear         - Clear the screen");
            println!("  splash         - Show the splash screen");
            println!("  uptime        - Show time since boot");
            println!("  beep <freq> <ms> - Play a beep sound (default: 440Hz, 150ms)");
            println!("  sound <on|off> - Enable or disable sound");
            println!("  graph <expr>  - Plot f(x) in Mode 13h (e.g. graph 4*x/3 + 2/3)");
            println!("  mute          - Toggle sound mute");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- SHELL ---");
            vga_buffer::clear_color();
            println!("  echo <text>   - Print text back");
            println!("  color <name>  - Change text color (white, cyan, green, yellow, red, pink)");
            println!("  calc <expr>   - Evaluate a math expression (e.g. calc 2^10 + 42)");
            println!("  crunch <mode> - Math cruncher (pi, factor, primes, fib, collatz)");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- ANIMATIONS ---");
            vga_buffer::clear_color();
            println!("  matrix        - Start the Matrix effect");
            println!("  fire          - Start the fire animation, based on the classic DOOM fire effect");
            println!("  gfx [plasma|fire|test] - VGA Mode 13h (320x200x256) graphics demo");
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("--- GAMES ---");
            vga_buffer::clear_color();
            println!("  snake         - Start the Snake game");
            println!("  piano         - Start the Piano game");
            println!("  raycast       - 3D Wolfenstein-style raycaster");
        }
        "calc" => {
            if arg.is_empty() {
                println!("Usage: calc <expr> (e.g. calc sin(pi/2) + 2^10)");
                return;
            }
            match crate::grapher::eval_const(arg) {
                Some(val) => {
                    let neg = val < 0;
                    let abs = val.unsigned_abs();
                    let int_part = abs >> 16;
                    let frac_4 = ((abs & 0xFFFF) * 10_000 + 32_768) >> 16;

                    let sign = if neg && (int_part > 0 || frac_4 > 0) { "-" } else { "" };
                    if frac_4 == 0 {
                        println!("= {}{}", sign, int_part);
                    } else {
                        // Enlève les zéros inutiles à droite (ex: 2.5000 -> 2.5)
                        let mut f = frac_4;
                        let mut digits = 4usize;
                        while f % 10 == 0 && digits > 1 {
                            f /= 10;
                            digits -= 1;
                        }
                        match digits {
                            1 => println!("= {}{}.{:01}", sign, int_part, f),
                            2 => println!("= {}{}.{:02}", sign, int_part, f),
                            3 => println!("= {}{}.{:03}", sign, int_part, f),
                            _ => println!("= {}{}.{:04}", sign, int_part, f),
                        }
                    }
                }
                None => {
                    println!("Invalid expression: '{}'", arg);
                }
            }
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
        "crunch" => {
                crate::crunch::run(arg);
        }
        "raycast" => {
            crate::raycast::start();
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
        "cpuid" => {
        crate::sysinfo::print_cpuid();
        }
        "bench" => {
            crate::sysinfo::run_bench();
        }
        "splash" => {
            crate::print_splash();
            let text_color = SHELL.lock().text_color;
            vga_buffer::set_color(text_color, Color::Black);
        }
        "graph" => {
            crate::grapher::start(arg);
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
        "gfx" => {
            let mode = match arg {
                "fire" => 1,
                "test" => 2,
                _ => 0,
            };
            crate::gfx_demo::start(mode);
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