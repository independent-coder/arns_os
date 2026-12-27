//! ArnsAI Shell CLI — thin kernel frontend over the pure `#![no_std]` `arns_ai` LLM engine crate.

use alloc::string::String;
use alloc::vec::Vec;

pub use arns_ai::{SimdTier, detect_simd_tier};

use arns_ai::{ChatSession, Tokenizer, parse_gguf};

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, smp};

#[inline]
fn load_model_bytes(path: &str) -> Result<Vec<u8>, String> {
    crate::fs::read_any(path)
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
        println!("  ai train [corpus.txt] [steps]    - Train a Char-LM from scratch (AdamW + HD loss curve)");
        println!("Supported: GGUF v2/v3 (LLaMA / Qwen2 / SmolLM) in Q4_0, Q8_0, Q4_K, Q5_K, Q6_K, F16, F32.");
        println!("Tip: Models can be loaded from ArnsFS, /ntfs/..., or /fat/...");
        return;
    }

    if trimmed == "train" || trimmed.starts_with("train ") {
        let rest = trimmed.strip_prefix("train").unwrap_or("").trim();
        run_trainer(rest);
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
    let seed = unsafe { core::arch::x86_64::_rdtsc() };
    let mut session = ChatSession::new(&data, &model, seed);

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "Loaded {} ({}L, dim={}, vocab={}, chat={}) | {} cores | {}",
        session.model.arch,
        session.model.n_layers,
        session.model.dim,
        session.model.vocab_size,
        session.tokenizer.template.name(),
        cores,
        tier.name()
    );
    vga_buffer::clear_color();

    let run_turn = |session: &mut ChatSession<'_>, prompt: &str, max_new: usize, keep_history: bool| {
        let mut gen_start_tick = 0u64;
        let mut speak_buf = String::new();
        if speak_mode {
            crate::ac97::start_live_stream("ArnsAI Voice");
        }

        vga_buffer::set_color(Color::LightCyan, Color::Black);
        let res = session.generate_turn(prompt, max_new, 0.7, keep_history, |piece| {
            if gen_start_tick == 0 {
                gen_start_tick = interrupts::ticks();
            }
            print!("{}", piece);
            if speak_mode {
                speak_buf.push_str(piece);
                if piece.contains('.') || piece.contains('!') || piece.contains('?') || piece.contains('\n') {
                    crate::speak::speak_ai_sentence(&speak_buf);
                    speak_buf.clear();
                } else {
                    crate::ac97::poll();
                }
            }
            interrupts::pop_scancode() != Some(0x01)
        });
        if speak_mode && !speak_buf.trim().is_empty() {
            crate::speak::speak_ai_sentence(&speak_buf);
        }
        vga_buffer::clear_color();

        match res {
            Ok(stats) => {
                let dt_ticks = if stats.generated_tokens > 0 {
                    interrupts::ticks().wrapping_sub(gen_start_tick).max(1)
                } else {
                    1
                };
                let tok_x10 = (stats.generated_tokens as u64 * interrupts::TIMER_HZ * 10) / dt_ticks;
                vga_buffer::set_color(Color::DarkGray, Color::Black);
                println!(
                    "\n  [{} tokens | {}.{} tok/s | ctx {}/{} | {} cores | {}]",
                    stats.generated_tokens,
                    tok_x10 / 10,
                    tok_x10 % 10,
                    stats.kv_pos,
                    stats.max_seq_len,
                    cores,
                    tier.name()
                );
                vga_buffer::clear_color();
            }
            Err(e) => println!("\n[ai error: {}]", e),
        }
    };

    if let Some(p) = single_prompt {
        run_turn(&mut session, p, 256, false);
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
            session.clear_history();
            println!("  [Conversation memory cleared]");
            continue;
        }
        run_turn(&mut session, q, 256, true);
    }
}

fn run_trainer(arg: &str) {
    let mut parts = arg.split_whitespace();
    let first = parts.next();
    let second = parts.next();

    let (corpus_name, corpus_bytes, steps): (&str, Vec<u8>, usize) = match first {
        None => (
            "builtin-demo",
            arns_ai::train::BUILTIN_CORPUS.as_bytes().to_vec(),
            600,
        ),
        Some(tok) => {
            if let Ok(n) = tok.parse::<usize>() {
                (
                    "builtin-demo",
                    arns_ai::train::BUILTIN_CORPUS.as_bytes().to_vec(),
                    n.clamp(50, 5000),
                )
            } else {
                let st = second
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(600)
                    .clamp(50, 5000);
                match load_model_bytes(tok) {
                    Ok(bytes) => (tok, bytes, st),
                    Err(e) => {
                        println!("ai train: {}", e);
                        return;
                    }
                }
            }
        }
    };

    let seed = unsafe { core::arch::x86_64::_rdtsc() };
    let mut trainer = match arns_ai::train::CharLmTrainer::new(&corpus_bytes, seed) {
        Ok(t) => t,
        Err(e) => {
            println!("ai train: {}", e);
            return;
        }
    };

    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "=== ArnsAI On-Device Neural LM Trainer ({} params | vocab={} | corpus='{}', {} B) ===",
        trainer.param_count(),
        trainer.vocab.len(),
        corpus_name,
        corpus_bytes.len()
    );
    vga_buffer::clear_color();
    println!("Training {} steps (AdamW, batch=16, lr=0.01) — press Esc to stop early...", steps);

    let mut loss_hist: Vec<f32> = Vec::with_capacity(steps);
    let t0 = interrupts::ticks();
    let mut stopped = false;

    for step in 1..=steps {
        let lr = 0.012 * (1.0 - 0.7 * (step as f32 / steps as f32));
        let loss = trainer.train_step(16, lr);
        loss_hist.push(loss);

        // Poll Esc to abort cleanly
        while let Some(sc) = interrupts::pop_scancode() {
            if sc == 0x01 {
                stopped = true;
            }
        }

        if step == 1 || step % 100 == 0 || step == steps || stopped {
            let l_int = (loss * 1000.0) as u32;
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!(
                "  step {:>4}/{} | loss = {}.{:03}",
                step,
                steps,
                l_int / 1000,
                l_int % 1000
            );
            vga_buffer::clear_color();

            // Draw live Tokyo Night HD loss curve in top-right corner
            let hist_ref = &loss_hist;
            crate::fb::with_fb(|f| {
                let fw = f.width();
                let pw = 340usize.min(fw.saturating_sub(24));
                let ph = 130usize;
                let px = fw.saturating_sub(pw + 12);
                let py = 12usize;
                f.fill_rect(px, py, pw, ph, 16, 20, 34);
                f.draw_rect_outline(px, py, pw, ph, 122, 162, 247);
                f.draw_str_8x8(px + 8, py + 6, "ArnsAI Live Training Loss (AdamW)", 122, 162, 247, 1);
                let max_l = hist_ref.first().copied().unwrap_or(4.5).max(1.0);
                let plot_w = pw.saturating_sub(16);
                let plot_h = ph.saturating_sub(30);
                let n = hist_ref.len().max(1);
                for x in 0..plot_w {
                    let idx = (x * n) / plot_w;
                    let lv = hist_ref[idx.min(n - 1)];
                    let bh = ((lv / max_l) * (plot_h as f32)).clamp(1.0, plot_h as f32) as usize;
                    f.fill_rect(px + 8 + x, py + ph - 8 - bh, 1, bh, 158, 206, 106);
                }
            });

            if step % 200 == 0 || step == steps || stopped {
                let seed_prompt = core::str::from_utf8(&corpus_bytes[..corpus_bytes.len().min(8)])
                    .unwrap_or("ArnsOS ");
                let sample = trainer.generate(seed_prompt, 72, 0.55);
                let clean: String = sample.chars().map(|c| if c == '\n' { ' ' } else { c }).collect();
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("    sample> {}", clean);
                vga_buffer::clear_color();
            }
        }
        if stopped {
            println!("Training stopped early by user.");
            break;
        }
    }

    let elapsed_ms = ((interrupts::ticks().saturating_sub(t0)) * 1000) / interrupts::TIMER_HZ.max(1);
    println!("Done in {} ms! Interactive generation (type a prompt or 'exit'):", elapsed_ms);
    loop {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        print!("Prompt> ");
        vga_buffer::clear_color();
        let line = interrupts::read_line_blocking();
        let p = line.trim();
        if p.is_empty() || p == "exit" || p == "quit" {
            break;
        }
        let out = trainer.generate(p, 120, 0.55);
        println!("{}\n", out);
    }
}
