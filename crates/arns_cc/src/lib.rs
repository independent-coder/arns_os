//! **ArnsCC** — 100% Pure-Rust `#![no_std]` Self-Hosting ArnsScript -> x86_64 ELF64 Compiler.
//!
//! Compiles ArnsScript source directly into native x86_64 machine code packaged in a
//! standalone Ring 3 ELF64 binary executable by ArnsOS (`exec out.elf`).

#![no_std]

extern crate alloc;

pub mod asm;
pub mod compiler;
pub mod x86;

use alloc::string::String;
use alloc::vec::Vec;

pub fn compile_arnsscript_to_elf(src: &str) -> Result<Vec<u8>, String> {
    compiler::compile_source(src)
}

pub fn assemble_x86_64_to_elf(src: &str) -> Result<Vec<u8>, String> {
    asm::assemble_to_elf(src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_arithmetic_loop_and_functions_to_valid_elf64() {
        let src = r#"
            fn fact(n) {
                if n <= 1 {
                    return 1
                }
                return n * fact(n - 1)
            }

            let sum = 0
            let i = 1
            while i <= 5 {
                sum = sum + i
                i = i + 1
            }
            println("fact(5) = ", fact(5))
            exit(sum)
        "#;
        let elf = compile_arnsscript_to_elf(src).expect("valid ArnsScript");
        assert!(elf.len() > 120);
        assert_eq!(&elf[0..4], b"\x7FELF");
        assert_eq!(elf[4], 2); // ELF64
        assert_eq!(u16::from_le_bytes([elf[18], elf[19]]), 62); // EM_X86_64
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        assert!(entry >= x86::BASE_VADDR);
    }

    #[test]
    fn compiles_graphics_and_sound_builtins() {
        let src = r#"
            fb_rect(10, 20, 200, 100, 0x1A2B3C)
            fb_text(20, 40, "Hello Ring 3!", 0xFFFFFF)
            beep(440, 50)
            sleep(10)
            exit(0)
        "#;
        let elf = compile_arnsscript_to_elf(src).expect("valid builtins");
        assert_eq!(&elf[0..4], b"\x7FELF");
    }

    #[test]
    fn assembles_simple_x86_64_hello_to_elf64() {
        let src = r#"
            ; Print Hello and exit(0)
            mov rax, 1
            mov rdi, 1
            mov rsi, msg
            mov rdx, 14
            syscall
            xor rax, rax
            xor rdi, rdi
            syscall
            msg:
            db "Hello ArnsOS!\n"
        "#;
        let elf = assemble_x86_64_to_elf(src).expect("valid asm");
        assert_eq!(&elf[0..4], b"\x7FELF");
        assert!(elf.len() > 140);
    }

    #[test]
    fn compiles_nn_train_example_to_elf64() {
        let src = include_str!("../examples/nn_train.as");
        let elf = compile_arnsscript_to_elf(src).expect("nn_train.as compiles cleanly");
        assert_eq!(&elf[0..4], b"\x7FELF");
        assert!(elf.len() > 512);
    }

    #[test]
    fn compiles_arrays_and_for_loops_to_elf64() {
        let src = r#"
            let a = [0; 8]
            for i in 0..8 {
                a[i] = i * i
            }
            let sum = 0
            for i in 0..8 {
                sum = sum + a[i]
            }
            exit(sum)
        "#;
        let elf = compile_arnsscript_to_elf(src).expect("arrays + for loop compile cleanly");
        assert_eq!(&elf[0..4], b"\x7FELF");
    }

    #[test]
    fn rejects_undefined_variable_and_syntax_error() {
        assert!(compile_arnsscript_to_elf("let x = unknown_var").is_err());
        assert!(compile_arnsscript_to_elf("let x = \"unterminated").is_err());
    }
}
