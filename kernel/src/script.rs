use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, sound};

const MAX_STEPS: usize = 50_000;

#[derive(Clone)]
enum Value {
    Int(i64),
    Str(String),
}

impl Value {
    fn as_int(&self) -> i64 {
        match self {
            Value::Int(n) => *n,
            Value::Str(s) => s.parse::<i64>().unwrap_or(0),
        }
    }

    fn as_str(&self) -> String {
        match self {
            Value::Int(n) => format!("{}", n),
            Value::Str(s) => s.clone(),
        }
    }
}

struct Env {
    vars: BTreeMap<String, Value>,
    steps: usize,
}

impl Env {
    fn new() -> Self {
        Self {
            vars: BTreeMap::new(),
            steps: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Int(i64),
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
            let start = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            if i >= b.len() {
                return Err("Unterminated string literal".to_string());
            }
            let text = core::str::from_utf8(&b[start..i]).unwrap_or("");
            toks.push(Tok::Str(text.to_string()));
            i += 1;
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            let num_str = core::str::from_utf8(&b[start..i]).unwrap_or("0");
            let n = num_str.parse::<i64>().map_err(|_| "Invalid integer".to_string())?;
            toks.push(Tok::Int(n));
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

    fn eval_expr(&mut self, env: &Env) -> Result<Value, String> {
        self.eval_cmp(env)
    }

    fn eval_cmp(&mut self, env: &Env) -> Result<Value, String> {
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
                            let a = left.as_int();
                            let b = right.as_int();
                            match op {
                                Tok::EqEq => a == b,
                                Tok::NotEq => a != b,
                                Tok::Lt => a < b,
                                Tok::Le => a <= b,
                                Tok::Gt => a > b,
                                Tok::Ge => a >= b,
                                _ => false,
                            }
                        }
                    };
                    Value::Int(if res { 1 } else { 0 })
                }
                _ => break,
            };
            left = cmp;
        }
        Ok(left)
    }

    fn eval_add(&mut self, env: &Env) -> Result<Value, String> {
        let mut left = self.eval_mul(env)?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Plus => {
                    self.next();
                    let right = self.eval_mul(env)?;
                    left = match (&left, &right) {
                        (Value::Str(a), _) => Value::Str(format!("{}{}", a, right.as_str())),
                        (_, Value::Str(b)) => Value::Str(format!("{}{}", left.as_str(), b)),
                        _ => Value::Int(left.as_int().wrapping_add(right.as_int())),
                    };
                }
                Tok::Minus => {
                    self.next();
                    let right = self.eval_mul(env)?;
                    left = Value::Int(left.as_int().wrapping_sub(right.as_int()));
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn eval_mul(&mut self, env: &Env) -> Result<Value, String> {
        let mut left = self.eval_unary(env)?;
        while let Some(op) = self.peek().cloned() {
            match op {
                Tok::Star => {
                    self.next();
                    let right = self.eval_unary(env)?;
                    left = Value::Int(left.as_int().wrapping_mul(right.as_int()));
                }
                Tok::Slash => {
                    self.next();
                    let right = self.eval_unary(env)?;
                    let r = right.as_int();
                    if r == 0 {
                        return Err("Division by zero".to_string());
                    }
                    left = Value::Int(left.as_int() / r);
                }
                Tok::Percent => {
                    self.next();
                    let right = self.eval_unary(env)?;
                    let r = right.as_int();
                    if r == 0 {
                        return Err("Modulo by zero".to_string());
                    }
                    left = Value::Int(left.as_int() % r);
                }
                _ => break,
            }
        }
        Ok(left)
    }

    fn eval_unary(&mut self, env: &Env) -> Result<Value, String> {
        if let Some(Tok::Minus) = self.peek() {
            self.next();
            let v = self.eval_unary(env)?;
            return Ok(Value::Int(v.as_int().wrapping_neg()));
        }
        self.eval_atom(env)
    }

    fn eval_atom(&mut self, env: &Env) -> Result<Value, String> {
        match self.next().cloned() {
            Some(Tok::Int(n)) => Ok(Value::Int(n)),
            Some(Tok::Str(s)) => Ok(Value::Str(s)),
            Some(Tok::Ident(name)) => Ok(env.vars.get(&name).cloned().unwrap_or(Value::Int(0))),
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

fn eval_str(expr: &str, env: &Env) -> Result<Value, String> {
    let toks = tokenize(expr)?;
    if toks.is_empty() {
        return Ok(Value::Int(0));
    }
    let mut p = Parser { toks: &toks, pos: 0 };
    p.eval_expr(env)
}

fn find_matching_end(lines: &[&str], start: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    for i in start..lines.len() {
        let l = lines[i].trim();
        if l.starts_with("if ") || l.starts_with("while ") || l.starts_with("for ") {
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
            let val = if let Ok(n) = trimmed.parse::<i64>() {
                Value::Int(n)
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
                env.vars.insert(var.clone(), Value::Int(cur));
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
