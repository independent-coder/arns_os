//! Glob (`*`, `?`) and pure-Rust Regex (`/pattern/`) matcher for ArnsOS Shell.

pub(super) fn is_pattern(s: &str) -> bool {
    s.contains('*') || s.contains('?') || (s.len() >= 2 && s.starts_with('/') && s.ends_with('/'))
}

pub(super) fn glob_match(pat: &str, text: &str) -> bool {
    let p = pat.as_bytes();
    let t = text.as_bytes();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub(super) fn match_pattern(pat: &str, text: &str) -> bool {
    if pat.len() >= 2 && pat.starts_with('/') && pat.ends_with('/') {
        regex_match(&pat[1..pat.len() - 1], text)
    } else {
        glob_match(pat, text)
    }
}

/// Match a regex pattern anywhere in `text` (supports `|`, `^`, `$`, `.`, `*`, `+`, `?`, `[a-z]`, `[^...]`, `\d`, `\w`, `\s`).
pub fn regex_match(pattern: &str, text: &str) -> bool {
    for branch in pattern.split('|') {
        if regex_match_branch(branch.as_bytes(), text.as_bytes()) {
            return true;
        }
    }
    false
}

fn regex_match_branch(pat: &[u8], text: &[u8]) -> bool {
    if pat.first() == Some(&b'^') {
        return regex_here(&pat[1..], text);
    }
    for start in 0..=text.len() {
        if regex_here(pat, &text[start..]) {
            return true;
        }
    }
    false
}

fn parse_atom(pat: &[u8]) -> Option<(usize, fn(u8, &[u8]) -> bool, &[u8])> {
    if pat.is_empty() {
        return None;
    }
    match pat[0] {
        b'.' => Some((1, |_, _| true, &[])),
        b'\\' if pat.len() >= 2 => {
            let pred: fn(u8, &[u8]) -> bool = match pat[1] {
                b'd' => |c, _| c.is_ascii_digit(),
                b'D' => |c, _| !c.is_ascii_digit(),
                b'w' => |c, _| c.is_ascii_alphanumeric() || c == b'_',
                b'W' => |c, _| !(c.is_ascii_alphanumeric() || c == b'_'),
                b's' => |c, _| c.is_ascii_whitespace(),
                b'S' => |c, _| !c.is_ascii_whitespace(),
                _ => |c, lit| lit.first() == Some(&c),
            };
            Some((2, pred, &pat[1..2]))
        }
        b'[' => {
            if let Some(end) = pat[1..].iter().position(|&b| b == b']') {
                let inner = &pat[1..1 + end];
                let pred: fn(u8, &[u8]) -> bool = |c, cls| {
                    let (neg, body) = if cls.first() == Some(&b'^') {
                        (true, &cls[1..])
                    } else {
                        (false, cls)
                    };
                    let mut matched = false;
                    let mut i = 0;
                    while i < body.len() {
                        if i + 2 < body.len() && body[i + 1] == b'-' {
                            if c >= body[i] && c <= body[i + 2] {
                                matched = true;
                                break;
                            }
                            i += 3;
                        } else {
                            if c == body[i] {
                                matched = true;
                                break;
                            }
                            i += 1;
                        }
                    }
                    if neg { !matched } else { matched }
                };
                Some((end + 2, pred, inner))
            } else {
                Some((1, |c, lit| lit.first() == Some(&c), &pat[0..1]))
            }
        }
        _ => Some((1, |c, lit| lit.first() == Some(&c), &pat[0..1])),
    }
}

fn regex_here(pat: &[u8], text: &[u8]) -> bool {
    if pat.is_empty() {
        return true;
    }
    if pat == b"$" {
        return text.is_empty();
    }
    let Some((atom_len, pred, extra)) = parse_atom(pat) else {
        return true;
    };
    let rest = &pat[atom_len..];
    if let Some(&q @ (b'*' | b'+' | b'?')) = rest.first() {
        let after_q = &rest[1..];
        match q {
            b'*' => {
                let mut i = 0;
                while i <= text.len() {
                    if regex_here(after_q, &text[i..]) {
                        return true;
                    }
                    if i < text.len() && pred(text[i], extra) {
                        i += 1;
                    } else {
                        break;
                    }
                }
                false
            }
            b'+' => {
                if text.is_empty() || !pred(text[0], extra) {
                    return false;
                }
                let mut i = 1;
                while i <= text.len() {
                    if regex_here(after_q, &text[i..]) {
                        return true;
                    }
                    if i < text.len() && pred(text[i], extra) {
                        i += 1;
                    } else {
                        break;
                    }
                }
                false
            }
            b'?' => {
                if regex_here(after_q, text) {
                    return true;
                }
                !text.is_empty() && pred(text[0], extra) && regex_here(after_q, &text[1..])
            }
            _ => false,
        }
    } else {
        !text.is_empty() && pred(text[0], extra) && regex_here(rest, &text[1..])
    }
}
