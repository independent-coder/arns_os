use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, sound};

const MAX_STEPS: usize = 50_000;

#[derive(Clone)]
enum Value {
    Num(f64),
    Str(String),
}

fn format_num(n: f64) -> String {
    let rounded = if n >= 0.0 { (n + 0.5) as i64 } else { (n - 0.5) as i64 };
    if (n - rounded as f64).abs() < 1e-9 {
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
            Value::Num(n) => *n,
            Value::Str(s) => s.parse::<f64>().unwrap_or(0.0),
        }
    }

    fn as_int(&self) -> i64 {
        self.as_num() as i64
    }

    fn as_str(&self) -> String {
        match self {
            Value::Num(n) => format_num(*n),
            Value::Str(s) => s.clone(),
        }
    }
}

struct Env {
    vars: BTreeMap<String, Value>,
    funcs: BTreeMap<String, Vec<String>>,
    rng: u64,
    steps: usize,
}

impl Env {
    fn new() -> Self {
        let seed = interrupts::ticks()
            .wrapping_mul(6364136223846793005)
            ^ unsafe { core::arch::x86_64::_rdtsc() }
            ^ 0x9E37_79B9_7F4A_7C15;
        Self {
            vars: BTreeMap::new(),
            funcs: BTreeMap::new(),
            rng: if seed == 0 { 1 } else { seed },
            steps: 0,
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
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Str(String),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    LParen,
    RParen,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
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
        if c == b'#' {
            break;
        }
        if c == b'"' {
            i += 1;
            let mut text = String::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => text.push('\n'),
                        b't' => text.push_str("    "),
                        b'"' => text.push('"'),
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
            toks.push(Tok::Ident(id.to_string()));
            continue;
        }
        let next = b.get(i + 1).copied().unwrap_or(0);
        match (c, next) {
            (b'=', b'=') => { toks.push(Tok::EqEq); i += 2; }
            (b'!', b'=') => { toks.push(Tok::NotEq); i += 2; }
            (b'<', b'=') => { toks.push(Tok::Le); i += 2; }
            (b'>', b'=') => { toks.push(Tok::Ge); i += 2; }
            (b'<', _) => { toks.push(Tok::Lt); i += 1; }
            (b'>', _) => { toks.push(Tok::Gt); i += 1; }
            (b'+', _) => { toks.push(Tok::Plus); i += 1; }
            (b'-', _) => { toks.push(Tok::Minus); i += 1; }
            (b'*', _) => { toks.push(Tok::Star); i += 1; }
            (b'/', _) => { toks.push(Tok::Slash); i += 1; }
            (b'%', _) => { toks.push(Tok::Percent); i += 1; }
            (b'(', _) => { toks.push(Tok::LParen); i += 1; }
            (b')', _) => { toks.push(Tok::RParen); i += 1; }
            (b',', _) => { toks.push(Tok::Comma); i += 1; }
            _ => return Err(format!("Unexpected character '{}'", c as char)),
        }
    }
    Ok(toks)
}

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
        self.eval_cmp(env)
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
                    Value::Num(if res { 1.0 } else { 0.0 })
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
        let mut left = self.eval_unary(env)?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Star => {
                    self.next();
                    let right = self.eval_unary(env)?;
                    left = Value::Num(left.as_num() * right.as_num());
                }
                Tok::Slash => {
                    self.next();
                    let right = self.eval_unary(env)?;
                    let r = right.as_num();
                    if r == 0.0 {
                        return Err("Division by zero".to_string());
                    }
                    left = Value::Num(left.as_num() / r);
                }
                Tok::Percent => {
                    self.next();
                    let right = self.eval_unary(env)?;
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

    fn eval_unary(&mut self, env: &mut Env) -> Result<Value, String> {
        if let Some(Tok::Minus) = self.peek() {
            self.next();
            let v = self.eval_unary(env)?;
            return Ok(Value::Num(-v.as_num()));
        }
        self.eval_atom(env)
    }

    fn eval_atom(&mut self, env: &mut Env) -> Result<Value, String> {
        match self.next().cloned() {
            Some(Tok::Num(n)) => Ok(Value::Num(n)),
            Some(Tok::Str(s)) => Ok(Value::Str(s)),
            Some(Tok::Ident(name)) => {
                if name == "rand" && self.peek() == Some(&Tok::LParen) {
                    self.next(); // consume '('
                    let a = self.eval_expr(env)?.as_int();
                    let val = if self.peek() == Some(&Tok::Comma) {
                        self.next(); // consume ','
                        let b = self.eval_expr(env)?.as_int();
                        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                        let span = (hi - lo + 1).max(1) as u64;
                        lo + (env.next_rand() % span) as i64
                    } else {
                        let span = a.max(1) as u64;
                        (env.next_rand() % span) as i64
                    };
                    if self.next() != Some(&Tok::RParen) {
                        return Err("Expected ')' after rand(...)".to_string());
                    }
                    Ok(Value::Num(val as f64))
                } else {
                    Ok(env.vars.get(&name).cloned().unwrap_or(Value::Num(0.0)))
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
        return Ok(Value::Num(0.0));
    }
    let mut p = Parser { toks: &toks, pos: 0 };
    p.eval_expr(env)
}

fn find_matching_end(lines: &[&str], start: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for i in start..lines.len() {
        let l = lines[i].trim();
        if l.starts_with("if ") || l.starts_with("while ") || l.starts_with("for ") || l.starts_with("fn ") {
            depth += 1;
        } else if l == "end" {
            if depth == 0 {
                return Ok(i);
            }
            depth -= 1;
        }
    }
    Err(format!("Missing 'end' for block at line {}", start))
}

fn find_else_or_end(lines: &[&str], start: usize) -> Result<(Option<usize>, usize), String> {
    let mut depth = 0usize;
    let mut else_idx = None;
    for i in start..lines.len() {
        let l = lines[i].trim();
        if l.starts_with("if ") || l.starts_with("while ") || l.starts_with("for ") {
            depth += 1;
        } else if l == "else" && depth == 0 && else_idx.is_none() {
            else_idx = Some(i);
        } else if l == "end" {
            if depth == 0 {
                return Ok((else_idx, i));
            }
            depth -= 1;
        }
    }
    Err(format!("Missing 'end' for 'if' at line {}", start))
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

fn exec_block(lines: &[&str], env: &mut Env) -> Result<(), String> {
    let mut pc = 0usize;
    while pc < lines.len() {
        env.steps += 1;
        if env.steps > MAX_STEPS {
            return Err("Execution step limit exceeded (infinite loop?)".to_string());
        }

        let raw = lines[pc].trim();
        // Strip comments outside quotes if line starts with #
        if raw.is_empty() || raw.starts_with('#') {
            pc += 1;
            continue;
        }

        if let Some(rest) = raw.strip_prefix("let ") {
            let (name, expr) = rest
                .split_once('=')
                .ok_or_else(|| format!("Syntax error in 'let' at: {}", raw))?;
            let val = eval_str(expr.trim(), env)?;
            env.vars.insert(name.trim().to_string(), val);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("print ") {
            let toks = tokenize(rest)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            while p.pos < p.toks.len() {
                if p.peek() == Some(&Tok::Comma) {
                    p.next();
                    continue;
                }
                let val = p.eval_expr(env)?;
                print!("{}", val.as_str());
            }
            println!();
            pc += 1;
        } else if raw == "print" {
            println!();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("input ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts
                .next()
                .ok_or_else(|| format!("Usage: input <var> [\"prompt\"]"))?
                .trim();
            if let Some(prompt_expr) = parts.next() {
                let p = eval_str(prompt_expr.trim(), env)?;
                print!("{}", p.as_str());
            }
            let entered = interrupts::read_line_blocking();
            let trimmed = entered.trim();
            let val = if let Ok(n) = trimmed.parse::<f64>() {
                Value::Num(n)
            } else {
                Value::Str(trimmed.to_string())
            };
            env.vars.insert(var.to_string(), val);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("beep ") {
            let toks = tokenize(rest)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let freq = p.eval_expr(env)?.as_int().clamp(20, 20_000) as u32;
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            let ms = if p.pos < p.toks.len() {
                p.eval_expr(env)?.as_int().clamp(10, 5000) as u32
            } else {
                120
            };
            sound::play_tone(freq, ms);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("sleep ") {
            let ticks = eval_str(rest, env)?.as_int().clamp(0, 600) as u64;
            sleep_ticks(ticks);
            pc += 1;
        } else if raw == "clear" {
            vga_buffer::clear_screen();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("table ") {
            let toks = tokenize(rest)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let mut row_strs: Vec<String> = Vec::new();
            while p.pos < p.toks.len() {
                row_strs.push(p.eval_expr(env)?.as_str());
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
            let host = eval_str(rest.trim(), env)?.as_str();
            crate::net::ping(&host);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("dns ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts
                .next()
                .ok_or_else(|| "Usage: dns <var> <host>".to_string())?
                .trim();
            let host_expr = parts
                .next()
                .ok_or_else(|| "Usage: dns <var> <host>".to_string())?
                .trim();
            let host = eval_str(host_expr, env)?.as_str();
            let ip_str = match crate::net::dns_resolve(&host) {
                Some(ip) => format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                None => String::new(),
            };
            env.vars.insert(var.to_string(), Value::Str(ip_str));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("fetch ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts
                .next()
                .ok_or_else(|| "Usage: fetch <var> <url>".to_string())?
                .trim();
            let url_expr = parts
                .next()
                .ok_or_else(|| "Usage: fetch <var> <url>".to_string())?
                .trim();
            let url = eval_str(url_expr, env)?.as_str();
            let body = match crate::http::fetch_body(&url) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => String::new(),
            };
            env.vars.insert(var.to_string(), Value::Str(body));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("download ") {
            let trimmed = rest.trim();
            if let Some(url_part) = trimmed
                .strip_suffix("> view")
                .or_else(|| trimmed.strip_suffix(">view"))
            {
                let url = eval_str(url_part.trim().trim_end_matches(',').trim(), env)?.as_str();
                if let Some(bytes) = crate::http::fetch_body(&url) {
                    let short = url.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("RAM");
                    crate::viewer::start_from_bytes(short, &bytes);
                } else {
                    println!("Download failed for '{}'.", url);
                }
                pc += 1;
                continue;
            }
            let toks = tokenize(rest)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let url = p.eval_expr(env)?.as_str();
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            if p.pos >= p.toks.len() {
                return Err("Usage: download <url> <filename | > view>".to_string());
            }
            let fname = p.eval_expr(env)?.as_str();
            if let Some(bytes) = crate::http::fetch_body(&url) {
                let len = bytes.len();
                crate::ramfs::write(&fname, &bytes);
                println!("Downloaded '{}' ({} B).", fname, len);
            } else {
                println!("Download failed for '{}'.", url);
            }
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("read ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            let var = parts
                .next()
                .ok_or_else(|| "Usage: read <var> <filename>".to_string())?
                .trim();
            let fname_expr = parts
                .next()
                .ok_or_else(|| "Usage: read <var> <filename>".to_string())?
                .trim();
            let fname = eval_str(fname_expr, env)?.as_str();
            let text = match crate::ramfs::read(&fname) {
                Some(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                None => String::new(),
            };
            env.vars.insert(var.to_string(), Value::Str(text));
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("write ") {
            let toks = tokenize(rest)?;
            let mut p = Parser { toks: &toks, pos: 0 };
            let fname = p.eval_expr(env)?.as_str();
            if p.peek() == Some(&Tok::Comma) {
                p.next();
            }
            if p.pos >= p.toks.len() {
                return Err("Usage: write <filename> <content>".to_string());
            }
            let content = p.eval_expr(env)?.as_str();
            crate::ramfs::write(&fname, content.as_bytes());
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("view ") {
            let fname = eval_str(rest.trim(), env)?.as_str();
            crate::viewer::start(&fname);
            pc += 1;
        } else if raw == "raster" {
            crate::raster::start();
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("bitblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 6 {
                return Err("Usage: bitblt dx dy w h sx sy [copy|xor|and|or|not|invert]".to_string());
            }
            let dx = eval_str(parts[0], env)?.as_int() as isize;
            let dy = eval_str(parts[1], env)?.as_int() as isize;
            let w = eval_str(parts[2], env)?.as_int().max(0) as usize;
            let h = eval_str(parts[3], env)?.as_int().max(0) as usize;
            let sx = eval_str(parts[4], env)?.as_int() as isize;
            let sy = eval_str(parts[5], env)?.as_int() as isize;
            let rop = crate::raster::parse_rop(parts.get(6).copied().unwrap_or("copy"));
            crate::raster::script_bitblt(dx, dy, w, h, sx, sy, rop);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("patblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 7 {
                return Err("Usage: patblt x y w h r g b [copy|xor|and|or|not|invert]".to_string());
            }
            let x = eval_str(parts[0], env)?.as_int().max(0) as usize;
            let y = eval_str(parts[1], env)?.as_int().max(0) as usize;
            let w = eval_str(parts[2], env)?.as_int().max(0) as usize;
            let h = eval_str(parts[3], env)?.as_int().max(0) as usize;
            let r = eval_str(parts[4], env)?.as_int().clamp(0, 255) as u8;
            let g = eval_str(parts[5], env)?.as_int().clamp(0, 255) as u8;
            let b = eval_str(parts[6], env)?.as_int().clamp(0, 255) as u8;
            let rop = crate::raster::parse_rop(parts.get(7).copied().unwrap_or("copy"));
            crate::raster::script_patblt(x, y, w, h, r, g, b, rop);
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("stretchblt ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() < 8 {
                return Err("Usage: stretchblt dx dy dw dh sx sy sw sh [copy|xor|and|or|not|invert]".to_string());
            }
            let dx = eval_str(parts[0], env)?.as_int().max(0) as usize;
            let dy = eval_str(parts[1], env)?.as_int().max(0) as usize;
            let dw = eval_str(parts[2], env)?.as_int().max(0) as usize;
            let dh = eval_str(parts[3], env)?.as_int().max(0) as usize;
            let sx = eval_str(parts[4], env)?.as_int().max(0) as usize;
            let sy = eval_str(parts[5], env)?.as_int().max(0) as usize;
            let sw = eval_str(parts[6], env)?.as_int().max(0) as usize;
            let sh = eval_str(parts[7], env)?.as_int().max(0) as usize;
            let rop = crate::raster::parse_rop(parts.get(8).copied().unwrap_or("copy"));
            crate::raster::script_stretchblt(dx, dy, dw, dh, sx, sy, sw, sh, rop);
            pc += 1;
        } else if let Some(cond_str) = raw.strip_prefix("if ") {
            let (else_idx, end_idx) = find_else_or_end(lines, pc + 1)?;
            let cond = eval_str(cond_str, env)?.as_int() != 0;
            if cond {
                let stop = else_idx.unwrap_or(end_idx);
                exec_block(&lines[pc + 1..stop], env)?;
            } else if let Some(ei) = else_idx {
                exec_block(&lines[ei + 1..end_idx], env)?;
            }
            pc = end_idx + 1;
        } else if let Some(cond_str) = raw.strip_prefix("while ") {
            let end_idx = find_matching_end(lines, pc + 1)?;
            while eval_str(cond_str, env)?.as_int() != 0 {
                env.steps += 1;
                if env.steps > MAX_STEPS {
                    return Err("Execution step limit exceeded (infinite loop?)".to_string());
                }
                exec_block(&lines[pc + 1..end_idx], env)?;
            }
            pc = end_idx + 1;
        } else if let Some(name) = raw.strip_prefix("fn ") {
            let end_idx = find_matching_end(lines, pc + 1)?;
            let fn_name = name.trim().trim_end_matches("()").trim().to_string();
            let body: Vec<String> = lines[pc + 1..end_idx]
                .iter()
                .map(|s| s.to_string())
                .collect();
            env.funcs.insert(fn_name, body);
            pc = end_idx + 1;
        } else if let Some(name) = raw.strip_prefix("call ") {
            let fn_name = name.trim().trim_end_matches("()").trim();
            let body = env
                .funcs
                .get(fn_name)
                .cloned()
                .ok_or_else(|| format!("Undefined function '{}'", fn_name))?;
            let refs: Vec<&str> = body.iter().map(|s| s.as_str()).collect();
            exec_block(&refs, env)?;
            pc += 1;
        } else if let Some(rest) = raw.strip_prefix("for ") {
            let end_idx = find_matching_end(lines, pc + 1)?;
            let (lhs, rhs) = rest
                .split_once('=')
                .ok_or_else(|| format!("Expected '=' in 'for': {}", raw))?;
            let (start_s, end_s) = rhs
                .split_once(" to ")
                .ok_or_else(|| format!("Expected 'to' in 'for': {}", raw))?;
            let var = lhs.trim().to_string();
            let start_v = eval_str(start_s.trim(), env)?.as_int();
            let end_v = eval_str(end_s.trim(), env)?.as_int();
            for cur in start_v..=end_v {
                env.vars.insert(var.clone(), Value::Num(cur as f64));
                exec_block(&lines[pc + 1..end_idx], env)?;
            }
            pc = end_idx + 1;
        } else {
            return Err(format!("Unknown statement: '{}'", raw));
        }
    }
    Ok(())
}

pub fn run_file(filename: &str) {
    let Some(data) = crate::ramfs::read(filename) else {
        println!("Script not found: '{}'", filename);
        return;
    };
    let Ok(src) = core::str::from_utf8(&data) else {
        println!("Cannot run binary file: '{}'", filename);
        return;
    };

    let lines: Vec<&str> = src.lines().collect();
    let mut env = Env::new();
    if let Err(e) = exec_block(&lines, &mut env) {
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("ArnsScript error: {}", e);
        vga_buffer::clear_color();
    }
}
