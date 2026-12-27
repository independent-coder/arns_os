//! Compact x86_64 Assembler -> ArnsOS Ring 3 ELF64 (`asm <in.asm> [out.elf]`).
//!
//! Supported syntax:
//! - Comments: `;`, `#`, or `//`
//! - Labels: `loop:`, `msg:`
//! - Data: `db "Hello\n"`, `db 65, 66, 10`
//! - Instructions: `mov`, `add`, `sub`, `imul`, `xor`, `cmp`, `test`, `neg`,
//!   `push`, `pop`, `jmp`, `je`/`jz`, `jne`/`jnz`, `call`, `ret`, `syscall`, `nop`

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::x86::{CodeBuf, Label, Reg};

fn parse_reg(s: &str) -> Option<Reg> {
    match s.to_ascii_lowercase().as_str() {
        "rax" => Some(Reg::Rax),
        "rcx" => Some(Reg::Rcx),
        "rdx" => Some(Reg::Rdx),
        "rbx" => Some(Reg::Rbx),
        "rsp" => Some(Reg::Rsp),
        "rbp" => Some(Reg::Rbp),
        "rsi" => Some(Reg::Rsi),
        "rdi" => Some(Reg::Rdi),
        "r8" => Some(Reg::R8),
        "r9" => Some(Reg::R9),
        "r10" => Some(Reg::R10),
        "r11" => Some(Reg::R11),
        _ => None,
    }
}

fn parse_imm(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(neg_hex) = s.strip_prefix("-0x").or_else(|| s.strip_prefix("-0X")) {
        i64::from_str_radix(neg_hex, 16).ok().map(|v| -v)
    } else {
        s.parse::<i64>().ok()
    }
}

fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'"' && (i == 0 || b[i - 1] != b'\\') {
            in_str = !in_str;
        } else if !in_str {
            if b[i] == b';' || b[i] == b'#' || (b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'/') {
                return &line[..i];
            }
        }
        i += 1;
    }
    line
}

fn parse_db_bytes(rest: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let b = rest.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'0' => out.push(0),
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        other => out.push(other),
                    }
                } else {
                    out.push(b[i]);
                }
                i += 1;
            }
            if i >= b.len() {
                return Err("Unterminated string in db".to_string());
            }
            i += 1;
        } else {
            let st = i;
            while i < b.len() && b[i] != b',' && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            let tok = core::str::from_utf8(&b[st..i]).unwrap_or("");
            let v = parse_imm(tok).ok_or_else(|| format!("Invalid db byte '{}'", tok))?;
            out.push((v & 0xFF) as u8);
        }
    }
    Ok(out)
}

pub fn assemble_to_elf(src: &str) -> Result<Vec<u8>, String> {
    let mut buf = CodeBuf::new();
    let mut code_labels: BTreeMap<String, Label> = BTreeMap::new();
    let mut data_labels: BTreeMap<String, usize> = BTreeMap::new();

    // Pass 1: collect data labels (`label:` followed by `db ...`) and pre-create code labels
    let cleaned: Vec<&str> = src
        .lines()
        .map(|l| strip_comment(l).trim())
        .filter(|l| !l.is_empty())
        .collect();

    let mut pending_label: Option<String> = None;
    for &line in &cleaned {
        if let Some(lbl) = line.strip_suffix(':') {
            pending_label = Some(lbl.trim().to_string());
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("db ") || lower.starts_with("db\t") {
            let off = buf.add_rodata(&parse_db_bytes(line[2..].trim())?);
            if let Some(name) = pending_label.take() {
                data_labels.insert(name, off);
            }
        } else if let Some(name) = pending_label.take() {
            let l = buf.new_label();
            code_labels.insert(name, l);
        }
    }

    // Pass 2: emit instructions
    for (idx, &line) in cleaned.iter().enumerate() {
        let lineno = idx + 1;
        if let Some(lbl) = line.strip_suffix(':') {
            let name = lbl.trim();
            if let Some(&l) = code_labels.get(name) {
                buf.bind_label(l);
            }
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let op = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.next().unwrap_or("").trim();

        if op == "db" {
            continue;
        }

        let get_lbl = |name: &str, labels: &mut BTreeMap<String, Label>, buf: &mut CodeBuf| -> Label {
            if let Some(&l) = labels.get(name) {
                l
            } else {
                let l = buf.new_label();
                labels.insert(name.to_string(), l);
                l
            }
        };

        match op.as_str() {
            "nop" => buf.code.push(0x90),
            "ret" => buf.ret(),
            "syscall" => buf.syscall(),
            "push" => {
                let r = parse_reg(rest).ok_or_else(|| format!("line {}: invalid reg '{}'", lineno, rest))?;
                buf.push_r64(r);
            }
            "pop" => {
                let r = parse_reg(rest).ok_or_else(|| format!("line {}: invalid reg '{}'", lineno, rest))?;
                buf.pop_r64(r);
            }
            "neg" => {
                let r = parse_reg(rest).ok_or_else(|| format!("line {}: invalid reg '{}'", lineno, rest))?;
                buf.neg_r64(r);
            }
            "jmp" => {
                let l = get_lbl(rest, &mut code_labels, &mut buf);
                buf.jmp(l);
            }
            "je" | "jz" => {
                let l = get_lbl(rest, &mut code_labels, &mut buf);
                buf.jz(l);
            }
            "jne" | "jnz" => {
                let l = get_lbl(rest, &mut code_labels, &mut buf);
                buf.jnz(l);
            }
            "call" => {
                let l = get_lbl(rest, &mut code_labels, &mut buf);
                buf.call(l);
            }
            "mov" | "add" | "sub" | "imul" | "xor" | "cmp" | "test" => {
                let mut ops = rest.splitn(2, ',');
                let lhs = ops.next().unwrap_or("").trim();
                let rhs = ops.next().unwrap_or("").trim();
                let dst = parse_reg(lhs).ok_or_else(|| format!("line {}: expected reg, got '{}'", lineno, lhs))?;

                if op == "mov" {
                    if let Some(src_r) = parse_reg(rhs) {
                        buf.mov_r64_r64(dst, src_r);
                    } else if let Some(imm) = parse_imm(rhs) {
                        buf.mov_r64_imm64(dst, imm as u64);
                    } else if let Some(&ro_off) = data_labels.get(rhs) {
                        buf.mov_r64_rodata_addr(dst, ro_off);
                    } else {
                        return Err(format!("line {}: unknown operand '{}'", lineno, rhs));
                    }
                } else if op == "xor" {
                    let src_r = parse_reg(rhs).ok_or_else(|| format!("line {}: expected reg, got '{}'", lineno, rhs))?;
                    let w = 1u8;
                    let r = ((src_r as u8) >> 3) & 1;
                    let b = ((dst as u8) >> 3) & 1;
                    buf.code.push(0x40 | (w << 3) | (r << 2) | b);
                    buf.code.push(0x31);
                    buf.code.push(0xC0 | (((src_r as u8) & 7) << 3) | ((dst as u8) & 7));
                } else {
                    let src_r = parse_reg(rhs).ok_or_else(|| format!("line {}: expected reg, got '{}'", lineno, rhs))?;
                    match op.as_str() {
                        "add" => buf.add_r64_r64(dst, src_r),
                        "sub" => buf.sub_r64_r64(dst, src_r),
                        "imul" => buf.imul_r64_r64(dst, src_r),
                        "cmp" => buf.cmp_r64_r64(dst, src_r),
                        "test" => buf.test_r64_r64(dst, src_r),
                        _ => {}
                    }
                }
            }
            _ => return Err(format!("line {}: unknown instruction '{}'", lineno, op)),
        }
    }

    buf.build_elf64(0).map_err(|e| e.to_string())
}
