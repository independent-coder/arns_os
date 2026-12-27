//! ArnsAI Shell CLI — thin kernel frontend over the pure `#![no_std]` `arns_ai` LLM engine crate.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub use arns_ai::{SimdTier, detect_simd_tier};

use arns_ai::{RunState, Tokenizer, decode_token, forward_token, parse_gguf, sample_next};

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, ramfs, smp};

fn load_model_bytes(path: &str) -> Result<Vec<u8>, String> {
    if let Some(sub) = path.strip_prefix("/ntfs/") {
        return crate::ntfs::read_file(sub).map_err(|e| format!("NTFS read error: {}", e));
    }
    if path.starts_with("/ntfs") && path[5..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        if let Some((num_s, rest)) = path[5..].split_once('/') {
            if let Ok(vidx) = num_s.parse::<usize>() {
                if !crate::ntfs::select_volume(vidx) {
                    return Err(format!("NTFS volume {} not found", vidx));
                }
                return crate::ntfs::read_file(rest).map_err(|e| format!("NTFS{} read error: {}", vidx, e));
            }
        }
    }
    if let Some(sub) = path.strip_prefix("/fat/") {
        return crate::fat32::read_file(sub).map_err(|e| format!("FAT32 read error: {}", e));
    }
    let (in_ntfs, ncwd) = crate::shell::cwd_is_ntfs();
    if in_ntfs {
        let full = crate::shell::resolve_fat_path(&ncwd, path);
        return crate::ntfs::read_file(&full).map_err(|e| format!("NTFS read error ({}): {}", full, e));
    }
    let (in_fat, fcwd) = crate::shell::cwd_is_fat32();
    if in_fat {
        let full = crate::shell::resolve_fat_path(&fcwd, path);
        return crate::fat32::read_file(&full).map_err(|e| format!("FAT32 read error ({}): {}", full, e));
    }
    let resolved = crate::shell::resolve_arns_path(path);
    ramfs::read(&resolved)
        .or_else(|| ramfs::read(path))
        .ok_or_else(|| format!("File not found: '{}'", path))
}

pub fn run(arg: &str) {
    let trimmed = arg.trim();
    let tier = detect_simd_tier();
    let cores = smp::online_cpus();

    if trimmed.is_empty() {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!(
            "=== ArnsAI — Local Bare-Metal LLM Engine ({} cores | SIMD: {}) ===",
            cores,
            tier.name()
        );
        vga_buffer::clear_color();
        println!("Usage:");
        println!("  ai <model.gguf>                  - Interactive streaming chat");
        println!("  ai <model.gguf> --speak          - Interactive chat with live ArnsSpeak voice");
        println!("  ai <model.gguf> \"<prompt>\"       - Single-shot generation");
        println!("  ai info <model.gguf>             - Inspect GGUF model metadata");
        println!("Supported: GGUF v2/v3 (LLaMA / Qwen2 / SmolLM) in Q4_0, Q8_0, Q4_K, Q5_K, Q6_K, F16, F32.");
        println!("Tip: Models can be loaded from ArnsFS, /ntfs/..., or /fat/...");
        return;
    }

    if let Some(path) = trimmed.strip_prefix("info ") {
        let p = path.trim().trim_matches('"');
        println!("Loading '{}'...", p);
        let data = match load_model_bytes(p) {
            Ok(d) => d,
            Err(e) => {
                println!("ai: {}", e);
                return;
            }
        };
        match parse_gguf(&data) {
            Ok(m) => {
                let sample_q = m
                    .tensors
                    .get("blk.0.attn_q.weight")
                    .map(|t| t.qtype.name())
                    .unwrap_or("?");
                let tok = Tokenizer::new(&m);
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== GGUF Model Info: '{}' ===", p);
                vga_buffer::clear_color();
                println!(
                    "  Architecture : {} (RoPE: {} | Chat: {})",
                    m.arch,
                    if m.neox_rope { "NeoX/Split" } else { "LLaMA" },
                    tok.template.name()
                );
                println!(
                    "  Dimensions   : dim={} | ffn={} | layers={} | heads={} (kv={})",
                    m.dim, m.hidden_dim, m.n_layers, m.n_heads, m.n_kv_heads
                );
                println!(
                    "  Vocab / Ctx  : {} tokens | ctx_len={} | quant={}",
                    m.vocab_size, m.max_seq_len, sample_q
                );
                println!(
                    "  File / SIMD  : {} | {} cores | {}",
                    crate::shell::fmt_size(data.len() as u64),
                    cores,
                    tier.name()
                );
            }
            Err(e) => println!("ai info: {}", e),
        }
        return;
    }

    // Detect optional `--speak` flag
    let speak_mode = trimmed.contains("--speak");
    let cleaned_arg = trimmed.replace("--speak", "");
    let trimmed = cleaned_arg.trim();

    // Parse `<model_path>` and optional `"<prompt>"`
    let (model_path, single_prompt) = if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some((p, after)) = rest.split_once('"') {
            let pr = after.trim().trim_matches('"');
            (p, if pr.is_empty() { None } else { Some(pr) })
        } else {
            (rest, None)
        }
    } else if let Some((p, after)) = trimmed.split_once(' ') {
        let pr = after.trim().trim_matches('"');
        (p, if pr.is_empty() { None } else { Some(pr) })
    } else {
        (trimmed, None)
    };

    println!("ArnsAI: Loading '{}' ({} cores | {})...", model_path, cores, tier.name());
    let data = match load_model_bytes(model_path) {
        Ok(d) => d,
        Err(e) => {
            println!("ai: {}", e);
            return;
        }
    };
    let model = match parse_gguf(&data) {
        Ok(m) => m,
        Err(e) => {
            println!("ai: {}", e);
            return;
        }
    };

    let tokenizer = Tokenizer::new(&model);

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "Loaded {} ({}L, dim={}, vocab={}, chat={}) | {} cores | {}",
        model.arch,
        model.n_layers,
        model.dim,
        model.vocab_size,
        tokenizer.template.name(),
        cores,
        tier.name()
    );
    vga_buffer::clear_color();

    let mut state = RunState::new(&model);
    let mut rng = unsafe { core::arch::x86_64::_rdtsc() } | 1;
    let mut kv_pos = 0usize;

    let mut generate = |prompt: &str, max_new: usize, keep_history: bool, kv_pos: &mut usize| {
        if !keep_history || *kv_pos + 128 >= model.max_seq_len {
            *kv_pos = 0;
        }
        let first_turn = *kv_pos == 0;
        let prompt_tokens = tokenizer.encode_chat_turn(prompt, first_turn);
        if prompt_tokens.is_empty() {
            return;
        }
        let (prompt_tokens, mut pos) = if *kv_pos + prompt_tokens.len() + 16 >= model.max_seq_len {
            *kv_pos = 0;
            (tokenizer.encode_chat_turn(prompt, true), 0usize)
        } else {
            (prompt_tokens, *kv_pos)
        };

        let mut token = prompt_tokens[0];
        let prompt_end = pos + prompt_tokens.len();
        let limit = (prompt_end + max_new).min(model.max_seq_len);
        let mut gen_start_tick = 0u64;
        let mut gen_count = 0usize;
        let mut speak_buf = String::new();
        if speak_mode {
            crate::ac97::start_live_stream("ArnsAI Voice");
        }

        vga_buffer::set_color(Color::LightCyan, Color::Black);
        while pos < limit {
            if let Err(e) = forward_token(&model, &data, &mut state, token, pos, tier) {
                println!("\n[ai error: {}]", e);
                break;
            }
            let next = if pos + 1 < prompt_end {
                prompt_tokens[pos + 1 - (prompt_end - prompt_tokens.len())]
            } else {
                if gen_count == 0 {
                    gen_start_tick = interrupts::ticks();
                }
                let n = sample_next(&mut state.logits, 0.7, &mut rng);
                if tokenizer.is_stop(n) {
                    pos += 1;
                    break;
                }
                let piece = decode_token(&model, n);
                print!("{}", piece);
                if speak_mode {
                    speak_buf.push_str(&piece);
                    if piece.contains('.') || piece.contains('!') || piece.contains('?') || piece.contains('\n') {
                        crate::speak::speak_ai_sentence(&speak_buf);
                        speak_buf.clear();
                    } else {
                        crate::ac97::poll();
                    }
                }
                gen_count += 1;
                if interrupts::pop_scancode() == Some(0x01) {
                    pos += 1;
                    break;
                }
                n
            };
            token = next;
            pos += 1;
        }
        if speak_mode && !speak_buf.trim().is_empty() {
            crate::speak::speak_ai_sentence(&speak_buf);
        }
        vga_buffer::clear_color();
        *kv_pos = if keep_history { pos } else { 0 };

        let dt_ticks = if gen_count > 0 {
            interrupts::ticks().wrapping_sub(gen_start_tick).max(1)
        } else {
            1
        };
        let tok_x10 = (gen_count as u64 * interrupts::TIMER_HZ * 10) / dt_ticks;
        vga_buffer::set_color(Color::DarkGray, Color::Black);
        println!(
            "\n  [{} tokens | {}.{} tok/s | ctx {}/{} | {} cores | {}]",
            gen_count,
            tok_x10 / 10,
            tok_x10 % 10,
            *kv_pos,
            model.max_seq_len,
            cores,
            tier.name()
        );
        vga_buffer::clear_color();
    };

    if let Some(p) = single_prompt {
        generate(p, 256, false, &mut kv_pos);
        return;
    }

    println!("Interactive chat ready! Commands: 'clear' (reset memory), 'exit'/'quit' (Esc stops reply).\n");
    loop {
        vga_buffer::set_color(Color::Yellow, Color::Black);
        print!("You> ");
        vga_buffer::clear_color();
        let line = interrupts::read_line_blocking();
        let q = line.trim();
        if q.is_empty() {
            continue;
        }
        if q == "exit" || q == "quit" {
            break;
        }
        if q == "clear" || q == "reset" {
            kv_pos = 0;
            println!("  [Conversation memory cleared]");
            continue;
        }
        generate(q, 256, true, &mut kv_pos);
    }
}
