//! UNIX-style command chaining (`;`, `&&`), pipelines (`|`), redirections (`>`, `>>`),
//! and built-in pipe filters (`grep`, `head`, `tail`, `wc`, `sort`, `cat`, `tee`, `say`).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vga_buffer;
use crate::{print, println};

use super::{cwd_is_fat32, execute_single, match_pattern, resolve_arns_path, resolve_fat_path};

pub(super) fn parse_quoted_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'"' {
            i += 1;
            let start = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            out.push(core::str::from_utf8(&b[start..i]).unwrap_or("").to_string());
            if i < b.len() && b[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push(core::str::from_utf8(&b[start..i]).unwrap_or("").to_string());
        }
    }
    out
}

/// Split a shell line on unquoted `;` or `&&`, returning `(segment, require_prev_ok)`.
pub(super) fn split_chained_commands(line: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut next_req_ok = false;

    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
            i += 1;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
            i += 1;
        } else if !in_sq && !in_dq && ch == b';' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push((seg.to_string(), next_req_ok));
            }
            next_req_ok = false;
            i += 1;
            start = i;
        } else if !in_sq && !in_dq && ch == b'&' && i + 1 < b.len() && b[i + 1] == b'&' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push((seg.to_string(), next_req_ok));
            }
            next_req_ok = true;
            i += 2;
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push((tail.to_string(), next_req_ok));
    }
    out
}

/// Split a single chained segment on unquoted `|`, returning pipeline stages.
pub(super) fn split_pipeline(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;

    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
        } else if !in_sq && !in_dq && ch == b'|' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push(seg.to_string());
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Parse trailing unquoted `>` (overwrite) or `>>` (append) redirection from a command stage.
pub(super) fn split_redirect(stage: &str) -> (&str, Option<(&str, bool)>) {
    let b = stage.as_bytes();
    let mut in_sq = false;
    let mut in_dq = false;
    let mut i = 0usize;
    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
        } else if !in_sq && !in_dq && ch == b'>' {
            let append = i + 1 < b.len() && b[i + 1] == b'>';
            let target_start = if append { i + 2 } else { i + 1 };
            let target = stage[target_start..].trim().trim_matches('"');
            let left = stage[..i].trim();
            if !left.is_empty() && !target.is_empty() {
                return (left, Some((target, append)));
            }
            break;
        }
        i += 1;
    }
    (stage, None)
}

fn write_redirect_output(target: &str, data: &str, append: bool) {
    let (in_fat, fat_cwd) = cwd_is_fat32();
    if let Some(sub) = target.strip_prefix("/fat/") {
        let p = resolve_fat_path("/", sub);
        let mut final_bytes = if append {
            crate::fat32::read_file(&p).unwrap_or_default()
        } else {
            Vec::new()
        };
        final_bytes.extend_from_slice(data.as_bytes());
        if let Err(e) = crate::fat32::write_file(&p, &final_bytes) {
            println!("redirect error: {}", e);
        }
    } else if in_fat {
        let p = resolve_fat_path(&fat_cwd, target);
        let mut final_bytes = if append {
            crate::fat32::read_file(&p).unwrap_or_default()
        } else {
            Vec::new()
        };
        final_bytes.extend_from_slice(data.as_bytes());
        if let Err(e) = crate::fat32::write_file(&p, &final_bytes) {
            println!("redirect error: {}", e);
        }
    } else {
        let path = resolve_arns_path(target);
        if append {
            let mut existing = crate::ramfs::read(&path).unwrap_or_default();
            existing.extend_from_slice(data.as_bytes());
            crate::ramfs::write(&path, &existing);
        } else {
            crate::ramfs::write(&path, data.as_bytes());
        }
    }
}

fn run_pipe_filter(cmd: &str, arg: &str, stdin: &str) -> bool {
    match cmd {
        "grep" => {
            let pat = arg.trim().trim_matches('"');
            if pat.is_empty() {
                println!("Usage: <cmd> | grep <pattern>");
                return true;
            }
            let pat_low = pat.to_ascii_lowercase();
            let is_re = pat.len() >= 2 && pat.starts_with('/') && pat.ends_with('/');
            for line in stdin.lines() {
                let matched = if is_re {
                    match_pattern(pat, line)
                } else {
                    line.to_ascii_lowercase().contains(&pat_low)
                };
                if matched {
                    println!("{}", line);
                }
            }
            true
        }
        "head" => {
            let n = arg.trim().trim_start_matches("-n").trim().parse::<usize>().unwrap_or(10);
            for line in stdin.lines().take(n) {
                println!("{}", line);
            }
            true
        }
        "tail" => {
            let n = arg.trim().trim_start_matches("-n").trim().parse::<usize>().unwrap_or(10);
            let lines: Vec<&str> = stdin.lines().collect();
            let start = lines.len().saturating_sub(n);
            for line in &lines[start..] {
                println!("{}", line);
            }
            true
        }
        "wc" => {
            let lines = stdin.lines().count();
            let words = stdin.split_whitespace().count();
            let bytes = stdin.len();
            if arg.trim() == "-l" {
                println!("{}", lines);
            } else {
                println!("  {} lines  {} words  {} bytes", lines, words, bytes);
            }
            true
        }
        "sort" => {
            let mut lines: Vec<&str> = stdin.lines().collect();
            if arg.trim() == "-r" {
                lines.sort_by(|a, b| b.cmp(a));
            } else {
                lines.sort();
            }
            for line in lines {
                println!("{}", line);
            }
            true
        }
        "cat" => {
            print!("{}", stdin);
            true
        }
        "tee" => {
            let target = arg.trim().trim_matches('"');
            if !target.is_empty() {
                write_redirect_output(target, stdin, false);
            }
            print!("{}", stdin);
            true
        }
        "say" => {
            let full = if arg.trim().is_empty() {
                alloc::format!("\"{}\"", stdin.replace('\n', " "))
            } else {
                alloc::format!("{} \"{}\"", arg.trim(), stdin.replace('\n', " "))
            };
            crate::speak::run_say(&full);
            true
        }
        _ => false,
    }
}

pub(super) fn execute_pipeline(segment: &str) -> bool {
    let stages = split_pipeline(segment);
    if stages.is_empty() {
        return true;
    }

    let mut pipe_data: Option<String> = None;
    let last_idx = stages.len() - 1;
    let mut ok = true;

    for (idx, raw_stage) in stages.iter().enumerate() {
        let is_last = idx == last_idx;
        let (stage_cmd, redir) = if is_last {
            split_redirect(raw_stage)
        } else {
            (raw_stage.as_str(), None)
        };

        let need_capture = !is_last || redir.is_some();
        if need_capture {
            vga_buffer::start_capture();
        }

        let (cmd, arg) = match stage_cmd.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (stage_cmd, ""),
        };

        if let Some(ref stdin_str) = pipe_data {
            if !run_pipe_filter(cmd, arg, stdin_str) {
                execute_single(stage_cmd);
            }
        } else {
            execute_single(stage_cmd);
        }

        if need_capture {
            let captured = vga_buffer::stop_capture();
            if captured.starts_with("Unknown command:") || captured.starts_with("File not found:") {
                ok = false;
            }
            if let Some((target, append)) = redir {
                write_redirect_output(target, &captured, append);
            } else {
                pipe_data = Some(captured);
            }
        }
    }
    ok
}
