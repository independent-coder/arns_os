//! Formatted HD ASCII tables and categorized `help` reference for ArnsOS Shell.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{print, println};

/// Render a clean, auto-sized ASCII box table to the console (also works over SSH).
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    if headers.is_empty() {
        return;
    }
    let ncols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(ncols) {
            if cell.len() > widths[i] {
                widths[i] = cell.len();
            }
        }
    }

    // Clamp last column if table exceeds console width
    let (screen_cols, _) = vga_buffer::dims();
    let border_overhead = 1 + ncols * 3; // '|' + " cell |" per col
    let total_w: usize = border_overhead + widths.iter().sum::<usize>();
    if total_w > screen_cols && screen_cols > border_overhead + 8 {
        let excess = total_w - screen_cols;
        let last = ncols - 1;
        widths[last] = widths[last].saturating_sub(excess).max(8);
    }

    let build_rule = |left: char, mid: char, right: char| -> String {
        let mut s = String::with_capacity(screen_cols * 3);
        s.push(left);
        for (idx, &w) in widths.iter().enumerate() {
            for _ in 0..(w + 2) {
                s.push('─');
            }
            s.push(if idx + 1 == ncols { right } else { mid });
        }
        s
    };

    let top_rule = build_rule('┌', '┬', '┐');
    let mid_rule = build_rule('├', '┼', '┤');
    let bot_rule = build_rule('└', '┴', '┘');

    vga_buffer::set_color(Color::Cyan, Color::Black);
    println!("{}", top_rule);

    print!("│");
    for (i, h) in headers.iter().enumerate() {
        let w = widths[i];
        let text = if h.len() > w { &h[..w] } else { *h };
        vga_buffer::set_color(Color::Yellow, Color::Blue);
        print!(" {:<width$} ", text, width = w);
        vga_buffer::set_color(Color::Cyan, Color::Black);
        print!("│");
    }
    println!();
    println!("{}", mid_rule);

    for row in rows {
        vga_buffer::set_color(Color::Cyan, Color::Black);
        print!("│");
        for i in 0..ncols {
            let w = widths[i];
            let raw = row.get(i).map(|s| s.as_str()).unwrap_or("");
            let text = if raw.len() > w { &raw[..w] } else { raw };
            let col = if i == 0 {
                Color::LightCyan
            } else if raw == "RUNNING" {
                Color::LightGreen
            } else if raw == "STOPPED" {
                Color::DarkGray
            } else {
                Color::White
            };
            vga_buffer::set_color(col, Color::Black);
            print!(" {:<width$} ", text, width = w);
            vga_buffer::set_color(Color::Cyan, Color::Black);
            print!("│");
        }
        println!();
    }

    vga_buffer::set_color(Color::Cyan, Color::Black);
    println!("{}", bot_rule);
    vga_buffer::clear_color();
}

pub(super) fn print_help_table(title: &str, entries: &[(&str, &str)]) {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== {} ===", title);
    vga_buffer::clear_color();
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|(c, d)| alloc::vec![(*c).to_string(), (*d).to_string()])
        .collect();
    print_table(&["Command", "Description"], &rows);
}

pub(super) fn cmd_help(arg: &str) {
    match arg {
        "sys" => print_help_table(
            "SYSTEM & HARDWARE",
            &[
                ("about / fetch", "System info / Neofetch summary"),
                ("htop / top", "ArnsTop live HD CPU/RAM/Disk & service monitor"),
                ("ps / kill <tid>", "List live kernel threads / terminate thread"),
                ("bg <cmd> / & / spawn", "Run command in background thread / spawn demo"),
                ("cpuid / lspci", "CPU brand & features / PCI bus scan"),
                ("gpu <cmd>", "AMD Polaris/RX 570 bare-metal compute (info|bench|load|dispatch|isa)"),
                ("lsblk / lsusb", "AHCI SATA, ATA & USB 2.0 EHCI drives"),
                ("service <cmd>", "Background services (httpd|ftpd|sshd|netd|autosave)"),
                ("df / mem", "ArnsFS disk & dynamic physical RAM heap stats"),
                ("bench", "CPU, RAM & fixed-point cycle benchmarks"),
                ("uptime / date / time", "Uptime, hardware RTC date/time & timezone (tz)"),
                ("res / font / keymap", "Live display resolution, font & keyboard layout"),
                ("clear / splash", "Clear console / show splash logo"),
                ("panic / reboot", "Trigger panic demo / reboot system"),
            ],
        ),
        "net" => print_help_table(
            "NETWORKING & SERVERS",
            &[
                ("net / dhcp", "Ethernet NIC status / DHCP lease"),
                ("ping / nslookup", "ICMP ping / UDP DNS lookup"),
                ("curl / httpget", "HTTP/HTTPS (TLS 1.3) fetch (-o file)"),
                ("speedtest [kb]", "HTTPS TLS 1.3 latency & throughput test"),
                ("httpd [port]", "Live Web Control Center (TCP :80)"),
                ("ftpd [port]", "RFC 959 FTP Server (TCP :21, PASV :2122)"),
                ("sshd [port]", "Pure-Rust SSH-2 Server (TCP :22, ECDH-P256)"),
                ("browse [url]", "ArnsWeb HD graphical HTML/HTTPS browser"),
                ("torrent <file|url>", "BitTorrent client (BEP 3 / tracker / peer wire)"),
            ],
        ),
        "ai" => print_help_table(
            "LOCAL AI & LLM",
            &[
                ("ai / llm", "ArnsAI local GGUF/transformer inference & chat"),
                ("ai train [file] [n]", "Train a Char-LM from scratch (AdamW + HD loss)"),
                ("speak <text>", "ArnsSpeak offline formant TTS synthesizer"),
            ],
        ),
        "audio" => print_help_table(
            "AUDIO & SYNTH",
            &[
                ("audio", "Audio subsystem status (HDA / AC'97 / PC Spk)"),
                ("audio vol <0-100>", "Set 16-bit stereo master volume"),
                ("audio demo / stop", "Play 16-bit synth demo / stop audio"),
                ("play <file|stop>", "WAV / MP3 / FLAC / QOA / AIFF / AU / AAZ1"),
                ("aaz <in.wav>", "Encode WAV to ArnsAudioZip (.aaz 4:1)"),
                ("piano", "HD oscilloscope + 16-bit stereo synth piano"),
                ("beep <hz> <ms>", "PC Speaker tone (sound on|off / mute)"),
            ],
        ),
        "shell" => print_help_table(
            "SHELL, TABLES & MATH",
            &[
                ("echo <text>", "Print text (supports $VAR)"),
                ("table \"H1|H2\" ...", "Render a pixel-perfect HD table"),
                ("set K=V / env", "Set, unset, or list environment variables"),
                ("history", "Command history (PgUp/PgDn/Wheel scrolls)"),
                ("color <name>", "white, cyan, green, yellow, red, pink"),
                ("scale <1|1.5|2>", "Set HD console text scale"),
                ("calc <expr>", "Evaluate math (e.g. calc 2^10 + 42)"),
                ("crunch <mode>", "gflops, sha256, matmul, pi, factor, primes, fib, collatz"),
                ("graph <expr>", "Plot f(x) in HD"),
            ],
        ),
        "files" => print_help_table(
            "FILES, FOLDERS & ARNSSCRIPT",
            &[
                ("cd <dir|/usb|/fat>", "Change directory (ArnsFS, /usb, /fat, ..)"),
                ("pwd / mkdir / rmdir", "Show path / create or remove folders"),
                ("mv / rename", "Move/rename files or folders (glob/regex)"),
                ("ls [glob|/re/]", "List current folder (supports *, ?, /regex/)"),
                ("cat / grep", "Print file(s) / regex search across files"),
                ("touch / write / rm", "Create, write, append, mkfile, rm (glob/re)"),
                ("edit <file>", "ArnsEdit 2.0 HD code editor (ArnsFS & FAT32)"),
                ("hex <file> [> out]", "ArnsHex HD hex viewer & hexdump export"),
                ("run / arns", "ArnsScript 3.0: run <f.as> [args], run -e \"code\", or REPL"),
                ("sync", "Flush ArnsFS to AHCI/ATA disk"),
                ("arnsmpeg / ffmpeg", "Universal media transcoder & compressor (Img/Aud/AVI/.az)"),
                ("zip / unzip", "ArnsZip (.az) LZ77 + CRC32 (glob/regex)"),
                ("getexif <file>", "EXIF/JPEG/PNG/BMP/IAZ/WAV/MP3/AAZ1 (glob)"),
                ("fat32 / ntfs <cmd>", "FAT32 / NTFS admin CLI (info|mount|import|export)"),
                ("exec <elf>", "Execute a Ring 3 x86_64 ELF user binary"),
                ("compile <in.as> [out]", "Compile ArnsScript to native x86_64 Ring 3 ELF64"),
                ("asm <in.asm> [out]", "Assemble x86_64 assembly to Ring 3 ELF64"),
            ],
        ),
        "gfx" => print_help_table(
            "GRAPHICS, WM & APPS",
            &[
                ("wm", "ArnsWM 3.0 native HD desktop environment"),
                ("sheet / excel", "ArnsSheet HD spreadsheet (formulas + CSV)"),
                ("sort [image]", "ArnsSortViz HD numbers & image sorting visualizer"),
                ("video <file>", "ArnsVideo HD (4K/1080p30 H.264/HEVC + AAC/MP3/PCM)"),
                ("view [file|dir]", "ArnsView 3.0 HD photo studio, gallery, filters & histogram"),
                ("explorer / fm", "ArnsExplorer HD dual-pane file manager (ArnsFS/FAT32/NTFS)"),
                ("play [file|stop]", "ArnsPlayer HD 2.0 audio player & real-time visualizer"),
                ("ss / screenshot", "Super-HD PNG/JPG/IAZ/BMP screenshot (F12 / Shift+F12=JPG)"),
                ("paint [file]", "ArnsPaint HD pixel-art (.iaz & .bmp)"),
                ("fonted", "ArnsFontEd 8x8 bitmap font editor"),
                ("browse [url]", "ArnsWeb HD HTML/HTTPS browser"),
                ("raster", "ArnsRasterPlayground GDI BitBlt/PatBlt 60 FPS"),
                ("blackhole", "General Relativity Schwarzschild Black Hole (bh / gargantua)"),
                ("galaxy", "3D Volumetric Spiral Galaxy & Nebula Raymarcher (space / nebula)"),
                ("mandelbulb", "3D Mandelbulb SDF Fractal Raymarcher (bulb)"),
                ("fluid", "Real-Time Navier-Stokes Neon Fluid Simulator (smoke)"),
                ("pathtrace", "Progressive SMP Path Tracer w/ Volumetric Godrays (pt)"),
                ("mandel", "HD Mandelbrot fractal (128-bit & 256-bit)"),
                ("matrix / fire", "HD Matrix rain / DOOM fire effect"),
                ("gfx / fps", "Graphics demo / FPS overlay toggle"),
            ],
        ),
        "games" => print_help_table(
            "GAMES & SANDBOX",
            &[
                ("snake", "Classic HD Snake game"),
                ("breakout", "HD Breakout (PS/2 Mouse / A-D)"),
                ("raycast", "3D Wolfenstein raycaster (Q16.16 fixed-point)"),
                ("sand", "HD Falling Sand physics sandbox"),
                ("seigneurie", "La Seigneurie — Nouvelle-France (1665) sim"),
                ("gb / gameboy", "ArnsGB — Pure-Rust Game Boy / GBC emulator (.gb/.gbc)"),
                ("bytebeat / bb", "ArnsByteBeat Studio — Real-time ByteBeat synth & fractal"),
                ("speak / tts / say", "ArnsSpeak — Pure-Rust Klatt-80 FR/EN speech & singing synth"),
                ("dither / ditherboy", "ArnsDither — DitherBoy retro dithering & palette studio"),
                ("miner / btc", "ArnsMiner — Multi-core SMP Bitcoin SHA-256d & Stratum miner"),
                ("hasher / hash", "ArnsHasher — 8-algorithm file hasher, comparator & verifier"),
                ("js <code|file.js>", "ArnsJS — Pure-Rust QuickJS ES2023+ JavaScript engine"),
                ("piano", "HD oscilloscope + 16-bit stereo synth piano"),
            ],
        ),
        _ => {
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!(
                "=== ArnsOS v{} Command Reference (use 'help <category>') ===",
                env!("CARGO_PKG_VERSION")
            );
            vga_buffer::clear_color();
            let rows = alloc::vec![
                alloc::vec![
                    String::from("sys"),
                    String::from("about fetch cpuid lspci lsblk lsusb service df mem bench uptime date res font keymap clear reboot"),
                ],
                alloc::vec![
                    String::from("net"),
                    String::from("net dhcp ping nslookup curl speedtest torrent httpd ftpd sshd browse"),
                ],
                alloc::vec![
                    String::from("ai"),
                    String::from("ai llm speak (GGUF v2/v3 local LLM + on-device Char-LM trainer + TTS)"),
                ],
                alloc::vec![
                    String::from("audio"),
                    String::from("audio play aaz piano beep sound mute"),
                ],
                alloc::vec![
                    String::from("files"),
                    String::from("cd pwd mkdir rmdir mv ls cat grep touch write append rm edit hex compile asm exec run sync arnsmpeg zip unzip getexif fat32 ntfs"),
                ],
                alloc::vec![
                    String::from("shell"),
                    String::from("echo table set unset env history color scale calc crunch graph locale"),
                ],
                alloc::vec![
                    String::from("gfx"),
                    String::from("wm sheet view paint ss screenshot video raster mandel matrix fire gfx fps"),
                ],
                alloc::vec![
                    String::from("games"),
                    String::from("snake breakout raycast sand seigneurie gb piano"),
                ],
            ];
            print_table(&["Category", "Commands"], &rows);
        }
    }
}
