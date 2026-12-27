#![no_std]
extern crate alloc;

pub mod layout;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub type CssColor = (u8, u8, u8);

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CssDisplay {
    Block,
    Inline,
    Flex,
    None,
}

#[derive(Clone, Copy, Default)]
pub struct CssProps {
    pub color: Option<CssColor>,
    pub bg: Option<CssColor>,
    pub border: Option<CssColor>,
    pub display: Option<CssDisplay>,
    pub align: Option<TextAlign>,
    pub large_font: Option<bool>,
}

impl CssProps {
    pub fn merge_from(&mut self, other: &CssProps) {
        if other.color.is_some() {
            self.color = other.color;
        }
        if other.bg.is_some() {
            self.bg = other.bg;
        }
        if other.border.is_some() {
            self.border = other.border;
        }
        if other.display.is_some() {
            self.display = other.display;
        }
        if other.align.is_some() {
            self.align = other.align;
        }
        if other.large_font.is_some() {
            self.large_font = other.large_font;
        }
    }
}

struct CssSelector {
    tag: Option<String>,
    class: Option<String>,
    id: Option<String>,
    specificity: u16,
}

impl CssSelector {
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('@') || trimmed.contains(':') && !trimmed.contains(":root") {
            // Skip pseudo-classes like :hover, :focus, :before, :after for static layout
            if trimmed.contains(":hover")
                || trimmed.contains(":focus")
                || trimmed.contains(":active")
                || trimmed.contains(":before")
                || trimmed.contains(":after")
                || trimmed.contains("::")
            {
                return None;
            }
        }
        // Take the rightmost simple selector segment (e.g. ".p-nav .p-nav-list > a.link" -> "a.link")
        let last = trimmed
            .rsplit(|c: char| c.is_ascii_whitespace() || c == '>' || c == '+' || c == '~')
            .find(|s| !s.is_empty())?;
        let base = last.split(':').next().unwrap_or("").trim();
        let base = base.split('[').next().unwrap_or("").trim();
        if base.is_empty() || base == "*" {
            return None;
        }

        let mut tag: Option<String> = None;
        let mut class: Option<String> = None;
        let mut id: Option<String> = None;
        let mut spec: u16 = 0;

        if let Some(hash_pos) = base.find('#') {
            let t_part = &base[..hash_pos];
            if !t_part.is_empty() && !t_part.starts_with('.') {
                tag = Some(t_part.to_ascii_lowercase());
                spec += 1;
            }
            let after = &base[hash_pos + 1..];
            let id_end = after.find('.').unwrap_or(after.len());
            if id_end > 0 {
                id = Some(after[..id_end].to_string());
                spec += 100;
            }
            if id_end < after.len() {
                let c_part = &after[id_end + 1..];
                if !c_part.is_empty() {
                    class = Some(c_part.split('.').next().unwrap_or("").to_string());
                    spec += 10;
                }
            }
        } else if let Some(dot_pos) = base.find('.') {
            let t_part = &base[..dot_pos];
            if !t_part.is_empty() {
                tag = Some(t_part.to_ascii_lowercase());
                spec += 1;
            }
            let c_part = &base[dot_pos + 1..];
            let first_c = c_part.split('.').next().unwrap_or("");
            if !first_c.is_empty() {
                class = Some(first_c.to_string());
                spec += 10;
            }
        } else {
            tag = Some(base.to_ascii_lowercase());
            spec += 1;
        }

        if spec == 0 {
            return None;
        }
        Some(Self { tag, class, id, specificity: spec })
    }

    fn matches(&self, tag: &str, id: Option<&str>, classes: &[&str]) -> bool {
        if let Some(ref req_t) = self.tag {
            if !req_t.eq_ignore_ascii_case(tag) {
                return false;
            }
        }
        if let Some(ref req_id) = self.id {
            match id {
                Some(el_id) if el_id == req_id => {}
                _ => return false,
            }
        }
        if let Some(ref req_c) = self.class {
            if !classes.iter().any(|c| *c == req_c.as_str()) {
                return false;
            }
        }
        true
    }
}

struct CssRule {
    sel: CssSelector,
    props: CssProps,
}

pub struct StyleSheet {
    rules: Vec<CssRule>,
}

impl StyleSheet {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn parse_css(&mut self, raw_css: &str) {
        // Strip /* ... */ comments
        let mut clean = String::with_capacity(raw_css.len().min(131072));
        let bytes = raw_css.as_bytes();
        let mut i = 0usize;
        let limit = bytes.len().min(131072);
        while i < limit {
            if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < limit && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(limit);
                continue;
            }
            clean.push(bytes[i] as char);
            i += 1;
        }

        let cb = clean.as_bytes();
        let mut pos = 0usize;
        while pos < cb.len() && self.rules.len() < 1500 {
            // Skip whitespace
            while pos < cb.len() && cb[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= cb.len() {
                break;
            }
            // Skip @-rules (@media, @keyframes, @font-face, @import, ...)
            if cb[pos] == b'@' {
                while pos < cb.len() && cb[pos] != b'{' && cb[pos] != b';' {
                    pos += 1;
                }
                if pos < cb.len() && cb[pos] == b';' {
                    pos += 1;
                    continue;
                }
                if pos < cb.len() && cb[pos] == b'{' {
                    let mut depth = 1usize;
                    pos += 1;
                    while pos < cb.len() && depth > 0 {
                        if cb[pos] == b'{' {
                            depth += 1;
                        } else if cb[pos] == b'}' {
                            depth -= 1;
                        }
                        pos += 1;
                    }
                    continue;
                }
            }

            let sel_start = pos;
            while pos < cb.len() && cb[pos] != b'{' {
                pos += 1;
            }
            if pos >= cb.len() {
                break;
            }
            let sel_str = &clean[sel_start..pos];
            pos += 1; // skip '{'

            let decl_start = pos;
            let mut depth = 1usize;
            while pos < cb.len() && depth > 0 {
                if cb[pos] == b'{' {
                    depth += 1;
                } else if cb[pos] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                pos += 1;
            }
            let decl_str = &clean[decl_start..pos];
            if pos < cb.len() {
                pos += 1; // skip '}'
            }

            let props = parse_declarations(decl_str);
            if props.color.is_none()
                && props.bg.is_none()
                && props.border.is_none()
                && props.display.is_none()
                && props.align.is_none()
                && props.large_font.is_none()
            {
                continue;
            }

            for part in sel_str.split(',') {
                if let Some(sel) = CssSelector::parse(part) {
                    self.rules.push(CssRule { sel, props });
                    if self.rules.len() >= 1500 {
                        break;
                    }
                }
            }
        }
    }

    pub fn compute(
        &self,
        tag: &str,
        id: Option<&str>,
        classes: &[&str],
        inline: Option<&str>,
    ) -> CssProps {
        let mut out = CssProps::default();
        // Apply in 3 specificity tiers: tag (<10), class (10..99), id (>=100)
        for tier in 0..3u8 {
            for rule in &self.rules {
                let s = rule.sel.specificity;
                let in_tier = match tier {
                    0 => s < 10,
                    1 => (10..100).contains(&s),
                    _ => s >= 100,
                };
                if in_tier && rule.sel.matches(tag, id, classes) {
                    out.merge_from(&rule.props);
                }
            }
        }
        if let Some(inl) = inline {
            let p = parse_declarations(inl);
            out.merge_from(&p);
        }
        out
    }

    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
}

pub fn parse_declarations(decls: &str) -> CssProps {
    let mut p = CssProps::default();
    for item in decls.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v
            .split("!important")
            .next()
            .unwrap_or("")
            .trim();
        if val.is_empty() {
            continue;
        }
        match key.as_str() {
            "color" => {
                if let Some(c) = parse_color(val) {
                    p.color = Some(c);
                }
            }
            "background-color" | "background" => {
                if let Some(c) = extract_color_from_shorthand(val) {
                    p.bg = Some(c);
                }
            }
            "border-color" | "border" | "border-top" | "border-bottom" => {
                if let Some(c) = extract_color_from_shorthand(val) {
                    p.border = Some(c);
                }
            }
            "display" => {
                let lv = val.to_ascii_lowercase();
                if lv == "none" {
                    p.display = Some(CssDisplay::None);
                } else if lv == "flex" || lv == "inline-flex" || lv == "grid" {
                    p.display = Some(CssDisplay::Flex);
                } else if lv == "inline" || lv == "inline-block" {
                    p.display = Some(CssDisplay::Inline);
                } else if lv == "block" {
                    p.display = Some(CssDisplay::Block);
                }
            }
            "visibility" => {
                if val.eq_ignore_ascii_case("hidden") {
                    p.display = Some(CssDisplay::None);
                }
            }
            "text-align" => {
                let lv = val.to_ascii_lowercase();
                if lv == "center" {
                    p.align = Some(TextAlign::Center);
                } else if lv == "right" {
                    p.align = Some(TextAlign::Right);
                } else if lv == "left" {
                    p.align = Some(TextAlign::Left);
                }
            }
            "font-size" => {
                let lv = val.to_ascii_lowercase();
                if let Some(px_s) = lv.strip_suffix("px") {
                    if let Ok(px) = px_s.trim().parse::<u32>() {
                        p.large_font = Some(px >= 22);
                    }
                } else if lv == "x-large" || lv == "xx-large" {
                    p.large_font = Some(true);
                }
            }
            _ => {}
        }
    }
    p
}

fn extract_color_from_shorthand(val: &str) -> Option<CssColor> {
    if let Some(c) = parse_color(val) {
        return Some(c);
    }
    // Check inside rgb(...) or rgba(...)
    if let Some(idx) = val.find("rgb") {
        if let Some(end) = val[idx..].find(')') {
            if let Some(c) = parse_color(&val[idx..=idx + end]) {
                return Some(c);
            }
        }
    }
    for tok in val.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == '(' || c == ')') {
        if let Some(c) = parse_color(tok) {
            return Some(c);
        }
    }
    None
}

pub fn parse_color(raw: &str) -> Option<CssColor> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        let hb = hex.as_bytes();
        if hb.len() == 3 {
            let r = hex_digit(hb[0])? * 17;
            let g = hex_digit(hb[1])? * 17;
            let b = hex_digit(hb[2])? * 17;
            return Some((r, g, b));
        } else if hb.len() == 6 || hb.len() == 8 {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some((r, g, b));
        }
        return None;
    }

    let low = s.to_ascii_lowercase();
    if let Some(inner) = low
        .strip_prefix("rgb(")
        .or_else(|| low.strip_prefix("rgba("))
        .and_then(|x| x.strip_suffix(')'))
    {
        let mut nums = [0u8; 3];
        let mut cnt = 0usize;
        for part in inner.split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace()) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if cnt < 3 {
                let v = p.parse::<u16>().ok()?.min(255) as u8;
                nums[cnt] = v;
                cnt += 1;
            } else {
                // Alpha check: if rgba(..., 0) treat as transparent
                if p == "0" || p == "0.0" {
                    return None;
                }
                break;
            }
        }
        if cnt == 3 {
            return Some((nums[0], nums[1], nums[2]));
        }
        return None;
    }

    match low.as_str() {
        "black" => Some((0, 0, 0)),
        "white" => Some((255, 255, 255)),
        "red" => Some((220, 48, 48)),
        "crimson" => Some((220, 20, 60)),
        "green" => Some((36, 156, 68)),
        "lime" => Some((80, 220, 80)),
        "blue" => Some((48, 112, 232)),
        "navy" => Some((18, 36, 92)),
        "royalblue" => Some((65, 105, 225)),
        "skyblue" => Some((120, 195, 245)),
        "cyan" | "aqua" => Some((70, 215, 235)),
        "teal" => Some((24, 136, 136)),
        "yellow" => Some((245, 225, 65)),
        "gold" => Some((238, 192, 48)),
        "orange" => Some((240, 142, 42)),
        "purple" => Some((148, 68, 196)),
        "magenta" | "fuchsia" => Some((220, 68, 210)),
        "pink" => Some((245, 152, 182)),
        "gray" | "grey" => Some((136, 142, 156)),
        "darkgray" | "darkgrey" => Some((88, 94, 108)),
        "lightgray" | "lightgrey" => Some((212, 216, 224)),
        "silver" => Some((192, 196, 204)),
        "whitesmoke" => Some((245, 245, 245)),
        "beige" => Some((245, 245, 220)),
        "brown" => Some((150, 75, 50)),
        _ => None,
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn luminance(c: CssColor) -> u32 {
    (c.0 as u32 * 299 + c.1 as u32 * 587 + c.2 as u32 * 114) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_props_merge_preserves_unset_and_overrides_set() {
        let mut base = CssProps {
            color: Some((255, 255, 255)),
            bg: Some((10, 20, 30)),
            display: Some(CssDisplay::Block),
            ..Default::default()
        };
        let over = CssProps {
            color: Some((0, 128, 255)),
            align: Some(TextAlign::Center),
            ..Default::default()
        };
        base.merge_from(&over);
        assert_eq!(base.color, Some((0, 128, 255)));
        assert_eq!(base.bg, Some((10, 20, 30)));
        assert!(base.align == Some(TextAlign::Center));
    }

    #[test]
    fn luminance_bounds() {
        assert_eq!(luminance((0, 0, 0)), 0);
        assert_eq!(luminance((255, 255, 255)), 255);
        assert!(luminance((0, 255, 0)) > luminance((0, 0, 255)));
    }
}
