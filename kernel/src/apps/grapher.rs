use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const SCALE: i64 = 1 << 16; // Q47.16 fixed-point (1.0 = 65536)
const TWO_PI: i64 = 411_775;
const HALF_PI: i64 = 102_944;
const MAX_EXPR: usize = 64;

const PRESETS: [&str; 6] = [
    "x^2",
    "sin(x)*2",
    "4*x/3 + 4",
    "1/x",
    "0.2*x^3 - x",
    "sqrt(abs(x))*2 - 2",
];

// Palette indices (legacy)
#[allow(dead_code)]
const COL_BG: u8 = 0;
#[allow(dead_code)]
const COL_GRID: u8 = 1;
#[allow(dead_code)]
const COL_AXIS: u8 = 2;
#[allow(dead_code)]
const COL_CURVE: u8 = 3;
#[allow(dead_code)]
const COL_HUD_BG: u8 = 4;
#[allow(dead_code)]
const COL_TEXT: u8 = 5;
#[allow(dead_code)]
const COL_ACCENT: u8 = 6;
#[allow(dead_code)]
const COL_DIM: u8 = 7;

const QUARTER_SIN: [u8; 65] = [
    0, 3, 6, 9, 12, 16, 19, 22,
    25, 28, 31, 34, 37, 40, 43, 46,
    49, 51, 54, 57, 60, 63, 65, 68,
    71, 73, 76, 78, 81, 83, 85, 88,
    90, 92, 94, 96, 98, 100, 102, 104,
    106, 107, 109, 111, 112, 113, 115, 116,
    117, 118, 120, 121, 122, 122, 123, 124,
    125, 125, 126, 126, 126, 127, 127, 127,
    127,
];

// --- Tiny 3x5 pixel font for axis labels & compact bottom HUD ---
#[allow(dead_code)]
fn mini_glyph(c: u8) -> [u8; 5] {
    match c.to_ascii_uppercase() {
        b'0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        b'1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        b'2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        b'3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        b'4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        b'5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        b'6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        b'7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        b'8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        b'9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        b'-' => [0b000, 0b000, 0b111, 0b000, 0b000],
        b'+' => [0b000, 0b010, 0b111, 0b010, 0b000],
        b'.' => [0b000, 0b000, 0b000, 0b000, 0b010],
        b',' => [0b000, 0b000, 0b000, 0b010, 0b100],
        b':' => [0b000, 0b010, 0b000, 0b010, 0b000],
        b'=' => [0b000, 0b111, 0b000, 0b111, 0b000],
        b'/' => [0b001, 0b001, 0b010, 0b100, 0b100],
        b'(' => [0b010, 0b100, 0b100, 0b100, 0b010],
        b')' => [0b010, 0b001, 0b001, 0b001, 0b010],
        b'[' => [0b110, 0b100, 0b100, 0b100, 0b110],
        b']' => [0b011, 0b001, 0b001, 0b001, 0b011],
        b'A' => [0b010, 0b101, 0b111, 0b101, 0b101],
        b'B' => [0b110, 0b101, 0b110, 0b101, 0b110],
        b'C' => [0b111, 0b100, 0b100, 0b100, 0b111],
        b'D' => [0b110, 0b101, 0b101, 0b101, 0b110],
        b'E' => [0b111, 0b100, 0b110, 0b100, 0b111],
        b'F' => [0b111, 0b100, 0b110, 0b100, 0b100],
        b'G' => [0b111, 0b100, 0b101, 0b101, 0b111],
        b'H' => [0b101, 0b101, 0b111, 0b101, 0b101],
        b'I' => [0b111, 0b010, 0b010, 0b010, 0b111],
        b'K' => [0b101, 0b101, 0b110, 0b101, 0b101],
        b'L' => [0b100, 0b100, 0b100, 0b100, 0b111],
        b'M' => [0b101, 0b111, 0b101, 0b101, 0b101],
        b'N' => [0b111, 0b101, 0b101, 0b101, 0b101],
        b'O' => [0b111, 0b101, 0b101, 0b101, 0b111],
        b'P' => [0b111, 0b101, 0b111, 0b100, 0b100],
        b'Q' => [0b111, 0b101, 0b101, 0b111, 0b001],
        b'R' => [0b110, 0b101, 0b110, 0b101, 0b101],
        b'S' => [0b111, 0b100, 0b111, 0b001, 0b111],
        b'T' => [0b111, 0b010, 0b010, 0b010, 0b010],
        b'U' => [0b101, 0b101, 0b101, 0b101, 0b111],
        b'V' => [0b101, 0b101, 0b101, 0b101, 0b010],
        b'W' => [0b101, 0b101, 0b101, 0b111, 0b101],
        b'X' => [0b101, 0b101, 0b010, 0b101, 0b101],
        b'Y' => [0b101, 0b101, 0b010, 0b010, 0b010],
        b'Z' => [0b111, 0b001, 0b010, 0b100, 0b111],
        _ => [0; 5],
    }
}



struct StrBuf {
    buf: [u8; 96],
    len: usize,
}

impl StrBuf {
    fn new() -> Self {
        Self { buf: [0; 96], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for StrBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

fn write_fp(out: &mut StrBuf, val: i64) {
    if val < 0 {
        let _ = out.write_str("-");
    }
    let abs = val.unsigned_abs();
    let int_part = abs >> 16;
    let frac = ((abs & 0xFFFF) * 100) >> 16;
    let _ = write!(out, "{}.{:02}", int_part, frac);
}

// --- Fixed-point math ---

fn fp_mul(a: i64, b: i64) -> Option<i64> {
    let res = (a as i128 * b as i128) >> 16;
    if res.abs() > (1_000_000i128 << 16) {
        None
    } else {
        Some(res as i64)
    }
}

fn fp_div(a: i64, b: i64) -> Option<i64> {
    if b == 0 {
        return None;
    }
    let res = ((a as i128) << 16) / (b as i128);
    if res.abs() > (1_000_000i128 << 16) {
        None
    } else {
        Some(res as i64)
    }
}

fn fp_sin(x: i64) -> i64 {
    let angle = (((x as i128 * 256) / TWO_PI as i128).rem_euclid(256)) as u8;
    let idx = (angle & 0x3F) as usize;
    let s = match angle >> 6 {
        0 => QUARTER_SIN[idx] as i64,
        1 => QUARTER_SIN[64 - idx] as i64,
        2 => -(QUARTER_SIN[idx] as i64),
        _ => -(QUARTER_SIN[64 - idx] as i64),
    };
    (s * SCALE) / 127
}

fn fp_cos(x: i64) -> i64 {
    fp_sin(x.wrapping_add(HALF_PI))
}

fn fp_sqrt(x: i64) -> Option<i64> {
    if x < 0 {
        return None;
    }
    if x == 0 {
        return Some(0);
    }
    let n = (x as u128) << 16;
    let mut g = 1u128 << ((128 - n.leading_zeros()) / 2 + 1);
    loop {
        let next = (g + n / g) >> 1;
        if next >= g {
            return Some(g as i64);
        }
        g = next;
    }
}

fn fp_pow(base: i64, exp: i64) -> Option<i64> {
    let n = exp / SCALE;
    if !(-10..=10).contains(&n) {
        return None;
    }
    let mut acc = SCALE;
    let count = n.unsigned_abs();
    for _ in 0..count {
        acc = fp_mul(acc, base)?;
    }
    if n < 0 {
        fp_div(SCALE, acc)
    } else {
        Some(acc)
    }
}

// --- Recursive-descent expression evaluator ---

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    x: i64,
}

impl<'a> Parser<'a> {
    fn new(expr: &'a str, x: i64) -> Self {
        Self { src: expr.as_bytes(), pos: 0, x }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src[self.pos] == b' ' {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.get(self.pos).copied()
    }

    fn parse_expr(&mut self) -> Option<i64> {
        let mut val = self.parse_term()?;
        while let Some(c) = self.peek() {
            match c {
                b'+' => {
                    self.pos += 1;
                    val = val.checked_add(self.parse_term()?)?;
                }
                b'-' => {
                    self.pos += 1;
                    val = val.checked_sub(self.parse_term()?)?;
                }
                _ => break,
            }
        }
        Some(val)
    }

    fn parse_term(&mut self) -> Option<i64> {
        let mut val = self.parse_power()?;
        while let Some(c) = self.peek() {
            match c {
                b'*' => {
                    self.pos += 1;
                    val = fp_mul(val, self.parse_power()?)?;
                }
                b'/' => {
                    self.pos += 1;
                    val = fp_div(val, self.parse_power()?)?;
                }
                b'x' | b'X' | b'(' | b'a'..=b'z' | b'A'..=b'Z' => {
                    val = fp_mul(val, self.parse_power()?)?;
                }
                _ => break,
            }
        }
        Some(val)
    }

    fn parse_power(&mut self) -> Option<i64> {
        let base = self.parse_unary()?;
        if self.peek() == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_unary()?;
            fp_pow(base, exp)
        } else {
            Some(base)
        }
    }

    fn parse_unary(&mut self) -> Option<i64> {
        match self.peek()? {
            b'-' => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            b'+' => {
                self.pos += 1;
                self.parse_unary()
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Option<i64> {
        let c = self.peek()?;
        if c == b'(' {
            self.pos += 1;
            let val = self.parse_expr()?;
            if self.peek() == Some(b')') {
                self.pos += 1;
            }
            return Some(val);
        }
        if c.is_ascii_digit() || c == b'.' {
            return self.parse_number();
        }
        if c.is_ascii_alphabetic() {
            let start = self.pos;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_alphabetic() {
                self.pos += 1;
            }
            let ident = core::str::from_utf8(&self.src[start..self.pos]).ok()?;
            return match ident {
                "x" | "X" => Some(self.x),
                "pi" | "PI" => Some(TWO_PI / 2),
                "sin" => Some(fp_sin(self.parse_func_arg()?)),
                "cos" => Some(fp_cos(self.parse_func_arg()?)),
                "abs" => Some(self.parse_func_arg()?.abs()),
                "sqrt" => fp_sqrt(self.parse_func_arg()?),
                _ => None,
            };
        }
        None
    }

    fn parse_func_arg(&mut self) -> Option<i64> {
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let val = self.parse_expr()?;
            if self.peek() == Some(b')') {
                self.pos += 1;
            }
            Some(val)
        } else {
            self.parse_unary()
        }
    }

    fn parse_number(&mut self) -> Option<i64> {
        let mut int_part: i64 = 0;
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
            int_part = int_part
                .checked_mul(10)?
                .checked_add((self.src[self.pos] - b'0') as i64)?;
            self.pos += 1;
        }
        let mut frac_part: i64 = 0;
        if self.pos < self.src.len() && self.src[self.pos] == b'.' {
            self.pos += 1;
            let mut div: i64 = 10;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                let d = (self.src[self.pos] - b'0') as i64;
                if div <= 100_000 {
                    frac_part += (d * SCALE) / div;
                    div *= 10;
                }
                self.pos += 1;
            }
        }
        Some(int_part * SCALE + frac_part)
    }
}

fn eval(expr: &str, x: i64) -> Option<i64> {
    let mut p = Parser::new(expr, x);
    p.parse_expr()
}

pub fn eval_const(expr: &str) -> Option<i64> {
    let mut p = Parser::new(expr, 0);
    let val = p.parse_expr()?;
    if p.peek().is_some() {
        return None; // Caractères invalides à la fin
    }
    Some(val)
}

// --- Grapher state ---

struct GraphState {
    expr: [u8; MAX_EXPR],
    expr_len: usize,
    backup_expr: [u8; MAX_EXPR],
    backup_len: usize,
    editing: bool,
    preset_idx: usize,
    center_x: i64,
    center_y: i64,
    px_per_unit: i64,
    dirty: bool,
}

impl GraphState {
    fn set_expr(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let len = bytes.len().min(MAX_EXPR);
        self.expr[..len].copy_from_slice(&bytes[..len]);
        self.expr_len = len;
        self.dirty = true;
    }

    fn reset_view(&mut self) {
        self.center_x = 0;
        self.center_y = 0;
        self.px_per_unit = 20;
        self.dirty = true;
    }
}

static STATE: Mutex<GraphState> = Mutex::new(GraphState {
    expr: [0; MAX_EXPR],
    expr_len: 0,
    backup_expr: [0; MAX_EXPR],
    backup_len: 0,
    editing: false,
    preset_idx: 0,
    center_x: 0,
    center_y: 0,
    px_per_unit: 20,
    dirty: true,
});

#[allow(dead_code)]
fn load_palette() {}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(expr: &str) {
    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let state = &mut *guard;
        state.reset_view();
        state.px_per_unit = 48; // Nice HD default zoom
        state.editing = false;
        if expr.is_empty() {
            state.preset_idx = 0;
            state.set_expr(PRESETS[0]);
        } else {
            state.set_expr(expr);
        }
    });

    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    ACTIVE.store(false, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    let mut should_stop = false;

    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
let state = &mut *guard;

        if state.editing {
            match key {
                DecodedKey::Unicode('\n') => {
                    state.editing = false;
                    state.dirty = true;
                }
                DecodedKey::Unicode('\x1b') => {
                    // Cancel: restore previous expression
                    let len = state.backup_len;
                    state.expr[..len].copy_from_slice(&state.backup_expr[..len]);
                    state.expr_len = len;
                    state.editing = false;
                    state.dirty = true;
                }
                DecodedKey::Unicode('\x08') => {
                    if state.expr_len > 0 {
                        state.expr_len -= 1;
                        state.dirty = true;
                    }
                }
                DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                    // 33 chars max so it fits cleanly in the 320px top bar
                    if state.expr_len < MAX_EXPR.min(33) {
                        let idx = state.expr_len;
                        state.expr[idx] = c as u8;
                        state.expr_len += 1;
                        state.dirty = true;
                    }
                }
                _ => {}
            }
            return;
        }

        let pan_step = (SCALE * 20) / state.px_per_unit.max(1);

        match key {
            DecodedKey::Unicode('q' | 'Q' | '\x1b') => should_stop = true,
            DecodedKey::Unicode('e' | 'E' | '\n') => {
                let len = state.expr_len;
                state.backup_expr[..len].copy_from_slice(&state.expr[..len]);
                state.backup_len = len;
                state.editing = true;
                state.dirty = true;
            }
            DecodedKey::Unicode('w' | 'W') | DecodedKey::RawKey(KeyCode::ArrowUp) => {
                state.center_y += pan_step;
                state.dirty = true;
            }
            DecodedKey::Unicode('s' | 'S') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
                state.center_y -= pan_step;
                state.dirty = true;
            }
            DecodedKey::Unicode('a' | 'A') | DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                state.center_x -= pan_step;
                state.dirty = true;
            }
            DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::ArrowRight) => {
                state.center_x += pan_step;
                state.dirty = true;
            }
            DecodedKey::Unicode('+' | '=' | 'z' | 'Z') => {
                state.px_per_unit = (state.px_per_unit + 4).min(120);
                state.dirty = true;
            }
            DecodedKey::Unicode('-' | '_' | 'x' | 'X') => {
                state.px_per_unit = (state.px_per_unit - 4).max(4);
                state.dirty = true;
            }
            DecodedKey::Unicode('r' | 'R') => state.reset_view(),
            DecodedKey::Unicode('\t' | ' ') => {
                state.preset_idx = (state.preset_idx + 1) % PRESETS.len();
                let next = PRESETS[state.preset_idx];
                state.set_expr(next);
            }
            _ => {}
        }
    });

    if should_stop {
        stop();
    }
}

fn draw_line_fb(f: &mut Framebuffer, mut x0: isize, mut y0: isize, x1: isize, y1: isize, r: u8, g: u8, b: u8, top: isize, bot: isize) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x0 >= 0 && y0 >= top && y0 < bot {
            f.put_pixel(x0 as usize, y0 as usize, r, g, b);
            if y0 + 1 < bot {
                f.put_pixel(x0 as usize, (y0 + 1) as usize, r, g, b);
            }
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

pub fn update() {
    let (fb_w, fb_h) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut guard = STATE.lock();
        let state = &mut *guard;
        if !state.dirty {
            return;
        }
        state.dirty = false;
        fb::with_fb(|f| render(state, f, fb_w, fb_h));
    });
}

fn render(state: &mut GraphState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let top_h: isize = 28;
    let bot_h: isize = 34;
    let plot_bot: isize = fb_h as isize - bot_h;
    let cx_px: isize = (fb_w / 2) as isize;
    let cy_px: isize = top_h + ((plot_bot - top_h) / 2);
    let ppu = state.px_per_unit;

    f.clear(14, 18, 28);

    let origin_x = cx_px - ((state.center_x * ppu) / SCALE) as isize;
    let origin_y = cy_px + ((state.center_y * ppu) / SCALE) as isize;

    let step = ppu as isize;
    if step >= 8 {
        let mut gx = origin_x.rem_euclid(step);
        while gx < fb_w as isize {
            f.fill_rect(gx as usize, top_h as usize, 1, (plot_bot - top_h) as usize, 28, 36, 52);
            gx += step;
        }
        let mut gy = origin_y.rem_euclid(step);
        while gy < plot_bot {
            if gy >= top_h {
                f.fill_rect(0, gy as usize, fb_w, 1, 28, 36, 52);
            }
            gy += step;
        }
    }

    let label_step: i64 = if ppu >= 32 { 1 } else if ppu >= 16 { 2 } else { 5 };

    if origin_y >= top_h && origin_y < plot_bot {
        f.fill_rect(0, origin_y as usize, fb_w, 1, 110, 128, 155);
        let min_u = (state.center_x - ((cx_px as i64) * SCALE) / ppu) / SCALE - 1;
        let max_u = (state.center_x + ((cx_px as i64) * SCALE) / ppu) / SCALE + 1;
        for u in min_u..=max_u {
            if u == 0 || u % label_step != 0 {
                continue;
            }
            let px = origin_x + (u * ppu) as isize;
            if px >= 16 && px < fb_w as isize - 24 {
                f.fill_rect(px as usize, (origin_y - 3) as usize, 1, 7, 130, 150, 180);
                let mut lb = StrBuf::new();
                let _ = write!(lb, "{}", u);
                let ly = if origin_y + 14 < plot_bot { origin_y + 6 } else { origin_y - 12 };
                f.draw_str_8x8((px - (lb.len as isize * 4)).max(0) as usize, ly as usize, lb.as_str(), 130, 150, 180, 1);
            }
        }
    }

    if origin_x >= 0 && origin_x < fb_w as isize {
        f.fill_rect(origin_x as usize, top_h as usize, 1, (plot_bot - top_h) as usize, 110, 128, 155);
        let half_h = ((plot_bot - top_h) / 2) as i64;
        let min_u = (state.center_y - (half_h * SCALE) / ppu) / SCALE - 1;
        let max_u = (state.center_y + (half_h * SCALE) / ppu) / SCALE + 1;
        for u in min_u..=max_u {
            if u == 0 || u % label_step != 0 {
                continue;
            }
            let py = origin_y - (u * ppu) as isize;
            if py >= top_h + 8 && py < plot_bot - 10 {
                f.fill_rect((origin_x - 3).max(0) as usize, py as usize, 7, 1, 130, 150, 180);
                let mut lb = StrBuf::new();
                let _ = write!(lb, "{}", u);
                let lx = if origin_x + 32 < fb_w as isize { origin_x + 6 } else { origin_x - 28 };
                f.draw_str_8x8(lx.max(0) as usize, (py - 4) as usize, lb.as_str(), 130, 150, 180, 1);
            }
        }
    }

    let mut expr_copy = [0u8; MAX_EXPR];
    let len = state.expr_len;
    expr_copy[..len].copy_from_slice(&state.expr[..len]);
    let expr = core::str::from_utf8(&expr_copy[..len]).unwrap_or("x");

    let mut prev_y: Option<isize> = None;
    for px in 0..fb_w as isize {
        let x = state.center_x + ((px - cx_px) as i64 * SCALE) / ppu;
        if let Some(y) = eval(expr, x) {
            let py = cy_px - ((y - state.center_y) * ppu / SCALE) as isize;
            if py >= top_h - 120 && py < plot_bot + 120 {
                if let Some(last_y) = prev_y {
                    if (py - last_y).abs() < 240 {
                        draw_line_fb(f, px - 1, last_y, px, py, 64, 240, 255, top_h, plot_bot);
                    }
                } else if py >= top_h && py < plot_bot {
                    f.put_pixel(px as usize, py as usize, 64, 240, 255);
                }
                prev_y = Some(py);
            } else {
                prev_y = None;
            }
        } else {
            prev_y = None;
        }
    }

    let y0 = eval(expr, 0);
    if let Some(yv) = y0 {
        let py0 = cy_px - ((yv - state.center_y) * ppu / SCALE) as isize;
        if origin_x >= 3 && origin_x < fb_w as isize - 3 && py0 >= top_h + 3 && py0 < plot_bot - 3 {
            f.fill_rect((origin_x - 3) as usize, (py0 - 3) as usize, 7, 7, 255, 220, 72);
        }
    }

    f.fill_rect(0, 0, fb_w, top_h as usize, 20, 28, 46);
    f.fill_rect(0, (top_h - 1) as usize, fb_w, 1, 56, 189, 248);
    f.draw_str_8x8(10, 10, "f(x) = ", 255, 220, 72, 1);
    f.draw_str_8x8(66, 10, expr, 255, 255, 255, 1);
    if state.editing {
        let cursor_x = 66 + len * 8;
        f.fill_rect(cursor_x, 8, 8, 12, 255, 220, 72);
    }

    f.fill_rect(0, plot_bot as usize, fb_w, bot_h as usize, 20, 28, 46);
    f.fill_rect(0, plot_bot as usize, fb_w, 1, 56, 189, 248);

    let mut info = StrBuf::new();
    let _ = info.write_str("f(0)=");
    match y0 {
        Some(yv) => write_fp(&mut info, yv),
        None => { let _ = info.write_str("UNDEF"); }
    }
    let _ = write!(info, "  |  1u={}px  |  Center=(", ppu);
    write_fp(&mut info, state.center_x);
    let _ = info.write_str(", ");
    write_fp(&mut info, state.center_y);
    let _ = info.write_str(")");
    f.draw_str_8x8(10, (plot_bot + 6) as usize, info.as_str(), 255, 220, 72, 1);

    let hint = if state.editing {
        "EDIT MODE: Type expression  |  Enter: Plot  |  Backspace: Delete  |  Esc: Cancel"
    } else {
        "WASD/Arrows: Pan  |  +/-: Zoom  |  E: Edit f(x)  |  Tab: Preset  |  R: Reset  |  Q: Exit"
    };
    f.draw_str_8x8(10, (plot_bot + 20) as usize, hint, 210, 225, 240, 1);
}