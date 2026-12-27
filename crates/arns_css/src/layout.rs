//! Real W3C CSS Layout Engine (`simplecss` + `taffy` 0.7) for `#![no_std]` ArnsOS.
//!
//! Pipeline:
//!   HTML + CSS -> Arena `DomTree` -> `simplecss` Style Resolution -> `taffy::TaffyTree`
//!   (Flexbox + CSS Grid + Block Layout + Text Wrapping Measure) -> Flat `Vec<PaintBox>`

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use taffy::prelude::*;

use crate::{parse_color, CssColor, TextAlign};

// ============================================================================
// Public Paint Output
// ============================================================================

#[derive(Clone)]
pub struct PaintBox {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub bg: Option<CssColor>,
    pub border: Option<CssColor>,
    pub border_w: u16,
    pub radius: u16,
    pub text_lines: Vec<String>,
    pub text_color: CssColor,
    pub font_scale: usize, // 1 (8x8), 2 (16x16), 3 (24x24)
    pub align: TextAlign,
    pub href: Option<String>,
    pub img_src: Option<String>,
    pub pad_l: i32,
    pub pad_t: i32,
}

pub struct LayoutPage {
    pub title: String,
    pub bg: CssColor,
    pub doc_height: i32,
    pub boxes: Vec<PaintBox>,
    pub css_rules_count: usize,
    pub dom_nodes_count: usize,
}

// ============================================================================
// Lightweight Arena HTML DOM Parser
// ============================================================================

struct DomNode {
    tag: String, // "#root", "#text", or lowercase tag name
    id: String,
    classes: Vec<String>,
    inline_style: String,
    href: Option<String>,
    img_src: Option<String>,
    img_w: Option<f32>,
    img_h: Option<f32>,
    text: String,
    parent: Option<usize>,
    children: Vec<usize>,
}

struct DomTree {
    nodes: Vec<DomNode>,
}

impl DomTree {
    fn new() -> Self {
        let root = DomNode {
            tag: String::from("#root"),
            id: String::new(),
            classes: Vec::new(),
            inline_style: String::new(),
            href: None,
            img_src: None,
            img_w: None,
            img_h: None,
            text: String::new(),
            parent: None,
            children: Vec::new(),
        };
        Self { nodes: vec![root] }
    }

    fn add_node(&mut self, parent: usize, mut node: DomNode) -> usize {
        let id = self.nodes.len();
        node.parent = Some(parent);
        self.nodes.push(node);
        self.nodes[parent].children.push(id);
        id
    }
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'&' {
            if let Some(semi) = s[i..].find(';').filter(|&p| p <= 10) {
                let ent = &s[i + 1..i + semi];
                let rep = match ent {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" | "#39" => Some("'"),
                    "nbsp" => Some(" "),
                    "mdash" => Some("--"),
                    "ndash" => Some("-"),
                    "middot" => Some("*"),
                    "copy" => Some("(c)"),
                    "rarr" => Some("->"),
                    "larr" => Some("<-"),
                    _ => None,
                };
                if let Some(r) = rep {
                    out.push_str(r);
                    i += semi + 1;
                    continue;
                }
                if let Some(num) = ent.strip_prefix('#') {
                    let cp = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                        u32::from_str_radix(hex, 16).ok()
                    } else {
                        num.parse::<u32>().ok()
                    };
                    if let Some(ch) = cp.and_then(char::from_u32) {
                        if ch.is_ascii() {
                            out.push(ch);
                        } else {
                            out.push(' ');
                        }
                        i += semi + 1;
                        continue;
                    }
                }
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::new();
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn parse_attr(attrs: &str, name: &str) -> Option<String> {
    let low = attrs.to_ascii_lowercase();
    let mut search = 0usize;
    while let Some(pos) = low[search..].find(name) {
        let abs = search + pos;
        let before_ok = abs == 0 || !low.as_bytes()[abs - 1].is_ascii_alphanumeric();
        let after = abs + name.len();
        if before_ok && after < low.len() {
            let rest = attrs[after..].trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let val_s = after_eq.trim_start();
                if let Some(q) = val_s.bytes().next().filter(|&c| c == b'"' || c == b'\'') {
                    if let Some(end) = val_s[1..].find(q as char) {
                        return Some(decode_entities(&val_s[1..1 + end]));
                    }
                } else {
                    let end = val_s.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(val_s.len());
                    return Some(decode_entities(&val_s[..end]));
                }
            }
        }
        search = abs + 1;
    }
    None
}

fn is_void_tag(tag: &str) -> bool {
    matches!(
        tag,
        "br" | "hr" | "img" | "input" | "meta" | "link" | "area" | "base" | "col" | "embed" | "param" | "source" | "track" | "wbr"
    )
}

fn parse_html_dom(html: &str) -> (DomTree, String, String) {
    let mut dom = DomTree::new();
    let mut css = String::new();
    let mut title = String::new();
    let mut stack: Vec<usize> = vec![0];

    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut skip_tag: Option<&'static str> = None;
    let mut in_style = false;
    let mut in_title = false;
    let mut style_start = 0usize;
    let mut title_start = 0usize;

    while i < bytes.len() && dom.nodes.len() < 1500 {
        if bytes[i] == b'<' {
            // HTML comment
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                } else {
                    break;
                }
            }
            let Some(gt_rel) = html[i + 1..].find('>') else { break; };
            let tag_inner = html[i + 1..i + 1 + gt_rel].trim();
            let next_i = i + 1 + gt_rel + 1;

            if in_style {
                if tag_inner.to_ascii_lowercase().starts_with("/style") {
                    css.push_str(&html[style_start..i]);
                    css.push('\n');
                    in_style = false;
                }
                i = next_i;
                continue;
            }
            if in_title {
                if tag_inner.to_ascii_lowercase().starts_with("/title") {
                    title = decode_entities(html[title_start..i].trim());
                    in_title = false;
                }
                i = next_i;
                continue;
            }
            if let Some(sk) = skip_tag {
                let low = tag_inner.to_ascii_lowercase();
                if let Some(closed) = low.strip_prefix('/') {
                    if closed.trim() == sk {
                        skip_tag = None;
                    }
                }
                i = next_i;
                continue;
            }

            if tag_inner.starts_with('!') || tag_inner.starts_with('?') {
                i = next_i;
                continue;
            }

            if let Some(close_raw) = tag_inner.strip_prefix('/') {
                let close_tag = close_raw.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
                // Pop up to matching tag
                if let Some(pos) = stack.iter().rposition(|&nid| dom.nodes[nid].tag == close_tag) {
                    if pos > 0 {
                        stack.truncate(pos);
                    }
                }
                i = next_i;
                continue;
            }

            let self_closing = tag_inner.ends_with('/');
            let clean_inner = tag_inner.trim_end_matches('/').trim();
            let mut split = clean_inner.splitn(2, |c: char| c.is_whitespace());
            let tag_name = split.next().unwrap_or("").to_ascii_lowercase();
            let attrs = split.next().unwrap_or("");

            if tag_name == "style" {
                in_style = true;
                style_start = next_i;
                i = next_i;
                continue;
            }
            if tag_name == "title" {
                in_title = true;
                title_start = next_i;
                i = next_i;
                continue;
            }
            if tag_name == "script" {
                skip_tag = Some("script");
                i = next_i;
                continue;
            }
            if tag_name == "svg" {
                skip_tag = Some("svg");
                i = next_i;
                continue;
            }
            if matches!(tag_name.as_str(), "head" | "meta" | "link" | "noscript") {
                if tag_name == "head" {
                    // Let <style> and <title> inside <head> still parse!
                }
                i = next_i;
                continue;
            }

            let id = parse_attr(attrs, "id").unwrap_or_default();
            let classes: Vec<String> = parse_attr(attrs, "class")
                .map(|c| c.split_whitespace().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            let inline_style = parse_attr(attrs, "style").unwrap_or_default();
            let href = if tag_name == "a" { parse_attr(attrs, "href") } else { None };
            let (img_src, img_w, img_h, alt_text) = if tag_name == "img" {
                let src = parse_attr(attrs, "src")
                    .or_else(|| parse_attr(attrs, "data-src"));
                let iw = parse_attr(attrs, "width").and_then(|s| parse_px(&s));
                let ih = parse_attr(attrs, "height").and_then(|s| parse_px(&s));
                let alt = parse_attr(attrs, "alt").unwrap_or_else(|| String::from("[IMG]"));
                (src, iw, ih, alt)
            } else {
                (None, None, None, String::new())
            };

            let parent = *stack.last().unwrap_or(&0);
            let nid = dom.add_node(
                parent,
                DomNode {
                    tag: tag_name.clone(),
                    id,
                    classes,
                    inline_style,
                    href,
                    img_src,
                    img_w,
                    img_h,
                    text: alt_text,
                    parent: None,
                    children: Vec::new(),
                },
            );

            if !self_closing && !is_void_tag(&tag_name) {
                stack.push(nid);
            }
            i = next_i;
        } else {
            let next_lt = html[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            if !in_style && !in_title && skip_tag.is_none() {
                let raw = &html[i..next_lt];
                let collapsed = collapse_ws(&decode_entities(raw));
                let trimmed = collapsed.trim();
                if !trimmed.is_empty() {
                    let parent = *stack.last().unwrap_or(&0);
                    dom.add_node(
                        parent,
                        DomNode {
                            tag: String::from("#text"),
                            id: String::new(),
                            classes: Vec::new(),
                            inline_style: String::new(),
                            href: None,
                            img_src: None,
                            img_w: None,
                            img_h: None,
                            text: trimmed.to_string(),
                            parent: None,
                            children: Vec::new(),
                        },
                    );
                }
            }
            i = next_lt;
        }
    }

    (dom, css, title)
}

// ============================================================================
// `simplecss` Style Resolution -> `ComputedStyle` + `taffy::Style`
// ============================================================================

#[derive(Clone)]
struct ComputedStyle {
    taffy: Style,
    color: CssColor,
    bg: Option<CssColor>,
    border_color: Option<CssColor>,
    border_w: u16,
    radius: u16,
    font_scale: usize,
    align: TextAlign,
    display_none: bool,
}

impl ComputedStyle {
    fn default_for(tag: &str, parent_color: CssColor, dark_mode: bool) -> Self {
        let mut s = Style::default();
        let mut color = parent_color;
        let mut bg = None;
        let mut border_color = None;
        let mut border_w = 0u16;
        let mut radius = 0u16;
        let mut font_scale = 1usize;

        match tag {
            "#root" | "html" | "body" => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Column;
                s.size.width = percent(1.0_f32);
                if tag == "body" {
                    s.padding = Rect::length(16.0_f32);
                    s.gap = Size { width: length(0.0_f32), height: length(10.0_f32) };
                }
            }
            "h1" => {
                s.display = Display::Block;
                font_scale = 2;
                color = if dark_mode { (125, 207, 255) } else { (22, 74, 178) };
                s.margin = Rect { left: length(0.0_f32), right: length(0.0_f32), top: length(6.0_f32), bottom: length(6.0_f32) };
            }
            "h2" => {
                s.display = Display::Block;
                font_scale = 2;
                color = if dark_mode { (224, 175, 104) } else { (156, 84, 18) };
                s.margin = Rect { left: length(0.0_f32), right: length(0.0_f32), top: length(4.0_f32), bottom: length(4.0_f32) };
            }
            "h3" | "h4" => {
                s.display = Display::Block;
                color = if dark_mode { (158, 206, 106) } else { (30, 122, 68) };
                s.margin = Rect { left: length(0.0_f32), right: length(0.0_f32), top: length(3.0_f32), bottom: length(3.0_f32) };
            }
            "p" | "ul" | "ol" => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Column;
                s.gap = Size { width: length(0.0_f32), height: length(4.0_f32) };
                s.margin = Rect { left: length(0.0_f32), right: length(0.0_f32), top: length(2.0_f32), bottom: length(4.0_f32) };
            }
            "div" | "section" | "article" | "main" | "header" | "footer" | "nav" | "aside" | "li" => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Column;
            }
            "a" => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Row;
                color = if dark_mode { (115, 218, 202) } else { (24, 98, 214) };
            }
            "button" => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Row;
                s.align_items = Some(AlignItems::Center);
                s.justify_content = Some(JustifyContent::Center);
                s.padding = Rect { left: length(10.0_f32), right: length(10.0_f32), top: length(6.0_f32), bottom: length(6.0_f32) };
                bg = Some(if dark_mode { (42, 54, 86) } else { (215, 224, 244) });
                border_color = Some(if dark_mode { (122, 162, 247) } else { (46, 108, 224) });
                border_w = 1;
                radius = 4;
            }
            "code" | "pre" => {
                s.display = Display::Block;
                s.padding = Rect::length(6.0_f32);
                bg = Some(if dark_mode { (24, 31, 48) } else { (232, 236, 246) });
                color = if dark_mode { (168, 232, 176) } else { (32, 92, 54) };
                radius = 4;
            }
            "hr" => {
                s.display = Display::Block;
                s.size = Size { width: percent(1.0_f32), height: length(2.0_f32) };
                bg = Some(if dark_mode { (52, 68, 98) } else { (176, 186, 206) });
                s.margin = Rect { left: length(0.0_f32), right: length(0.0_f32), top: length(6.0_f32), bottom: length(6.0_f32) };
            }
            "img" => {
                s.display = Display::Block;
                s.size = Size { width: length(200.0_f32), height: length(120.0_f32) };
                s.margin = Rect { left: length(2.0_f32), right: length(2.0_f32), top: length(4.0_f32), bottom: length(4.0_f32) };
            }
            _ => {
                s.display = Display::Flex;
                s.flex_direction = FlexDirection::Row;
            }
        }

        Self {
            taffy: s,
            color,
            bg,
            border_color,
            border_w,
            radius,
            font_scale,
            align: TextAlign::Left,
            display_none: false,
        }
    }
}

fn parse_px(raw: &str) -> Option<f32> {
    let s = raw.trim().to_ascii_lowercase();
    if s == "0" {
        return Some(0.0);
    }
    if let Some(n) = s.strip_suffix("px") {
        return n.trim().parse::<f32>().ok();
    }
    if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        return n.trim().parse::<f32>().ok().map(|v| v * 12.0);
    }
    if let Some(n) = s.strip_suffix("pt") {
        return n.trim().parse::<f32>().ok().map(|v| v * 1.33);
    }
    s.parse::<f32>().ok()
}

fn parse_dim(raw: &str, vw: f32) -> Dimension {
    let s = raw.trim().to_ascii_lowercase();
    if s == "auto" {
        return Dimension::Auto;
    }
    if let Some(p) = s.strip_suffix('%') {
        if let Ok(v) = p.trim().parse::<f32>() {
            return percent(v / 100.0);
        }
    }
    if let Some(v) = s.strip_suffix("vw") {
        if let Ok(n) = v.trim().parse::<f32>() {
            return length(vw * n / 100.0);
        }
    }
    if let Some(px) = parse_px(&s) {
        return length(px);
    }
    Dimension::Auto
}

fn parse_lpa(raw: &str) -> LengthPercentageAuto {
    let s = raw.trim().to_ascii_lowercase();
    if s == "auto" {
        return LengthPercentageAuto::Auto;
    }
    if let Some(p) = s.strip_suffix('%') {
        if let Ok(v) = p.trim().parse::<f32>() {
            return LengthPercentageAuto::Percent(v / 100.0);
        }
    }
    if let Some(px) = parse_px(&s) {
        return LengthPercentageAuto::Length(px);
    }
    LengthPercentageAuto::Length(0.0)
}

fn parse_lp(raw: &str) -> LengthPercentage {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(p) = s.strip_suffix('%') {
        if let Ok(v) = p.trim().parse::<f32>() {
            return LengthPercentage::Percent(v / 100.0);
        }
    }
    if let Some(px) = parse_px(&s) {
        return LengthPercentage::Length(px);
    }
    LengthPercentage::Length(0.0)
}

fn parse_rect_lp(val: &str) -> Rect<LengthPercentage> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    match parts.len() {
        1 => {
            let v = parse_lp(parts[0]);
            Rect { left: v, right: v, top: v, bottom: v }
        }
        2 => {
            let v = parse_lp(parts[0]);
            let h = parse_lp(parts[1]);
            Rect { left: h, right: h, top: v, bottom: v }
        }
        3 => {
            let t = parse_lp(parts[0]);
            let h = parse_lp(parts[1]);
            let b = parse_lp(parts[2]);
            Rect { left: h, right: h, top: t, bottom: b }
        }
        n if n >= 4 => Rect {
            top: parse_lp(parts[0]),
            right: parse_lp(parts[1]),
            bottom: parse_lp(parts[2]),
            left: parse_lp(parts[3]),
        },
        _ => Rect::zero(),
    }
}

fn parse_rect_lpa(val: &str) -> Rect<LengthPercentageAuto> {
    let parts: Vec<&str> = val.split_whitespace().collect();
    match parts.len() {
        1 => {
            let v = parse_lpa(parts[0]);
            Rect { left: v, right: v, top: v, bottom: v }
        }
        2 => {
            let v = parse_lpa(parts[0]);
            let h = parse_lpa(parts[1]);
            Rect { left: h, right: h, top: v, bottom: v }
        }
        3 => {
            let t = parse_lpa(parts[0]);
            let h = parse_lpa(parts[1]);
            let b = parse_lpa(parts[2]);
            Rect { left: h, right: h, top: t, bottom: b }
        }
        n if n >= 4 => Rect {
            top: parse_lpa(parts[0]),
            right: parse_lpa(parts[1]),
            bottom: parse_lpa(parts[2]),
            left: parse_lpa(parts[3]),
        },
        _ => Rect::zero(),
    }
}

fn resolve_css_var<'a>(val: &'a str, vars: &'a BTreeMap<String, String>) -> &'a str {
    let trimmed = val.trim();
    if let Some(inner) = trimmed.strip_prefix("var(").and_then(|s| s.strip_suffix(')')) {
        let var_name = inner.split(',').next().unwrap_or("").trim();
        if let Some(found) = vars.get(var_name) {
            return found.as_str();
        }
    }
    trimmed
}

fn apply_declaration(st: &mut ComputedStyle, name: &str, raw_val: &str, vars: &BTreeMap<String, String>, vw: f32) {
    let val = resolve_css_var(raw_val, vars).trim_end_matches("!important").trim();
    let low = val.to_ascii_lowercase();
    match name.to_ascii_lowercase().as_str() {
        "display" => match low.as_str() {
            "none" => {
                st.taffy.display = Display::None;
                st.display_none = true;
            }
            "flex" | "inline-flex" => {
                st.taffy.display = Display::Flex;
                st.taffy.flex_direction = FlexDirection::Row;
                st.display_none = false;
            }
            "grid" | "inline-grid" => {
                st.taffy.display = Display::Grid;
                st.display_none = false;
            }
            "block" | "inline-block" | "inline" => {
                st.taffy.display = Display::Block;
                st.display_none = false;
            }
            _ => {}
        },
        "flex-direction" => match low.as_str() {
            "row" => st.taffy.flex_direction = FlexDirection::Row,
            "column" => st.taffy.flex_direction = FlexDirection::Column,
            "row-reverse" => st.taffy.flex_direction = FlexDirection::RowReverse,
            "column-reverse" => st.taffy.flex_direction = FlexDirection::ColumnReverse,
            _ => {}
        },
        "flex-wrap" => match low.as_str() {
            "wrap" => st.taffy.flex_wrap = FlexWrap::Wrap,
            "nowrap" => st.taffy.flex_wrap = FlexWrap::NoWrap,
            "wrap-reverse" => st.taffy.flex_wrap = FlexWrap::WrapReverse,
            _ => {}
        },
        "justify-content" => {
            st.taffy.justify_content = match low.as_str() {
                "flex-start" | "start" | "left" => Some(JustifyContent::FlexStart),
                "flex-end" | "end" | "right" => Some(JustifyContent::FlexEnd),
                "center" => Some(JustifyContent::Center),
                "space-between" => Some(JustifyContent::SpaceBetween),
                "space-around" => Some(JustifyContent::SpaceAround),
                "space-evenly" => Some(JustifyContent::SpaceEvenly),
                _ => st.taffy.justify_content,
            };
        }
        "align-items" => {
            st.taffy.align_items = match low.as_str() {
                "flex-start" | "start" => Some(AlignItems::FlexStart),
                "flex-end" | "end" => Some(AlignItems::FlexEnd),
                "center" => Some(AlignItems::Center),
                "stretch" => Some(AlignItems::Stretch),
                _ => st.taffy.align_items,
            };
        }
        "flex-grow" => {
            if let Ok(g) = low.parse::<f32>() {
                st.taffy.flex_grow = g.max(0.0);
            }
        }
        "flex-shrink" => {
            if let Ok(sh) = low.parse::<f32>() {
                st.taffy.flex_shrink = sh.max(0.0);
            }
        }
        "flex" => {
            if let Some(first) = low.split_whitespace().next() {
                if let Ok(g) = first.parse::<f32>() {
                    st.taffy.flex_grow = g.max(0.0);
                    st.taffy.flex_basis = length(0.0_f32);
                }
            }
        }
        "grid-template-columns" => {
            let mut tracks: Vec<TrackSizingFunction> = Vec::new();
            if let Some(inner) = low.strip_prefix("repeat(").and_then(|s| s.strip_suffix(')')) {
                let mut sp = inner.splitn(2, ',');
                let cnt_s = sp.next().unwrap_or("").trim();
                let count = if cnt_s == "auto-fit" || cnt_s == "auto-fill" {
                    // Responsive column count based on viewport width
                    ((vw / 280.0) as usize).clamp(1, 4)
                } else {
                    cnt_s.parse::<usize>().unwrap_or(2).clamp(1, 6)
                };
                for _ in 0..count {
                    tracks.push(fr(1.0_f32));
                }
            } else {
                for tok in low.split_whitespace() {
                    if let Some(f) = tok.strip_suffix("fr").and_then(|n| n.parse::<f32>().ok()) {
                        tracks.push(fr(f.max(0.1)));
                    } else if let Some(px) = parse_px(tok) {
                        tracks.push(length(px));
                    } else {
                        tracks.push(fr(1.0_f32));
                    }
                }
            }
            if !tracks.is_empty() {
                st.taffy.grid_template_columns = tracks;
            }
        }
        "gap" => {
            let parts: Vec<&str> = low.split_whitespace().collect();
            if parts.len() == 1 {
                let g = parse_lp(parts[0]);
                st.taffy.gap = Size { width: g, height: g };
            } else if parts.len() >= 2 {
                st.taffy.gap = Size { width: parse_lp(parts[1]), height: parse_lp(parts[0]) };
            }
        }
        "row-gap" => st.taffy.gap.height = parse_lp(&low),
        "column-gap" => st.taffy.gap.width = parse_lp(&low),
        "width" => st.taffy.size.width = parse_dim(&low, vw),
        "height" => st.taffy.size.height = parse_dim(&low, vw),
        "min-width" => st.taffy.min_size.width = parse_dim(&low, vw),
        "max-width" => st.taffy.max_size.width = parse_dim(&low, vw),
        "min-height" => st.taffy.min_size.height = parse_dim(&low, vw),
        "max-height" => st.taffy.max_size.height = parse_dim(&low, vw),
        "padding" => st.taffy.padding = parse_rect_lp(&low),
        "padding-top" => st.taffy.padding.top = parse_lp(&low),
        "padding-right" => st.taffy.padding.right = parse_lp(&low),
        "padding-bottom" => st.taffy.padding.bottom = parse_lp(&low),
        "padding-left" => st.taffy.padding.left = parse_lp(&low),
        "margin" => st.taffy.margin = parse_rect_lpa(&low),
        "margin-top" => st.taffy.margin.top = parse_lpa(&low),
        "margin-right" => st.taffy.margin.right = parse_lpa(&low),
        "margin-bottom" => st.taffy.margin.bottom = parse_lpa(&low),
        "margin-left" => st.taffy.margin.left = parse_lpa(&low),
        "color" => {
            if let Some(c) = parse_color(val) {
                st.color = c;
            }
        }
        "background-color" | "background" => {
            for tok in val.split_whitespace() {
                let resolved = resolve_css_var(tok, vars);
                if let Some(c) = parse_color(resolved) {
                    st.bg = Some(c);
                    break;
                }
            }
        }
        "border" => {
            if low == "none" || low == "0" {
                st.border_color = None;
                st.border_w = 0;
                st.taffy.border = Rect::zero();
            } else {
                for tok in val.split_whitespace() {
                    let resolved = resolve_css_var(tok, vars);
                    if let Some(c) = parse_color(resolved) {
                        st.border_color = Some(c);
                    } else if let Some(px) = parse_px(resolved) {
                        let bw = (px as u16).clamp(1, 8);
                        st.border_w = bw;
                        st.taffy.border = Rect::length(bw as f32);
                    }
                }
                if st.border_color.is_some() && st.border_w == 0 {
                    st.border_w = 1;
                    st.taffy.border = Rect::length(1.0_f32);
                }
            }
        }
        "border-color" => {
            if let Some(c) = parse_color(val) {
                st.border_color = Some(c);
                if st.border_w == 0 {
                    st.border_w = 1;
                    st.taffy.border = Rect::length(1.0_f32);
                }
            }
        }
        "border-radius" => {
            if let Some(px) = parse_px(&low) {
                st.radius = (px as u16).clamp(0, 24);
            }
        }
        "font-size" => {
            if let Some(px) = parse_px(&low) {
                st.font_scale = if px >= 28.0 { 3 } else if px >= 18.0 { 2 } else { 1 };
            }
        }
        "text-align" => match low.as_str() {
            "center" => st.align = TextAlign::Center,
            "right" => st.align = TextAlign::Right,
            _ => st.align = TextAlign::Left,
        },
        _ => {}
    }
}

/// Match a `simplecss::Selector` against a node in our `DomTree` (supports tag, `.class`, `#id`, and combinators).
fn selector_matches_dom(sel: &simplecss::Selector, dom: &DomTree, nid: usize) -> bool {
    // Simple Element wrapper for `simplecss::Element` trait!
    struct DomElem<'a> {
        dom: &'a DomTree,
        nid: usize,
    }

    impl<'a> simplecss::Element for DomElem<'a> {
        fn parent_element(&self) -> Option<Self> {
            let p = self.dom.nodes[self.nid].parent?;
            if p == 0 {
                None
            } else {
                Some(DomElem { dom: self.dom, nid: p })
            }
        }

        fn prev_sibling_element(&self) -> Option<Self> {
            let p = self.dom.nodes[self.nid].parent?;
            let siblings = &self.dom.nodes[p].children;
            let pos = siblings.iter().position(|&c| c == self.nid)?;
            for &prev in siblings[..pos].iter().rev() {
                if self.dom.nodes[prev].tag != "#text" {
                    return Some(DomElem { dom: self.dom, nid: prev });
                }
            }
            None
        }

        fn has_local_name(&self, local_name: &str) -> bool {
            self.dom.nodes[self.nid].tag.eq_ignore_ascii_case(local_name)
        }

        fn attribute_matches(&self, local_name: &str, operator: simplecss::AttributeOperator) -> bool {
            let node = &self.dom.nodes[self.nid];
            match local_name {
                "id" => !node.id.is_empty() && operator.matches(&node.id),
                "class" => {
                    let joined = node.classes.join(" ");
                    !joined.is_empty() && operator.matches(&joined)
                }
                _ => false,
            }
        }

        fn pseudo_class_matches(&self, _class: simplecss::PseudoClass) -> bool {
            false
        }
    }

    sel.matches(&DomElem { dom, nid })
}

// ============================================================================
// Text Wrapping Helper
// ============================================================================

fn wrap_text(text: &str, max_width_px: f32, font_scale: usize) -> Vec<String> {
    let char_w = (8 * font_scale.max(1)) as f32;
    let max_chars = ((max_width_px / char_w) as usize).max(1);
    let mut lines = Vec::new();
    let mut cur = String::new();

    for word in text.split_whitespace() {
        let wlen = word.chars().count();
        let clen = cur.chars().count();
        if clen == 0 {
            if wlen <= max_chars {
                cur.push_str(word);
            } else {
                // Hard-wrap long word/URL
                let mut start = 0;
                let chars: Vec<char> = word.chars().collect();
                while start < chars.len() {
                    let end = (start + max_chars).min(chars.len());
                    lines.push(chars[start..end].iter().collect());
                    start = end;
                }
            }
        } else if clen + 1 + wlen <= max_chars {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(core::mem::take(&mut cur));
            cur.push_str(word);
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() && !text.is_empty() {
        lines.push(text.to_string());
    }
    lines
}

// ============================================================================
// Public Entry Point: `layout_html`
// ============================================================================

struct TextMeasureCtx {
    text: String,
    font_scale: usize,
}

pub fn layout_html(html: &str, extra_css: &str, viewport_w: usize, dark_mode: bool) -> LayoutPage {
    let (dom, inline_css, title) = parse_html_dom(html);
    let mut combined_css = String::with_capacity(extra_css.len() + inline_css.len() + 2);
    combined_css.push_str(extra_css);
    combined_css.push('\n');
    combined_css.push_str(&inline_css);

    let sheet = simplecss::StyleSheet::parse(&combined_css);
    let css_rules_count = sheet.rules.len();

    // Extract CSS custom properties (`--var: value`) from `:root` or any rule
    let mut css_vars: BTreeMap<String, String> = BTreeMap::new();
    for rule in &sheet.rules {
        for decl in &rule.declarations {
            if decl.name.starts_with("--") {
                css_vars.insert(decl.name.to_string(), decl.value.to_string());
            }
        }
    }

    let default_bg: CssColor = if dark_mode { (14, 18, 28) } else { (246, 247, 251) };
    let default_fg: CssColor = if dark_mode { (220, 228, 244) } else { (28, 34, 48) };
    let vw = viewport_w.max(320) as f32;

    // Resolve computed styles for every DOM node
    let mut computed: Vec<ComputedStyle> = Vec::with_capacity(dom.nodes.len());
    for nid in 0..dom.nodes.len() {
        let node = &dom.nodes[nid];
        let parent_color = node
            .parent
            .and_then(|p| computed.get(p))
            .map(|cs| cs.color)
            .unwrap_or(default_fg);
        let parent_scale = node
            .parent
            .and_then(|p| computed.get(p))
            .map(|cs| cs.font_scale)
            .unwrap_or(1);
        let parent_align = node
            .parent
            .and_then(|p| computed.get(p))
            .map(|cs| cs.align)
            .unwrap_or(TextAlign::Left);

        let mut cs = ComputedStyle::default_for(&node.tag, parent_color, dark_mode);
        if node.tag == "#text" {
            cs.font_scale = parent_scale;
            cs.align = parent_align;
        } else if nid > 0 {
            if node.tag == "img" {
                if let Some(iw) = node.img_w {
                    cs.taffy.size.width = length(iw.clamp(16.0, vw));
                }
                if let Some(ih) = node.img_h {
                    cs.taffy.size.height = length(ih.clamp(16.0, 600.0));
                }
            }
            // Apply matching `simplecss` rules
            for rule in &sheet.rules {
                if selector_matches_dom(&rule.selector, &dom, nid) {
                    for decl in &rule.declarations {
                        apply_declaration(&mut cs, decl.name, decl.value, &css_vars, vw);
                    }
                }
            }
            // Apply inline `style="..."` declarations (highest specificity)
            if !node.inline_style.is_empty() {
                for decl in simplecss::DeclarationTokenizer::from(node.inline_style.as_str()) {
                    apply_declaration(&mut cs, decl.name, decl.value, &css_vars, vw);
                }
            }
        }
        computed.push(cs);
    }

    // Determine page background from body/html if styled
    let mut page_bg = default_bg;
    for (nid, node) in dom.nodes.iter().enumerate() {
        if node.tag == "body" || node.tag == "html" {
            if let Some(bg) = computed[nid].bg {
                page_bg = bg;
            }
        }
    }

    // Build `taffy::TaffyTree`
    let mut tree: TaffyTree<TextMeasureCtx> = TaffyTree::new();
    let mut taffy_nodes: Vec<Option<NodeId>> = vec![None; dom.nodes.len()];

    fn build_taffy_rec(
        nid: usize,
        dom: &DomTree,
        computed: &[ComputedStyle],
        tree: &mut TaffyTree<TextMeasureCtx>,
        taffy_nodes: &mut [Option<NodeId>],
    ) -> Option<NodeId> {
        if computed[nid].display_none {
            return None;
        }
        let node = &dom.nodes[nid];
        if node.tag == "#text" || (node.tag == "img" && !node.text.is_empty()) {
            let ctx = TextMeasureCtx {
                text: node.text.clone(),
                font_scale: computed[nid].font_scale,
            };
            let tid = tree.new_leaf_with_context(computed[nid].taffy.clone(), ctx).ok()?;
            taffy_nodes[nid] = Some(tid);
            return Some(tid);
        }

        let mut child_ids = Vec::new();
        for &ch in &node.children {
            if let Some(cid) = build_taffy_rec(ch, dom, computed, tree, taffy_nodes) {
                child_ids.push(cid);
            }
        }
        let tid = tree.new_with_children(computed[nid].taffy.clone(), &child_ids).ok()?;
        taffy_nodes[nid] = Some(tid);
        Some(tid)
    }

    let root_tid = build_taffy_rec(0, &dom, &computed, &mut tree, &mut taffy_nodes);

    if let Some(rtid) = root_tid {
        let avail = Size {
            width: AvailableSpace::Definite(vw),
            height: AvailableSpace::MaxContent,
        };
        let _ = tree.compute_layout_with_measure(
            rtid,
            avail,
            |known_dims, avail_space, _nid, ctx, _style| {
                let Some(tctx) = ctx else {
                    return Size::ZERO;
                };
                let scale = tctx.font_scale.max(1);
                let char_w = (8 * scale) as f32;
                let line_h = (10 * scale + 4) as f32;
                let max_w = match known_dims.width {
                    Some(w) => w,
                    None => match avail_space.width {
                        AvailableSpace::Definite(w) => w.max(char_w),
                        AvailableSpace::MinContent => {
                            let longest = tctx.text.split_whitespace().map(|w| w.chars().count()).max().unwrap_or(1);
                            (longest as f32) * char_w
                        }
                        AvailableSpace::MaxContent => (tctx.text.chars().count().max(1) as f32) * char_w,
                    },
                };
                let lines = wrap_text(&tctx.text, max_w, scale);
                let longest_line = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
                let w = ((longest_line as f32) * char_w).min(max_w);
                let h = (lines.len().max(1) as f32) * line_h;
                Size {
                    width: known_dims.width.unwrap_or(w),
                    height: known_dims.height.unwrap_or(h),
                }
            },
        );
    }

    // Flatten computed Taffy layout into `Vec<PaintBox>` in paint order
    let mut boxes = Vec::new();
    let mut max_bottom = 0i32;

    #[allow(clippy::too_many_arguments)]
    fn collect_boxes(
        nid: usize,
        ox: f32,
        oy: f32,
        inherited_href: Option<&str>,
        dom: &DomTree,
        computed: &[ComputedStyle],
        tree: &TaffyTree<TextMeasureCtx>,
        taffy_nodes: &[Option<NodeId>],
        boxes: &mut Vec<PaintBox>,
        max_bottom: &mut i32,
    ) {
        let Some(tid) = taffy_nodes[nid] else { return; };
        let Ok(layout) = tree.layout(tid) else { return; };

        let x = ox + layout.location.x;
        let y = oy + layout.location.y;
        let w = layout.size.width;
        let h = layout.size.height;
        let bottom = (y + h) as i32;
        if bottom > *max_bottom {
            *max_bottom = bottom;
        }

        let node = &dom.nodes[nid];
        let cs = &computed[nid];
        let href = node.href.as_deref().or(inherited_href);

        let is_text_leaf = node.tag == "#text" || node.tag == "img";
        if is_text_leaf {
            let lines = if node.tag == "img" {
                if node.text.is_empty() { Vec::new() } else { wrap_text(&node.text, w.max(16.0), 1) }
            } else {
                wrap_text(&node.text, w.max(16.0), cs.font_scale)
            };
            boxes.push(PaintBox {
                x: x as i32,
                y: y as i32,
                w: w as i32,
                h: h as i32,
                bg: cs.bg,
                border: cs.border_color,
                border_w: cs.border_w,
                radius: cs.radius,
                text_lines: lines,
                text_color: cs.color,
                font_scale: cs.font_scale,
                align: cs.align,
                href: href.map(|s| s.to_string()),
                img_src: node.img_src.clone(),
                pad_l: 0,
                pad_t: 0,
            });
            return;
        }

        if nid > 0 && (cs.bg.is_some() || cs.border_color.is_some()) {
            boxes.push(PaintBox {
                x: x as i32,
                y: y as i32,
                w: w as i32,
                h: h as i32,
                bg: cs.bg,
                border: cs.border_color,
                border_w: cs.border_w,
                radius: cs.radius,
                text_lines: Vec::new(),
                text_color: cs.color,
                font_scale: cs.font_scale,
                align: cs.align,
                href: href.map(|s| s.to_string()),
                img_src: None,
                pad_l: layout.padding.left as i32,
                pad_t: layout.padding.top as i32,
            });
        }

        for &ch in &node.children {
            collect_boxes(ch, x, y, href, dom, computed, tree, taffy_nodes, boxes, max_bottom);
        }
    }

    collect_boxes(0, 0.0, 0.0, None, &dom, &computed, &tree, &taffy_nodes, &mut boxes, &mut max_bottom);

    LayoutPage {
        title,
        bg: page_bg,
        doc_height: max_bottom + 40,
        boxes,
        css_rules_count,
        dom_nodes_count: dom.nodes.len(),
    }
}
