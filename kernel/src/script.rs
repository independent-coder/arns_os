use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{fat32, fb, interrupts, mouse, print, println, ramfs, sound};

const MAX_CALL_DEPTH: usize = 64;

#[derive(Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    List(Vec<Value>),
}

fn format_num(n: f64) -> String {
    if n.is_nan() {
        return String::from("NaN");
    }
    if n.is_infinite() {
        return if n.is_sign_positive() { String::from("inf") } else { String::from("-inf") };
    }
    let rounded = if n >= 0.0 { (n + 0.5) as i64 } else { (n - 0.5) as i64 };
    if (n - rounded as f64).abs() < 1e-9 && n.abs() < 9e15 {
        return format!("{}", rounded);
    }
    let neg = n < 0.0;
    let abs = if neg { -n } else { n };
    let scaled = (abs * 10_000.0 + 0.5) as u64;
    let int_part = scaled / 10_000;
    let mut frac = scaled % 10_000;
    if frac == 0 {
        return if neg && int_part > 0 { format!("-{}", int_part) } else { format!("{}", int_part) };
    }
    let mut digits = 4usize;
    while frac % 10 == 0 && digits > 1 {
        frac /= 10;
        digits -= 1;
    }
    let sign = if neg { "-" } else { "" };
    match digits {
        1 => format!("{}{}.{:01}", sign, int_part, frac),
        2 => format!("{}{}.{:02}", sign, int_part, frac),
        3 => format!("{}{}.{:03}", sign, int_part, frac),
        _ => format!("{}{}.{:04}", sign, int_part, frac),
    }
}

impl Value {
    fn as_num(&self) -> f64 {
        match self {
            Value::Null => 0.0,
            Value::Bool(b) => if *b { 1.0 } else { 0.0 },
            Value::Num(n) => *n,
            Value::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0),
            Value::List(v) => v.len() as f64,
        }
    }

    fn as_int(&self) -> i64 {
        self.as_num() as i64
    }

    fn as_bool(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
            Value::List(v) => !v.is_empty(),
        }
    }

    fn as_str(&self) -> String {
        match self {
            Value::Null => String::from("null"),
            Value::Bool(b) => if *b { String::from("true") } else { String::from("false") },
            Value::Num(n) => format_num(*n),
            Value::Str(s) => s.clone(),
            Value::List(v) => {
                let mut out = String::from("[");
                for (i, item) in v.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&item.as_str());
                }
                out.push(']');
                out
            }
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "bool",
            Value::Num(_) => "num",
            Value::Str(_) => "str",
            Value::List(_) => "list",
        }
    }
}

#[derive(Clone)]
struct FuncDef {
    params: Vec<String>,
    body: Vec<String>,
}

enum Flow {
    None,
    Break,
    Continue,
    Return(Value),
    Abort,
}

struct Env {
    /// Stack of variable scopes (index 0 = global scope)
    scopes: Vec<BTreeMap<String, Value>>,
    funcs: BTreeMap<String, FuncDef>,
    cli_args: Vec<String>,
    rng: u64,
    steps: u64,
    gfx_active: bool,
    call_depth: usize,
}

impl Env {
    fn new(cli_args: Vec<String>) -> Self {
        let seed = interrupts::ticks()
            .wrapping_mul(6364136223846793005)
            ^ unsafe { core::arch::x86_64::_rdtsc() }
            ^ 0x9E37_79B9_7F4A_7C15;
        Self {
            scopes: vec![BTreeMap::new()],
            funcs: BTreeMap::new(),
            cli_args,
            rng: if seed == 0 { 1 } else { seed },
            steps: 0,
            gfx_active: false,
            call_depth: 0,
        }
    }

    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn get_var(&self, name: &str) -> Option<Value> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v.clone());
            }
        }
        None
    }

    /// Set an existing variable in the nearest enclosing scope, or create it in current scope.
    fn set_var(&mut self, name: &str, val: Value) {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                scope.insert(name.to_string(), val);
                return;
            }
        }
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name.to_string(), val);
        }
    }

    /// Declare/shadow variable in the current (innermost) scope.
    fn define_var(&mut self, name: &str, val: Value) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name.to_string(), val);
        }
    }

    fn get_var_mut(&mut self, name: &str) -> Option<&mut Value> {
        for scope in self.scopes.iter_mut().rev() {
            if scope.contains_key(name) {
                return scope.get_mut(name);
            }
        }
        None
    }
}

// ============================= NO_STD MATH HELPERS =============================

fn sqrt_f64(x: f64) -> f64 {
    if x <= 0.0 {
        return 0.0;
    }
    let mut g = if x > 1.0 { x * 0.5 } else { 1.0 };
    for _ in 0..24 {
        g = 0.5 * (g + x / g);
    }
    g
}

fn floor_f64(x: f64) -> f64 {
    let i = x as i64 as f64;
    if x < i { i - 1.0 } else { i }
}

fn ceil_f64(x: f64) -> f64 {
    let i = x as i64 as f64;
    if x > i { i + 1.0 } else { i }
}

fn round_f64(x: f64) -> f64 {
    if x >= 0.0 { floor_f64(x + 0.5) } else { ceil_f64(x - 0.5) }
}

fn sin_f64(mut x: f64) -> f64 {
    const PI: f64 = 3.14159265358979323846;
    const TWO_PI: f64 = 6.28318530717958647692;
    x -= floor_f64((x + PI) / TWO_PI) * TWO_PI;
    if x > PI * 0.5 {
        x = PI - x;
    } else if x < -PI * 0.5 {
        x = -PI - x;
    }
    let x2 = x * x;
    let mut term = x;
    let mut sum = x;
    for k in 1..=7 {
        term *= -x2 / ((2 * k) * (2 * k + 1)) as f64;
        sum += term;
    }
    sum
}

fn cos_f64(x: f64) -> f64 {
    sin_f64(x + 1.57079632679489661923)
}

fn atan_f64(x: f64) -> f64 {
    const PI_2: f64 = 1.57079632679489661923;
    if x > 1.0 {
        return PI_2 - atan_f64(1.0 / x);
    }
    if x < -1.0 {
        return -PI_2 - atan_f64(1.0 / x);
    }
    // Range reduction: atan(x) = 2 * atan(x / (1 + sqrt(1 + x^2)))
    let y = x / (1.0 + sqrt_f64(1.0 + x * x));
    let y2 = y * y;
    let mut term = y;
    let mut sum = y;
    for k in 1..=9 {
        term *= -y2;
        sum += term / (2 * k + 1) as f64;
    }
    2.0 * sum
}

fn atan2_f64(y: f64, x: f64) -> f64 {
    const PI: f64 = 3.14159265358979323846;
    if x > 0.0 {
        atan_f64(y / x)
    } else if x < 0.0 && y >= 0.0 {
        atan_f64(y / x) + PI
    } else if x < 0.0 && y < 0.0 {
        atan_f64(y / x) - PI
    } else if y > 0.0 {
        PI * 0.5
    } else if y < 0.0 {
        -PI * 0.5
    } else {
        0.0
    }
}

fn exp_f64(x: f64) -> f64 {
    if x < -700.0 {
        return 0.0;
    }
    if x > 700.0 {
        return f64::INFINITY;
    }
    const LN2: f64 = 0.69314718055994530942;
    let k = round_f64(x / LN2) as i32;
    let r = x - (k as f64) * LN2;
    let mut term = 1.0;
    let mut sum = 1.0;
    for i in 1..=14 {
        term *= r / (i as f64);
        sum += term;
    }
    if k >= 0 {
        let mut p = 1.0;
        for _ in 0..k {
            p *= 2.0;
        }
        sum * p
    } else {
        let mut p = 1.0;
        for _ in 0..(-k) {
            p *= 0.5;
        }
        sum * p
    }
}

fn ln_f64(mut x: f64) -> f64 {
    if x <= 0.0 {
        return f64::NAN;
    }
    const LN2: f64 = 0.69314718055994530942;
    let mut k = 0i32;
    while x > 1.5 {
        x *= 0.5;
        k += 1;
    }
    while x < 0.75 {
        x *= 2.0;
        k -= 1;
    }
    let y = (x - 1.0) / (x + 1.0);
    let y2 = y * y;
    let mut term = y;
    let mut sum = y;
    for i in 1..=12 {
        term *= y2;
        sum += term / (2 * i + 1) as f64;
    }
    2.0 * sum + (k as f64) * LN2
}

fn pow_f64(base: f64, exp: f64) -> f64 {
    let ei = exp as i64;
    if (exp - ei as f64).abs() < 1e-12 && ei.abs() <= 64 {
        let mut res = 1.0;
        let mut b = base;
        let mut n = ei.unsigned_abs();
        while n > 0 {
            if (n & 1) != 0 {
                res *= b;
            }
            b *= b;
            n >>= 1;
        }
        return if ei < 0 { 1.0 / res } else { res };
    }
    if base <= 0.0 {
        return 0.0;
    }
    exp_f64(exp * ln_f64(base))
}

// ============================= FILESYSTEM & INPUT HELPERS =============================

fn fs_read_bytes(path: &str) -> Option<Vec<u8>> {
    if let Some(fat_path) = path.strip_prefix("/fat") {
        let rel = if fat_path.is_empty() { "/" } else { fat_path };
        fat32::read_file(rel).ok()
    } else {
        let p = path.trim_start_matches('/');
        ramfs::read(p)
    }
}

fn fs_write_bytes(path: &str, data: &[u8]) -> Result<(), String> {
    if let Some(fat_path) = path.strip_prefix("/fat") {
        let rel = if fat_path.is_empty() { "/" } else { fat_path };
        fat32::write_file(rel, data).map_err(|e| e.to_string())
    } else {
        let p = path.trim_start_matches('/');
        ramfs::write(p, data);
        Ok(())
    }
}

fn fs_exists(path: &str) -> bool {
    if let Some(fat_path) = path.strip_prefix("/fat") {
        let rel = if fat_path.is_empty() { "/" } else { fat_path };
        fat32::read_file(rel).is_ok()
    } else {
        let p = path.trim_start_matches('/');
        ramfs::list().iter().any(|(n, _)| n == p) || ramfs::is_dir(p)
    }
}

fn scancode_to_key_name(sc: u8) -> Option<&'static str> {
    match sc {
        0x01 => Some("esc"),
        0x02 => Some("1"),
        0x03 => Some("2"),
        0x04 => Some("3"),
        0x05 => Some("4"),
        0x06 => Some("5"),
        0x07 => Some("6"),
        0x08 => Some("7"),
        0x09 => Some("8"),
        0x0A => Some("9"),
        0x0B => Some("0"),
        0x0E => Some("backspace"),
        0x0F => Some("tab"),
        0x10 => Some("q"),
        0x11 => Some("w"),
        0x12 => Some("e"),
        0x13 => Some("r"),
        0x14 => Some("t"),
        0x15 => Some("y"),
        0x16 => Some("u"),
        0x17 => Some("i"),
        0x18 => Some("o"),
        0x19 => Some("p"),
        0x1C => Some("enter"),
        0x1E => Some("a"),
        0x1F => Some("s"),
        0x20 => Some("d"),
        0x21 => Some("f"),
        0x22 => Some("g"),
        0x23 => Some("h"),
        0x24 => Some("j"),
        0x25 => Some("k"),
        0x26 => Some("l"),
        0x2C => Some("z"),
        0x2D => Some("x"),
        0x2E => Some("c"),
        0x2F => Some("v"),
        0x30 => Some("b"),
        0x31 => Some("n"),
        0x32 => Some("m"),
        0x39 => Some("space"),
        0x48 => Some("up"),
        0x4B => Some("left"),
        0x4D => Some("right"),
        0x50 => Some("down"),
        _ => None,
    }
}

fn parse_color(name: &str) -> Option<Color> {
    match name.to_ascii_lowercase().as_str() {
        "black" => Some(Color::Black),
        "blue" => Some(Color::Blue),
        "green" => Some(Color::Green),
        "cyan" => Some(Color::Cyan),
        "red" => Some(Color::Red),
        "magenta" | "purple" => Some(Color::Magenta),
        "brown" | "orange" => Some(Color::Brown),
        "gray" | "grey" | "light_gray" => Some(Color::LightGray),
        "dark_gray" | "dark_grey" => Some(Color::DarkGray),
        "light_blue" => Some(Color::LightBlue),
        "light_green" => Some(Color::LightGreen),
        "light_cyan" => Some(Color::LightCyan),
        "light_red" => Some(Color::LightRed),
        "pink" => Some(Color::Pink),
        "yellow" => Some(Color::Yellow),
        "white" => Some(Color::White),
        _ => None,
    }
}

// ============================= TOKENIZER =============================

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    Percent,
    LParen,
    RParen,
    LBracket,
    RBracket,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Comma,
}

fn tokenize(s: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'#' || (c == b'/' && b.get(i + 1) == Some(&b'/')) {
            break;
        }
        if c == b'"' || c == b'\'' {
            let quote = c;
            i += 1;
            let mut text = String::new();
            while i < b.len() && b[i] != quote {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => text.push('\n'),
                        b'r' => text.push('\r'),
                        b't' => text.push_str("    "),
                        b'"' => text.push('"'),
                        b'\'' => text.push('\''),
                        b'\\' => text.push('\\'),
                        other => {
                            text.push('\\');
                            text.push(other as char);
                        }
                    }
                    i += 1;
                } else {
                    text.push(b[i] as char);
                    i += 1;
                }
            }
            if i >= b.len() {
                return Err("Unterminated string literal".to_string());
            }
            toks.push(Tok::Str(text));
            i += 1;
            continue;
        }
        if c == b'0' && (b.get(i + 1) == Some(&b'x') || b.get(i + 1) == Some(&b'X')) {
            i += 2;
            let start = i;
            while i < b.len() && b[i].is_ascii_hexdigit() {
                i += 1;
            }
            let hex = core::str::from_utf8(&b[start..i]).unwrap_or("0");
            let v = u64::from_str_radix(hex, 16).map_err(|_| "Invalid hex literal".to_string())?;
            toks.push(Tok::Num(v as f64));
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            let mut seen_dot = false;
            while i < b.len() && (b[i].is_ascii_digit() || (b[i] == b'.' && !seen_dot)) {
                if b[i] == b'.' {
                    seen_dot = true;
                }
                i += 1;
            }
            let num_str = core::str::from_utf8(&b[start..i]).unwrap_or("0");
            let n = num_str.parse::<f64>().map_err(|_| "Invalid number".to_string())?;
            toks.push(Tok::Num(n));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let id = core::str::from_utf8(&b[start..i]).unwrap_or("");
            match id {
                "and" => toks.push(Tok::AndAnd),
                "or" => toks.push(Tok::OrOr),
                "not" => toks.push(Tok::Bang),
                _ => toks.push(Tok::Ident(id.to_string())),
            }
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        match (c, next) {
            (b'=', b'=') => { toks.push(Tok::EqEq); i += 2; }
            (b'!', b'=') => { toks.push(Tok::NotEq); i += 2; }
            (b'<', b'=') => { toks.push(Tok::Le); i += 2; }
            (b'>', b'=') => { toks.push(Tok::Ge); i += 2; }
            (b'&', b'&') => { toks.push(Tok::AndAnd); i += 2; }
            (b'|', b'|') => { toks.push(Tok::OrOr); i += 2; }
            (b'*', b'*') => { toks.push(Tok::StarStar); i += 2; }
            (b'!', _) => { toks.push(Tok::Bang); i += 1; }
            (b'<', _) => { toks.push(Tok::Lt); i += 1; }
            (b'>', _) => { toks.push(Tok::Gt); i += 1; }
            (b'+', _) => { toks.push(Tok::Plus); i += 1; }
            (b'-', _) => { toks.push(Tok::Minus); i += 1; }
            (b'*', _) => { toks.push(Tok::Star); i += 1; }
            (b'/', _) => { toks.push(Tok::Slash); i += 1; }
            (b'%', _) => { toks.push(Tok::Percent); i += 1; }
            (b'(', _) => { toks.push(Tok::LParen); i += 1; }
            (b')', _) => { toks.push(Tok::RParen); i += 1; }
            (b'[', _) => { toks.push(Tok::LBracket); i += 1; }
            (b']', _) => { toks.push(Tok::RBracket); i += 1; }
            (b',', _) => { toks.push(Tok::Comma); i += 1; }
            _ => return Err(format!("Unexpected character '{}'", c as char)),
        }
    }
    Ok(toks)
}

// ============================= GRAPHICS 2D DRAWING PRIMITIVES =============================

fn gfx_draw_line(x0: i32, y0: i32, x1: i32, y1: i32, r: u8, g: u8, b: u8) {
    fb::with_fb_no_present(|f| {
        let mut x0 = x0;
        let mut y0 = y0;
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        loop {
            if x0 >= 0 && y0 >= 0 {
                f.put_pixel(x0 as usize, y0 as usize, r, g, b);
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
    });
}

fn gfx_draw_circle(cx: i32, cy: i32, rad: i32, r: u8, g: u8, b: u8) {
    if rad <= 0 {
        return;
    }
    fb::with_fb_no_present(|f| {
        let r2 = rad * rad;
        for dy in -rad..=rad {
            let py = cy + dy;
            if py < 0 || py as usize >= f.height() {
                continue;
            }
            let dx_max = sqrt_f64((r2 - dy * dy).max(0) as f64) as i32;
            let x_start = (cx - dx_max).max(0) as usize;
            let x_end = (cx + dx_max).min(f.width() as i32 - 1);
            if x_end >= x_start as i32 {
                f.fill_rect(x_start, py as usize, (x_end - x_start as i32 + 1) as usize, 1, r, g, b);
            }
        }
    });
}

// ============================= BUILT-IN & USER FUNCTION CALLS =============================

fn call_function(name: &str, args: Vec<Value>, env: &mut Env) -> Result<Value, String> {
    // 1. User-defined function
    if let Some(fdef) = env.funcs.get(name).cloned() {
        if env.call_depth >= MAX_CALL_DEPTH {
            return Err(format!("Max recursion depth ({}) exceeded in '{}'", MAX_CALL_DEPTH, name));
        }
        env.call_depth += 1;
        let mut local = BTreeMap::new();
        for (i, pname) in fdef.params.iter().enumerate() {
            let val = args.get(i).cloned().unwrap_or(Value::Null);
            local.insert(pname.clone(), val);
        }
        env.scopes.push(local);
        let refs: Vec<&str> = fdef.body.iter().map(|s| s.as_str()).collect();
        let res = exec_block(&refs, 1, env);
        env.scopes.pop();
        env.call_depth -= 1;
        return match res? {
            Flow::Return(v) => Ok(v),
            _ => Ok(Value::Null),
        };
    }

    // 2. Built-in functions
    let arg_num = |i: usize| args.get(i).map(|v| v.as_num()).unwrap_or(0.0);
    let arg_int = |i: usize| args.get(i).map(|v| v.as_int()).unwrap_or(0);
    let arg_str = |i: usize| args.get(i).map(|v| v.as_str()).unwrap_or_default();

    match name {
        // ---- Math ----
        "abs" => Ok(Value::Num(arg_num(0).abs())),
        "min" => Ok(Value::Num(arg_num(0).min(arg_num(1)))),
        "max" => Ok(Value::Num(arg_num(0).max(arg_num(1)))),
        "clamp" => Ok(Value::Num(arg_num(0).clamp(arg_num(1), arg_num(2)))),
        "floor" => Ok(Value::Num(floor_f64(arg_num(0)))),
        "ceil" => Ok(Value::Num(ceil_f64(arg_num(0)))),
        "round" => Ok(Value::Num(round_f64(arg_num(0)))),
        "sqrt" => Ok(Value::Num(sqrt_f64(arg_num(0)))),
        "sin" => Ok(Value::Num(sin_f64(arg_num(0)))),
        "cos" => Ok(Value::Num(cos_f64(arg_num(0)))),
        "tan" => {
            let c = cos_f64(arg_num(0));
            Ok(Value::Num(if c.abs() < 1e-12 { 0.0 } else { sin_f64(arg_num(0)) / c }))
        }
        "atan2" => Ok(Value::Num(atan2_f64(arg_num(0), arg_num(1)))),
        "pow" => Ok(Value::Num(pow_f64(arg_num(0), arg_num(1)))),
        "log" | "ln" => Ok(Value::Num(ln_f64(arg_num(0)))),
        "exp" => Ok(Value::Num(exp_f64(arg_num(0)))),
        "pi" => Ok(Value::Num(3.14159265358979323846)),
        "rand" => {
            let val = if args.len() >= 2 {
                let a = arg_int(0);
                let b = arg_int(1);
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                let span = (hi - lo + 1).max(1) as u64;
                lo + (env.next_rand() % span) as i64
            } else if args.len() == 1 {
                let span = arg_int(0).max(1) as u64;
                (env.next_rand() % span) as i64
            } else {
                (env.next_rand() % 100) as i64
            };
            Ok(Value::Num(val as f64))
        }

        // ---- Types & Conversions ----
        "int" => Ok(Value::Num(arg_int(0) as f64)),
        "num" => Ok(Value::Num(arg_num(0))),
        "str" => Ok(Value::Str(arg_str(0))),
        "bool" => Ok(Value::Bool(args.first().map_or(false, |v| v.as_bool()))),
        "type" => Ok(Value::Str(args.first().map_or("null", |v| v.type_name()).to_string())),
        "chr" => {
            let c = arg_int(0).clamp(0, 127) as u8 as char;
            Ok(Value::Str(c.to_string()))
        }
        "ord" => {
            let s = arg_str(0);
            Ok(Value::Num(s.bytes().next().unwrap_or(0) as f64))
        }

        // ---- Strings & Lists ----
        "len" => match args.first() {
            Some(Value::Str(s)) => Ok(Value::Num(s.len() as f64)),
            Some(Value::List(v)) => Ok(Value::Num(v.len() as f64)),
            _ => Ok(Value::Num(0.0)),
        },
        "upper" => Ok(Value::Str(arg_str(0).to_ascii_uppercase())),
        "lower" => Ok(Value::Str(arg_str(0).to_ascii_lowercase())),
        "trim" => Ok(Value::Str(arg_str(0).trim().to_string())),
        "contains" => match args.first() {
            Some(Value::Str(s)) => Ok(Value::Bool(s.contains(&arg_str(1)))),
            Some(Value::List(v)) => {
                let needle = args.get(1).cloned().unwrap_or(Value::Null);
                Ok(Value::Bool(v.iter().any(|x| x == &needle)))
            }
            _ => Ok(Value::Bool(false)),
        },
        "replace" => Ok(Value::Str(arg_str(0).replace(&arg_str(1), &arg_str(2)))),
        "substr" => {
            let s = arg_str(0);
            let start = arg_int(1).max(0) as usize;
            let count = if args.len() >= 3 { arg_int(2).max(0) as usize } else { s.len() };
            let sub: String = s.chars().skip(start).take(count).collect();
            Ok(Value::Str(sub))
        }
        "split" => {
            let s = arg_str(0);
            let sep = if args.len() >= 2 { arg_str(1) } else { String::from(" ") };
            let items: Vec<Value> = if sep.is_empty() {
                s.chars().map(|c| Value::Str(c.to_string())).collect()
            } else {
                s.split(&sep).map(|p| Value::Str(p.to_string())).collect()
            };
            Ok(Value::List(items))
        }
        "join" => match args.first() {
            Some(Value::List(v)) => {
                let sep = if args.len() >= 2 { arg_str(1) } else { String::new() };
                let parts: Vec<String> = v.iter().map(|x| x.as_str()).collect();
                Ok(Value::Str(parts.join(&sep)))
            }
            _ => Ok(Value::Str(String::new())),
        },
        "slice" => match args.first() {
            Some(Value::List(v)) => {
                let st = arg_int(1).max(0) as usize;
                let en = if args.len() >= 3 { arg_int(2).max(0) as usize } else { v.len() };
                let st = st.min(v.len());
                let en = en.min(v.len()).max(st);
                Ok(Value::List(v[st..en].to_vec()))
            }
            Some(Value::Str(s)) => {
                let st = arg_int(1).max(0) as usize;
                let en = if args.len() >= 3 { arg_int(2).max(0) as usize } else { s.len() };
                let sub: String = s.chars().skip(st).take(en.saturating_sub(st)).collect();
                Ok(Value::Str(sub))
            }
            _ => Ok(Value::List(Vec::new())),
        },
        "range" => {
            let (start, end, step) = if args.len() == 1 {
                (0, arg_int(0), 1)
            } else if args.len() == 2 {
                (arg_int(0), arg_int(1), 1)
            } else {
                (arg_int(0), arg_int(1), arg_int(2))
            };
            let mut out = Vec::new();
            if step > 0 {
                let mut cur = start;
                while cur < end && out.len() < 10_000 {
                    out.push(Value::Num(cur as f64));
                    cur += step;
                }
            } else if step < 0 {
                let mut cur = start;
                while cur > end && out.len() < 10_000 {
                    out.push(Value::Num(cur as f64));
                    cur += step;
                }
            }
            Ok(Value::List(out))
        }

        // ---- System, OS, Files & Shell ----
        "ticks" => Ok(Value::Num(interrupts::ticks() as f64)),
        "ms" => Ok(Value::Num(((interrupts::ticks() * 1000) / interrupts::TIMER_HZ) as f64)),
        "uptime" => Ok(Value::Num((interrupts::ticks() / interrupts::TIMER_HZ) as f64)),
        "args" => Ok(Value::List(env.cli_args.iter().map(|s| Value::Str(s.clone())).collect())),
        "exec" => {
            let cmd = arg_str(0);
            Ok(Value::Str(crate::shell::exec_remote(&cmd)))
        }
        "exists" => Ok(Value::Bool(fs_exists(&arg_str(0)))),
        "read_file" => {
            let text = match fs_read_bytes(&arg_str(0)) {
                Some(b) => String::from_utf8_lossy(&b).into_owned(),
                None => String::new(),
            };
            Ok(Value::Str(text))
        }
        "write_file" => {
            let path = arg_str(0);
            let content = arg_str(1);
            fs_write_bytes(&path, content.as_bytes())?;
            Ok(Value::Bool(true))
        }
        "append_file" => {
            let path = arg_str(0);
            let mut existing = fs_read_bytes(&path).unwrap_or_default();
            existing.extend_from_slice(arg_str(1).as_bytes());
            fs_write_bytes(&path, &existing)?;
            Ok(Value::Bool(true))
        }
        "ls" => {
            let dir = arg_str(0);
            let p = dir.trim_matches('/');
            let mut out = Vec::new();
            if p.is_empty() {
                for (name, _) in ramfs::list() {
                    if !name.contains('/') {
                        out.push(Value::Str(name));
                    }
                }
            } else {
                let prefix = format!("{}/", p);
                for (name, _) in ramfs::list() {
                    if let Some(rest) = name.strip_prefix(&prefix) {
                        if !rest.contains('/') {
                            out.push(Value::Str(rest.to_string()));
                        }
                    }
                }
            }
            Ok(Value::List(out))
        }
        "mkdir" => {
            let path = arg_str(0);
            if let Some(fp) = path.strip_prefix("/fat") {
                let _ = fat32::mkdir(if fp.is_empty() { "/" } else { fp });
            } else {
                ramfs::mkdir(path.trim_start_matches('/'));
            }
            Ok(Value::Bool(true))
        }
        "rm" => {
            let path = arg_str(0);
            let ok = if let Some(fp) = path.strip_prefix("/fat") {
                fat32::remove(if fp.is_empty() { "/" } else { fp }).is_ok()
            } else {
                ramfs::remove(path.trim_start_matches('/'))
            };
            Ok(Value::Bool(ok))
        }

        // ---- Interactive Input, Audio & Framebuffer 2D GFX ----
        "fb_w" => Ok(Value::Num(fb::with_fb_no_present(|f| f.width()).unwrap_or(0) as f64)),
        "fb_h" => Ok(Value::Num(fb::with_fb_no_present(|f| f.height()).unwrap_or(0) as f64)),
        "mouse_x" => Ok(Value::Num(mouse::state_hd().0 as f64)),
        "mouse_y" => Ok(Value::Num(mouse::state_hd().1 as f64)),
        "mouse_btn" => Ok(Value::Num(mouse::state_hd().2 as f64)),
        "key" => {
            while let Some(sc) = interrupts::pop_scancode() {
                if sc < 0x80 {
                    if let Some(k) = scancode_to_key_name(sc) {
                        return Ok(Value::Str(k.to_string()));
                    }
                }
            }
            Ok(Value::Str(String::new()))
        }
        "tone" => {
            let freq = arg_int(0).clamp(20, 20_000) as u32;
            let ms = if args.len() >= 2 { arg_int(1).clamp(10, 5000) as u32 } else { 120 };
            sound::play_tone(freq, ms);
            Ok(Value::Null)
        }
        "sleep_ms" => {
            let ms = arg_int(0).clamp(0, 60_000) as u64;
            let ticks = ((ms * interrupts::TIMER_HZ) + 999) / 1000;
            sleep_ticks(ticks.max(if ms > 0 { 1 } else { 0 }));
            Ok(Value::Null)
        }
        "gfx_clear" => {
            env.gfx_active = true;
            let r = arg_int(0).clamp(0, 255) as u8;
            let g = arg_int(1).clamp(0, 255) as u8;
            let b = arg_int(2).clamp(0, 255) as u8;
            fb::with_fb_no_present(|f| f.clear(r, g, b));
            Ok(Value::Null)
        }
        "gfx_pixel" => {
            env.gfx_active = true;
            let x = arg_int(0).max(0) as usize;
            let y = arg_int(1).max(0) as usize;
            let r = arg_int(2).clamp(0, 255) as u8;
            let g = arg_int(3).clamp(0, 255) as u8;
            let b = arg_int(4).clamp(0, 255) as u8;
            fb::with_fb_no_present(|f| f.put_pixel(x, y, r, g, b));
            Ok(Value::Null)
        }
        "gfx_rect" => {
            env.gfx_active = true;
            let x = arg_int(0).max(0) as usize;
            let y = arg_int(1).max(0) as usize;
            let w = arg_int(2).max(0) as usize;
            let h = arg_int(3).max(0) as usize;
            let r = arg_int(4).clamp(0, 255) as u8;
            let g = arg_int(5).clamp(0, 255) as u8;
            let b = arg_int(6).clamp(0, 255) as u8;
            fb::with_fb_no_present(|f| f.fill_rect(x, y, w, h, r, g, b));
            Ok(Value::Null)
        }
        "gfx_box" => {
            env.gfx_active = true;
            let x = arg_int(0).max(0) as usize;
            let y = arg_int(1).max(0) as usize;
            let w = arg_int(2).max(0) as usize;
            let h = arg_int(3).max(0) as usize;
            let r = arg_int(4).clamp(0, 255) as u8;
            let g = arg_int(5).clamp(0, 255) as u8;
            let b = arg_int(6).clamp(0, 255) as u8;
            fb::with_fb_no_present(|f| f.draw_rect_outline(x, y, w, h, r, g, b));
            Ok(Value::Null)
        }
        "gfx_line" => {
            env.gfx_active = true;
            let x0 = arg_int(0) as i32;
            let y0 = arg_int(1) as i32;
            let x1 = arg_int(2) as i32;
            let y1 = arg_int(3) as i32;
            let r = arg_int(4).clamp(0, 255) as u8;
            let g = arg_int(5).clamp(0, 255) as u8;
            let b = arg_int(6).clamp(0, 255) as u8;
            gfx_draw_line(x0, y0, x1, y1, r, g, b);
            Ok(Value::Null)
        }
        "gfx_circle" => {
            env.gfx_active = true;
            let cx = arg_int(0) as i32;
            let cy = arg_int(1) as i32;
            let rad = arg_int(2).clamp(0, 2000) as i32;
            let r = arg_int(3).clamp(0, 255) as u8;
            let g = arg_int(4).clamp(0, 255) as u8;
            let b = arg_int(5).clamp(0, 255) as u8;
            gfx_draw_circle(cx, cy, rad, r, g, b);
            Ok(Value::Null)
        }
        "gfx_text" => {
            env.gfx_active = true;
            let x = arg_int(0).max(0) as usize;
            let y = arg_int(1).max(0) as usize;
            let txt = arg_str(2);
            let r = arg_int(3).clamp(0, 255) as u8;
            let g = arg_int(4).clamp(0, 255) as u8;
            let b = arg_int(5).clamp(0, 255) as u8;
            let scale = if args.len() >= 7 { arg_int(6).clamp(1, 8) as usize } else { 2 };
            fb::with_fb_no_present(|f| f.draw_str_8x8(x, y, &txt, r, g, b, scale));
            Ok(Value::Null)
        }
        "gfx_present" => {
            env.gfx_active = true;
            fb::with_fb(|_| {});
            Ok(Value::Null)
        }

        _ => Err(format!("Undefined function '{}'", name)),
    }
}

// ============================= EXPRESSION PARSER =============================

struct Parser<'a> {
    toks: &'a [Tok],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&Tok> {
        let t = self.toks.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    fn eval_expr(&mut self, env: &mut Env) -> Result<Value, String> {
        self.eval_or(env)
    }

    fn eval_or(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut left = self.eval_and(env)?;
        while self.peek() == Some(&Tok::OrOr) {
            self.next();
            let right = self.eval_and(env)?;
            left = Value::Bool(left.as_bool() || right.as_bool());
        }
        Ok(left)
    }

    fn eval_and(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut left = self.eval_cmp(env)?;
        while self.peek() == Some(&Tok::AndAnd) {
            self.next();
            let right = self.eval_cmp(env)?;
            left = Value::Bool(left.as_bool() && right.as_bool());
        }
        Ok(left)
    }

    fn eval_cmp(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut left = self.eval_add(env)?;
        while let Some(op) = self.peek().cloned() {
            let cmp = match op {
                Tok::EqEq | Tok::NotEq | Tok::Lt | Tok::Le | Tok::Gt | Tok::Ge => {
                    self.next();
                    let right = self.eval_add(env)?;
                    let res = match (&left, &right) {
                        (Value::Str(a), Value::Str(b)) => match op {
                            Tok::EqEq => a == b,
                            Tok::NotEq => a != b,
                            Tok::Lt => a < b,
                            Tok::Le => a <= b,
                            Tok::Gt => a > b,
                            Tok::Ge => a >= b,
                            _ => false,
                        },
                        (Value::Bool(a), Value::Bool(b)) => match op {
                            Tok::EqEq => a == b,
                            Tok::NotEq => a != b,
                            _ => false,
                        },
                        (Value::Null, Value::Null) => matches!(op, Tok::EqEq | Tok::Le | Tok::Ge),
                        (Value::Null, _) | (_, Value::Null) => matches!(op, Tok::NotEq),
                        _ => {
                            let a = left.as_num();
                            let b = right.as_num();
                            match op {
                                Tok::EqEq => (a - b).abs() < 1e-9,
                                Tok::NotEq => (a - b).abs() >= 1e-9,
                                Tok::Lt => a < b,
                                Tok::Le => a <= b,
                                Tok::Gt => a > b,
                                Tok::Ge => a >= b,
                                _ => false,
                            }
                        }
                    };
                    Value::Bool(res)
                }
                _ => break,
            };
            left = cmp;
        }
        Ok(left)
    }

    fn eval_add(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut left = self.eval_mul(env)?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Plus => {
                    self.next();
                    let right = self.eval_mul(env)?;
                    left = match (&left, &right) {
                        (Value::Str(a), _) => Value::Str(format!("{}{}", a, right.as_str())),
                        (_, Value::Str(b)) => Value::Str(format!("{}{}", left.as_str(), b)),
                        (Value::List(a), Value::List(b)) => {
                            let mut combined = a.clone();
                            combined.extend_from_slice(b);
                            Value::List(combined)
                        }
                        _ => Value::Num(left.as_num() + right.as_num()),
                    };
                }
                Tok::Minus => {
                    self.next();
                    let right = self.eval_mul(env)?;
                    left = Value::Num(left.as_num() - right.as_num());
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn eval_mul(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut left = self.eval_pow(env)?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Star => {
                    self.next();
                    let right = self.eval_pow(env)?;
                    left = match (&left, &right) {
                        (Value::Str(s), Value::Num(n)) => {
                            let cnt = (*n as isize).clamp(0, 1024) as usize;
                            Value::Str(s.repeat(cnt))
                        }
                        _ => Value::Num(left.as_num() * right.as_num()),
                    };
                }
                Tok::Slash => {
                    self.next();
                    let right = self.eval_pow(env)?;
                    let r = right.as_num();
                    if r == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    left = Value::Num(left.as_num() / r);
                }
                Tok::Percent => {
                    self.next();
                    let right = self.eval_pow(env)?;
                    let r = right.as_int();
                    if r == 0 {
                        return Err("Modulo by zero".to_string());
                    }
                    left = Value::Num((left.as_int() % r) as f64);
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn eval_pow(&mut self, env: &mut Env) -> Result<Value, String> {
        let base = self.eval_unary(env)?;
        if self.peek() == Some(&Tok::StarStar) {
            self.next();
            let exp = self.eval_pow(env)?;
            return Ok(Value::Num(pow_f64(base.as_num(), exp.as_num())));
        }
        Ok(base)
    }

    fn eval_unary(&mut self, env: &mut Env) -> Result<Value, String> {
        match self.peek() {
            Some(Tok::Minus) => {
                self.next();
                let v = self.eval_unary(env)?;
                Ok(Value::Num(-v.as_num()))
            }
            Some(Tok::Bang) => {
                self.next();
                let v = self.eval_unary(env)?;
                Ok(Value::Bool(!v.as_bool()))
            }
            _ => self.eval_postfix(env),
        }
    }

    fn eval_postfix(&mut self, env: &mut Env) -> Result<Value, String> {
        let mut val = self.eval_atom(env)?;
        while self.peek() == Some(&Tok::LBracket) {
            self.next(); // '['
            let idx_val = self.eval_expr(env)?;
            if self.next() != Some(&Tok::RBracket) {
                return Err("Expected ']'".to_string());
            }
            let raw_idx = idx_val.as_int();
            val = match val {
                Value::List(v) => {
                    let len = v.len() as i64;
                    let i = if raw_idx < 0 { len + raw_idx } else { raw_idx };
                    if i >= 0 && (i as usize) < v.len() {
                        v[i as usize].clone()
                    } else {
                        Value::Null
                    }
                }
                Value::Str(s) => {
                    let chars: Vec<char> = s.chars().collect();
                    let len = chars.len() as i64;
                    let i = if raw_idx < 0 { len + raw_idx } else { raw_idx };
                    if i >= 0 && (i as usize) < chars.len() {
                        Value::Str(chars[i as usize].to_string())
                    } else {
                        Value::Str(String::new())
                    }
                }
                _ => Value::Null,
            };
        }
        Ok(val)
    }

    fn eval_atom(&mut self, env: &mut Env) -> Result<Value, String> {
        match self.next().cloned() {
            Some(Tok::Num(n)) => Ok(Value::Num(n)),
            Some(Tok::Str(s)) => Ok(Value::Str(s)),
            Some(Tok::LBracket) => {
                let mut items = Vec::new();
                while self.peek() != Some(&Tok::RBracket) && self.peek().is_some() {
                    items.push(self.eval_expr(env)?);
                    if self.peek() == Some(&Tok::Comma) {
                        self.next();
                    } else {
                        break;
                    }
                }
                if self.next() != Some(&Tok::RBracket) {
                    return Err("Expected ']' in list literal".to_string());
                }
                Ok(Value::List(items))
            }
            Some(Tok::Ident(name)) => {
                if name == "true" {
                    return Ok(Value::Bool(true));
                }
                if name == "false" {
                    return Ok(Value::Bool(false));
                }
                if name == "null" {
                    return Ok(Value::Null);
                }
                if self.peek() == Some(&Tok::LParen) {
                    self.next(); // '('
                    let mut args = Vec::new();
                    while self.peek() != Some(&Tok::RParen) && self.peek().is_some() {
                        args.push(self.eval_expr(env)?);
                        if self.peek() == Some(&Tok::Comma) {
                            self.next();
                        } else {
                            break;
                        }
                    }
                    if self.next() != Some(&Tok::RParen) {
                        return Err(format!("Expected ')' after call to '{}'", name));
                    }
                    call_function(&name, args, env)
                } else {
                    Ok(env.get_var(&name).unwrap_or(Value::Num(0.0)))
                }
            }
            Some(Tok::LParen) => {
                let v = self.eval_expr(env)?;
                if self.next() != Some(&Tok::RParen) {
                    return Err("Expected ')'".to_string());
                }
                Ok(v)
            }
            _ => Err("Expected expression".to_string()),
        }
    }
}

fn eval_str(expr: &str, env: &mut Env) -> Result<Value, String> {
    let toks = tokenize(expr)?;
    if toks.is_empty() {
        return Ok(Value::Null);
    }
    let mut p = Parser { toks: &toks, pos: 0 };
    p.eval_expr(env)
}

// ============================= BLOCK STRUCTURE HELPERS =============================

fn is_block_opener(l: &str) -> bool {
    l.starts_with("if ") || l.starts_with("while ") || l.starts_with("for ") || l.starts_with("fn ")
}

fn find_matching_end(lines: &[&str], start: usize, base_line: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for i in start..lines.len() {
        let l = lines[i].trim();
        if is_block_opener(l) {
            depth += 1;
        } else if l == "end" {
            if depth == 0 {
                return Ok(i);
            }
            depth -= 1;
        }
    }
    Err(format!("Line {}: Missing 'end' for block", base_line + start))
}

/// Collect `if` / `elif` / `else` branches up to matching `end`.
/// Returns `(branches: Vec<(Option<&str>, usize, usize)>, end_idx)`.
fn parse_if_branches<'a>(
    lines: &'a [&'a str],
    if_idx: usize,
    base_line: usize,
) -> Result<(Vec<(Option<&'a str>, usize, usize)>, usize), String> {
    let mut depth = 0usize;
    let mut markers: Vec<(Option<&'a str>, usize)> = Vec::new();
    let first_cond = lines[if_idx].trim().strip_prefix("if ").unwrap_or("");
    markers.push((Some(first_cond), if_idx));

    for i in (if_idx + 1)..lines.len() {
        let l = lines[i].trim();
        if is_block_opener(l) {
            depth += 1;
        } else if depth == 0 {
            if let Some(c) = l.strip_prefix("elif ").or_else(|| l.strip_prefix("else if ")) {
                markers.push((Some(c), i));
            } else if l == "else" {
                markers.push((None, i));
            } else if l == "end" {
                let mut branches = Vec::new();
                for m in 0..markers.len() {
                    let (cond, start_line) = markers[m];
                    let body_start = start_line + 1;
                    let body_end = if m + 1 < markers.len() { markers[m + 1].1 } else { i };
                    branches.push((cond, body_start, body_end));
                }
                return Ok((branches, i));
            }
        } else if l == "end" {
            depth -= 1;
        }
    }
    Err(format!("Line {}: Missing 'end' for 'if'", base_line + if_idx))
}

fn sleep_ticks(ticks: u64) {
    let start = interrupts::ticks();
    let mut last = start;
    while interrupts::ticks().wrapping_sub(start) < ticks {
        x86_64::instructions::hlt();
        let now = interrupts::ticks();
        if now != last {
            last = now;
            sound::tick();
        }
    }
}

/// Split assignment `lhs op= rhs` or `lhs = rhs` outside quotes & brackets (ignoring `==`, `!=`, `<=`, `>=`).
fn split_assignment(raw: &str) -> Option<(&str, &'static str, &str)> {
    let b = raw.as_bytes();
    let mut in_quote = 0u8;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        let c = b[i];
        if in_quote != 0 {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == in_quote {
                in_quote = 0;
            }
            i += 1;
            continue;
        }
        if c == b'"' || c == b'\'' {
            in_quote = c;
            i += 1;
            continue;
        }
        if c == b'[' {
            bracket_depth += 1;
        } else if c == b']' {
            bracket_depth = bracket_depth.saturating_sub(1);
        } else if c == b'(' {
            paren_depth += 1;
        } else if c == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        } else if bracket_depth == 0 && paren_depth == 0 && c == b'=' {
            let prev = if i > 0 { b[i - 1] } else { 0 };
            let next = b.get(i + 1).copied().unwrap_or(0);
            if next == b'=' {
                i += 2;
                continue;
            }
            if matches!(prev, b'!' | b'<' | b'>') {
                i += 1;
                continue;
            }
            let (op, lhs_end) = match prev {
                b'+' => ("+=", i - 1),
                b'-' => ("-=", i - 1),
                b'*' => ("*=", i - 1),
                b'/' => ("/=", i - 1),
                b'%' => ("%=", i - 1),
                _ => ("=", i),
            };
            let lhs = raw[..lhs_end].trim();
            let rhs = raw[i + 1..].trim();
            if !lhs.is_empty() && !rhs.is_empty() {
                return Some((lhs, op, rhs));
            }
            return None;
        }
        i += 1;
    }
    None
}

fn apply_compound(cur: Value, op: &str, rhs: Value) -> Result<Value, String> {
    match op {
        "=" => Ok(rhs),
        "+=" => Ok(match (&cur, &rhs) {
            (Value::Str(a), _) => Value::Str(format!("{}{}", a, rhs.as_str())),
            (Value::List(a), Value::List(b)) => {
                let mut v = a.clone();
                v.extend_from_slice(b);
                Value::List(v)
            }
            _ => Value::Num(cur.as_num() + rhs.as_num()),
        }),
        "-=" => Ok(Value::Num(cur.as_num() - rhs.as_num())),
        "*=" => Ok(Value::Num(cur.as_num() * rhs.as_num())),
        "/=" => {
            let r = rhs.as_num();
            if r == 0.0 {
                return Err("Division by zero".to_string());
            }
            Ok(Value::Num(cur.as_num() / r))
        }
        "%=" => {
            let r = rhs.as_int();
            if r == 0 {
                return Err("Modulo by zero".to_string());
            }
            Ok(Value::Num((cur.as_int() % r) as f64))
        }
        _ => Ok(rhs),
    }
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

// ============================= EXECUTOR =============================

fn exec_block(lines: &[&str], base_line: usize, env: &mut Env) -> Result<Flow, String> {
    let mut pc = 0usize;
    while pc < lines.len() {
        env.steps += 1;
        // Allow Esc to abort runaway scripts cleanly in console mode
        if !env.gfx_active && (env.steps & 0xFF) == 0 {
            if let Some(0x01) = interrupts::pop_scancode() {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("\n[ArnsScript aborted by Esc]");
                vga_buffer::clear_color();
                return Ok(Flow::Abort);
            }
        }

        let line_no = base_line + pc;
        let raw = lines[pc].trim();
        if raw.is_empty() || raw.starts_with('#') || raw.starts_with("//") {
            pc += 1;
            continue;
        }

        let err_at = |msg: String| format!("Line {}: {}", line_no, msg);

        if raw == "break" {
            return Ok(Flow::Break);
        } else if raw == "continue" {
            return Ok(Flow::Continue);
        } else if raw == "return" {
            return Ok(Flow::Return(Value::Null));
        } else if let Some(rest) = raw.strip_prefix("return ") {
            let v = eval_str(rest.trim(), env).map_err(err_at)?;
            return Ok(Flow::Return(v));
        } else if let Some(rest) = raw.strip_prefix("let ") {
            let (name, expr) = rest
                .split_once('=')
                .ok_or_else(|| err_at(format!("Syntax error in 'let': {}", raw)))?;
            let val = eval_str(expr.trim(), env).map_err(err_at)?;
            env.define_var(name.trim(), val);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("push ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts.next().unwrap_or("").trim();
            let val_expr = parts.next().ok_or_else(|| err_at("Usage: push <list_var> <expr>".to_string()))?;
            let val = eval_str(val_expr.trim(), env).map_err(err_at)?;
            match env.get_var_mut(var) {
                Some(Value::List(v)) => v.push(val),
                _ => return Err(err_at(format!("'{}' is not a list", var))),
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("pop ") {
            let var = rest.trim();
            match env.get_var_mut(var) {
                Some(Value::List(v)) => { let _ = v.pop(); }
                _ => return Err(err_at(format!("'{}' is not a list", var))),
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("print ") {
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            while p.pos < p.toks.len() {
                if p.peek() == Some(&Tok::Comma) {
                    p.next();
                    continue;
                }
                let val = p.eval_expr(env).map_err(err_at)?;
                print!("{}", val.as_str());
            }
            println!();
            pc += 1;
        } else if raw == "print" {
            println!();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("puts ").or_else(|| raw.strip_prefix("print_inline ")) {
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            while p.pos < p.toks.len() {
                if p.peek() == Some(&Tok::Comma) {
                    p.next();
                    continue;
                }
                let val = p.eval_expr(env).map_err(err_at)?;
                print!("{}", val.as_str());
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("color ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.first().copied() == Some("reset") {
                vga_buffer::clear_color();
            } else {
                let fg = parts.first().and_then(|s| parse_color(s)).unwrap_or(Color::White);
                let bg = parts.get(1).and_then(|s| parse_color(s)).unwrap_or(Color::Black);
                vga_buffer::set_color(fg, bg);
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("shell ") {
            let cmd = eval_str(rest.trim(), env).map_err(err_at)?.as_str();
            crate::shell::run_command_line(&cmd);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("input ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts
                .next()
                .ok_or_else(|| err_at("Usage: input <var> [\"prompt\"]".to_string()))?
                .trim();
            if let Some(prompt_expr) = parts.next() {
                let p = eval_str(prompt_expr.trim(), env).map_err(err_at)?;
                print!("{}", p.as_str());
            }
            let entered = interrupts::read_line_blocking();
            let trimmed = entered.trim();
            let val = if let Ok(n) = trimmed.parse::<f64>() {
                Value::Num(n)
            } else {
                Value::Str(trimmed.to_string())
            };
            env.set_var(var, val);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("beep ") {
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let freq = p.eval_expr(env).map_err(err_at)?.as_int().clamp(20, 20_000) as u32;
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            let ms = if p.pos < p.toks.len() {
                p.eval_expr(env).map_err(err_at)?.as_int().clamp(10, 5000) as u32
            } else {
                120
            };
            sound::play_tone(freq, ms);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("sleep ") {
            let ticks = eval_str(rest, env).map_err(err_at)?.as_int().clamp(0, 6000) as u64;
            sleep_ticks(ticks);
            pc += 1;
        } else if raw == "clear" {
            vga_buffer::clear_screen();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("table ") {
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let mut row_strs: Vec<String> = Vec::new();
            while p.pos < p.toks.len() {
                row_strs.push(p.eval_expr(env).map_err(err_at)?.as_str());
                if p.peek() == Some(&Tok::Comma) {
                    p.next();
                }
            }
            if !row_strs.is_empty() {
                let headers: Vec<&str> = row_strs[0].split('|').map(|s| s.trim()).collect();
                let rows: Vec<Vec<String>> = row_strs[1..]
                    .iter()
                    .map(|r| r.split('|').map(|s| s.trim().to_string()).collect())
                    .collect();
                crate::shell::print_table(&headers, &rows);
            }
            pc += 1;
        } else if raw == "dhcp" {
            crate::net::dhcp();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("ping ") {
            let host = eval_str(rest.trim(), env).map_err(err_at)?.as_str();
            crate::net::ping(&host);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("dns ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts.next().ok_or_else(|| err_at("Usage: dns <var> <host>".to_string()))?.trim();
            let host_expr = parts.next().ok_or_else(|| err_at("Usage: dns <var> <host>".to_string()))?.trim();
            let host = eval_str(host_expr, env).map_err(err_at)?.as_str();
            let ip_str = match crate::net::dns_resolve(&host) {
                Some(ip) => format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                None => String::new(),
            };
            env.set_var(var, Value::Str(ip_str));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("fetch ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts.next().ok_or_else(|| err_at("Usage: fetch <var> <url>".to_string()))?.trim();
            let url_expr = parts.next().ok_or_else(|| err_at("Usage: fetch <var> <url>".to_string()))?.trim();
            let url = eval_str(url_expr, env).map_err(err_at)?.as_str();
            let body = match crate::http::fetch_body(&url) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => String::new(),
            };
            env.set_var(var, Value::Str(body));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("download ") {
            let trimmed = rest.trim();
            if let Some(url_part) = trimmed
                .strip_suffix("> view")
                .or_else(|| trimmed.strip_suffix(">view"))
            {
                let url = eval_str(url_part.trim().trim_end_matches(',').trim(), env).map_err(err_at)?.as_str();
                if let Some(bytes) = crate::http::fetch_body(&url) {
                    let short = url.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("RAM");
                    crate::viewer::start_from_bytes(short, &bytes);
                } else {
                    println!("Download failed for '{}'.", url);
                }
                pc += 1;
                continue;
            }
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let url = p.eval_expr(env).map_err(err_at)?.as_str();
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            if p.pos >= p.toks.len() {
                return Err(err_at("Usage: download <url> <filename | > view>".to_string()));
            }
            let fname = p.eval_expr(env).map_err(err_at)?.as_str();
            if let Some(bytes) = crate::http::fetch_body(&url) {
                let len = bytes.len();
                fs_write_bytes(&fname, &bytes).map_err(err_at)?;
                println!("Downloaded '{}' ({} B).", fname, len);
            } else {
                println!("Download failed for '{}'.", url);
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("read ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts.next().ok_or_else(|| err_at("Usage: read <var> <filename>".to_string()))?.trim();
            let fname_expr = parts.next().ok_or_else(|| err_at("Usage: read <var> <filename>".to_string()))?.trim();
            let fname = eval_str(fname_expr, env).map_err(err_at)?.as_str();
            let text = match fs_read_bytes(&fname) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => String::new(),
            };
            env.set_var(var, Value::Str(text));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("write ") {
            let toks = tokenize(rest).map_err(err_at)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let fname = p.eval_expr(env).map_err(err_at)?.as_str();
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            if p.pos >= p.toks.len() {
                return Err(err_at("Usage: write <filename> <content>".to_string()));
            }
            let content = p.eval_expr(env).map_err(err_at)?.as_str();
            fs_write_bytes(&fname, content.as_bytes()).map_err(err_at)?;
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("view ") {
            let fname = eval_str(rest.trim(), env).map_err(err_at)?.as_str();
            crate::viewer::start(&fname);
            pc += 1;
        } else if raw == "raster" {
            crate::raster::start();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("bitblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 6 {
                return Err(err_at("Usage: bitblt dx dy w h sx sy [copy|xor|and|or|not|invert]".to_string()));
            }
            let dx = eval_str(parts[0], env).map_err(err_at)?.as_int() as isize;
            let dy = eval_str(parts[1], env).map_err(err_at)?.as_int() as isize;
            let w = eval_str(parts[2], env).map_err(err_at)?.as_int().max(0) as usize;
            let h = eval_str(parts[3], env).map_err(err_at)?.as_int().max(0) as usize;
            let sx = eval_str(parts[4], env).map_err(err_at)?.as_int() as isize;
            let sy = eval_str(parts[5], env).map_err(err_at)?.as_int() as isize;
            let rop = crate::raster::parse_rop(parts.get(6).copied().unwrap_or("copy"));
            crate::raster::script_bitblt(dx, dy, w, h, sx, sy, rop);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("patblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 7 {
                return Err(err_at("Usage: patblt x y w h r g b [copy|xor|and|or|not|invert]".to_string()));
            }
            let x = eval_str(parts[0], env).map_err(err_at)?.as_int().max(0) as usize;
            let y = eval_str(parts[1], env).map_err(err_at)?.as_int().max(0) as usize;
            let w = eval_str(parts[2], env).map_err(err_at)?.as_int().max(0) as usize;
            let h = eval_str(parts[3], env).map_err(err_at)?.as_int().max(0) as usize;
            let r = eval_str(parts[4], env).map_err(err_at)?.as_int().clamp(0, 255) as u8;
            let g = eval_str(parts[5], env).map_err(err_at)?.as_int().clamp(0, 255) as u8;
            let b = eval_str(parts[6], env).map_err(err_at)?.as_int().clamp(0, 255) as u8;
            let rop = crate::raster::parse_rop(parts.get(7).copied().unwrap_or("copy"));
            crate::raster::script_patblt(x, y, w, h, r, g, b, rop);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("stretchblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 8 {
                return Err(err_at("Usage: stretchblt dx dy dw dh sx sy sw sh [copy|xor|and|or|not|invert]".to_string()));
            }
            let dx = eval_str(parts[0], env).map_err(err_at)?.as_int().max(0) as usize;
            let dy = eval_str(parts[1], env).map_err(err_at)?.as_int().max(0) as usize;
            let dw = eval_str(parts[2], env).map_err(err_at)?.as_int().max(0) as usize;
            let dh = eval_str(parts[3], env).map_err(err_at)?.as_int().max(0) as usize;
            let sx = eval_str(parts[4], env).map_err(err_at)?.as_int().max(0) as usize;
            let sy = eval_str(parts[5], env).map_err(err_at)?.as_int().max(0) as usize;
            let sw = eval_str(parts[6], env).map_err(err_at)?.as_int().max(0) as usize;
            let sh = eval_str(parts[7], env).map_err(err_at)?.as_int().max(0) as usize;
            let rop = crate::raster::parse_rop(parts.get(8).copied().unwrap_or("copy"));
            crate::raster::script_stretchblt(dx, dy, dw, dh, sx, sy, sw, sh, rop);
            pc += 1;
        } else if raw.starts_with("if ") {
            let (branches, end_idx) = parse_if_branches(lines, pc, base_line)?;
            for (cond_opt, b_start, b_end) in branches {
                let run_branch = match cond_opt {
                    Some(c) => eval_str(c, env).map_err(err_at)?.as_bool(),
                    None => true,
                };
                if run_branch {
                    match exec_block(&lines[b_start..b_end], base_line + b_start, env)? {
                        Flow::None => {}
                        flow => return Ok(flow),
                    }
                    break;
                }
            }
            pc = end_idx + 1;
        } else if let Some(cond_str) = raw.strip_prefix("while ") {
            let end_idx = find_matching_end(lines, pc + 1, base_line)?;
            while eval_str(cond_str, env).map_err(err_at)?.as_bool() {
                env.steps += 1;
                if !env.gfx_active && (env.steps & 0xFF) == 0 {
                    if let Some(0x01) = interrupts::pop_scancode() {
                        println!("\n[ArnsScript aborted by Esc]");
                        return Ok(Flow::Abort);
                    }
                }
                match exec_block(&lines[pc + 1..end_idx], base_line + pc + 1, env)? {
                    Flow::None | Flow::Continue => {}
                    Flow::Break => break,
                    Flow::Return(v) => return Ok(Flow::Return(v)),
                    Flow::Abort => return Ok(Flow::Abort),
                }
            }
            pc = end_idx + 1;
        } else if let Some(sig) = raw.strip_prefix("fn ") {
            let end_idx = find_matching_end(lines, pc + 1, base_line)?;
            let sig = sig.trim();
            let (fn_name, params) = if let Some((n, rest)) = sig.split_once('(') {
                let p_str = rest.trim_end_matches(')').trim();
                let params: Vec<String> = if p_str.is_empty() {
                    Vec::new()
                } else {
                    p_str.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
                };
                (n.trim().to_string(), params)
            } else {
                (sig.to_string(), Vec::new())
            };
            let body: Vec<String> = lines[pc + 1..end_idx].iter().map(|s| s.to_string()).collect();
            env.funcs.insert(fn_name, FuncDef { params, body });
            pc = end_idx + 1;
        } else if let Some(rest) = raw.strip_prefix("call ") {
            let rest = rest.trim();
            if rest.contains('(') {
                let _ = eval_str(rest, env).map_err(err_at)?;
            } else {
                let _ = call_function(rest, Vec::new(), env).map_err(err_at)?;
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("for ") {
            let end_idx = find_matching_end(lines, pc + 1, base_line)?;
            if let Some((var_s, iter_s)) = rest.split_once(" in ") {
                let var = var_s.trim().to_string();
                let iter_val = eval_str(iter_s.trim(), env).map_err(err_at)?;
                let items: Vec<Value> = match iter_val {
                    Value::List(v) => v,
                    Value::Str(s) => s.chars().map(|c| Value::Str(c.to_string())).collect(),
                    _ => Vec::new(),
                };
                for item in items {
                    env.define_var(&var, item);
                    match exec_block(&lines[pc + 1..end_idx], base_line + pc + 1, env)? {
                        Flow::None | Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(v) => return Ok(Flow::Return(v)),
                        Flow::Abort => return Ok(Flow::Abort),
                    }
                }
            } else {
                let (lhs, rhs) = rest
                    .split_once('=')
                    .ok_or_else(|| err_at(format!("Expected '=' or 'in' in 'for': {}", raw)))?;
                let (start_s, after_to) = rhs
                    .split_once(" to ")
                    .ok_or_else(|| err_at(format!("Expected 'to' in 'for': {}", raw)))?;
                let (end_s, step_v) = if let Some((es, st)) = after_to.split_once(" step ") {
                    (es.trim(), eval_str(st.trim(), env).map_err(err_at)?.as_int())
                } else {
                    (after_to.trim(), 1i64)
                };
                let var = lhs.trim().to_string();
                let start_v = eval_str(start_s.trim(), env).map_err(err_at)?.as_int();
                let end_v = eval_str(end_s, env).map_err(err_at)?.as_int();
                if step_v != 0 {
                    let mut cur = start_v;
                    while (step_v > 0 && cur <= end_v) || (step_v < 0 && cur >= end_v) {
                        env.define_var(&var, Value::Num(cur as f64));
                        match exec_block(&lines[pc + 1..end_idx], base_line + pc + 1, env)? {
                            Flow::None | Flow::Continue => {}
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                            Flow::Abort => return Ok(Flow::Abort),
                        }
                        cur += step_v;
                    }
                }
            }
            pc = end_idx + 1;
        } else if let Some((lhs, op, rhs)) = split_assignment(raw) {
            let rhs_val = eval_str(rhs, env).map_err(err_at)?;
            if let Some((arr_name, idx_part)) = lhs.split_once('[') {
                let arr_name = arr_name.trim();
                let idx_expr = idx_part.trim_end_matches(']').trim();
                let idx = eval_str(idx_expr, env).map_err(err_at)?.as_int();
                let cur = match env.get_var(arr_name) {
                    Some(Value::List(v)) => {
                        let i = if idx < 0 { v.len() as i64 + idx } else { idx };
                        if i >= 0 && (i as usize) < v.len() { v[i as usize].clone() } else { Value::Null }
                    }
                    _ => return Err(err_at(format!("'{}' is not a list", arr_name))),
                };
                let new_val = apply_compound(cur, op, rhs_val).map_err(err_at)?;
                if let Some(Value::List(v)) = env.get_var_mut(arr_name) {
                    let i = if idx < 0 { v.len() as i64 + idx } else { idx };
                    if i >= 0 && (i as usize) < v.len() {
                        v[i as usize] = new_val;
                    } else {
                        return Err(err_at(format!("List index {} out of bounds", idx)));
                    }
                }
            } else if is_valid_ident(lhs) {
                let cur = env.get_var(lhs).unwrap_or(Value::Num(0.0));
                let new_val = apply_compound(cur, op, rhs_val).map_err(err_at)?;
                env.set_var(lhs, new_val);
            } else {
                return Err(err_at(format!("Invalid assignment target '{}'", lhs)));
            }
            pc += 1;
        } else {
            // Bare expression statement (e.g. function call `gfx_rect(...)` or `foo(1, 2)`)
            let _ = eval_str(raw, env).map_err(err_at)?;
            pc += 1;
        }
    }
    Ok(Flow::None)
}

// ============================= PUBLIC ENTRY POINTS =============================

pub fn run_source(src: &str, cli_args: Vec<String>) {
    let lines: Vec<&str> = src.lines().collect();
    let mut env = Env::new(cli_args);
    let res = exec_block(&lines, 1, &mut env);
    vga_buffer::clear_color();
    if env.gfx_active {
        vga_buffer::redraw_all();
    }
    if let Err(e) = res {
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("ArnsScript error: {}", e);
        vga_buffer::clear_color();
    }
}

pub fn run_file(filename: &str) {
    run_file_with_args(filename, Vec::new());
}

pub fn run_file_with_args(filename: &str, cli_args: Vec<String>) {
    let Some(data) = fs_read_bytes(filename) else {
        println!("Script not found: '{}'", filename);
        return;
    };
    let Ok(src) = core::str::from_utf8(&data) else {
        println!("Cannot run binary file: '{}'", filename);
        return;
    };
    run_source(src, cli_args);
}

/// Interactive ArnsScript 2.0 REPL (`arns` / `script` command).
pub fn repl() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== ArnsScript 2.0 Interactive REPL ===");
    vga_buffer::clear_color();
    println!("Type expressions or statements (if/while/for/fn blocks supported). Type 'exit' to quit.");

    let mut env = Env::new(Vec::new());
    let mut block_buf: Vec<String> = Vec::new();
    let mut block_depth: usize = 0;

    loop {
        if block_depth == 0 {
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            print!("as> ");
        } else {
            vga_buffer::set_color(Color::Yellow, Color::Black);
            print!("... ");
        }
        vga_buffer::clear_color();

        let line = interrupts::read_line_blocking();
        let trimmed = line.trim();
        if block_depth == 0 && (trimmed == "exit" || trimmed == "quit") {
            break;
        }
        if trimmed.is_empty() && block_depth == 0 {
            continue;
        }

        if is_block_opener(trimmed) {
            block_depth += 1;
        } else if trimmed == "end" && block_depth > 0 {
            block_depth -= 1;
        }
        block_buf.push(line);

        if block_depth == 0 {
            let refs: Vec<&str> = block_buf.iter().map(|s| s.as_str()).collect();
            let single_expr = refs.len() == 1
                && !refs[0].trim().starts_with("let ")
                && !refs[0].trim().starts_with("print")
                && !refs[0].trim().starts_with("color ")
                && !refs[0].trim().starts_with("shell ")
                && !refs[0].trim().starts_with("push ")
                && !refs[0].trim().starts_with("pop ")
                && split_assignment(refs[0].trim()).is_none();

            if single_expr {
                match eval_str(refs[0].trim(), &mut env) {
                    Ok(Value::Null) => {}
                    Ok(v) => {
                        vga_buffer::set_color(Color::LightCyan, Color::Black);
                        println!("=> {}", v.as_str());
                        vga_buffer::clear_color();
                    }
                    Err(_) => {
                        if let Err(e) = exec_block(&refs, 1, &mut env) {
                            vga_buffer::set_color(Color::LightRed, Color::Black);
                            println!("Error: {}", e);
                            vga_buffer::clear_color();
                        }
                    }
                }
            } else if let Err(e) = exec_block(&refs, 1, &mut env) {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("Error: {}", e);
                vga_buffer::clear_color();
            }
            block_buf.clear();
        }
    }
    vga_buffer::clear_color();
}
