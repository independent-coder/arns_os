//! Self-Hosting ArnsScript -> Native x86_64 ELF64 Compiler.
//!
//! Supported subset of ArnsScript:
//! - `let x = <expr>` / `x = <expr>` (64-bit signed integer variables)
//! - `if <cond> { ... } [else { ... }]`
//! - `while <cond> { ... }`
//! - `fn name(a, b, ...) { ... return <expr> }` (supports recursion!)
//! - Full expression precedence: `||`, `&&`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `+`, `-`, `*`, `/`, `%`, unary `-`/`!`
//! - Ring 3 syscall builtins: `print`, `println`, `fb_rect`, `fb_text`, `beep`, `sleep`, `ticks`, `uptime_ms`, `getpid`, `read_key`, `wait_key`, `exit`.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::x86::{CodeBuf, Label, Reg};

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Int(i64),
    Str(String),
    Let,
    Fn,
    If,
    Else,
    While,
    For,
    In,
    Return,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    DotDot,
    Comma,
    Semi,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Eof,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments: // or #
        if c == b'#' || (c == b'/' && i + 1 < b.len() && b[i + 1] == b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // String literal
        if c == b'"' {
            i += 1;
            let mut s = String::new();
            while i < b.len() && b[i] != b'"' {
                if b[i] == b'\\' && i + 1 < b.len() {
                    i += 1;
                    match b[i] {
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        other => s.push(other as char),
                    }
                } else {
                    s.push(b[i] as char);
                }
                i += 1;
            }
            if i >= b.len() {
                return Err("Unterminated string literal".to_string());
            }
            i += 1;
            out.push(Tok::Str(s));
            continue;
        }
        // Number (decimal or 0x hex)
        if c.is_ascii_digit() {
            if c == b'0' && i + 1 < b.len() && (b[i + 1] == b'x' || b[i + 1] == b'X') {
                i += 2;
                let mut val: i64 = 0;
                while i < b.len() && b[i].is_ascii_hexdigit() {
                    let d = match b[i] {
                        b'0'..=b'9' => (b[i] - b'0') as i64,
                        b'a'..=b'f' => (b[i] - b'a' + 10) as i64,
                        b'A'..=b'F' => (b[i] - b'A' + 10) as i64,
                        _ => 0,
                    };
                    val = val.wrapping_mul(16).wrapping_add(d);
                    i += 1;
                }
                out.push(Tok::Int(val));
            } else {
                let mut val: i64 = 0;
                while i < b.len() && b[i].is_ascii_digit() {
                    val = val.wrapping_mul(10).wrapping_add((b[i] - b'0') as i64);
                    i += 1;
                }
                out.push(Tok::Int(val));
            }
            continue;
        }
        // Identifier / keyword
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let word = core::str::from_utf8(&b[st..i]).unwrap_or("");
            let tok = match word {
                "let" => Tok::Let,
                "fn" => Tok::Fn,
                "if" => Tok::If,
                "else" => Tok::Else,
                "while" => Tok::While,
                "for" => Tok::For,
                "in" => Tok::In,
                "return" => Tok::Return,
                "true" => Tok::Int(1),
                "false" => Tok::Int(0),
                _ => Tok::Ident(word.to_string()),
            };
            out.push(tok);
            continue;
        }
        // 2-char operators
        if i + 1 < b.len() {
            let pair = (c, b[i + 1]);
            let two = match pair {
                (b'=', b'=') => Some(Tok::Eq),
                (b'!', b'=') => Some(Tok::Ne),
                (b'<', b'=') => Some(Tok::Le),
                (b'>', b'=') => Some(Tok::Ge),
                (b'&', b'&') => Some(Tok::AndAnd),
                (b'|', b'|') => Some(Tok::OrOr),
                (b'.', b'.') => Some(Tok::DotDot),
                _ => None,
            };
            if let Some(t) = two {
                out.push(t);
                i += 2;
                continue;
            }
        }
        let single = match c {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b';' => Tok::Semi,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'=' => Tok::Assign,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'!' => Tok::Bang,
            _ => return Err(format!("Unexpected character '{}'", c as char)),
        };
        out.push(single);
        i += 1;
    }
    out.push(Tok::Eof);
    Ok(out)
}

#[derive(Clone)]
enum Expr {
    Int(i64),
    Str(String),
    Var(String),
    Index(String, alloc::boxed::Box<Expr>),
    UnaryNeg(alloc::boxed::Box<Expr>),
    UnaryNot(alloc::boxed::Box<Expr>),
    Bin(BinOp, alloc::boxed::Box<Expr>, alloc::boxed::Box<Expr>),
    Call(String, Vec<Expr>),
}

#[derive(Clone, Copy)]
enum BinOp {
    Add, Sub, Mul, Div, Mod,
    Eq, Ne, Lt, Le, Gt, Ge,
    And, Or,
}

enum Stmt {
    Let(String, Expr),
    ArrayDecl(String, usize),
    Assign(String, Expr),
    IndexAssign(String, Expr, Expr),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    For(String, Expr, Expr, Vec<Stmt>),
    Return(Option<Expr>),
    Expr(Expr),
}

struct FnDef {
    name: String,
    params: Vec<String>,
    body: Vec<Stmt>,
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> &Tok {
        self.toks.get(self.pos).unwrap_or(&Tok::Eof)
    }

    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        if self.pos < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn eat(&mut self, expected: &Tok) -> bool {
        if self.peek() == expected {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &Tok) -> Result<(), String> {
        if self.eat(expected) {
            Ok(())
        } else {
            Err(format!("Expected {:?}, got {:?}", expected, self.peek()))
        }
    }

    fn parse_program(&mut self) -> Result<(Vec<FnDef>, Vec<Stmt>), String> {
        let mut fns = Vec::new();
        let mut top = Vec::new();
        while *self.peek() != Tok::Eof {
            if self.eat(&Tok::Semi) {
                continue;
            }
            if *self.peek() == Tok::Fn {
                fns.push(self.parse_fn()?);
            } else {
                top.push(self.parse_stmt()?);
            }
        }
        Ok((fns, top))
    }

    fn parse_fn(&mut self) -> Result<FnDef, String> {
        self.expect(&Tok::Fn)?;
        let name = match self.next() {
            Tok::Ident(s) => s,
            other => return Err(format!("Expected fn name, got {:?}", other)),
        };
        self.expect(&Tok::LParen)?;
        let mut params = Vec::new();
        if *self.peek() != Tok::RParen {
            loop {
                match self.next() {
                    Tok::Ident(p) => params.push(p),
                    other => return Err(format!("Expected param name, got {:?}", other)),
                }
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        self.expect(&Tok::RParen)?;
        let body = self.parse_block()?;
        Ok(FnDef { name, params, body })
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.expect(&Tok::LBrace)?;
        let mut stmts = Vec::new();
        while *self.peek() != Tok::RBrace && *self.peek() != Tok::Eof {
            if self.eat(&Tok::Semi) {
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        self.expect(&Tok::RBrace)?;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        match self.peek().clone() {
            Tok::Let => {
                self.next();
                let name = match self.next() {
                    Tok::Ident(s) => s,
                    other => return Err(format!("Expected variable name after let, got {:?}", other)),
                };
                self.expect(&Tok::Assign)?;
                if self.eat(&Tok::LBracket) {
                    // `let arr = [0; N]`
                    let _init = self.parse_expr()?;
                    self.expect(&Tok::Semi)?;
                    let count = match self.next() {
                        Tok::Int(n) if n > 0 && n <= 4096 => n as usize,
                        other => return Err(format!("Expected array size 1..=4096, got {:?}", other)),
                    };
                    self.expect(&Tok::RBracket)?;
                    self.eat(&Tok::Semi);
                    Ok(Stmt::ArrayDecl(name, count))
                } else {
                    let e = self.parse_expr()?;
                    self.eat(&Tok::Semi);
                    Ok(Stmt::Let(name, e))
                }
            }
            Tok::For => {
                self.next();
                let var = match self.next() {
                    Tok::Ident(s) => s,
                    other => return Err(format!("Expected loop variable after for, got {:?}", other)),
                };
                self.expect(&Tok::In)?;
                let start = self.parse_expr()?;
                self.expect(&Tok::DotDot)?;
                let end = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::For(var, start, end, body))
            }
            Tok::If => {
                self.next();
                let cond = self.parse_expr()?;
                let then_b = self.parse_block()?;
                let else_b = if self.eat(&Tok::Else) {
                    if *self.peek() == Tok::If {
                        alloc::vec![self.parse_stmt()?]
                    } else {
                        self.parse_block()?
                    }
                } else {
                    Vec::new()
                };
                Ok(Stmt::If(cond, then_b, else_b))
            }
            Tok::While => {
                self.next();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::While(cond, body))
            }
            Tok::Return => {
                self.next();
                if matches!(self.peek(), Tok::Semi | Tok::RBrace | Tok::Eof) {
                    self.eat(&Tok::Semi);
                    Ok(Stmt::Return(None))
                } else {
                    let e = self.parse_expr()?;
                    self.eat(&Tok::Semi);
                    Ok(Stmt::Return(Some(e)))
                }
            }
            Tok::Ident(name) => {
                if self.toks.get(self.pos + 1) == Some(&Tok::Assign) {
                    self.pos += 2;
                    let e = self.parse_expr()?;
                    self.eat(&Tok::Semi);
                    Ok(Stmt::Assign(name, e))
                } else if self.toks.get(self.pos + 1) == Some(&Tok::LBracket) {
                    let saved = self.pos;
                    self.pos += 2;
                    let idx = self.parse_expr()?;
                    if self.eat(&Tok::RBracket) && self.eat(&Tok::Assign) {
                        let val = self.parse_expr()?;
                        self.eat(&Tok::Semi);
                        Ok(Stmt::IndexAssign(name, idx, val))
                    } else {
                        self.pos = saved;
                        let e = self.parse_expr()?;
                        self.eat(&Tok::Semi);
                        Ok(Stmt::Expr(e))
                    }
                } else {
                    let e = self.parse_expr()?;
                    self.eat(&Tok::Semi);
                    Ok(Stmt::Expr(e))
                }
            }
            _ => {
                let e = self.parse_expr()?;
                self.eat(&Tok::Semi);
                Ok(Stmt::Expr(e))
            }
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_and()?;
        while self.eat(&Tok::OrOr) {
            let rhs = self.parse_and()?;
            lhs = Expr::Bin(BinOp::Or, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_cmp()?;
        while self.eat(&Tok::AndAnd) {
            let rhs = self.parse_cmp()?;
            lhs = Expr::Bin(BinOp::And, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            let op = match self.peek() {
                Tok::Eq => BinOp::Eq,
                Tok::Ne => BinOp::Ne,
                Tok::Lt => BinOp::Lt,
                Tok::Le => BinOp::Le,
                Tok::Gt => BinOp::Gt,
                Tok::Ge => BinOp::Ge,
                _ => break,
            };
            self.next();
            let rhs = self.parse_add()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Tok::Plus => BinOp::Add,
                Tok::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let rhs = self.parse_mul()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Tok::Star => BinOp::Mul,
                Tok::Slash => BinOp::Div,
                Tok::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = Expr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.eat(&Tok::Minus) {
            return Ok(Expr::UnaryNeg(alloc::boxed::Box::new(self.parse_unary()?)));
        }
        if self.eat(&Tok::Bang) {
            return Ok(Expr::UnaryNot(alloc::boxed::Box::new(self.parse_unary()?)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Tok::Int(v) => Ok(Expr::Int(v)),
            Tok::Str(s) => Ok(Expr::Str(s)),
            Tok::LParen => {
                let e = self.parse_expr()?;
                self.expect(&Tok::RParen)?;
                Ok(e)
            }
            Tok::Ident(name) => {
                if self.eat(&Tok::LParen) {
                    let mut args = Vec::new();
                    if *self.peek() != Tok::RParen {
                        loop {
                            args.push(self.parse_expr()?);
                            if !self.eat(&Tok::Comma) {
                                break;
                            }
                        }
                    }
                    self.expect(&Tok::RParen)?;
                    Ok(Expr::Call(name, args))
                } else if self.eat(&Tok::LBracket) {
                    let idx = self.parse_expr()?;
                    self.expect(&Tok::RBracket)?;
                    Ok(Expr::Index(name, alloc::boxed::Box::new(idx)))
                } else {
                    Ok(Expr::Var(name))
                }
            }
            other => Err(format!("Unexpected token in expression: {:?}", other)),
        }
    }
}

struct Codegen {
    buf: CodeBuf,
    fn_labels: BTreeMap<String, (Label, usize)>,
    print_i64_lbl: Label,
}

struct FnScope {
    locals: BTreeMap<String, i32>,
    arrays: BTreeMap<String, (i32, usize)>,
    next_slot: i32,
    epilogue: Label,
}

impl FnScope {
    fn new(epilogue: Label) -> Self {
        Self {
            locals: BTreeMap::new(),
            arrays: BTreeMap::new(),
            next_slot: -8,
            epilogue,
        }
    }

    fn alloc_local(&mut self, name: &str) -> i32 {
        if let Some(&off) = self.locals.get(name) {
            return off;
        }
        let off = self.next_slot;
        self.next_slot -= 8;
        self.locals.insert(name.to_string(), off);
        off
    }

    fn alloc_array(&mut self, name: &str, count: usize) -> i32 {
        if let Some(&(off, _)) = self.arrays.get(name) {
            return off;
        }
        // Allocate `count` 8-byte slots; lowest address is `next_slot - (count - 1) * 8`
        let base_off = self.next_slot - ((count as i32) - 1) * 8;
        self.next_slot = base_off - 8;
        self.arrays.insert(name.to_string(), (base_off, count));
        base_off
    }
}

fn collect_locals(stmts: &[Stmt], sc: &mut FnScope) {
    for st in stmts {
        match st {
            Stmt::Let(n, _) | Stmt::Assign(n, _) => {
                sc.alloc_local(n);
            }
            Stmt::ArrayDecl(n, count) => {
                sc.alloc_array(n, *count);
            }
            Stmt::If(_, a, b) => {
                collect_locals(a, sc);
                collect_locals(b, sc);
            }
            Stmt::While(_, b) => collect_locals(b, sc),
            Stmt::For(v, _, _, b) => {
                sc.alloc_local(v);
                sc.alloc_local(&format!("__for_end_{}", v));
                collect_locals(b, sc);
            }
            _ => {}
        }
    }
}

impl Codegen {
    fn compile_fn(&mut self, label: Label, params: &[String], body: &[Stmt], is_entry: bool) -> Result<(), String> {
        let epilogue = self.buf.new_label();
        let mut sc = FnScope::new(epilogue);
        for p in params {
            sc.alloc_local(p);
        }
        collect_locals(body, &mut sc);

        let frame_bytes = (((-sc.next_slot) as u32) + 15) & !15;
        self.buf.bind_label(label);
        self.buf.push_r64(Reg::Rbp);
        self.buf.mov_r64_r64(Reg::Rbp, Reg::Rsp);
        if frame_bytes > 0 {
            self.buf.sub_rsp_imm32(frame_bytes);
        }

        // Copy arguments from System V / internal convention (rdi, rsi, rdx, rcx, r8, r9)
        let arg_regs = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];
        for (i, p) in params.iter().enumerate() {
            if i >= arg_regs.len() {
                return Err("Max 6 function parameters supported".to_string());
            }
            let off = sc.locals[p];
            self.buf.store_rbp(off, arg_regs[i]);
        }

        for st in body {
            self.emit_stmt(st, &sc)?;
        }

        // Default return value 0
        self.buf.mov_r64_imm64(Reg::Rax, 0);
        self.buf.bind_label(epilogue);
        self.buf.mov_r64_r64(Reg::Rsp, Reg::Rbp);
        self.buf.pop_r64(Reg::Rbp);

        if is_entry {
            // SYS_EXIT(rax)
            self.buf.mov_r64_r64(Reg::Rdi, Reg::Rax);
            self.buf.mov_r64_imm64(Reg::Rax, 0);
            self.buf.syscall();
        } else {
            self.buf.ret();
        }
        Ok(())
    }

    fn emit_stmt(&mut self, st: &Stmt, sc: &FnScope) -> Result<(), String> {
        match st {
            Stmt::Let(name, expr) | Stmt::Assign(name, expr) => {
                self.emit_expr(expr, sc)?;
                let off = *sc.locals.get(name).ok_or_else(|| format!("Unknown variable '{}'", name))?;
                self.buf.store_rbp(off, Reg::Rax);
            }
            Stmt::ArrayDecl(name, count) => {
                let &(base_off, _) = sc.arrays.get(name).ok_or_else(|| format!("Unknown array '{}'", name))?;
                self.buf.mov_r64_imm64(Reg::Rax, 0);
                for k in 0..*count {
                    self.buf.store_rbp(base_off + (k as i32) * 8, Reg::Rax);
                }
            }
            Stmt::IndexAssign(name, idx_expr, val_expr) => {
                let &(base_off, _) = sc.arrays.get(name).ok_or_else(|| format!("Undefined array '{}'", name))?;
                self.emit_expr(idx_expr, sc)?;
                self.buf.push_r64(Reg::Rax); // push idx
                self.emit_expr(val_expr, sc)?; // rax = val
                self.buf.pop_r64(Reg::Rdx); // rdx = idx
                self.buf.lea_rbp(Reg::Rcx, base_off); // rcx = &arr[0]
                self.buf.store_rcx_rdx_x8_rax();
            }
            Stmt::For(var, start, end, body) => {
                let var_off = *sc.locals.get(var).ok_or_else(|| format!("Unknown loop var '{}'", var))?;
                let end_key = format!("__for_end_{}", var);
                let end_off = *sc.locals.get(&end_key).ok_or("Missing for end slot")?;
                self.emit_expr(start, sc)?;
                self.buf.store_rbp(var_off, Reg::Rax);
                self.emit_expr(end, sc)?;
                self.buf.store_rbp(end_off, Reg::Rax);

                let lbl_top = self.buf.new_label();
                let lbl_end = self.buf.new_label();
                self.buf.bind_label(lbl_top);
                self.buf.load_rbp(Reg::Rax, var_off);
                self.buf.load_rbp(Reg::Rcx, end_off);
                self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx);
                self.buf.setcc_rax(0x9C); // setl (var < end)
                self.buf.test_r64_r64(Reg::Rax, Reg::Rax);
                self.buf.jz(lbl_end);

                for s in body {
                    self.emit_stmt(s, sc)?;
                }

                self.buf.load_rbp(Reg::Rax, var_off);
                self.buf.mov_r64_imm64(Reg::Rcx, 1);
                self.buf.add_r64_r64(Reg::Rax, Reg::Rcx);
                self.buf.store_rbp(var_off, Reg::Rax);
                self.buf.jmp(lbl_top);
                self.buf.bind_label(lbl_end);
            }
            Stmt::If(cond, then_b, else_b) => {
                let lbl_else = self.buf.new_label();
                let lbl_end = self.buf.new_label();
                self.emit_expr(cond, sc)?;
                self.buf.test_r64_r64(Reg::Rax, Reg::Rax);
                self.buf.jz(lbl_else);
                for s in then_b {
                    self.emit_stmt(s, sc)?;
                }
                if !else_b.is_empty() {
                    self.buf.jmp(lbl_end);
                }
                self.buf.bind_label(lbl_else);
                for s in else_b {
                    self.emit_stmt(s, sc)?;
                }
                self.buf.bind_label(lbl_end);
            }
            Stmt::While(cond, body) => {
                let lbl_top = self.buf.new_label();
                let lbl_end = self.buf.new_label();
                self.buf.bind_label(lbl_top);
                self.emit_expr(cond, sc)?;
                self.buf.test_r64_r64(Reg::Rax, Reg::Rax);
                self.buf.jz(lbl_end);
                for s in body {
                    self.emit_stmt(s, sc)?;
                }
                self.buf.jmp(lbl_top);
                self.buf.bind_label(lbl_end);
            }
            Stmt::Return(expr_opt) => {
                if let Some(e) = expr_opt {
                    self.emit_expr(e, sc)?;
                } else {
                    self.buf.mov_r64_imm64(Reg::Rax, 0);
                }
                self.buf.jmp(sc.epilogue);
            }
            Stmt::Expr(e) => {
                self.emit_expr(e, sc)?;
            }
        }
        Ok(())
    }

    fn emit_expr(&mut self, expr: &Expr, sc: &FnScope) -> Result<(), String> {
        match expr {
            Expr::Int(v) => self.buf.mov_r64_imm64(Reg::Rax, *v as u64),
            Expr::Str(s) => {
                let off = self.buf.add_rodata(s.as_bytes());
                self.buf.mov_r64_rodata_addr(Reg::Rax, off);
            }
            Expr::Var(name) => {
                let off = *sc.locals.get(name).ok_or_else(|| format!("Undefined variable '{}'", name))?;
                self.buf.load_rbp(Reg::Rax, off);
            }
            Expr::Index(name, idx_expr) => {
                let &(base_off, _) = sc.arrays.get(name).ok_or_else(|| format!("Undefined array '{}'", name))?;
                self.emit_expr(idx_expr, sc)?; // rax = idx
                self.buf.lea_rbp(Reg::Rcx, base_off);
                self.buf.load_rcx_rax_x8();
            }
            Expr::UnaryNeg(inner) => {
                self.emit_expr(inner, sc)?;
                self.buf.neg_r64(Reg::Rax);
            }
            Expr::UnaryNot(inner) => {
                self.emit_expr(inner, sc)?;
                self.buf.mov_r64_imm64(Reg::Rcx, 0);
                self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx);
                self.buf.setcc_rax(0x94); // sete
            }
            Expr::Bin(op, lhs, rhs) => {
                self.emit_expr(lhs, sc)?;
                self.buf.push_r64(Reg::Rax);
                self.emit_expr(rhs, sc)?;
                self.buf.mov_r64_r64(Reg::Rcx, Reg::Rax); // rcx = rhs
                self.buf.pop_r64(Reg::Rax); // rax = lhs
                match op {
                    BinOp::Add => self.buf.add_r64_r64(Reg::Rax, Reg::Rcx),
                    BinOp::Sub => self.buf.sub_r64_r64(Reg::Rax, Reg::Rcx),
                    BinOp::Mul => self.buf.imul_r64_r64(Reg::Rax, Reg::Rcx),
                    BinOp::Div => {
                        self.buf.cqo();
                        self.buf.idiv_r64(Reg::Rcx);
                    }
                    BinOp::Mod => {
                        self.buf.cqo();
                        self.buf.idiv_r64(Reg::Rcx);
                        self.buf.mov_r64_r64(Reg::Rax, Reg::Rdx);
                    }
                    BinOp::Eq => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x94); }
                    BinOp::Ne => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x95); }
                    BinOp::Lt => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x9C); }
                    BinOp::Le => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x9E); }
                    BinOp::Gt => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x9F); }
                    BinOp::Ge => { self.buf.cmp_r64_r64(Reg::Rax, Reg::Rcx); self.buf.setcc_rax(0x9D); }
                    BinOp::And => {
                        let lbl_f = self.buf.new_label();
                        let lbl_e = self.buf.new_label();
                        self.buf.test_r64_r64(Reg::Rax, Reg::Rax);
                        self.buf.jz(lbl_f);
                        self.buf.test_r64_r64(Reg::Rcx, Reg::Rcx);
                        self.buf.jz(lbl_f);
                        self.buf.mov_r64_imm64(Reg::Rax, 1);
                        self.buf.jmp(lbl_e);
                        self.buf.bind_label(lbl_f);
                        self.buf.mov_r64_imm64(Reg::Rax, 0);
                        self.buf.bind_label(lbl_e);
                    }
                    BinOp::Or => {
                        let lbl_t = self.buf.new_label();
                        let lbl_e = self.buf.new_label();
                        self.buf.test_r64_r64(Reg::Rax, Reg::Rax);
                        self.buf.jnz(lbl_t);
                        self.buf.test_r64_r64(Reg::Rcx, Reg::Rcx);
                        self.buf.jnz(lbl_t);
                        self.buf.mov_r64_imm64(Reg::Rax, 0);
                        self.buf.jmp(lbl_e);
                        self.buf.bind_label(lbl_t);
                        self.buf.mov_r64_imm64(Reg::Rax, 1);
                        self.buf.bind_label(lbl_e);
                    }
                }
            }
            Expr::Call(name, args) => {
                self.emit_call(name, args, sc)?;
            }
        }
        Ok(())
    }

    fn emit_call(&mut self, name: &str, args: &[Expr], sc: &FnScope) -> Result<(), String> {
        match name {
            "print" | "println" => {
                let nl = name == "println";
                if args.is_empty() {
                    if nl {
                        let off = self.buf.add_rodata(b"\n");
                        self.buf.mov_r64_imm64(Reg::Rdi, 1);
                        self.buf.mov_r64_rodata_addr(Reg::Rsi, off);
                        self.buf.mov_r64_imm64(Reg::Rdx, 1);
                        self.buf.mov_r64_imm64(Reg::Rax, 1);
                        self.buf.syscall();
                    }
                } else {
                    for (idx, a) in args.iter().enumerate() {
                        let is_last = idx + 1 == args.len();
                        if let Expr::Str(s) = a {
                            let mut bytes = s.as_bytes().to_vec();
                            if nl && is_last {
                                bytes.push(b'\n');
                            }
                            let len = bytes.len() as u64;
                            let off = self.buf.add_rodata(&bytes);
                            self.buf.mov_r64_imm64(Reg::Rdi, 1);
                            self.buf.mov_r64_rodata_addr(Reg::Rsi, off);
                            self.buf.mov_r64_imm64(Reg::Rdx, len);
                            self.buf.mov_r64_imm64(Reg::Rax, 1); // SYS_WRITE
                            self.buf.syscall();
                        } else {
                            self.emit_expr(a, sc)?;
                            self.buf.mov_r64_r64(Reg::Rdi, Reg::Rax);
                            self.buf.mov_r64_imm64(Reg::Rsi, if nl && is_last { 1 } else { 0 });
                            self.buf.call(self.print_i64_lbl);
                        }
                    }
                }
                self.buf.mov_r64_imm64(Reg::Rax, 0);
            }
            "exit" => {
                if let Some(a) = args.first() {
                    self.emit_expr(a, sc)?;
                    self.buf.mov_r64_r64(Reg::Rdi, Reg::Rax);
                } else {
                    self.buf.mov_r64_imm64(Reg::Rdi, 0);
                }
                self.buf.mov_r64_imm64(Reg::Rax, 0); // SYS_EXIT
                self.buf.syscall();
            }
            "sleep" | "sleep_ms" => {
                let a = args.first().ok_or("sleep(ms) requires 1 argument")?;
                self.emit_expr(a, sc)?;
                self.buf.mov_r64_r64(Reg::Rdi, Reg::Rax);
                self.buf.mov_r64_imm64(Reg::Rax, 5); // SYS_SLEEP_MS
                self.buf.syscall();
            }
            "beep" => {
                if args.len() != 2 {
                    return Err("beep(hz, ms) requires 2 arguments".to_string());
                }
                self.emit_expr(&args[0], sc)?;
                self.buf.push_r64(Reg::Rax);
                self.emit_expr(&args[1], sc)?;
                self.buf.mov_r64_r64(Reg::Rsi, Reg::Rax);
                self.buf.pop_r64(Reg::Rdi);
                self.buf.mov_r64_imm64(Reg::Rax, 9); // SYS_BEEP
                self.buf.syscall();
            }
            "fb_rect" => {
                if args.len() != 5 {
                    return Err("fb_rect(x, y, w, h, rgb) requires 5 arguments".to_string());
                }
                for a in args {
                    self.emit_expr(a, sc)?;
                    self.buf.push_r64(Reg::Rax);
                }
                self.buf.pop_r64(Reg::R8);  // rgb
                self.buf.pop_r64(Reg::R10); // h
                self.buf.pop_r64(Reg::Rdx); // w
                self.buf.pop_r64(Reg::Rsi); // y
                self.buf.pop_r64(Reg::Rdi); // x
                self.buf.mov_r64_imm64(Reg::Rax, 7); // SYS_FB_RECT
                self.buf.syscall();
            }
            "fb_text" => {
                if args.len() != 4 {
                    return Err("fb_text(x, y, \"str\", rgb) requires 4 arguments".to_string());
                }
                let Expr::Str(ref text) = args[2] else {
                    return Err("fb_text 3rd argument must be a string literal".to_string());
                };
                let off = self.buf.add_rodata(text.as_bytes());
                let len = text.len() as u64;
                self.emit_expr(&args[0], sc)?;
                self.buf.push_r64(Reg::Rax);
                self.emit_expr(&args[1], sc)?;
                self.buf.push_r64(Reg::Rax);
                self.emit_expr(&args[3], sc)?;
                self.buf.mov_r64_r64(Reg::R8, Reg::Rax); // rgb
                self.buf.pop_r64(Reg::Rsi); // y
                self.buf.pop_r64(Reg::Rdi); // x
                self.buf.mov_r64_rodata_addr(Reg::Rdx, off); // ptr
                self.buf.mov_r64_imm64(Reg::R10, len); // len
                self.buf.mov_r64_imm64(Reg::Rax, 8); // SYS_FB_TEXT
                self.buf.syscall();
            }
            "ticks" => { self.buf.mov_r64_imm64(Reg::Rax, 4); self.buf.syscall(); }
            "uptime_ms" => { self.buf.mov_r64_imm64(Reg::Rax, 12); self.buf.syscall(); }
            "getpid" => { self.buf.mov_r64_imm64(Reg::Rax, 11); self.buf.syscall(); }
            "read_key" => { self.buf.mov_r64_imm64(Reg::Rax, 2); self.buf.syscall(); }
            "wait_key" => { self.buf.mov_r64_imm64(Reg::Rax, 3); self.buf.syscall(); }
            _ => {
                let &(lbl, expected_n) = self
                    .fn_labels
                    .get(name)
                    .ok_or_else(|| format!("Unknown function '{}'", name))?;
                if args.len() != expected_n {
                    return Err(format!(
                        "Function '{}' expects {} args, got {}",
                        name,
                        expected_n,
                        args.len()
                    ));
                }
                for a in args {
                    self.emit_expr(a, sc)?;
                    self.buf.push_r64(Reg::Rax);
                }
                let arg_regs = [Reg::Rdi, Reg::Rsi, Reg::Rdx, Reg::Rcx, Reg::R8, Reg::R9];
                for i in (0..args.len()).rev() {
                    self.buf.pop_r64(arg_regs[i]);
                }
                self.buf.call(lbl);
            }
        }
        Ok(())
    }
}

pub fn compile_source(src: &str) -> Result<Vec<u8>, String> {
    let toks = lex(src)?;
    let mut parser = Parser { toks, pos: 0 };
    let (fns, top) = parser.parse_program()?;

    let mut cg = Codegen {
        buf: CodeBuf::new(),
        fn_labels: BTreeMap::new(),
        print_i64_lbl: Label(0),
    };
    cg.print_i64_lbl = cg.buf.new_label();

    for f in &fns {
        let lbl = cg.buf.new_label();
        cg.fn_labels.insert(f.name.clone(), (lbl, f.params.len()));
    }

    let entry_lbl = cg.buf.new_label();
    let entry_off = cg.buf.code.len();
    cg.compile_fn(entry_lbl, &[], &top, true)?;

    for f in &fns {
        let (lbl, _) = cg.fn_labels[&f.name];
        cg.compile_fn(lbl, &f.params, &f.body, false)?;
    }

    cg.buf.emit_print_i64_helper(cg.print_i64_lbl);
    cg.buf.build_elf64(entry_off).map_err(|e| e.to_string())
}
