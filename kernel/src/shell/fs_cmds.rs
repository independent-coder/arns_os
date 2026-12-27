//! File, archive, and self-hosting toolchain shell commands (`asm`, `compile`, `exec`, `zip`, `unzip`).

use crate::vga_buffer::{self, Color};
use crate::println;

use super::{expand_arns_cwd, is_pattern, resolve_arns_path};

pub(super) fn cmd_asm(arg: &str) {
    if arg.is_empty() {
        println!("Usage: asm <source.asm> [out.elf]");
        return;
    }
    let mut parts = arg.split_whitespace();
    let src_arg = parts.next().unwrap_or("");
    let out_arg = parts.next();
    let bytes = match crate::fs::read_any(src_arg) {
        Ok(b) => b,
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("asm: {}", e);
            vga_buffer::clear_color();
            return;
        }
    };
    let Ok(src) = core::str::from_utf8(&bytes) else {
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("asm: source file is not valid UTF-8");
        vga_buffer::clear_color();
        return;
    };
    match arns_cc::assemble_x86_64_to_elf(src) {
        Ok(elf) => {
            let out_name = if let Some(o) = out_arg {
                resolve_arns_path(o)
            } else {
                let stem = src_arg.strip_suffix(".asm").unwrap_or(src_arg);
                resolve_arns_path(&alloc::format!("{}.elf", stem))
            };
            crate::ramfs::write(&out_name, &elf);
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!(
                "asm: OK -> '{}' ({} bytes x86_64 ELF64). Run with: exec {}",
                out_name,
                elf.len(),
                out_name
            );
            vga_buffer::clear_color();
        }
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("asm error: {}", e);
            vga_buffer::clear_color();
        }
    }
}

pub(super) fn cmd_compile(arg: &str) {
    if arg.is_empty() {
        println!("Usage: compile <source.as> [out.elf]");
        return;
    }
    let mut parts = arg.split_whitespace();
    let src_arg = parts.next().unwrap_or("");
    let out_arg = parts.next();
    // Convenience: auto-dispatch `.asm` files to the assembler!
    if src_arg.ends_with(".asm") {
        cmd_asm(arg);
        return;
    }
    let bytes = match crate::fs::read_any(src_arg) {
        Ok(b) => b,
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("compile: {}", e);
            vga_buffer::clear_color();
            return;
        }
    };
    let Ok(src) = core::str::from_utf8(&bytes) else {
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("compile: source file is not valid UTF-8");
        vga_buffer::clear_color();
        return;
    };
    match arns_cc::compile_arnsscript_to_elf(src) {
        Ok(elf) => {
            let out_name = if let Some(o) = out_arg {
                resolve_arns_path(o)
            } else {
                let stem = src_arg.strip_suffix(".as").unwrap_or(src_arg);
                resolve_arns_path(&alloc::format!("{}.elf", stem))
            };
            crate::ramfs::write(&out_name, &elf);
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!(
                "compile: OK -> '{}' ({} bytes x86_64 ELF64). Run with: exec {}",
                out_name,
                elf.len(),
                out_name
            );
            vga_buffer::clear_color();
        }
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("compile error: {}", e);
            vga_buffer::clear_color();
        }
    }
}

pub(super) fn cmd_exec(arg: &str) {
    if arg.is_empty() {
        println!("Usage: exec <file.elf> [args...]  (or ./<file.elf> [args...])");
        println!("Built-in Ring 3 ELF64 demos: 'exec hello.elf', 'exec crash.elf'");
        return;
    }
    let mut parts = arg.trim().splitn(2, char::is_whitespace);
    let target = parts.next().unwrap_or("").trim();
    let elf_args = parts.next().unwrap_or("").trim();
    match crate::fs::read_any(target) {
        Ok(elf_bytes) => match crate::user::exec_elf_with_args(&elf_bytes, elf_args) {
            Ok(code) => {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("[Ring 3] '{}' exited with code {}", target, code);
                vga_buffer::clear_color();
            }
            Err(e) => {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("[Ring 3] Failed to execute '{}': {}", target, e);
                vga_buffer::clear_color();
            }
        },
        Err(e) => println!("exec: {}", e),
    }
}

pub(super) fn cmd_zip(arg: &str) {
    if arg.is_empty() {
        println!("Usage: zip <file|glob|/regex/>");
        return;
    }
    let targets = if is_pattern(arg) {
        expand_arns_cwd(arg)
    } else {
        alloc::vec![resolve_arns_path(arg)]
    };
    if targets.is_empty() {
        println!("No files match '{}'.", arg);
        return;
    }
    for fname in targets {
        if let Some(data) = crate::ramfs::read(&fname) {
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            let compressed = crate::arnszip::compress(&data);
            let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
            let out_name = alloc::format!("{}.az", fname);
            let orig = data.len();
            let comp = compressed.len();
            crate::ramfs::write(&out_name, &compressed);
            let saved_pct = if orig > 0 && comp < orig {
                ((orig - comp) * 100) / orig
            } else {
                0
            };
            println!(
                "ArnsZip: '{}' -> '{}' ({} B -> {} B, {}% saved, {} cycles)",
                fname, out_name, orig, comp, saved_pct, cycles
            );
        } else {
            println!("File not found: '{}'", fname);
        }
    }
}

pub(super) fn cmd_unzip(arg: &str) {
    if arg.is_empty() {
        println!("Usage: unzip <file.az|glob|/regex/>");
        return;
    }
    let targets = if is_pattern(arg) {
        expand_arns_cwd(arg)
    } else {
        alloc::vec![resolve_arns_path(arg)]
    };
    if targets.is_empty() {
        println!("No files match '{}'.", arg);
        return;
    }
    for fname in targets {
        if let Some(data) = crate::ramfs::read(&fname) {
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            match crate::arnszip::decompress(&data) {
                Ok(raw) => {
                    let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
                    let out_name = fname.strip_suffix(".az").unwrap_or("unzipped.bin");
                    let len = raw.len();
                    crate::ramfs::write(out_name, &raw);
                    println!(
                        "ArnsZip: '{}' -> '{}' ({} B, CRC32 OK, {} cycles)",
                        fname, out_name, len, cycles
                    );
                }
                Err(e) => println!("ArnsZip error ({}): {}", fname, e),
            }
        } else {
            println!("File not found: '{}'", fname);
        }
    }
}
