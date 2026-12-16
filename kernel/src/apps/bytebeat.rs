//! **ArnsByteBeat Studio 2.0** — Real-Time Interactive ByteBeat Synthesizer & Audio-Reactive GDI Visualizer.
//!
//! Features:
//! - Bytecode-compiled C/JS ByteBeat expression engine (`t`, `+ - * / %`, `& | ^ ~ << >>`,
//!   `== != < <= > >=`, ternary `? :`, parentheses, decimal & `0x` hex literals, up to 512 chars)
//! - Full OS & QEMU host **Clipboard** (`Ctrl+V` Paste / `Ctrl+C` Copy + clickable `[Paste]`/`[Copy]`)
//! - 10 legendary built-in presets + live editable formula bar (`E` or click)
//! - **4 Audio-Reactive Visualizers (`V` or tabs)**:
//!   0. *Dual* (Fractal Bit-Matrix + Oscilloscope, with draggable horizontal splitter)
//!   1. *GDI Bass Chaos* (Audio-reactive GDI XOR/INVERT/StretchBlt feedback tunnel reacting to bass & peak!)
//!   2. *Spectrum* (32-band energy bars with peak-hold caps + live Bass/Peak meters)
//!   3. *Lissajous* (Glowing X-Y CRT phase portrait with bass-reactive color)
//! - **Draggable `arns_ui::Splitter` panels** (resize Presets sidebar & Dual split, double-click to reset)

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::ui::{SplitAxis, Splitter};
use crate::{ac97, fb, interrupts, mouse, vga_buffer};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const TOP_H: usize = 26;
const BOT_H: usize = 24;
const RATES: [u32; 6] = [8000, 11025, 16000, 22050, 32000, 44100];
const VIZ_NAMES: [&str; 4] = ["Dual", "GDI Bass", "Spectrum", "Lissajous"];
const GDI_W: usize = 320;
const GDI_H: usize = 180;

const PRESETS: [(&str, u32, &str); 10] = [
    ("1. Viznut Classic", 8000, "t*((42&t>>10)%14)"),
    ("2. Sierpinski Harmony", 8000, "t&t>>8"),
    ("3. The 42 Melody", 8000, "t*(42&t>>10)"),
    ("4. Crowd Techno", 8000, "((t<<1)^((t<<1)+(t>>7)&t>>12))|t>>(4-(1^7&(t>>19)))|t>>7"),
    ("5. Xpansive Glitch", 8000, "(t*(t>>5|t>>8))>>(t>>16)"),
    ("6. Lost in Space", 8000, "((t*(t>>8|t>>9)&46&t>>8))^(t&t>>13|t>>6)"),
    ("7. Street Surfer", 8000, "t*(((t>>12)|(t>>8))&(63&(t>>4)))"),
    ("8. Cyber Arpeggio", 8000, "(t>>6|t|t>>(t>>16))*10+((t>>11)&7)"),
    ("9. Fractal Bassline", 8000, "t*(t>>11&t>>8&123&t>>3)"),
    ("0. Deep Acid", 11025, "((t>>7|t|t>>6)*10+4*(t&t>>13|t>>6))"),
];

// ============================= BYTECODE COMPILER & VM =============================

#[derive(Clone, Copy)]
enum Op {
    PushConst(i64),
    PushT,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Neg,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    JmpIfZero(usize),
    Jmp(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tok {
    Num(i64),
    T,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Shl,
    Shr,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Question,
    Colon,
    LParen,
    RParen,
}

fn tokenize(src: &str) -> Result<Vec<Tok>, &'static str> {
    let b = src.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b't' || c == b'T' {
            out.push(Tok::T);
            i += 1;
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            if c == b'0' && i + 1 < b.len() && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                i += 2;
                let hex_start = i;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let s = core::str::from_utf8(&b[hex_start..i]).map_err(|_| "Bad hex")?;
                let v = i64::from_str_radix(s, 16).map_err(|_| "Bad hex number")?;
                out.push(Tok::Num(v));
            } else {
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                let s = core::str::from_utf8(&b[start..i]).map_err(|_| "Bad number")?;
                let v = s.parse::<i64>().map_err(|_| "Bad integer")?;
                out.push(Tok::Num(v));
            }
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        match (c, next) {
            (b'<', b'<') => { out.push(Tok::Shl); i += 2; }
            (b'>', b'>') => { out.push(Tok::Shr); i += 2; }
            (b'=', b'=') => { out.push(Tok::EqEq); i += 2; }
            (b'!', b'=') => { out.push(Tok::NotEq); i += 2; }
            (b'<', b'=') => { out.push(Tok::Le); i += 2; }
            (b'>', b'=') => { out.push(Tok::Ge); i += 2; }
            (b'+', _) => { out.push(Tok::Plus); i += 1; }
            (b'-', _) => { out.push(Tok::Minus); i += 1; }
            (b'*', _) => { out.push(Tok::Star); i += 1; }
            (b'/', _) => { out.push(Tok::Slash); i += 1; }
            (b'%', _) => { out.push(Tok::Percent); i += 1; }
            (b'&', _) => { out.push(Tok::Amp); i += 1; }
            (b'|', _) => { out.push(Tok::Pipe); i += 1; }
            (b'^', _) => { out.push(Tok::Caret); i += 1; }
            (b'~', _) => { out.push(Tok::Tilde); i += 1; }
            (b'<', _) => { out.push(Tok::Lt); i += 1; }
            (b'>', _) => { out.push(Tok::Gt); i += 1; }
            (b'?', _) => { out.push(Tok::Question); i += 1; }
            (b':', _) => { out.push(Tok::Colon); i += 1; }
            (b'(', _) => { out.push(Tok::LParen); i += 1; }
            (b')', _) => { out.push(Tok::RParen); i += 1; }
            _ => return Err("Unexpected character"),
        }
    }
    Ok(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
    ops: Vec<Op>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<Tok> {
        self.toks.get(self.pos).copied()
    }
    fn bump(&mut self) -> Option<Tok> {
        let t = self.peek()?;
        self.pos += 1;
        Some(t)
    }

    fn parse_ternary(&mut self) -> Result<(), &'static str> {
        self.parse_bitor()?;
        if self.peek() == Some(Tok::Question) {
            self.bump();
            let jz_idx = self.ops.len();
            self.ops.push(Op::JmpIfZero(0));
            self.parse_ternary()?;
            if self.bump() != Some(Tok::Colon) {
                return Err("Expected ':' in ternary");
            }
            let jmp_idx = self.ops.len();
            self.ops.push(Op::Jmp(0));
            let else_target = self.ops.len();
            self.ops[jz_idx] = Op::JmpIfZero(else_target);
            self.parse_ternary()?;
            let end_target = self.ops.len();
            self.ops[jmp_idx] = Op::Jmp(end_target);
        }
        Ok(())
    }

    fn parse_bitor(&mut self) -> Result<(), &'static str> {
        self.parse_bitxor()?;
        while self.peek() == Some(Tok::Pipe) {
            self.bump();
            self.parse_bitxor()?;
            self.ops.push(Op::BitOr);
        }
        Ok(())
    }

    fn parse_bitxor(&mut self) -> Result<(), &'static str> {
        self.parse_bitand()?;
        while self.peek() == Some(Tok::Caret) {
            self.bump();
            self.parse_bitand()?;
            self.ops.push(Op::BitXor);
        }
        Ok(())
    }

    fn parse_bitand(&mut self) -> Result<(), &'static str> {
        self.parse_eq()?;
        while self.peek() == Some(Tok::Amp) {
            self.bump();
            self.parse_eq()?;
            self.ops.push(Op::BitAnd);
        }
        Ok(())
    }

    fn parse_eq(&mut self) -> Result<(), &'static str> {
        self.parse_rel()?;
        while let Some(t @ (Tok::EqEq | Tok::NotEq)) = self.peek() {
            self.bump();
            self.parse_rel()?;
            self.ops.push(if t == Tok::EqEq { Op::Eq } else { Op::Ne });
        }
        Ok(())
    }

    fn parse_rel(&mut self) -> Result<(), &'static str> {
        self.parse_shift()?;
        while let Some(t @ (Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge)) = self.peek() {
            self.bump();
            self.parse_shift()?;
            self.ops.push(match t {
                Tok::Lt => Op::Lt,
                Tok::Le => Op::Le,
                Tok::Gt => Op::Gt,
                _ => Op::Ge,
            });
        }
        Ok(())
    }

    fn parse_shift(&mut self) -> Result<(), &'static str> {
        self.parse_add()?;
        while let Some(t @ (Tok::Shl | Tok::Shr)) = self.peek() {
            self.bump();
            self.parse_add()?;
            self.ops.push(if t == Tok::Shl { Op::Shl } else { Op::Shr });
        }
        Ok(())
    }

    fn parse_add(&mut self) -> Result<(), &'static str> {
        self.parse_mul()?;
        while let Some(t @ (Tok::Plus | Tok::Minus)) = self.peek() {
            self.bump();
            self.parse_mul()?;
            self.ops.push(if t == Tok::Plus { Op::Add } else { Op::Sub });
        }
        Ok(())
    }

    fn parse_mul(&mut self) -> Result<(), &'static str> {
        self.parse_unary()?;
        while let Some(t @ (Tok::Star | Tok::Slash | Tok::Percent)) = self.peek() {
            self.bump();
            self.parse_unary()?;
            self.ops.push(match t {
                Tok::Star => Op::Mul,
                Tok::Slash => Op::Div,
                _ => Op::Mod,
            });
        }
        Ok(())
    }

    fn parse_unary(&mut self) -> Result<(), &'static str> {
        match self.peek() {
            Some(Tok::Minus) => {
                self.bump();
                self.parse_unary()?;
                self.ops.push(Op::Neg);
                Ok(())
            }
            Some(Tok::Plus) => {
                self.bump();
                self.parse_unary()
            }
            Some(Tok::Tilde) => {
                self.bump();
                self.parse_unary()?;
                self.ops.push(Op::BitNot);
                Ok(())
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<(), &'static str> {
        match self.bump() {
            Some(Tok::Num(n)) => {
                self.ops.push(Op::PushConst(n));
                Ok(())
            }
            Some(Tok::T) => {
                self.ops.push(Op::PushT);
                Ok(())
            }
            Some(Tok::LParen) => {
                self.parse_ternary()?;
                if self.bump() != Some(Tok::RParen) {
                    return Err("Missing ')'");
                }
                Ok(())
            }
            _ => Err("Expected expression"),
        }
    }
}

fn compile_expr(src: &str) -> Result<Vec<Op>, &'static str> {
    let toks = tokenize(src)?;
    if toks.is_empty() {
        return Err("Empty formula");
    }
    let mut p = Parser { toks: &toks, pos: 0, ops: Vec::new() };
    p.parse_ternary()?;
    if p.pos != toks.len() {
        return Err("Trailing tokens");
    }
    Ok(p.ops)
}

#[inline]
fn eval_ops(ops: &[Op], t: i64) -> u8 {
    let mut stack = [0i64; 64];
    let mut sp = 0usize;
    let mut ip = 0usize;
    while ip < ops.len() {
        match ops[ip] {
            Op::PushConst(v) => { if sp < 64 { stack[sp] = v; sp += 1; } }
            Op::PushT => { if sp < 64 { stack[sp] = t; sp += 1; } }
            Op::Add => if sp >= 2 { sp -= 1; stack[sp - 1] = stack[sp - 1].wrapping_add(stack[sp]); }
            Op::Sub => if sp >= 2 { sp -= 1; stack[sp - 1] = stack[sp - 1].wrapping_sub(stack[sp]); }
            Op::Mul => if sp >= 2 { sp -= 1; stack[sp - 1] = stack[sp - 1].wrapping_mul(stack[sp]); }
            Op::Div => if sp >= 2 { sp -= 1; let d = stack[sp]; stack[sp - 1] = if d == 0 { 0 } else { stack[sp - 1].wrapping_div(d) }; }
            Op::Mod => if sp >= 2 { sp -= 1; let d = stack[sp]; stack[sp - 1] = if d == 0 { 0 } else { stack[sp - 1].wrapping_rem(d) }; }
            Op::Shl => if sp >= 2 { sp -= 1; stack[sp - 1] = stack[sp - 1].wrapping_shl((stack[sp] & 63) as u32); }
            Op::Shr => if sp >= 2 { sp -= 1; stack[sp - 1] = stack[sp - 1].wrapping_shr((stack[sp] & 63) as u32); }
            Op::BitAnd => if sp >= 2 { sp -= 1; stack[sp - 1] &= stack[sp]; }
            Op::BitOr => if sp >= 2 { sp -= 1; stack[sp - 1] |= stack[sp]; }
            Op::BitXor => if sp >= 2 { sp -= 1; stack[sp - 1] ^= stack[sp]; }
            Op::BitNot => if sp >= 1 { stack[sp - 1] = !stack[sp - 1]; }
            Op::Neg => if sp >= 1 { stack[sp - 1] = stack[sp - 1].wrapping_neg(); }
            Op::Eq => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] == stack[sp] { 1 } else { 0 }; }
            Op::Ne => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] != stack[sp] { 1 } else { 0 }; }
            Op::Lt => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] < stack[sp] { 1 } else { 0 }; }
            Op::Le => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] <= stack[sp] { 1 } else { 0 }; }
            Op::Gt => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] > stack[sp] { 1 } else { 0 }; }
            Op::Ge => if sp >= 2 { sp -= 1; stack[sp - 1] = if stack[sp - 1] >= stack[sp] { 1 } else { 0 }; }
            Op::JmpIfZero(target) => {
                if sp >= 1 {
                    sp -= 1;
                    if stack[sp] == 0 {
                        ip = target;
                        continue;
                    }
                }
            }
            Op::Jmp(target) => {
                ip = target;
                continue;
            }
        }
        ip += 1;
    }
    if sp > 0 { (stack[sp - 1] & 0xFF) as u8 } else { 0 }
}

// ============================= STUDIO STATE & UI =============================

struct ByteBeatState {
    preset_idx: Option<usize>,
    formula: String,
    ops: Vec<Op>,
    parse_err: Option<&'static str>,
    editing: bool,
    rate_idx: usize,
    viz_mode: usize, // 0=Dual, 1=GDI Bass Chaos, 2=Spectrum, 3=Lissajous
    signed_mode: bool,
    paused: bool,
    t: u64,
    phase_accum: u64,
    last_tick: u64,
    frame: u32,
    rng: u32,
    // Audio-reactive telemetry
    bass_level: u32, // 0..=255 smoothed low-pass energy
    peak_level: u32, // 0..=255 smoothed overall amplitude
    mid_level: u32,  // 0..=255 smoothed high-frequency energy
    lp_state: i32,
    bands: [u8; 32],
    band_peaks: [u8; 32],
    // Visualizers
    matrix: Vec<u8>,
    matrix_col: usize,
    wave: [u8; 256],
    gdi_buf: Vec<u32>, // 320x180 persistent RGB24-in-u32 audio-reactive GDI Raster canvas
    gdi_tmp: Vec<u32>,
    // Draggable Splitters
    split_v: Splitter,
    split_h: Splitter,
    // Mouse & Toast
    mx: i32,
    my: i32,
    prev_left: bool,
    toast: String,
    toast_until: u64,
}

static STATE: Mutex<Option<ByteBeatState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

impl ByteBeatState {
    #[inline]
    fn next_rand(&mut self) -> u32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        self.rng
    }

    fn select_preset(&mut self, idx: usize) {
        let (_, rate, expr) = PRESETS[idx % PRESETS.len()];
        self.preset_idx = Some(idx % PRESETS.len());
        self.formula = expr.to_string();
        self.rate_idx = RATES.iter().position(|&r| r == rate).unwrap_or(0);
        self.recompile();
        self.t = 0;
        self.phase_accum = 0;
    }

    fn recompile(&mut self) {
        match compile_expr(&self.formula) {
            Ok(ops) => {
                self.ops = ops;
                self.parse_err = None;
            }
            Err(e) => {
                self.parse_err = Some(e);
            }
        }
    }

    fn paste_clipboard(&mut self, now: u64) {
        let clip = interrupts::clipboard_get();
        let clean: String = clip
            .chars()
            .filter(|c| c.is_ascii() && !c.is_ascii_control())
            .take(512)
            .collect();
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            self.toast = String::from("Clipboard is empty");
        } else {
            self.formula = trimmed.to_string();
            self.preset_idx = None;
            self.recompile();
            self.t = 0;
            self.phase_accum = 0;
            self.toast = if self.parse_err.is_none() {
                format!("Pasted formula ({} chars)", self.formula.len())
            } else {
                format!("Pasted (syntax: {})", self.parse_err.unwrap_or("err"))
            };
        }
        self.toast_until = now + interrupts::TIMER_HZ * 2;
    }

    fn copy_clipboard(&mut self, now: u64) {
        interrupts::clipboard_set(&self.formula);
        self.toast = format!("Copied formula ({} chars) to clipboard", self.formula.len());
        self.toast_until = now + interrupts::TIMER_HZ * 2;
    }

    /// Update the 320x180 persistent GDI Raster Chaos canvas reacting live to bass, mid & peak!
    fn step_gdi_chaos(&mut self) {
        let bass = self.bass_level;
        let peak = self.peak_level;
        let mid = self.mid_level;
        let frame = self.frame;

        // 1. Feedback StretchBlt Tunnel (zoom speed scales directly with bass!)
        let zoom = 1usize + ((bass as usize) / 48).min(6);
        let shift_x = if bass > 155 {
            ((self.next_rand() % 9) as isize) - 4
        } else {
            0
        };
        let src = &self.gdi_buf;
        let dst = &mut self.gdi_tmp;
        let sw = GDI_W - zoom * 2;
        let sh = GDI_H - zoom * 2;
        for y in 0..GDI_H {
            let sy = zoom + (y * sh) / GDI_H;
            let srow = sy * GDI_W;
            let drow = y * GDI_W;
            let glitch = if bass > 165 && ((y + frame as usize) & 15) < 3 {
                shift_x
            } else {
                0
            };
            for x in 0..GDI_W {
                let sx = ((zoom + (x * sw) / GDI_W) as isize + glitch).clamp(0, (GDI_W - 1) as isize) as usize;
                let px = src[srow + sx];
                // Subtle decay so trails stay vibrant without washing out to white
                let r = ((px >> 16) & 0xFF).saturating_sub(4);
                let g = ((px >> 8) & 0xFF).saturating_sub(4);
                let b = (px & 0xFF).saturating_sub(3);
                dst[drow + x] = (r << 16) | (g << 8) | b;
            }
        }
        core::mem::swap(&mut self.gdi_buf, &mut self.gdi_tmp);

        // 2. Audio-reactive GDI PatBlt XOR / INVERT bars proportional to peak & mid
        let n_bars = 1 + ((peak as usize) / 45).min(5);
        for _ in 0..n_bars {
            let r1 = self.next_rand() as usize;
            let r2 = self.next_rand() as usize;
            let bw = 12 + (r1 % (24 + (bass as usize / 2).max(1)));
            let bh = 6 + ((r1 >> 8) % (18 + (mid as usize / 3).max(1)));
            let bx = r2 % GDI_W.saturating_sub(bw).max(1);
            let by = (r2 >> 10) % GDI_H.saturating_sub(bh).max(1);
            let (cr, cg, cb) = bytebeat_color(((r1 ^ (frame as usize * 7) ^ (bass as usize)) & 0xFF) as u8);
            let col = ((cr as u32) << 16) | ((cg as u32) << 8) | (cb as u32);
            let invert = bass > 175 && (r1 & 3) == 0;
            for py in by..(by + bh).min(GDI_H) {
                let row = py * GDI_W;
                for px in bx..(bx + bw).min(GDI_W) {
                    let cur = self.gdi_buf[row + px];
                    self.gdi_buf[row + px] = if invert {
                        (!cur) & 0x00FF_FFFF
                    } else {
                        (cur ^ col) & 0x00FF_FFFF
                    };
                }
            }
        }

        // 3. Bass-pulsing concentric GDI XOR ring in center!
        let radius = (14 + (bass as i32) * 58 / 255).clamp(10, 82);
        let cx = (GDI_W / 2) as i32;
        let cy = (GDI_H / 2) as i32;
        let ring_col: u32 = if bass > 150 { 0xFF40B0 } else { 0x40E8FF };
        let mut x = radius;
        let mut y = 0i32;
        let mut err = 1 - x;
        while x >= y {
            let pts = [
                (cx + x, cy + y), (cx + y, cy + x), (cx - y, cy + x), (cx - x, cy + y),
                (cx - x, cy - y), (cx - y, cy - x), (cx + y, cy - x), (cx + x, cy - y),
            ];
            for (px, py) in pts {
                if px >= 0 && py >= 0 && px < GDI_W as i32 && py < GDI_H as i32 {
                    let idx = (py as usize) * GDI_W + (px as usize);
                    self.gdi_buf[idx] ^= ring_col;
                }
            }
            y += 1;
            if err < 0 {
                err += 2 * y + 1;
            } else {
                x -= 1;
                err += 2 * (y - x) + 1;
            }
        }

        // 4. Live waveform ribbon stamped across center with OR ROP
        for i in 0..256usize {
            let px = (i * GDI_W) / 256;
            let wy = ((GDI_H as i32) / 2 + ((self.wave[i] as i32 - 128) * 65) / 128)
                .clamp(1, (GDI_H - 2) as i32) as usize;
            self.gdi_buf[wy * GDI_W + px] |= 0x7DCFFF;
            self.gdi_buf[(wy + 1) * GDI_W + px] |= 0xBB9AF7;
        }
    }
}

pub fn start(arg: &str) {
    let custom = arg.trim().trim_matches('"');
    let now = interrupts::ticks();
    let (mx, my, _) = mouse::state_hd();

    let mut st = ByteBeatState {
        preset_idx: Some(0),
        formula: String::from(PRESETS[0].2),
        ops: Vec::new(),
        parse_err: None,
        editing: false,
        rate_idx: 0,
        viz_mode: 0,
        signed_mode: false,
        paused: false,
        t: 0,
        phase_accum: 0,
        last_tick: now,
        frame: 0,
        rng: 0x1337_BEEF ^ (now as u32),
        bass_level: 0,
        peak_level: 0,
        mid_level: 0,
        lp_state: 0,
        bands: [0; 32],
        band_peaks: [0; 32],
        matrix: vec![0u8; 256 * 128],
        matrix_col: 0,
        wave: [128u8; 256],
        gdi_buf: vec![0x0010_121Cu32; GDI_W * GDI_H],
        gdi_tmp: vec![0u32; GDI_W * GDI_H],
        split_v: Splitter::new(SplitAxis::Vertical, 200, 120, 420),
        split_h: Splitter::new(SplitAxis::Horizontal, 560, 250, 780),
        mx,
        my,
        prev_left: false,
        toast: String::new(),
        toast_until: 0,
    };

    if !custom.is_empty() {
        st.preset_idx = None;
        st.formula = custom.to_string();
        st.recompile();
    } else {
        st.select_preset(0);
    }

    ac97::start_live_stream("ArnsByteBeat");
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    render();
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let now = interrupts::ticks();
    let ctrl = interrupts::ctrl_held();
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    // Global Ctrl+V (Paste) and Ctrl+C (Copy) work both in normal & edit mode!
    if ctrl {
        match key {
            DecodedKey::Unicode('\x16') | DecodedKey::Unicode('v') | DecodedKey::Unicode('V') => {
                st.paste_clipboard(now);
                return;
            }
            DecodedKey::Unicode('\x03') | DecodedKey::Unicode('c') | DecodedKey::Unicode('C') => {
                st.copy_clipboard(now);
                return;
            }
            _ => {}
        }
    }

    if st.editing {
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('\n') => {
                st.editing = false;
            }
            DecodedKey::Unicode('\x08') => {
                st.formula.pop();
                st.preset_idx = None;
                st.recompile();
            }
            DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                if st.formula.len() < 512 {
                    st.formula.push(c);
                    st.preset_idx = None;
                    st.recompile();
                }
            }
            _ => {}
        }
        return;
    }

    match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') => {
            *guard = None;
            drop(guard);
            ac97::stop();
            ACTIVE.store(false, Ordering::Relaxed);
            vga_buffer::clear_screen();
        }
        DecodedKey::Unicode(' ') => st.paused = !st.paused,
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            st.t = 0;
            st.phase_accum = 0;
        }
        DecodedKey::Unicode('e') | DecodedKey::Unicode('E') => st.editing = true,
        DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => st.signed_mode = !st.signed_mode,
        DecodedKey::Unicode('v') | DecodedKey::Unicode('V') => {
            st.viz_mode = (st.viz_mode + 1) % VIZ_NAMES.len();
            st.toast = format!("Visualizer: {}", VIZ_NAMES[st.viz_mode]);
            st.toast_until = now + interrupts::TIMER_HZ * 2;
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
            st.rate_idx = (st.rate_idx + 1).min(RATES.len() - 1);
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            st.rate_idx = st.rate_idx.saturating_sub(1);
        }
        DecodedKey::Unicode('1') => st.select_preset(0),
        DecodedKey::Unicode('2') => st.select_preset(1),
        DecodedKey::Unicode('3') => st.select_preset(2),
        DecodedKey::Unicode('4') => st.select_preset(3),
        DecodedKey::Unicode('5') => st.select_preset(4),
        DecodedKey::Unicode('6') => st.select_preset(5),
        DecodedKey::Unicode('7') => st.select_preset(6),
        DecodedKey::Unicode('8') => st.select_preset(7),
        DecodedKey::Unicode('9') => st.select_preset(8),
        DecodedKey::Unicode('0') => st.select_preset(9),
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let now = interrupts::ticks();
    let (mx, my, buttons) = mouse::state_hd();
    let left = (buttons & 1) != 0;
    let (fb_w, fb_h) = fb::dimensions();

    let mut need_render = false;
    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        let dbl = interrupts::TIMER_HZ / 3;
        let (v_vis, _) = st.split_v.update(mx, my, left, st.prev_left, 0, fb_w, TOP_H, fb_h.saturating_sub(BOT_H), now, dbl);
        let left_w = st.split_v.pos(0, fb_w).clamp(150, fb_w.saturating_sub(340).max(150));
        let cx = left_w + 10;
        let cw = fb_w.saturating_sub(left_w + 18);
        let vy = TOP_H + 106;
        let rem_h = fb_h.saturating_sub(vy + BOT_H + 8);
        let h_vis = if st.viz_mode == 0 {
            st.split_h.update(mx, my, left, st.prev_left, vy, rem_h, cx, cx + cw, now, dbl).0
        } else {
            false
        };
        if v_vis || h_vis {
            need_render = true;
        }

        if mx != st.mx || my != st.my {
            st.mx = mx;
            st.my = my;
            need_render = true;
        }
        if left && !st.prev_left && !st.split_v.is_captured() && !st.split_h.is_captured() {
            let ux = mx.max(0) as usize;
            let uy = my.max(0) as usize;
            // Left panel preset clicks
            if ux >= 10 && ux < left_w.saturating_sub(10) && uy >= TOP_H + 34 && uy < TOP_H + 34 + PRESETS.len() * 26 {
                let idx = (uy - (TOP_H + 34)) / 26;
                if idx < PRESETS.len() {
                    st.select_preset(idx);
                    st.editing = false;
                    need_render = true;
                }
            }
            // Formula bar + [Copy] / [Paste] buttons (y: TOP_H+10..+38)
            let paste_x = cx + cw.saturating_sub(58);
            let copy_x = paste_x.saturating_sub(60);
            if uy >= TOP_H + 10 && uy < TOP_H + 38 {
                if ux >= paste_x && ux < cx + cw {
                    st.paste_clipboard(now);
                    need_render = true;
                } else if ux >= copy_x && ux < paste_x - 4 {
                    st.copy_clipboard(now);
                    need_render = true;
                } else if ux >= cx && ux < copy_x - 4 {
                    st.editing = true;
                    need_render = true;
                }
            }
            // Row 1: Sample Rate + Pause + Reset (y: TOP_H + 46 .. + 68)
            if uy >= TOP_H + 46 && uy < TOP_H + 68 && ux >= cx {
                let rel = ux - cx;
                let idx = rel / 74;
                if idx < RATES.len() {
                    st.rate_idx = idx;
                    need_render = true;
                } else {
                    let bx = cx + RATES.len() * 74 + 8;
                    if ux >= bx && ux < bx + 72 {
                        st.paused = !st.paused;
                        need_render = true;
                    } else if ux >= bx + 76 && ux < bx + 148 {
                        st.t = 0;
                        st.phase_accum = 0;
                        need_render = true;
                    }
                }
            }
            // Row 2: Visualizer Mode Tabs (y: TOP_H + 74 .. + 96)
            if uy >= TOP_H + 74 && uy < TOP_H + 96 && ux >= cx {
                let idx = (ux - cx) / 104;
                if idx < VIZ_NAMES.len() {
                    st.viz_mode = idx;
                    need_render = true;
                }
            }
        }
        st.prev_left = left;

        // Synthesize 48 kHz stereo PCM for elapsed ticks (60 Hz -> 800 frames/tick)
        if !st.paused && !st.ops.is_empty() && now != st.last_tick {
            let dt = now.wrapping_sub(st.last_tick).min(3);
            st.last_tick = now;
            st.frame = st.frame.wrapping_add(1);
            let out_frames = (dt as usize) * 800;
            let rate = RATES[st.rate_idx] as u64;
            let mut pcm = Vec::with_capacity(out_frames * 2);
            let mut last_b = eval_ops(&st.ops, st.t as i64);

            let mut bass_sum: u64 = 0;
            let mut peak_sum: u64 = 0;
            let mut mid_sum: u64 = 0;
            let mut prev_centered: i32 = 0;

            for i in 0..out_frames {
                st.phase_accum += rate;
                while st.phase_accum >= 48_000 {
                    st.phase_accum -= 48_000;
                    st.t = st.t.wrapping_add(1);
                    last_b = eval_ops(&st.ops, st.t as i64);
                }
                let centered = if st.signed_mode {
                    (last_b as i8) as i32
                } else {
                    last_b as i32 - 128
                };
                // 1-pole low-pass filter for real-time Bass detection!
                st.lp_state += (centered * 16 - st.lp_state) >> 5;
                let lp_abs = (st.lp_state / 16).abs() as u64;
                let hp_abs = (centered - prev_centered).abs() as u64;
                prev_centered = centered;

                bass_sum += lp_abs;
                peak_sum += centered.abs() as u64;
                mid_sum += hp_abs;

                let s = (centered * 140) as i16;
                pcm.push(s);
                pcm.push(s);
                if i < 256 {
                    st.wave[i] = last_b;
                }
            }

            let n = out_frames.max(1) as u64;
            let cur_bass = ((bass_sum * 3) / n).min(255) as u32;
            let cur_peak = ((peak_sum * 3) / n).min(255) as u32;
            let cur_mid = ((mid_sum * 2) / n).min(255) as u32;
            st.bass_level = (st.bass_level * 2 + cur_bass * 3) / 5;
            st.peak_level = (st.peak_level * 2 + cur_peak * 3) / 5;
            st.mid_level = (st.mid_level * 2 + cur_mid * 3) / 5;

            // Update 32 spectrum energy bands + peak-hold caps
            for b in 0..32usize {
                let mut acc = 0u32;
                let stride = (b + 1).min(16);
                for k in 0..8usize {
                    let i0 = (b * 8 + k) & 255;
                    let i1 = (i0 + stride) & 255;
                    let d = (st.wave[i0] as i32 - st.wave[i1] as i32).abs() as u32;
                    let a = (st.wave[i0] as i32 - 128).abs() as u32;
                    acc += if b < 8 { (a * 2 + st.bass_level) / 2 } else { (a + d) / 2 };
                }
                let val = ((acc / 8) * 2).min(255) as u8;
                st.bands[b] = ((st.bands[b] as u16 * 2 + val as u16 * 3) / 5) as u8;
                if st.bands[b] >= st.band_peaks[b] {
                    st.band_peaks[b] = st.bands[b];
                } else {
                    st.band_peaks[b] = st.band_peaks[b].saturating_sub(3);
                }
            }

            // Update scrolling 2D fractal matrix column
            let col = st.matrix_col;
            let base_t = st.t.saturating_sub(128);
            for y in 0..128usize {
                st.matrix[y * 256 + col] = eval_ops(&st.ops, (base_t + y as u64) as i64);
            }
            st.matrix_col = (st.matrix_col + 1) & 255;

            if st.viz_mode == 1 {
                st.step_gdi_chaos();
            }

            ac97::push_live_pcm_48k(&pcm);
            need_render = true;
        }
    }

    ac97::poll();

    if need_render {
        render();
    }
}

#[inline]
fn bytebeat_color(v: u8) -> (u8, u8, u8) {
    let r = if v > 160 { ((v - 160) as u16 * 255 / 95) as u8 } else { v / 4 };
    let g = if v < 128 { (v as u16 * 190 / 128) as u8 } else { ((255 - v) as u16 * 220 / 127) as u8 };
    let b = (40u16 + (v as u16 * 215 / 255)) as u8;
    (r, g, b)
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };
    let now = interrupts::ticks();

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let theme = &crate::ui::TOKYO_NIGHT;

        f.fill_rect(0, 0, fb_w, fb_h, theme.bg.0, theme.bg.1, theme.bg.2);

        // Top bar
        let name = st.preset_idx.map(|i| PRESETS[i].0).unwrap_or("Custom Formula");
        let left_hdr = format!(
            "ArnsByteBeat 2.0 | {} | {} Hz | Viz: {}",
            name,
            RATES[st.rate_idx],
            VIZ_NAMES[st.viz_mode]
        );
        let right_hdr = if st.paused {
            format!("PAUSED | t={}", st.t)
        } else {
            format!("BASS:{:3}% | t={} | Vol:{}%", (st.bass_level * 100) / 255, st.t, ac97::volume())
        };
        crate::ui::draw_top_bar(f, TOP_H, &left_hdr, Some(&right_hdr), theme);

        let body_h = fb_h.saturating_sub(TOP_H + BOT_H);
        let left_w = st.split_v.pos(0, fb_w).clamp(150, fb_w.saturating_sub(340).max(150));

        // Left Panel: 10 Presets + Live Bass/Peak/Mid Meters
        let lph = body_h.saturating_sub(8);
        crate::ui::draw_panel(f, 4, TOP_H + 4, left_w.saturating_sub(8), lph, 22, false, theme);
        f.draw_str_8x8(14, TOP_H + 11, "PRESETS (1-0)", theme.accent.0, theme.accent.1, theme.accent.2, 1);

        let max_c = left_w.saturating_sub(28) / 8;
        for (i, (pname, _, _)) in PRESETS.iter().enumerate() {
            let py = TOP_H + 34 + i * 26;
            if py + 22 > TOP_H + lph.saturating_sub(92) {
                break;
            }
            let active = st.preset_idx == Some(i);
            let hov = st.mx >= 10 && st.mx < (left_w.saturating_sub(10)) as i32 && st.my >= py as i32 && st.my < (py + 22) as i32;
            let bg = if active { theme.selection } else if hov { theme.header } else { theme.bg };
            f.fill_rect(10, py, left_w.saturating_sub(20), 22, bg.0, bg.1, bg.2);
            let bc = if active { theme.border_focus } else { theme.border };
            f.draw_rect_outline(10, py, left_w.saturating_sub(20), 22, bc.0, bc.1, bc.2);
            let tc = if active { (255, 255, 255) } else { theme.text };
            f.draw_str_8x8(16, py + 7, crate::ui::trunc_str(pname, max_c), tc.0, tc.1, tc.2, 1);
        }

        // Live Bass / Peak / Mid Audio Meters at bottom of Left Panel
        let my0 = TOP_H + lph.saturating_sub(82);
        let mw = left_w.saturating_sub(24);
        if mw > 60 {
            let meters = [
                ("BASS", (st.bass_level * 100 / 255) as usize, (247, 118, 142)),
                ("PEAK", (st.peak_level * 100 / 255) as usize, (125, 207, 255)),
                ("HIGH", (st.mid_level * 100 / 255) as usize, (187, 154, 247)),
            ];
            for (idx, (lbl, pct, col)) in meters.iter().enumerate() {
                let y = my0 + idx * 24;
                f.draw_str_8x8(12, y + 2, lbl, col.0, col.1, col.2, 1);
                crate::ui::draw_progress_bar(f, 52, y + 2, mw.saturating_sub(42), 10, *pct, *col, theme);
            }
        }

        // Vertical Draggable Splitter
        st.split_v.draw(f, 0, fb_w, TOP_H + 4, fb_h.saturating_sub(BOT_H + 4));

        // Right Main Stage
        let cx = left_w + 10;
        let cw = fb_w.saturating_sub(left_w + 18);

        // 1. Live Formula Bar + [Copy] + [Paste]
        let fy = TOP_H + 10;
        let paste_x = cx + cw.saturating_sub(58);
        let copy_x = paste_x.saturating_sub(60);
        let form_w = copy_x.saturating_sub(cx + 6);
        let fb_col = if st.editing { theme.border_focus } else if st.parse_err.is_some() { theme.err } else { theme.border };
        f.fill_rect(cx, fy, form_w, 28, 12, 14, 24);
        f.draw_rect_outline(cx, fy, form_w, 28, fb_col.0, fb_col.1, fb_col.2);
        let badge = if let Some(err) = st.parse_err {
            err
        } else if st.editing {
            "EDIT"
        } else {
            "OK"
        };
        let bcol = if st.parse_err.is_some() { theme.err } else if st.editing { theme.warn } else { theme.success };
        let b_x = cx + form_w.saturating_sub(badge.len() * 8 + 8);
        f.draw_str_8x8(b_x, fy + 10, badge, bcol.0, bcol.1, bcol.2, 1);
        let max_f = b_x.saturating_sub(cx + 58) / 8;
        let f_disp = if st.editing { format!("{}_", st.formula) } else { st.formula.clone() };
        f.draw_str_8x8(cx + 8, fy + 10, "f(t)=", theme.accent.0, theme.accent.1, theme.accent.2, 1);
        f.draw_str_8x8(cx + 50, fy + 10, crate::ui::trunc_str(&f_disp, max_f), 240, 245, 255, 1);

        let h_copy = st.mx >= copy_x as i32 && st.mx < (copy_x + 56) as i32 && st.my >= fy as i32 && st.my < (fy + 28) as i32;
        let h_paste = st.mx >= paste_x as i32 && st.mx < (paste_x + 58) as i32 && st.my >= fy as i32 && st.my < (fy + 28) as i32;
        crate::ui::Button::new(copy_x, fy, 56, 28).draw(f, "Copy", h_copy, theme.header, theme);
        crate::ui::Button::new(paste_x, fy, 58, 28).draw(f, "Paste", h_paste, (38, 78, 138), theme);

        // 2. Row 1: Sample Rate + Transport
        let ry = TOP_H + 46;
        for (i, &r) in RATES.iter().enumerate() {
            let bx = cx + i * 74;
            if bx + 68 > cx + cw {
                break;
            }
            let lbl = format!("{}Hz", r);
            let hov = st.mx >= bx as i32 && st.mx < (bx + 68) as i32 && st.my >= ry as i32 && st.my < (ry + 22) as i32;
            let bg = if i == st.rate_idx { (38, 78, 138) } else { theme.header };
            crate::ui::Button::new(bx, ry, 68, 22).draw(f, &lbl, hov, bg, theme);
        }
        let tbx = cx + RATES.len() * 74 + 8;
        if tbx + 148 <= cx + cw {
            let h1 = st.mx >= tbx as i32 && st.mx < (tbx + 72) as i32 && st.my >= ry as i32 && st.my < (ry + 22) as i32;
            let h2 = st.mx >= (tbx + 76) as i32 && st.mx < (tbx + 148) as i32 && st.my >= ry as i32 && st.my < (ry + 22) as i32;
            crate::ui::Button::new(tbx, ry, 72, 22).draw(
                f,
                if st.paused { "Resume" } else { "Pause" },
                h1,
                if st.paused { (96, 40, 52) } else { theme.header },
                theme,
            );
            crate::ui::Button::new(tbx + 76, ry, 72, 22).draw(f, "Reset", h2, theme.header, theme);
        }

        // 3. Row 2: Visualizer Mode Tabs
        let ty = TOP_H + 74;
        for (i, &vname) in VIZ_NAMES.iter().enumerate() {
            let bx = cx + i * 104;
            if bx + 98 > cx + cw {
                break;
            }
            let hov = st.mx >= bx as i32 && st.mx < (bx + 98) as i32 && st.my >= ty as i32 && st.my < (ty + 22) as i32;
            let bg = if i == st.viz_mode { (72, 46, 132) } else { theme.panel };
            crate::ui::Button::new(bx, ty, 98, 22).draw(f, vname, hov, bg, theme);
        }

        // 4. Active Visualizer Stage
        let vy = TOP_H + 106;
        let rem_h = fb_h.saturating_sub(vy + BOT_H + 8);
        if cw > 32 && rem_h > 48 {
            match st.viz_mode {
                0 => {
                    // DUAL: Fractal Bit-Matrix + Draggable Horizontal Splitter + Oscilloscope
                    let split_y = st.split_h.pos(vy, rem_h);
                    let mat_h = split_y.saturating_sub(vy + 4);
                    let scope_y = split_y + 4;
                    let scope_h = (vy + rem_h).saturating_sub(scope_y);

                    if mat_h > 24 {
                        f.draw_rect_outline(cx, vy, cw, mat_h, theme.border.0, theme.border.1, theme.border.2);
                        let iw = cw - 2;
                        let ih = mat_h - 2;
                        for py in 0..ih {
                            let my = (py * 128) / ih;
                            let row = my * 256;
                            for px in 0..iw {
                                let mx_col = (st.matrix_col + (px * 256) / iw) & 255;
                                let (r, g, b) = bytebeat_color(st.matrix[row + mx_col]);
                                f.put_pixel(cx + 1 + px, vy + 1 + py, r, g, b);
                            }
                        }
                        f.draw_str_8x8(cx + 10, vy + 8, "FRACTAL BIT-MATRIX", 255, 255, 255, 1);
                    }

                    st.split_h.draw(f, vy, rem_h, cx, cx + cw);

                    if scope_h > 24 {
                        f.fill_rect(cx, scope_y, cw, scope_h, 10, 12, 20);
                        f.draw_rect_outline(cx, scope_y, cw, scope_h, theme.border.0, theme.border.1, theme.border.2);
                        let mid = (scope_y + scope_h / 2) as i32;
                        f.fill_rect(cx + 1, mid as usize, cw - 2, 1, 30, 36, 56);
                        let mut prev_x = cx as i32 + 2;
                        let mut prev_y = mid;
                        for i in 0..256 {
                            let sx = cx as i32 + 2 + ((i * (cw - 4)) / 255) as i32;
                            let v = st.wave[i] as i32 - 128;
                            let sy = (mid - (v * ((scope_h as i32) / 2 - 6)) / 128)
                                .clamp(scope_y as i32 + 2, (scope_y + scope_h - 3) as i32);
                            if i > 0 {
                                crate::ui::gdi::draw_line(f, prev_x, prev_y, sx, sy, (125, 207, 255));
                            }
                            prev_x = sx;
                            prev_y = sy;
                        }
                        f.draw_str_8x8(cx + 10, scope_y + 8, "WAVEFORM OSCILLOSCOPE", theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
                    }
                }
                1 => {
                    // AUDIO-REACTIVE GDI RASTER CHAOS (XOR/INVERT/StretchBlt reacting to Bass!)
                    f.draw_rect_outline(cx, vy, cw, rem_h, theme.border_focus.0, theme.border_focus.1, theme.border_focus.2);
                    let iw = cw - 2;
                    let ih = rem_h - 2;
                    for py in 0..ih {
                        let sy = (py * GDI_H) / ih;
                        let row = sy * GDI_W;
                        for px in 0..iw {
                            let sx = (px * GDI_W) / iw;
                            let p = st.gdi_buf[row + sx];
                            f.put_pixel(cx + 1 + px, vy + 1 + py, ((p >> 16) & 0xFF) as u8, ((p >> 8) & 0xFF) as u8, (p & 0xFF) as u8);
                        }
                    }
                    f.draw_str_8x8(cx + 10, vy + 8, "GDI BASS CHAOS (AUDIO-REACTIVE XOR/STRETCHBLT)", 255, 255, 255, 1);
                }
                2 => {
                    // 32-BAND NEON SPECTRUM + PEAK-HOLD CAPS
                    f.fill_rect(cx, vy, cw, rem_h, 10, 12, 20);
                    f.draw_rect_outline(cx, vy, cw, rem_h, theme.border.0, theme.border.1, theme.border.2);
                    let pad = 12usize;
                    let inner_w = cw.saturating_sub(pad * 2);
                    let inner_h = rem_h.saturating_sub(36);
                    let bar_step = (inner_w / 32).max(4);
                    let bar_w = bar_step.saturating_sub(3).max(2);
                    let base_y = vy + rem_h - 12;
                    for b in 0..32usize {
                        let bx = cx + pad + b * bar_step;
                        let bh = ((st.bands[b] as usize) * inner_h) / 255;
                        let ph = ((st.band_peaks[b] as usize) * inner_h) / 255;
                        let col = if b < 8 {
                            (247, 118, 142) // Bass pink/red
                        } else if b < 18 {
                            (125, 207, 255) // Mid cyan
                        } else {
                            (187, 154, 247) // High purple
                        };
                        if bh > 0 {
                            f.fill_rect(bx, base_y - bh, bar_w, bh, col.0, col.1, col.2);
                        }
                        if ph > 2 {
                            f.fill_rect(bx, base_y - ph, bar_w, 2, 255, 255, 255);
                        }
                    }
                    f.draw_str_8x8(cx + 10, vy + 8, "32-BAND NEON SPECTRUM (BASS / MID / HIGH)", theme.accent.0, theme.accent.1, theme.accent.2, 1);
                }
                _ => {
                    // LISSAJOUS X-Y CRT PHASE SCOPE
                    f.fill_rect(cx, vy, cw, rem_h, 8, 10, 18);
                    f.draw_rect_outline(cx, vy, cw, rem_h, theme.border.0, theme.border.1, theme.border.2);
                    let mcx = (cx + cw / 2) as i32;
                    let mcy = (vy + rem_h / 2) as i32;
                    let rad_x = (cw as i32 / 2 - 16).max(20);
                    let rad_y = (rem_h as i32 / 2 - 16).max(20);
                    f.fill_rect(cx + 1, mcy as usize, cw - 2, 1, 24, 30, 48);
                    f.fill_rect(mcx as usize, vy + 1, 1, rem_h - 2, 24, 30, 48);
                    let col = if st.bass_level > 155 { (247, 118, 142) } else { (125, 207, 255) };
                    let mut px0 = mcx;
                    let mut py0 = mcy;
                    for i in 0..240usize {
                        let x = mcx + ((st.wave[i] as i32 - 128) * rad_x) / 128;
                        let y = mcy - ((st.wave[(i + 16) & 255] as i32 - 128) * rad_y) / 128;
                        if i > 0 {
                            crate::ui::gdi::draw_line(f, px0, py0, x, y, col);
                        }
                        px0 = x;
                        py0 = y;
                    }
                    f.draw_str_8x8(cx + 10, vy + 8, "LISSAJOUS X-Y PHASE SCOPE", theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
                }
            }
        }

        // Bottom Status Bar + Unified Cursor
        let hints = if now < st.toast_until && !st.toast.is_empty() {
            st.toast.as_str()
        } else {
            "1-0:Presets  V:Visualizer  Ctrl+V/C:Paste/Copy  E:Edit  Space:Pause  R:Reset  +/-:Rate  Drag Splitters  Esc:Quit"
        };
        crate::ui::draw_status_bar(f, BOT_H, hints, theme);
        crate::ui::draw_cursor(f, st.mx, st.my);
    });
}
