use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::apps::css_lite::{self, CssColor, CssDisplay, CssProps, StyleSheet, TextAlign};
use crate::fb::{self, Framebuffer};
use crate::interrupts::{self, LineEditor};
use crate::{http, mouse, ramfs, vga_buffer};

const TAB_H: usize = 30;
const NAV_H: usize = 38;
const BM_H: usize = 26;
const CHROME_H: usize = TAB_H + NAV_H + BM_H; // 94px
const FIND_H: usize = 30;
const STATUS_H: usize = 24;
const MAX_TABS: usize = 8;
const MAX_REMOTE_IMGS_PER_PAGE: usize = 18;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusMode {
    Page,
    UrlBar,
    FindBar,
    FormInput(usize), // index into active tab's form_inputs
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextStyle {
    H1,
    H2,
    H3,
    Body,
    Code,
    Quote,
    Muted,
}

#[derive(Clone, Copy)]
struct Theme {
    bg: (u8, u8, u8),
    chrome_bg: (u8, u8, u8),
    tab_bg: (u8, u8, u8),
    tab_active: (u8, u8, u8),
    border: (u8, u8, u8),
    accent: (u8, u8, u8),
    text: (u8, u8, u8),
    muted: (u8, u8, u8),
    h1: (u8, u8, u8),
    h2: (u8, u8, u8),
    h3: (u8, u8, u8),
    link: (u8, u8, u8),
    link_hover: (u8, u8, u8),
    code_bg: (u8, u8, u8),
    code_fg: (u8, u8, u8),
    quote_bg: (u8, u8, u8),
    quote_bar: (u8, u8, u8),
    card_bg: (u8, u8, u8),
    card_hover: (u8, u8, u8),
    input_bg: (u8, u8, u8),
    find_hl: (u8, u8, u8),
}

const DARK_THEME: Theme = Theme {
    bg: (14, 18, 28),
    chrome_bg: (22, 27, 42),
    tab_bg: (18, 22, 34),
    tab_active: (30, 38, 58),
    border: (52, 68, 98),
    accent: (122, 162, 247),
    text: (220, 228, 244),
    muted: (132, 148, 178),
    h1: (125, 207, 255),
    h2: (224, 175, 104),
    h3: (158, 206, 106),
    link: (115, 218, 202),
    link_hover: (255, 224, 102),
    code_bg: (24, 31, 48),
    code_fg: (168, 232, 176),
    quote_bg: (20, 27, 44),
    quote_bar: (122, 162, 247),
    card_bg: (22, 29, 46),
    card_hover: (32, 42, 66),
    input_bg: (12, 16, 26),
    find_hl: (110, 82, 24),
};

const LIGHT_THEME: Theme = Theme {
    bg: (246, 247, 251),
    chrome_bg: (228, 232, 242),
    tab_bg: (212, 218, 232),
    tab_active: (246, 247, 251),
    border: (176, 186, 206),
    accent: (46, 108, 224),
    text: (28, 34, 48),
    muted: (102, 114, 138),
    h1: (22, 74, 178),
    h2: (156, 84, 18),
    h3: (30, 122, 68),
    link: (24, 98, 214),
    link_hover: (196, 56, 28),
    code_bg: (232, 236, 246),
    code_fg: (32, 92, 54),
    quote_bg: (236, 240, 250),
    quote_bar: (46, 108, 224),
    card_bg: (235, 239, 248),
    card_hover: (220, 228, 244),
    input_bg: (255, 255, 255),
    find_hl: (255, 232, 128),
};

#[allow(dead_code)]
struct InlineThumb {
    orig_w: usize,
    orig_h: usize,
    w: usize,
    h: usize,
    fmt: &'static str,
    rgb: Vec<u8>,
}

struct FormInputState {
    action: String,
    param_name: String,
    placeholder: String,
    submit_label: String,
    editor: LineEditor,
}

struct InlineImage {
    label: String,
    href: String,
    thumb: InlineThumb,
}

enum DocItem {
    TextLine {
        text: String,
        style: TextStyle,
        link: Option<String>,
        indent: usize,
        height: usize,
        fg: Option<CssColor>,
        bg: Option<CssColor>,
        border: Option<CssColor>,
        align: TextAlign,
    },
    NavBar {
        links: Vec<(String, String)>,
        bg: Option<CssColor>,
        fg: Option<CssColor>,
        height: usize,
    },
    TableRow {
        cells: Vec<String>,
        is_header: bool,
        height: usize,
    },
    Rule {
        height: usize,
    },
    ImageRow {
        imgs: Vec<InlineImage>,
        height: usize,
    },
    FormBox {
        input_idx: usize,
        height: usize,
    },
    SpeedDial {
        height: usize,
    },
}

impl DocItem {
    fn height(&self) -> usize {
        match self {
            DocItem::TextLine { height, .. } => *height,
            DocItem::NavBar { height, .. } => *height,
            DocItem::TableRow { height, .. } => *height,
            DocItem::Rule { height } => *height,
            DocItem::ImageRow { height, .. } => *height,
            DocItem::FormBox { height, .. } => *height,
            DocItem::SpeedDial { height } => *height,
        }
    }

    fn matches_query(&self, q_lower: &str) -> bool {
        if q_lower.is_empty() {
            return false;
        }
        match self {
            DocItem::TextLine { text, .. } => text.to_ascii_lowercase().contains(q_lower),
            DocItem::NavBar { links, .. } => links
                .iter()
                .any(|(l, _)| l.to_ascii_lowercase().contains(q_lower)),
            DocItem::TableRow { cells, .. } => cells
                .iter()
                .any(|c| c.to_ascii_lowercase().contains(q_lower)),
            DocItem::ImageRow { imgs, .. } => imgs
                .iter()
                .any(|im| im.label.to_ascii_lowercase().contains(q_lower)),
            _ => false,
        }
    }
}

struct HitLink {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    href: String,
}

struct HitFormBox {
    input_idx: usize,
    box_x0: i32,
    box_y0: i32,
    box_x1: i32,
    box_y1: i32,
    btn_x0: i32,
    btn_y0: i32,
    btn_x1: i32,
    btn_y1: i32,
}

struct Bookmark {
    label: String,
    url: String,
}

struct Tab {
    url: String,
    title: String,
    status: String,
    raw_source: String,
    raw_bytes: Vec<u8>,
    view_source: bool,
    page_bg: Option<CssColor>,
    page_fg: Option<CssColor>,
    css_rules: usize,
    taffy_page: Option<css_lite::layout::LayoutPage>,
    taffy_imgs: alloc::collections::BTreeMap<String, InlineThumb>,
    items: Vec<DocItem>,
    form_inputs: Vec<FormInputState>,
    scroll_y: usize,
    total_h: usize,
    history: Vec<String>,
    hist_pos: usize,
    last_raw_img: Option<(String, Vec<u8>)>,
}

impl Tab {
    fn new() -> Self {
        Self {
            url: String::from("arns://home"),
            title: String::from("New Tab"),
            status: String::from("Ready"),
            raw_source: String::new(),
            raw_bytes: Vec::new(),
            view_source: false,
            page_bg: None,
            page_fg: None,
            css_rules: 0,
            taffy_page: None,
            taffy_imgs: alloc::collections::BTreeMap::new(),
            items: Vec::new(),
            form_inputs: Vec::new(),
            scroll_y: 0,
            total_h: 0,
            history: Vec::new(),
            hist_pos: 0,
            last_raw_img: None,
        }
    }

    fn recompute_total_h(&mut self) {
        self.total_h = self.items.iter().map(|it| it.height()).sum::<usize>() + 36;
    }
}

struct BrowserState {
    tabs: Vec<Tab>,
    active_tab: usize,
    bookmarks: Vec<Bookmark>,
    focus: FocusMode,
    url_editor: LineEditor,
    find_open: bool,
    find_editor: LineEditor,
    find_matches: Vec<usize>, // item indices
    find_cursor: usize,
    dark_mode: bool,
    css_enabled: bool,
    load_remote_imgs: bool,
    hit_links: Vec<HitLink>,
    hit_forms: Vec<HitFormBox>,
    hovered_link: Option<String>,
    dragging_scrollbar: bool,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    dirty: bool,
    pending_nav: Option<(String, bool)>, // (url, push_history)
    pending_fullscreen_img: Option<(String, Vec<u8>)>,
}

const SPEED_DIAL: [(&str, &str, &str, (u8, u8, u8)); 8] = [
    ("DuckDuckGo Lite", "Private Web Search", "https://lite.duckduckgo.com/lite/", (222, 88, 51)),
    ("Wikipedia", "Free Encyclopedia", "https://en.m.wikipedia.org/wiki/Operating_system", (100, 149, 237)),
    ("Hacker News", "Tech & Systems News", "https://news.ycombinator.com/", (242, 128, 36)),
    ("ArnsOS Docs", "Official GitHub Pages", "https://independent-coder.github.io/arns_os/", (122, 162, 247)),
    ("Example.com", "IANA TLS 1.3 Test", "https://example.com/", (86, 182, 134)),
    ("CERN 1991", "First Website Ever", "http://info.cern.ch/", (180, 138, 240)),
    ("NeverSSL", "Plain HTTP Test", "http://neverssl.com/", (214, 168, 72)),
    ("Text NPR", "Clean News Reader", "https://text.npr.org/", (88, 178, 212)),
];

fn default_bookmarks() -> Vec<Bookmark> {
    let mut b = Vec::new();
    b.push(Bookmark { label: "Home".into(), url: "arns://home".into() });
    b.push(Bookmark { label: "CSS".into(), url: "arns://css".into() });
    b.push(Bookmark { label: "DDG".into(), url: "https://lite.duckduckgo.com/lite/".into() });
    b.push(Bookmark { label: "Wiki".into(), url: "https://en.m.wikipedia.org/wiki/Main_Page".into() });
    b.push(Bookmark { label: "HN".into(), url: "https://news.ycombinator.com/".into() });
    b.push(Bookmark { label: "Docs".into(), url: "https://independent-coder.github.io/arns_os/".into() });
    b.push(Bookmark { label: "Example".into(), url: "https://example.com/".into() });
    b.push(Bookmark { label: "CERN".into(), url: "http://info.cern.ch/".into() });
    b
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let nl = raw[i..].windows(2).position(|w| w == b"\r\n")?;
        let size_line = core::str::from_utf8(&raw[i..i + nl]).ok()?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let sz = usize::from_str_radix(hex_part, 16).ok()?;
        i += nl + 2;
        if sz == 0 {
            return Some(out);
        }
        if i + sz > raw.len() {
            out.extend_from_slice(&raw[i..]);
            return Some(out);
        }
        out.extend_from_slice(&raw[i..i + sz]);
        i += sz;
        if i + 2 <= raw.len() && &raw[i..i + 2] == b"\r\n" {
            i += 2;
        }
    }
    Some(out)
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                if semi <= 12 {
                    let ent = &s[i + 1..i + semi];
                    let rep: Option<&str> = match ent {
                        "amp" => Some("&"),
                        "lt" => Some("<"),
                        "gt" => Some(">"),
                        "quot" => Some("\""),
                        "apos" | "#39" | "#039" | "#x27" => Some("'"),
                        "nbsp" | "#160" | "#xA0" | "#xa0" => Some(" "),
                        "copy" => Some("(c)"),
                        "reg" => Some("(R)"),
                        "trade" => Some("(TM)"),
                        "mdash" | "#8212" | "#x2014" => Some("--"),
                        "ndash" | "#8211" | "#x2013" => Some("-"),
                        "lsquo" | "rsquo" | "#8216" | "#8217" => Some("'"),
                        "ldquo" | "rdquo" | "#8220" | "#8221" => Some("\""),
                        "hellip" | "#8230" => Some("..."),
                        "bull" | "middot" | "#8226" | "#183" => Some("*"),
                        "rarr" | "#8594" => Some("->"),
                        "larr" | "#8592" => Some("<-"),
                        "laquo" => Some("<<"),
                        "raquo" => Some(">>"),
                        _ => None,
                    };
                    if let Some(r) = rep {
                        out.push_str(r);
                        i += semi + 1;
                        continue;
                    }
                    if let Some(num_str) = ent.strip_prefix('#') {
                        let code = if let Some(hx) = num_str.strip_prefix('x').or_else(|| num_str.strip_prefix('X')) {
                            u32::from_str_radix(hx, 16).ok()
                        } else {
                            num_str.parse::<u32>().ok()
                        };
                        if let Some(cp) = code {
                            if (0x20..=0x7E).contains(&cp) {
                                out.push(cp as u8 as char);
                                i += semi + 1;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        let b = bytes[i];
        if (0x20..=0x7E).contains(&b) {
            out.push(b as char);
        } else if b == b'\n' || b == b'\r' || b == b'\t' {
            out.push(' ');
        } else if b >= 0xC0 {
            // Simple UTF-8 fallback for common Latin/punctuation sequences
            if i + 1 < bytes.len() && b == 0xC3 {
                let mapped = match bytes[i + 1] {
                    0xA0..=0xA5 => 'a',
                    0xA7 => 'c',
                    0xA8..=0xAB => 'e',
                    0xAC..=0xAF => 'i',
                    0xB1 => 'n',
                    0xB2..=0xB6 => 'o',
                    0xB9..=0xBC => 'u',
                    0x80..=0x85 => 'A',
                    0x87 => 'C',
                    0x88..=0x8B => 'E',
                    0x8C..=0x8F => 'I',
                    0x92..=0x96 => 'O',
                    0x99..=0x9C => 'U',
                    _ => ' ',
                };
                out.push(mapped);
                i += 2;
                continue;
            } else if i + 2 < bytes.len() && b == 0xE2 && bytes[i + 1] == 0x80 {
                let mapped = match bytes[i + 2] {
                    0x93 | 0x94 => '-',
                    0x98 | 0x99 => '\'',
                    0x9C | 0x9D => '"',
                    0xA2 => '*',
                    0xA6 => '.',
                    _ => ' ',
                };
                out.push(mapped);
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn extract_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let lower = tag_inner.to_ascii_lowercase();
    let pat = format!("{}=", attr_name);
    let mut search_from = 0usize;
    while let Some(pos) = lower[search_from..].find(&pat) {
        let abs = search_from + pos;
        let ok_boundary = abs == 0
            || lower.as_bytes()[abs - 1].is_ascii_whitespace()
            || lower.as_bytes()[abs - 1] == b'/';
        if !ok_boundary {
            search_from = abs + pat.len();
            continue;
        }
        let start = abs + pat.len();
        let rest = tag_inner[start..].trim_start();
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"')?;
            return Some(decode_entities(stripped[..end].trim()));
        } else if let Some(stripped) = rest.strip_prefix('\'') {
            let end = stripped.find('\'')?;
            return Some(decode_entities(stripped[..end].trim()));
        } else {
            let end = rest
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .unwrap_or(rest.len());
            return Some(decode_entities(rest[..end].trim()));
        }
    }
    None
}

fn resolve_url(base_url: &str, href: &str) -> String {
    let h = href.trim();
    if h.is_empty() || h.starts_with('#') || h.starts_with("javascript:") {
        return base_url.to_string();
    }
    if h.starts_with("http://") || h.starts_with("https://") || h.starts_with("arns://") {
        return h.to_string();
    }
    if let Some(rest) = h.strip_prefix("//") {
        return format!("https://{}", rest);
    }
    if let Some(scheme_sep) = base_url.find("://") {
        let scheme = &base_url[..scheme_sep];
        let after_scheme = &base_url[scheme_sep + 3..];
        let (host_port, base_path) = match after_scheme.find('/') {
            Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
            None => (after_scheme, "/"),
        };
        if h.starts_with('/') {
            return format!("{}://{}{}", scheme, host_port, h);
        }
        if h.starts_with('?') {
            let path_no_q = base_path.split('?').next().unwrap_or("/");
            return format!("{}://{}{}{}", scheme, host_port, path_no_q, h);
        }
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        return format!("{}://{}{}{}", scheme, host_port, dir, h);
    }
    h.to_string()
}

struct ParsedDoc {
    title: String,
    items: Vec<DocItem>,
    form_inputs: Vec<FormInputState>,
    page_bg: Option<CssColor>,
    page_fg: Option<CssColor>,
    css_rules: usize,
    ext_css: String,
}

fn push_inline_image(items: &mut Vec<DocItem>, img: InlineImage, max_w: usize) {
    let img_w = img.thumb.w;
    let img_h = img.thumb.h;
    if let Some(DocItem::ImageRow { imgs, height }) = items.last_mut() {
        let cur_w: usize = imgs.iter().map(|im| im.thumb.w + 10).sum();
        if cur_w + img_w <= max_w {
            *height = (*height).max(img_h + 16);
            imgs.push(img);
            return;
        }
    }
    items.push(DocItem::ImageRow {
        imgs: alloc::vec![img],
        height: img_h + 16,
    });
}

fn collect_stylesheet(base_url: &str, html: &str, fetch_external: bool) -> (StyleSheet, String) {
    let mut sheet = StyleSheet::new();
    let mut ext_css = String::new();
    let bytes = html.as_bytes();
    let mut i = 0usize;
    let mut ext_fetched = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(close_rel) = html[i + 1..].find('>') {
                let raw_tag = html[i + 1..i + 1 + close_rel].trim();
                let lower = raw_tag.to_ascii_lowercase();
                if lower.starts_with("style") && !lower.starts_with("style/") {
                    let body_start = i + 1 + close_rel + 1;
                    if let Some(end_rel) = html[body_start..].to_ascii_lowercase().find("</style") {
                        sheet.parse_css(&html[body_start..body_start + end_rel]);
                        i = body_start + end_rel + 8;
                        continue;
                    }
                } else if fetch_external && ext_fetched < 4 && lower.starts_with("link") {
                    if let Some(rel) = extract_attr(raw_tag, "rel") {
                        if rel.to_ascii_lowercase().contains("stylesheet") {
                            if let Some(href) = extract_attr(raw_tag, "href") {
                                let full = resolve_url(base_url, &href);
                                if full.starts_with("http://") || full.starts_with("https://") {
                                    ext_fetched += 1;
                                    vga_buffer::start_capture();
                                    let res = http::fetch_url_full(&full);
                                    let _ = vga_buffer::stop_capture();
                                    if let Ok((_, hdrs, body)) = res {
                                        let decoded = if hdrs.to_ascii_lowercase().contains("transfer-encoding: chunked") {
                                            decode_chunked_body(&body).unwrap_or(body)
                                        } else {
                                            body
                                        };
                                        let take = decoded.len().min(131072);
                                        let css_text = String::from_utf8_lossy(&decoded[..take]);
                                        sheet.parse_css(&css_text);
                                        ext_css.push_str(&css_text);
                                        ext_css.push('\n');
                                    }
                                }
                            }
                        }
                    }
                }
                i += close_rel + 2;
                continue;
            }
        }
        i += 1;
    }
    (sheet, ext_css)
}

fn wrap_and_push_styled(
    items: &mut Vec<DocItem>,
    text: &str,
    style: TextStyle,
    link: Option<String>,
    indent: usize,
    max_width_px: usize,
    css: CssProps,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "*" {
        return;
    }
    let scale = if style == TextStyle::H1 || css.large_font == Some(true) { 2 } else { 1 };
    let char_w = 8 * scale;
    let line_h = match style {
        TextStyle::H1 => 28,
        TextStyle::H2 => 20,
        TextStyle::H3 => 18,
        TextStyle::Code => 15,
        _ => if scale == 2 { 24 } else { 16 },
    };
    let avail_px = max_width_px.saturating_sub(indent);
    let max_chars = (avail_px / char_w).max(16);
    let align = css.align.unwrap_or(TextAlign::Left);

    let mut cur_line = String::new();
    for word in trimmed.split_whitespace() {
        if cur_line.is_empty() {
            if word.len() > max_chars {
                cur_line.push_str(&word[..max_chars]);
            } else {
                cur_line.push_str(word);
            }
        } else if cur_line.len() + 1 + word.len() <= max_chars {
            cur_line.push(' ');
            cur_line.push_str(word);
        } else {
            items.push(DocItem::TextLine {
                text: cur_line,
                style,
                link: link.clone(),
                indent,
                height: line_h,
                fg: css.color,
                bg: css.bg,
                border: css.border,
                align,
            });
            cur_line = if word.len() > max_chars {
                word[..max_chars].to_string()
            } else {
                word.to_string()
            };
        }
    }
    if !cur_line.is_empty() {
        items.push(DocItem::TextLine {
            text: cur_line,
            style,
            link,
            indent,
            height: line_h,
            fg: css.color,
            bg: css.bg,
            border: css.border,
            align,
        });
    }
}

fn wrap_and_push(
    items: &mut Vec<DocItem>,
    text: &str,
    style: TextStyle,
    link: Option<String>,
    indent: usize,
    max_width_px: usize,
) {
    wrap_and_push_styled(items, text, style, link, indent, max_width_px, CssProps::default());
}

fn parse_html_document(
    base_url: &str,
    html: &str,
    viewport_w: usize,
    load_remote_imgs: bool,
    css_enabled: bool,
) -> ParsedDoc {
    let max_w = viewport_w.saturating_sub(56).max(240);
    let mut title = String::from("Untitled Page");
    let mut items: Vec<DocItem> = Vec::new();
    let mut form_inputs: Vec<FormInputState> = Vec::new();

    let (sheet, ext_css) = if css_enabled {
        collect_stylesheet(base_url, html, base_url.starts_with("http"))
    } else {
        (StyleSheet::new(), String::new())
    };
    let body_props = if css_enabled {
        sheet.compute("body", None, &[], None)
    } else {
        CssProps::default()
    };
    let mut page_bg = body_props.bg;
    let mut page_fg = body_props.color;

    let mut cur_style = TextStyle::Body;
    let mut cur_link: Option<String> = None;
    let mut cur_indent = 0usize;
    let mut in_title = false;
    let mut in_pre = false;
    let mut in_li = false;
    let mut skip_depth = 0usize;
    let mut hidden_depth = 0usize;
    let mut nav_depth = 0usize;
    let mut nav_links: Vec<(String, String)> = Vec::new();
    let mut nav_bg: Option<CssColor> = None;
    let mut nav_fg: Option<CssColor> = None;
    let mut style_stack: Vec<(String, CssProps, bool)> = Vec::new();
    let mut buf = String::new();
    let mut title_buf = String::new();
    let mut cur_form_action: Option<String> = None;
    let mut in_table_row = false;
    let mut row_cells: Vec<String> = Vec::new();
    let mut row_is_header = false;
    let mut remote_img_count = 0usize;

    let effective_css = |stack: &[(String, CssProps, bool)]| -> CssProps {
        let mut p = CssProps::default();
        for (_, sp, _) in stack {
            if sp.color.is_some() { p.color = sp.color; }
            if sp.bg.is_some() { p.bg = sp.bg; }
            if sp.border.is_some() { p.border = sp.border; }
            if sp.align.is_some() { p.align = sp.align; }
            if sp.large_font.is_some() { p.large_font = sp.large_font; }
        }
        p
    };

    let flush = |items: &mut Vec<DocItem>,
                 buf: &mut String,
                 style: TextStyle,
                 link: &Option<String>,
                 indent: usize,
                 in_pre: bool,
                 in_li: bool,
                 css: CssProps| {
        if in_pre {
            for raw_line in buf.lines() {
                let dec = decode_entities(raw_line);
                if !dec.is_empty() {
                    items.push(DocItem::TextLine {
                        text: dec,
                        style: TextStyle::Code,
                        link: link.clone(),
                        indent: indent + 8,
                        height: 15,
                        fg: css.color,
                        bg: css.bg,
                        border: None,
                        align: TextAlign::Left,
                    });
                }
            }
            buf.clear();
            return;
        }
        let decoded = decode_entities(buf);
        let trimmed = decoded.trim();
        if !trimmed.is_empty() {
            if in_li {
                let with_bullet = format!("* {}", trimmed);
                wrap_and_push_styled(items, &with_bullet, style, link.clone(), indent, max_w, css);
            } else {
                wrap_and_push_styled(items, trimmed, style, link.clone(), indent, max_w, css);
            }
        }
        buf.clear();
    };

    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
            }
            if let Some(close_rel) = html[i + 1..].find('>') {
                let raw_tag = html[i + 1..i + 1 + close_rel].trim();
                let is_closing = raw_tag.starts_with('/');
                let is_self_closing = raw_tag.ends_with('/');
                let clean_tag = raw_tag.trim_start_matches('/').trim_end_matches('/').trim();
                let tag_name = clean_tag
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();

                if in_title && is_closing && tag_name == "title" {
                    in_title = false;
                    let t = decode_entities(&title_buf).trim().to_string();
                    if !t.is_empty() {
                        title = t;
                    }
                    i += close_rel + 2;
                    continue;
                }

                if tag_name == "title" && !is_closing {
                    in_title = true;
                    title_buf.clear();
                    i += close_rel + 2;
                    continue;
                }

                if matches!(tag_name.as_str(), "script" | "style" | "head" | "svg" | "noscript") {
                    if is_closing {
                        skip_depth = skip_depth.saturating_sub(1);
                    } else if !is_self_closing {
                        skip_depth += 1;
                    }
                    i += close_rel + 2;
                    continue;
                }

                if skip_depth == 0 {
                    // Track CSS-Lite style & display:none stack for container/inline tags
                    let is_void = is_self_closing
                        || matches!(tag_name.as_str(), "img" | "br" | "hr" | "input" | "meta" | "link" | "area" | "base" | "col" | "source");

                    let mut tag_css = CssProps::default();
                    if css_enabled && !is_closing {
                        let id_attr = extract_attr(clean_tag, "id");
                        let cls_attr = extract_attr(clean_tag, "class").unwrap_or_default();
                        let classes: Vec<&str> = cls_attr.split_whitespace().collect();
                        let inl_attr = extract_attr(clean_tag, "style");
                        tag_css = sheet.compute(&tag_name, id_attr.as_deref(), &classes, inl_attr.as_deref());

                        if tag_name == "body" {
                            if tag_css.bg.is_some() { page_bg = tag_css.bg; }
                            if tag_css.color.is_some() { page_fg = tag_css.color; }
                        }

                        let is_hidden = tag_css.display == Some(CssDisplay::None)
                            || clean_tag.contains(" hidden")
                            || classes.iter().any(|c| *c == "u-srOnly" || *c == "sr-only" || *c == "visually-hidden" || *c == "hidden");

                        if !is_void {
                            if is_hidden {
                                hidden_depth += 1;
                            }
                            style_stack.push((tag_name.clone(), tag_css, is_hidden));
                        } else if is_hidden {
                            i += close_rel + 2;
                            continue;
                        }
                    } else if css_enabled && is_closing {
                        if let Some(pos) = style_stack.iter().rposition(|(t, _, _)| t == &tag_name) {
                            let (_, _, was_hidden) = style_stack.remove(pos);
                            if was_hidden {
                                hidden_depth = hidden_depth.saturating_sub(1);
                            }
                        }
                    }

                    if hidden_depth > 0 {
                        buf.clear();
                        i += close_rel + 2;
                        continue;
                    }

                    let cur_css = effective_css(&style_stack);

                    // Horizontal <nav> collector
                    if tag_name == "nav" {
                        flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                        if !is_closing {
                            nav_depth += 1;
                            nav_links.clear();
                            nav_bg = tag_css.bg.or(cur_css.bg);
                            nav_fg = tag_css.color.or(cur_css.color);
                        } else if nav_depth > 0 {
                            nav_depth -= 1;
                            if nav_depth == 0 && !nav_links.is_empty() {
                                // Estimate wrapped rows for NavBar height
                                let mut rx = 0usize;
                                let mut rows = 1usize;
                                for (lbl, _) in &nav_links {
                                    let lw = lbl.len() * 8 + 18;
                                    if rx > 0 && rx + lw > max_w {
                                        rows += 1;
                                        rx = lw;
                                    } else {
                                        rx += lw;
                                    }
                                }
                                items.push(DocItem::NavBar {
                                    links: nav_links.clone(),
                                    bg: nav_bg,
                                    fg: nav_fg,
                                    height: rows * 24 + 8,
                                });
                                nav_links.clear();
                            }
                        }
                        i += close_rel + 2;
                        continue;
                    }

                    if nav_depth > 0 {
                        if tag_name == "a" {
                            if is_closing {
                                let lbl = decode_entities(&buf).trim().to_string();
                                if !lbl.is_empty() && lbl.len() <= 28 && nav_links.len() < 16 {
                                    if let Some(href) = cur_link.take() {
                                        nav_links.push((lbl, href));
                                    }
                                }
                                cur_link = None;
                                buf.clear();
                            } else if let Some(href) = extract_attr(clean_tag, "href") {
                                buf.clear();
                                cur_link = Some(resolve_url(base_url, &href));
                            }
                        }
                        i += close_rel + 2;
                        continue;
                    }

                    match tag_name.as_str() {
                        "h1" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H1 };
                        }
                        "h2" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H2 };
                        }
                        "h3" | "h4" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H3 };
                        }
                        "blockquote" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            if is_closing {
                                cur_style = TextStyle::Body;
                                cur_indent = cur_indent.saturating_sub(18);
                            } else {
                                cur_style = TextStyle::Quote;
                                cur_indent += 18;
                            }
                        }
                        "pre" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            in_pre = !is_closing;
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::Code };
                        }
                        "code" => {
                            if !in_pre {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, false, in_li, cur_css);
                                cur_style = if is_closing { TextStyle::Body } else { TextStyle::Code };
                            }
                        }
                        "form" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            if is_closing {
                                cur_form_action = None;
                            } else {
                                let act = extract_attr(clean_tag, "action")
                                    .map(|a| resolve_url(base_url, &a))
                                    .unwrap_or_else(|| base_url.to_string());
                                cur_form_action = Some(act);
                            }
                        }
                        "input" if !is_closing => {
                            let ty = extract_attr(clean_tag, "type")
                                .unwrap_or_else(|| String::from("text"))
                                .to_ascii_lowercase();
                            if matches!(ty.as_str(), "text" | "search" | "") {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                                let name = extract_attr(clean_tag, "name")
                                    .unwrap_or_else(|| String::from("q"));
                                let placeholder = extract_attr(clean_tag, "placeholder")
                                    .unwrap_or_else(|| format!("Enter {}...", name));
                                let val = extract_attr(clean_tag, "value").unwrap_or_default();
                                let action = cur_form_action
                                    .clone()
                                    .unwrap_or_else(|| base_url.to_string());
                                let mut ed = LineEditor::new(160);
                                if !val.is_empty() {
                                    ed.set_text(val.as_bytes());
                                }
                                let idx = form_inputs.len();
                                form_inputs.push(FormInputState {
                                    action,
                                    param_name: name,
                                    placeholder,
                                    submit_label: String::from("Search"),
                                    editor: ed,
                                });
                                items.push(DocItem::FormBox {
                                    input_idx: idx,
                                    height: 36,
                                });
                            }
                        }
                        "tr" => {
                            if !is_closing {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                                in_table_row = true;
                                row_cells.clear();
                                row_is_header = false;
                            } else if in_table_row {
                                let tail = decode_entities(&buf).trim().to_string();
                                if !tail.is_empty() {
                                    row_cells.push(tail);
                                }
                                buf.clear();
                                if !row_cells.is_empty() {
                                    if row_cells.len() == 1 {
                                        wrap_and_push_styled(
                                            &mut items,
                                            &row_cells[0],
                                            if row_is_header { TextStyle::H3 } else { TextStyle::Body },
                                            cur_link.clone(),
                                            cur_indent,
                                            max_w,
                                            cur_css,
                                        );
                                    } else {
                                        items.push(DocItem::TableRow {
                                            cells: row_cells.clone(),
                                            is_header: row_is_header,
                                            height: 22,
                                        });
                                    }
                                }
                                row_cells.clear();
                                in_table_row = false;
                            }
                        }
                        "td" | "th" => {
                            if in_table_row {
                                if is_closing {
                                    let cell = decode_entities(&buf).trim().to_string();
                                    row_cells.push(cell);
                                    buf.clear();
                                } else if tag_name == "th" {
                                    row_is_header = true;
                                }
                            } else if tag_name == "th" {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                                cur_style = if is_closing { TextStyle::Body } else { TextStyle::H3 };
                            }
                        }
                        "p" | "div" | "section" | "article" | "header" | "footer" | "table"
                        | "ul" | "ol" | "br" => {
                            if !in_table_row {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            }
                        }
                        "hr" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            items.push(DocItem::Rule { height: 16 });
                        }
                        "li" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            if !is_closing {
                                cur_indent = 16;
                                in_li = true;
                            } else {
                                cur_indent = 0;
                                in_li = false;
                            }
                        }
                        "a" => {
                            if !in_table_row {
                                flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                                if is_closing {
                                    cur_link = None;
                                } else if let Some(href) = extract_attr(clean_tag, "href") {
                                    cur_link = Some(resolve_url(base_url, &href));
                                }
                            }
                        }
                        "img" if !is_closing => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, cur_css);
                            let src_opt = extract_attr(clean_tag, "src")
                                .or_else(|| extract_attr(clean_tag, "data-src"));
                            if let Some(src) = src_opt {
                                if src.starts_with("data:") {
                                    i += close_rel + 2;
                                    continue;
                                }
                                let alt = extract_attr(clean_tag, "alt")
                                    .filter(|a| !a.is_empty())
                                    .unwrap_or_else(|| src.clone());
                                let full_src = resolve_url(base_url, &src);
                                let click_href = cur_link.clone().unwrap_or_else(|| full_src.clone());
                                let mut decoded_ok = false;

                                let local_name = full_src
                                    .strip_prefix("arns://file/")
                                    .unwrap_or(src.trim_start_matches('/'));
                                if let Some(img_bytes) = ramfs::read(local_name) {
                                    if let Some((ow, oh, tw, th, fmt, rgb)) =
                                        crate::viewer::decode_thumbnail(&img_bytes, 340)
                                    {
                                        push_inline_image(
                                            &mut items,
                                            InlineImage {
                                                label: alt.clone(),
                                                href: click_href.clone(),
                                                thumb: InlineThumb { orig_w: ow, orig_h: oh, w: tw, h: th, fmt, rgb },
                                            },
                                            max_w,
                                        );
                                        decoded_ok = true;
                                    }
                                } else if load_remote_imgs
                                    && remote_img_count < MAX_REMOTE_IMGS_PER_PAGE
                                    && (full_src.starts_with("http://") || full_src.starts_with("https://"))
                                    && !full_src.ends_with(".svg")
                                {
                                    remote_img_count += 1;
                                    vga_buffer::start_capture();
                                    let res = http::fetch_url_full(&full_src);
                                    let _ = vga_buffer::stop_capture();
                                    if let Ok((_, _, img_bytes)) = res {
                                        if img_bytes.len() <= 2 * 1024 * 1024 {
                                            if let Some((ow, oh, tw, th, fmt, rgb)) =
                                                crate::viewer::decode_thumbnail(&img_bytes, 340)
                                            {
                                                push_inline_image(
                                                    &mut items,
                                                    InlineImage {
                                                        label: alt.clone(),
                                                        href: click_href.clone(),
                                                        thumb: InlineThumb { orig_w: ow, orig_h: oh, w: tw, h: th, fmt, rgb },
                                                    },
                                                    max_w,
                                                );
                                                decoded_ok = true;
                                            }
                                        }
                                    }
                                }

                                if !decoded_ok {
                                    wrap_and_push(
                                        &mut items,
                                        &format!("[IMG: {}]", alt),
                                        TextStyle::Muted,
                                        Some(click_href),
                                        cur_indent,
                                        max_w,
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }

                i += close_rel + 2;
                continue;
            }
        }

        let ch = bytes[i] as char;
        if in_title {
            title_buf.push(ch);
        } else if skip_depth == 0 && hidden_depth == 0 {
            buf.push(ch);
        }
        i += 1;
    }

    let end_css = effective_css(&style_stack);
    flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent, in_pre, in_li, end_css);
    ParsedDoc {
        title,
        items,
        form_inputs,
        page_bg,
        page_fg,
        css_rules: sheet.rule_count(),
        ext_css,
    }
}

fn build_home_tab(tab: &mut Tab, vw: usize) {
    let max_w = vw.saturating_sub(56).max(240);
    tab.url = String::from("arns://home");
    tab.title = String::from("ArnsWeb Home");
    tab.raw_source = String::from("<!-- Built-in ArnsWeb 2.0 Speed-Dial Home Portal -->");
    tab.raw_bytes.clear();
    tab.view_source = false;
    tab.page_bg = None;
    tab.page_fg = None;
    tab.css_rules = 0;
    tab.items.clear();
    tab.form_inputs.clear();
    tab.last_raw_img = None;

    tab.items.push(DocItem::TextLine {
        text: String::from("ArnsWeb 2.0"),
        style: TextStyle::H1,
        link: None,
        indent: 0,
        height: 30,
        fg: None,
        bg: None,
        border: None,
        align: TextAlign::Left,
    });
    tab.items.push(DocItem::TextLine {
        text: String::from("Pure-Rust HD Browser  |  Multi-Tab  |  CSS-Lite Engine  |  TLS 1.3  |  Image Grids"),
        style: TextStyle::Muted,
        link: None,
        indent: 0,
        height: 20,
        fg: None,
        bg: None,
        border: None,
        align: TextAlign::Left,
    });

    // Quick DuckDuckGo search box right on Home!
    tab.form_inputs.push(FormInputState {
        action: String::from("https://lite.duckduckgo.com/lite/"),
        param_name: String::from("q"),
        placeholder: String::from("Search the web with DuckDuckGo Lite..."),
        submit_label: String::from("Search"),
        editor: LineEditor::new(160),
    });
    tab.items.push(DocItem::FormBox {
        input_idx: 0,
        height: 40,
    });

    tab.items.push(DocItem::TextLine {
        text: String::from("Speed Dial"),
        style: TextStyle::H2,
        link: None,
        indent: 0,
        height: 22,
        fg: None,
        bg: None,
        border: None,
        align: TextAlign::Left,
    });
    tab.items.push(DocItem::SpeedDial { height: 158 });

    tab.items.push(DocItem::Rule { height: 16 });
    tab.items.push(DocItem::TextLine {
        text: String::from("Local ArnsFS Files (Click to view HTML / Text / Images)"),
        style: TextStyle::H2,
        link: None,
        indent: 0,
        height: 22,
        fg: None,
        bg: None,
        border: None,
        align: TextAlign::Left,
    });

    let mut files = ramfs::list();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut shown = 0usize;
    for (name, size) in files {
        if shown >= 40 {
            wrap_and_push(
                &mut tab.items,
                "... (use 'explorer' for full directory tree)",
                TextStyle::Muted,
                None,
                16,
                max_w,
            );
            break;
        }
        let sz_str = if size >= 1024 * 1024 {
            format!("{}.{} MiB", size / (1024 * 1024), (size % (1024 * 1024)) / 104858)
        } else if size >= 1024 {
            format!("{} KiB", size / 1024)
        } else {
            format!("{} B", size)
        };
        tab.items.push(DocItem::TextLine {
            text: format!("* {}  ({})", name, sz_str),
            style: TextStyle::Body,
            link: Some(format!("arns://file/{}", name)),
            indent: 14,
            height: 16,
            fg: None,
            bg: None,
            border: None,
            align: TextAlign::Left,
        });
        shown += 1;
    }

    tab.status = String::from("Ready  |  Ctrl+T: Tab  Ctrl+L: URL  Ctrl+F: Find  C: CSS-Lite  D: Theme  U: Source");
    tab.recompute_total_h();
}

fn draw_line_editor_box(
    f: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    ed: &LineEditor,
    placeholder: &str,
    focused: bool,
    t: &Theme,
    text_rgb: (u8, u8, u8),
) {
    f.fill_rect(x, y, w, h, t.input_bg.0, t.input_bg.1, t.input_bg.2);
    let brd = if focused { t.accent } else { t.border };
    f.draw_rect_outline(x, y, w, h, brd.0, brd.1, brd.2);

    let inner_x = x + 6;
    let max_chars = w.saturating_sub(14) / 8;
    let ty = y + h.saturating_sub(8) / 2;

    if ed.buf.is_empty() && !focused {
        let clip_len = placeholder.len().min(max_chars);
        f.draw_str_8x8(inner_x, ty, &placeholder[..clip_len], t.muted.0, t.muted.1, t.muted.2, 1);
        return;
    }

    let scroll = if ed.cursor > max_chars.saturating_sub(1) {
        ed.cursor - max_chars.saturating_sub(1)
    } else {
        0
    };
    let end = (scroll + max_chars).min(ed.buf.len());
    let sel = if focused { ed.selection() } else { None };

    for idx in scroll..end {
        let cx = inner_x + (idx - scroll) * 8;
        if let Some((sa, sb)) = sel {
            if idx >= sa && idx < sb {
                f.fill_rect(cx, ty.saturating_sub(2), 8, 12, 52, 108, 214);
            }
        }
        let ch = ed.buf[idx] as char;
        let s = [ch as u8];
        if let Ok(st) = core::str::from_utf8(&s) {
            f.draw_str_8x8(cx, ty, st, text_rgb.0, text_rgb.1, text_rgb.2, 1);
        }
    }

    if focused {
        let cur_vis = ed.cursor.saturating_sub(scroll).min(max_chars);
        let cur_x = inner_x + cur_vis * 8;
        f.fill_rect(cur_x, ty.saturating_sub(2), 2, 12, t.accent.0, t.accent.1, t.accent.2);
    }
}

impl BrowserState {
    fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    fn theme(&self) -> &'static Theme {
        if self.dark_mode { &DARK_THEME } else { &LIGHT_THEME }
    }

    fn sync_url_bar(&mut self) {
        let u = self.tab().url.clone();
        self.url_editor.set_text(u.as_bytes());
    }

    fn new_tab(&mut self, url: &str) {
        if self.tabs.len() >= MAX_TABS {
            self.tab_mut().status = String::from("Maximum 8 tabs reached");
            self.dirty = true;
            return;
        }
        self.tabs.push(Tab::new());
        self.active_tab = self.tabs.len() - 1;
        self.focus = FocusMode::Page;
        self.navigate(url, true);
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 {
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.focus = FocusMode::Page;
        self.sync_url_bar();
        self.recompute_find_matches();
        self.dirty = true;
    }

    fn toggle_bookmark(&mut self) {
        let url = self.tab().url.clone();
        if let Some(pos) = self.bookmarks.iter().position(|b| b.url == url) {
            if self.bookmarks.len() > 1 {
                self.bookmarks.remove(pos);
                self.tab_mut().status = String::from("Removed from Bookmarks");
            }
        } else {
            let mut lbl = self.tab().title.clone();
            if lbl.len() > 14 {
                lbl.truncate(14);
            }
            if lbl.is_empty() {
                lbl = String::from("Page");
            }
            self.bookmarks.push(Bookmark { label: lbl, url });
            self.tab_mut().status = String::from("Added to Bookmarks!");
        }
        self.dirty = true;
    }

    fn is_bookmarked(&self, url: &str) -> bool {
        self.bookmarks.iter().any(|b| b.url == url)
    }

    fn save_current_to_arnsfs(&mut self) {
        let url = self.tab().url.clone();
        let data = if let Some((_, ref raw)) = self.tab().last_raw_img {
            raw.clone()
        } else if !self.tab().raw_bytes.is_empty() {
            self.tab().raw_bytes.clone()
        } else {
            self.tab().raw_source.as_bytes().to_vec()
        };
        if data.is_empty() {
            self.tab_mut().status = String::from("Nothing to save");
            self.dirty = true;
            return;
        }
        let base = url
            .split('?')
            .next()
            .unwrap_or("page")
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty() && s.len() <= 40)
            .unwrap_or("page.html");
        let clean: String = base
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' { c } else { '_' })
            .collect();
        let fname = if clean.contains('.') { clean } else { format!("{}.html", clean) };
        ramfs::write(&fname, &data);
        self.tab_mut().status = format!("Saved {} ({} B) to ArnsFS!", fname, data.len());
        self.dirty = true;
    }

    fn toggle_view_source(&mut self) {
        let (fb_w, _) = fb::dimensions();
        let vw = if fb_w > 0 { fb_w } else { 1280 };
        let load_imgs = self.load_remote_imgs;
        let css_on = self.css_enabled;
        let t = self.tab_mut();
        t.view_source = !t.view_source;
        t.scroll_y = 0;
        if t.view_source {
            t.page_bg = None;
            t.page_fg = None;
            t.items.clear();
            t.form_inputs.clear();
            let src = t.raw_source.clone();
            for (idx, line) in src.lines().enumerate() {
                let numbered = format!("{:4} | {}", idx + 1, line);
                wrap_and_push(&mut t.items, &numbered, TextStyle::Code, None, 0, vw.saturating_sub(48));
            }
            t.status = String::from("Viewing HTML Source (press U to return)");
            t.recompute_total_h();
        } else if t.url == "arns://home" {
            build_home_tab(t, vw);
        } else {
            let url = t.url.clone();
            let src = t.raw_source.clone();
            let parsed = parse_html_document(&url, &src, vw, load_imgs, css_on);
            t.title = parsed.title;
            t.items = parsed.items;
            t.form_inputs = parsed.form_inputs;
            t.page_bg = parsed.page_bg;
            t.page_fg = parsed.page_fg;
            t.css_rules = parsed.css_rules;
            t.status = format!("Rendered {} ({} CSS rules)", url, parsed.css_rules);
            t.recompute_total_h();
        }
        self.recompute_find_matches();
        self.dirty = true;
    }

    fn toggle_css_mode(&mut self) {
        self.css_enabled = !self.css_enabled;
        let css_on = self.css_enabled;
        let (fb_w, _) = fb::dimensions();
        let vw = if fb_w > 0 { fb_w } else { 1280 };
        let load_imgs = self.load_remote_imgs;
        let is_home = self.tab().url == "arns://home";
        let is_src = self.tab().view_source;
        if !is_home && !is_src && !self.tab().raw_source.is_empty() && self.tab().last_raw_img.is_none() {
            let url = self.tab().url.clone();
            let src = self.tab().raw_source.clone();
            let dark_mode = self.dark_mode;
            let parsed = parse_html_document(&url, &src, vw, load_imgs, css_on);
            let t = self.tab_mut();
            t.title = parsed.title;
            t.items = parsed.items;
            t.form_inputs = parsed.form_inputs;
            t.page_bg = parsed.page_bg;
            t.page_fg = parsed.page_fg;
            t.css_rules = parsed.css_rules;
            t.taffy_page = if css_on {
                let lp = css_lite::layout::layout_html(&src, &parsed.ext_css, vw.saturating_sub(20), dark_mode);
                t.css_rules = lp.css_rules_count;
                Some(lp)
            } else {
                None
            };
            t.scroll_y = 0;
            t.status = if css_on {
                format!("Taffy CSS ON ({} rules)", t.css_rules)
            } else {
                String::from("CSS OFF (Clean Reader Mode)")
            };
            t.recompute_total_h();
            if let Some(ref lp) = t.taffy_page {
                t.total_h = (lp.doc_height.max(0) as usize).max(400);
            }
            self.recompute_find_matches();
        } else {
            self.tab_mut().status = if css_on {
                String::from("CSS-Lite: ON")
            } else {
                String::from("CSS-Lite: OFF (Clean Reader Mode)")
            };
        }
        self.dirty = true;
    }

    fn recompute_find_matches(&mut self) {
        self.find_matches.clear();
        self.find_cursor = 0;
        let q = String::from_utf8_lossy(&self.find_editor.buf).to_ascii_lowercase();
        if q.is_empty() {
            return;
        }
        let tab_idx = self.active_tab;
        for (idx, it) in self.tabs[tab_idx].items.iter().enumerate() {
            if it.matches_query(&q) {
                self.find_matches.push(idx);
            }
        }
    }

    fn scroll_to_find_match(&mut self) {
        if let Some(&item_idx) = self.find_matches.get(self.find_cursor) {
            let y_off: usize = self.tab().items[..item_idx].iter().map(|it| it.height()).sum();
            self.tab_mut().scroll_y = y_off.saturating_sub(40);
            self.dirty = true;
        }
    }

    fn draw_loading_banner(&self, msg: &str) {
        let (fb_w, fb_h) = fb::dimensions();
        if fb_w < 320 || fb_h < 200 {
            return;
        }
        let t = self.theme();
        fb::with_fb(|f| {
            let bw = 520.min(fb_w.saturating_sub(40));
            let bh = 56;
            let bx = (fb_w - bw) / 2;
            let by = CHROME_H + 40;
            f.fill_rect(bx, by, bw, bh, t.chrome_bg.0, t.chrome_bg.1, t.chrome_bg.2);
            f.draw_rect_outline(bx, by, bw, bh, t.accent.0, t.accent.1, t.accent.2);
            f.draw_str_8x8(bx + 16, by + 12, "ArnsWeb 2.0  |  Loading...", t.accent.0, t.accent.1, t.accent.2, 1);
            let max_c = bw.saturating_sub(32) / 8;
            let clipped = if msg.len() > max_c { &msg[..max_c] } else { msg };
            f.draw_str_8x8(bx + 16, by + 32, clipped, t.text.0, t.text.1, t.text.2, 1);
            f.present();
        });
    }

    fn normalize_input_url(raw: &str) -> String {
        let s = raw.trim();
        if s.is_empty() {
            return String::from("arns://home");
        }
        if s.contains("://") {
            return s.to_string();
        }
        if ramfs::read(s).is_some() {
            return format!("arns://file/{}", s);
        }
        if !s.contains(' ') && s.contains('.') {
            return format!("https://{}", s);
        }
        // Smart Omnibox: treat as DuckDuckGo Lite search query!
        format!("https://lite.duckduckgo.com/lite/?q={}", url_encode(s))
    }

    fn navigate(&mut self, target_url: &str, push_hist: bool) {
        let url = Self::normalize_input_url(target_url);
        let (fb_w, _) = fb::dimensions();
        let vw = if fb_w > 0 { fb_w } else { 1280 };
        let load_imgs = self.load_remote_imgs;

        self.focus = FocusMode::Page;
        {
            let t = self.tab_mut();
            t.url = url.clone();
            t.scroll_y = 0;
            t.view_source = false;
            t.last_raw_img = None;
            if push_hist {
                if t.hist_pos + 1 < t.history.len() {
                    t.history.truncate(t.hist_pos + 1);
                }
                if t.history.last() != Some(&url) {
                    t.history.push(url.clone());
                }
                t.hist_pos = t.history.len().saturating_sub(1);
            }
        }
        self.sync_url_bar();

        // 1. Built-in Home Speed-Dial
        if url == "arns://home" {
            self.tab_mut().taffy_page = None;
            build_home_tab(self.tab_mut(), vw);
            self.recompute_find_matches();
            self.dirty = true;
            return;
        }

        // 1b. Built-in ArnsCSS 2.0 (simplecss + taffy Flexbox & Grid) Showcase
        if url == "arns://css" {
            const CSS_DEMO_HTML: &str = r#"<!DOCTYPE html>
<html>
<head>
<title>ArnsCSS 2.0 — Flexbox &amp; CSS Grid Engine</title>
<style>
:root { --bg: #0f1322; --card: #1a2036; --accent: #7aa2f7; --green: #9ece6a; --gold: #e0af68; --cyan: #7dcfff; }
body { background: var(--bg); color: #dce4f4; padding: 20px; gap: 16px; }
.nav { display: flex; flex-direction: row; justify-content: space-between; align-items: center; background: #181d30; border: 1px solid #384468; border-radius: 8px; padding: 14px 20px; }
.brand { color: var(--cyan); font-size: 20px; }
.nav-links { display: flex; flex-direction: row; gap: 16px; }
.pill { background: #263050; border: 1px solid #526898; border-radius: 6px; padding: 6px 12px; color: #c0caf5; }
.hero { display: flex; flex-direction: column; align-items: center; background: #161b2e; border: 1px solid #415080; border-radius: 10px; padding: 24px; gap: 10px; }
.hero-title { font-size: 24px; color: #7dcfff; text-align: center; }
.hero-sub { color: #9aa5ce; text-align: center; }
.grid { display: grid; grid-template-columns: repeat(3, 1fr); gap: 14px; }
.card { display: flex; flex-direction: column; background: var(--card); border: 1px solid #3b466a; border-radius: 8px; padding: 16px; gap: 8px; }
.card-h { color: var(--gold); font-size: 18px; }
.card-g { color: var(--green); font-size: 18px; }
.card-c { color: var(--cyan); font-size: 18px; }
.row2 { display: flex; flex-direction: row; gap: 14px; }
.half { flex: 1; background: #171c2e; border: 1px solid #354064; border-radius: 8px; padding: 16px; gap: 6px; }
.footer { display: flex; flex-direction: row; justify-content: space-between; background: #141828; border: 1px solid #2e3654; border-radius: 6px; padding: 12px 18px; color: #7884a8; }
</style>
</head>
<body>
  <div class="nav">
    <div class="brand">ArnsCSS 2.0 (simplecss + taffy)</div>
    <div class="nav-links">
      <a class="pill" href="arns://home">Home</a>
      <a class="pill" href="https://independent-coder.github.io/arns_os/">ArnsOS Docs</a>
      <a class="pill" href="https://example.com/">Example.com</a>
    </div>
  </div>
  <div class="hero">
    <div class="hero-title">Real W3C Flexbox &amp; CSS Grid on Bare-Metal Rust!</div>
    <div class="hero-sub">100% pure Rust #![no_std] layout engine powered by simplecss + taffy 0.7 inside ArnsWeb 3.0. Toggle the CSS button above to compare with Reader Mode.</div>
  </div>
  <div class="grid">
    <div class="card">
      <div class="card-h">CSS Grid 3-Col</div>
      <p>True grid-template-columns: repeat(3, 1fr) computed by Taffy with responsive gaps, padding, and borders.</p>
    </div>
    <div class="card">
      <div class="card-g">Flexbox Layout</div>
      <p>Supports flex-direction, justify-content: space-between, align-items, flex-grow, and nested flex containers.</p>
    </div>
    <div class="card">
      <div class="card-c">CSS Variables</div>
      <p>Resolves :root --custom-properties, rounded borders, hex/rgb/named colors, and clickable links natively.</p>
    </div>
  </div>
  <div class="row2">
    <div class="half">
      <div class="card-g">Flex: 1 Left Pane</div>
      <p>Side-by-side equal-width flex panels automatically sized to the exact framebuffer viewport width.</p>
    </div>
    <div class="half">
      <div class="card-h">QuickJS-rs Live JS</div>
      <p id="js-live">Waiting for JS...</p>
    </div>
  </div>
  <div class="footer">
    <div>ArnsOS v1.5.0 | Pure Rust x86_64</div>
    <div>Click CSS in toolbar to toggle Taffy / Reader Mode</div>
  </div>
  <script>
    const sq = [2, 4, 8, 16].map(x => x * x).join(", ");
    document.getElementById("js-live").textContent = "ES2023 QuickJS-rs LIVE! Squares: " + sq + " | UA: " + navigator.userAgent;
  </script>
</body>
</html>"#;
            self.load_payload(&url, "css_demo", "text/html", CSS_DEMO_HTML.as_bytes(), vw, load_imgs);
            self.recompute_find_matches();
            return;
        }

        // 2. Local ArnsFS file
        if let Some(fname) = url.strip_prefix("arns://file/") {
            if let Some(data) = ramfs::read(fname) {
                self.load_payload(&url, fname, "local", &data, vw, load_imgs);
            } else {
                self.set_error_page(&url, &format!("Local file '{}' not found in ArnsFS.", fname), vw);
            }
            self.recompute_find_matches();
            return;
        }

        // 3. Remote HTTP / HTTPS (TLS 1.3)
        self.draw_loading_banner(&format!("Fetching {} ...", url));
        vga_buffer::start_capture();
        let fetch_res = http::fetch_url_full(&url);
        let _ = vga_buffer::stop_capture();

        match fetch_res {
            Ok((final_url, headers, body)) => {
                let decoded_body = if headers.to_ascii_lowercase().contains("transfer-encoding: chunked") {
                    decode_chunked_body(&body).unwrap_or(body)
                } else {
                    body
                };
                self.tab_mut().url = final_url.clone();
                self.sync_url_bar();
                let short = final_url
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("remote");
                self.load_payload(&final_url, short, &headers, &decoded_body, vw, load_imgs);
            }
            Err(e) => {
                self.set_error_page(&url, &e, vw);
            }
        }
        self.recompute_find_matches();
    }

    fn load_payload(
        &mut self,
        url: &str,
        label: &str,
        headers: &str,
        body: &[u8],
        vw: usize,
        load_imgs: bool,
    ) {
        let is_img = (body.len() >= 8 && &body[0..8] == b"\x89PNG\r\n\x1a\n")
            || (body.len() >= 2 && body[0] == 0xFF && body[1] == 0xD8)
            || (body.len() >= 4 && &body[0..4] == b"IAZ1")
            || (body.len() >= 2 && &body[0..2] == b"BM")
            || (body.len() >= 12 && &body[0..4] == b"RIFF" && &body[8..12] == b"WEBP")
            || (body.len() >= 6 && (&body[0..6] == b"GIF89a" || &body[0..6] == b"GIF87a"))
            || (body.len() >= 2 && &body[0..2] == b"P6");

        let css_on = self.css_enabled;
        let dark_mode = self.dark_mode;
        let t = self.tab_mut();
        t.raw_bytes = body.to_vec();
        t.page_bg = None;
        t.page_fg = None;
        t.css_rules = 0;
        t.taffy_page = None;
        t.taffy_imgs.clear();

        if is_img {
            if let Some((ow, oh, tw, th, fmt, rgb)) = crate::viewer::decode_thumbnail(body, 480) {
                t.title = format!("{} ({} {}x{})", label, fmt, ow, oh);
                t.last_raw_img = Some((label.to_string(), body.to_vec()));
                t.raw_source = format!("Binary image: {} ({} {}x{}, {} bytes)", label, fmt, ow, oh, body.len());
                t.items.clear();
                t.form_inputs.clear();
                wrap_and_push(
                    &mut t.items,
                    &format!("Image: {}  [{} {}x{}, {} KiB]", label, fmt, ow, oh, body.len() / 1024),
                    TextStyle::H2,
                    None,
                    0,
                    vw.saturating_sub(56),
                );
                wrap_and_push(
                    &mut t.items,
                    "[Click image below to open in Fullscreen ArnsView 3.0 Studio, or press S to Save]",
                    TextStyle::Muted,
                    Some(String::from("arns://fullscreen-img")),
                    0,
                    vw.saturating_sub(56),
                );
                t.items.push(DocItem::ImageRow {
                    imgs: alloc::vec![InlineImage {
                        label: label.to_string(),
                        href: String::from("arns://fullscreen-img"),
                        thumb: InlineThumb { orig_w: ow, orig_h: oh, w: tw, h: th, fmt, rgb },
                    }],
                    height: th + 30,
                });
                t.status = format!("Loaded image {} ({} KiB)", label, body.len() / 1024);
                t.recompute_total_h();
                self.dirty = true;
                return;
            }
        }

        let text = String::from_utf8_lossy(body).into_owned();
        t.raw_source = text.clone();
        let is_html = url.ends_with(".html")
            || url.ends_with(".htm")
            || headers.to_ascii_lowercase().contains("text/html")
            || text.contains("<html")
            || text.contains("<HTML")
            || text.contains("<!DOCTYPE")
            || text.contains("<!doctype")
            || text.contains("<body")
            || text.contains("<h1")
            || text.contains("<p>");

        if is_html {
            let parsed = parse_html_document(url, &text, vw, load_imgs, css_on);
            t.title = parsed.title;
            t.items = parsed.items;
            t.form_inputs = parsed.form_inputs;
            t.page_bg = parsed.page_bg;
            t.page_fg = parsed.page_fg;
            t.css_rules = parsed.css_rules;
            if css_on {
                let (js_html, _js_logs, js_count) = arns_js::run_page_scripts(&text);
                let lp = css_lite::layout::layout_html(&js_html, &parsed.ext_css, vw.saturating_sub(20), dark_mode);
                if !lp.title.is_empty() {
                    t.title = lp.title.clone();
                }
                t.css_rules = lp.css_rules_count;
                t.total_h = (lp.doc_height.max(0) as usize).max(400);
                // Decode real <img> elements for Taffy layout boxes!
                let mut imgs_map = alloc::collections::BTreeMap::new();
                if load_imgs {
                    let mut fetched = 0usize;
                    for b in &lp.boxes {
                        if fetched >= MAX_REMOTE_IMGS_PER_PAGE {
                            break;
                        }
                        if let Some(ref raw_src) = b.img_src {
                            if imgs_map.contains_key(raw_src) || raw_src.starts_with("data:") {
                                continue;
                            }
                            let full = resolve_url(url, raw_src);
                            let raw_bytes: Option<Vec<u8>> = if full.starts_with("http://") || full.starts_with("https://") {
                                fetched += 1;
                                vga_buffer::start_capture();
                                let res = http::fetch_url_full(&full);
                                let _ = vga_buffer::stop_capture();
                                if let Ok((_, hdrs, body)) = res {
                                    if hdrs.to_ascii_lowercase().contains("transfer-encoding: chunked") {
                                        Some(decode_chunked_body(&body).unwrap_or(body))
                                    } else {
                                        Some(body)
                                    }
                                } else {
                                    None
                                }
                            } else {
                                ramfs::read(raw_src)
                            };
                            if let Some(bytes) = raw_bytes {
                                if let Some((ow, oh, tw, th, fmt, rgb)) = crate::viewer::decode_thumbnail(&bytes, 320) {
                                    imgs_map.insert(
                                        raw_src.clone(),
                                        InlineThumb { orig_w: ow, orig_h: oh, w: tw, h: th, fmt, rgb },
                                    );
                                }
                            }
                        }
                    }
                }
                t.status = format!(
                    "Taffy CSS ({} rules, {} nodes, {} imgs, {} js)",
                    lp.css_rules_count,
                    lp.dom_nodes_count,
                    imgs_map.len(),
                    js_count
                );
                t.taffy_imgs = imgs_map;
                t.taffy_page = Some(lp);
            } else {
                t.taffy_page = None;
                t.status = String::from("Loaded (Reader Mode)");
                t.recompute_total_h();
            }
            self.dirty = true;
            return;
        } else {
            t.title = label.to_string();
            t.items.clear();
            t.form_inputs.clear();
            for line in text.lines() {
                wrap_and_push(&mut t.items, line, TextStyle::Code, None, 0, vw.saturating_sub(56));
            }
            t.status = format!("Loaded {} ({} B)", url, body.len());
        }
        t.recompute_total_h();
        self.dirty = true;
    }

    fn set_error_page(&mut self, url: &str, err: &str, vw: usize) {
        let html = format!(
            "<html><head><title>Navigation Error</title></head><body>\
<h1>Unable to load page</h1>\
<blockquote>URL: {}</blockquote>\
<p>Error: {}</p>\
<hr>\
<p><a href=\"arns://home\">Return to ArnsWeb 2.0 Home Portal</a></p>\
</body></html>",
            url, err
        );
        let parsed = parse_html_document(url, &html, vw, false, false);
        let t = self.tab_mut();
        t.title = parsed.title;
        t.raw_source = html;
        t.raw_bytes.clear();
        t.page_bg = None;
        t.page_fg = None;
        t.css_rules = 0;
        t.items = parsed.items;
        t.form_inputs = parsed.form_inputs;
        t.status = format!("Error: {}", err);
        t.recompute_total_h();
        self.dirty = true;
    }

    fn submit_form(&mut self, input_idx: usize) {
        let Some(inp) = self.tab().form_inputs.get(input_idx) else {
            return;
        };
        let query = String::from_utf8_lossy(&inp.editor.buf).into_owned();
        let sep = if inp.action.contains('?') { '&' } else { '?' };
        let target = format!("{}{}{}={}", inp.action, sep, inp.param_name, url_encode(&query));
        self.pending_nav = Some((target, true));
    }

    fn handle_mouse(&mut self, mx: i32, my: i32, left: bool, fb_w: i32, fb_h: i32) {
        let just_pressed = left && !self.prev_left;
        self.prev_left = left;

        let view_top = CHROME_H + if self.find_open { FIND_H } else { 0 };
        let view_bot = (fb_h as usize).saturating_sub(STATUS_H);
        let view_h = view_bot.saturating_sub(view_top);

        // Active scrollbar drag
        if self.dragging_scrollbar {
            if !left {
                self.dragging_scrollbar = false;
            } else {
                let total_h = self.tab().total_h;
                if total_h > view_h && view_h > 24 {
                    let max_s = total_h - view_h;
                    let rel = (my as usize).saturating_sub(view_top).min(view_h);
                    self.tab_mut().scroll_y = (rel * max_s) / view_h.max(1);
                    self.dirty = true;
                }
            }
            return;
        }

        // Update hovered link
        let mut new_hover: Option<String> = None;
        for hl in &self.hit_links {
            if mx >= hl.x0 && mx < hl.x1 && my >= hl.y0 && my < hl.y1 {
                new_hover = Some(hl.href.clone());
                break;
            }
        }
        if new_hover != self.hovered_link {
            self.hovered_link = new_hover;
            self.dirty = true;
        }

        if !just_pressed {
            return;
        }

        // 1. Tab Bar clicks (y < TAB_H)
        if my < TAB_H as i32 {
            // Window Close [X]
            if mx >= fb_w - 34 {
                ACTIVE.store(false, Ordering::Relaxed);
                return;
            }
            let tab_area_w = (fb_w as usize).saturating_sub(76);
            let n = self.tabs.len().max(1);
            let tab_w = (tab_area_w / n).clamp(96, 200);
            for idx in 0..self.tabs.len() {
                let tx0 = (6 + idx * (tab_w + 4)) as i32;
                let tx1 = tx0 + tab_w as i32;
                if mx >= tx0 && mx < tx1 {
                    // Tab close [x] on right side of tab
                    if mx >= tx1 - 22 {
                        self.close_tab(idx);
                    } else {
                        self.active_tab = idx;
                        self.focus = FocusMode::Page;
                        self.sync_url_bar();
                        self.recompute_find_matches();
                        self.dirty = true;
                    }
                    return;
                }
            }
            // [+] New Tab button
            let plus_x = (6 + self.tabs.len() * (tab_w + 4)) as i32;
            if mx >= plus_x && mx < plus_x + 28 {
                self.new_tab("arns://home");
            }
            return;
        }

        // 2. Nav & Omnibox Bar clicks (TAB_H .. TAB_H + NAV_H)
        if my < (TAB_H + NAV_H) as i32 {
            // [<] Back
            if mx >= 8 && mx < 36 {
                let t = self.tab_mut();
                if t.hist_pos > 0 {
                    t.hist_pos -= 1;
                    let u = t.history[t.hist_pos].clone();
                    self.pending_nav = Some((u, false));
                }
                return;
            }
            // [>] Forward
            if mx >= 40 && mx < 68 {
                let t = self.tab_mut();
                if t.hist_pos + 1 < t.history.len() {
                    t.hist_pos += 1;
                    let u = t.history[t.hist_pos].clone();
                    self.pending_nav = Some((u, false));
                }
                return;
            }
            // [R] Reload
            if mx >= 72 && mx < 100 {
                let u = self.tab().url.clone();
                self.pending_nav = Some((u, false));
                return;
            }
            // [Home]
            if mx >= 104 && mx < 152 {
                self.pending_nav = Some((String::from("arns://home"), true));
                return;
            }

            // Right-side utility buttons (right to left)
            let save_x = fb_w - 50;
            let src_x = save_x - 42;
            let theme_x = src_x - 34;
            let css_x = theme_x - 42;
            let img_x = css_x - 42;
            let star_x = img_x - 32;
            let go_x = star_x - 38;

            if mx >= save_x && mx < fb_w - 6 {
                self.save_current_to_arnsfs();
                return;
            }
            if mx >= src_x && mx < save_x - 4 {
                self.toggle_view_source();
                return;
            }
            if mx >= theme_x && mx < src_x - 4 {
                self.dark_mode = !self.dark_mode;
                self.dirty = true;
                return;
            }
            if mx >= css_x && mx < theme_x - 4 {
                self.toggle_css_mode();
                return;
            }
            if mx >= img_x && mx < css_x - 4 {
                self.load_remote_imgs = !self.load_remote_imgs;
                let state_s = if self.load_remote_imgs { "ON" } else { "OFF" };
                self.tab_mut().status = format!("Remote inline images: {} (press R to reload)", state_s);
                self.dirty = true;
                return;
            }
            if mx >= star_x && mx < img_x - 4 {
                self.toggle_bookmark();
                return;
            }
            if mx >= go_x && mx < star_x - 4 {
                let target = String::from_utf8_lossy(&self.url_editor.buf).into_owned();
                self.focus = FocusMode::Page;
                self.pending_nav = Some((target, true));
                return;
            }
            // URL Omnibox click
            if mx >= 158 && mx < go_x - 4 {
                self.focus = FocusMode::UrlBar;
                self.url_editor.sel_anchor = Some(0);
                self.url_editor.cursor = self.url_editor.buf.len();
                self.dirty = true;
                return;
            }
            return;
        }

        // 3. Bookmarks Bar clicks (TAB_H + NAV_H .. CHROME_H)
        if my < CHROME_H as i32 {
            let mut bx = 10i32;
            for bm in &self.bookmarks {
                let bw = (bm.label.len() * 8 + 16) as i32;
                if bx + bw >= fb_w - 8 {
                    break;
                }
                if mx >= bx && mx < bx + bw {
                    self.pending_nav = Some((bm.url.clone(), true));
                    return;
                }
                bx += bw + 6;
            }
            return;
        }

        // 4. Find Bar clicks
        if self.find_open && my < (CHROME_H + FIND_H) as i32 {
            let close_x = fb_w - 30;
            let next_x = close_x - 50;
            let prev_x = next_x - 50;
            if mx >= close_x {
                self.find_open = false;
                self.focus = FocusMode::Page;
                self.dirty = true;
                return;
            }
            if mx >= next_x && mx < close_x - 4 {
                if !self.find_matches.is_empty() {
                    self.find_cursor = (self.find_cursor + 1) % self.find_matches.len();
                    self.scroll_to_find_match();
                }
                return;
            }
            if mx >= prev_x && mx < next_x - 4 {
                if !self.find_matches.is_empty() {
                    self.find_cursor = if self.find_cursor == 0 {
                        self.find_matches.len() - 1
                    } else {
                        self.find_cursor - 1
                    };
                    self.scroll_to_find_match();
                }
                return;
            }
            self.focus = FocusMode::FindBar;
            self.dirty = true;
            return;
        }

        // 5. Right Scrollbar click/drag
        if mx >= fb_w - 16 && my >= view_top as i32 && my < view_bot as i32 {
            self.dragging_scrollbar = true;
            let total_h = self.tab().total_h;
            if total_h > view_h && view_h > 24 {
                let max_s = total_h - view_h;
                let rel = (my as usize).saturating_sub(view_top).min(view_h);
                self.tab_mut().scroll_y = (rel * max_s) / view_h.max(1);
                self.dirty = true;
            }
            return;
        }

        // 6. Form input boxes / Submit buttons
        for hf in &self.hit_forms {
            if mx >= hf.box_x0 && mx < hf.box_x1 && my >= hf.box_y0 && my < hf.box_y1 {
                self.focus = FocusMode::FormInput(hf.input_idx);
                self.dirty = true;
                return;
            }
            if mx >= hf.btn_x0 && mx < hf.btn_x1 && my >= hf.btn_y0 && my < hf.btn_y1 {
                let idx = hf.input_idx;
                self.submit_form(idx);
                return;
            }
        }

        self.focus = FocusMode::Page;

        // 7. Document link / Speed-Dial click
        if let Some(href) = self.hovered_link.clone() {
            if href == "arns://fullscreen-img" {
                if let Some((lbl, raw)) = self.tab().last_raw_img.clone() {
                    self.pending_fullscreen_img = Some((lbl, raw));
                }
            } else {
                self.pending_nav = Some((href, true));
            }
        }
    }

    fn render(&mut self, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
        let t = *self.theme();
        let view_top = CHROME_H + if self.find_open { FIND_H } else { 0 };
        let view_bot = fb_h.saturating_sub(STATUS_H);
        let view_h = view_bot.saturating_sub(view_top);

        let tab_idx = self.active_tab;
        let use_taffy = self.css_enabled
            && !self.tabs[tab_idx].view_source
            && self.tabs[tab_idx].taffy_page.is_some();

        let canvas_bg = if use_taffy {
            self.tabs[tab_idx].taffy_page.as_ref().unwrap().bg
        } else if self.css_enabled {
            self.tabs[tab_idx].page_bg.unwrap_or(t.bg)
        } else {
            t.bg
        };
        let canvas_is_light = css_lite::luminance(canvas_bg) > 135;
        let default_body_fg = if self.css_enabled {
            if let Some(pfg) = self.tabs[tab_idx].page_fg {
                pfg
            } else if canvas_is_light {
                (26, 32, 46)
            } else {
                t.text
            }
        } else {
            t.text
        };

        f.clear(canvas_bg.0, canvas_bg.1, canvas_bg.2);

        self.hit_links.clear();
        self.hit_forms.clear();

        let scroll_y = self.tabs[tab_idx].scroll_y;

        if use_taffy {
            if let Some(ref lp) = self.tabs[tab_idx].taffy_page {
                let sb_x = fb_w.saturating_sub(14) as i32;
                for b in &lp.boxes {
                    let sx = b.x;
                    let sy = view_top as i32 + b.y - scroll_y as i32;
                    let bw = b.w.max(0);
                    let bh = b.h.max(0);
                    if sy + bh < view_top as i32 || sy >= view_bot as i32 || bw <= 0 || bh <= 0 {
                        continue;
                    }
                    // Clip vertical bounds to viewport
                    let cy0 = sy.max(view_top as i32);
                    let cy1 = (sy + bh).min(view_bot as i32);
                    let cx0 = sx.max(0);
                    let cx1 = (sx + bw).min(sb_x);
                    if cx1 <= cx0 || cy1 <= cy0 {
                        continue;
                    }
                    let draw_x = cx0 as usize;
                    let draw_y = cy0 as usize;
                    let draw_w = (cx1 - cx0) as usize;
                    let draw_h = (cy1 - cy0) as usize;

                    let is_hovered_link = b.href.is_some()
                        && mx >= cx0 && mx < cx1 && my >= cy0 && my < cy1;

                    if let Some(bg) = b.bg {
                        let bg_col = if is_hovered_link {
                            (bg.0.saturating_add(16), bg.1.saturating_add(20), bg.2.saturating_add(28))
                        } else {
                            bg
                        };
                        if b.radius > 0 && sy >= view_top as i32 && sy + bh <= view_bot as i32 {
                            crate::ui::gdi::fill_rounded_rect(f, draw_x, draw_y, draw_w, draw_h, b.radius as usize, bg_col);
                        } else {
                            f.fill_rect(draw_x, draw_y, draw_w, draw_h, bg_col.0, bg_col.1, bg_col.2);
                        }
                    }

                    if let Some(bc) = b.border {
                        let bc_col = if is_hovered_link { t.link_hover } else { bc };
                        if b.radius > 0 && sy >= view_top as i32 && sy + bh <= view_bot as i32 {
                            crate::ui::gdi::draw_rounded_rect_outline(f, draw_x, draw_y, draw_w, draw_h, b.radius as usize, bc_col);
                        } else {
                            f.draw_rect_outline(draw_x, draw_y, draw_w, draw_h, bc_col.0, bc_col.1, bc_col.2);
                        }
                    }

                    let mut drew_img = false;
                    if let Some(ref src) = b.img_src {
                        if let Some(thumb) = self.tabs[tab_idx].taffy_imgs.get(src) {
                            // Blit decoded RGB image scaled into the Taffy box (preserving aspect ratio)
                            let tw = thumb.w.max(1);
                            let th = thumb.h.max(1);
                            let scale_w = (bw as f32) / (tw as f32);
                            let scale_h = (bh as f32) / (th as f32);
                            let sc = if scale_w < scale_h { scale_w } else { scale_h };
                            let rw = ((tw as f32 * sc) as i32).max(1);
                            let rh = ((th as f32 * sc) as i32).max(1);
                            let ox = sx + (bw - rw) / 2;
                            let oy = sy + (bh - rh) / 2;
                            for py in 0..rh {
                                let fy = oy + py;
                                if fy < view_top as i32 || fy >= view_bot as i32 {
                                    continue;
                                }
                                let img_y = ((py as usize) * th / (rh as usize)).min(th - 1);
                                for px in 0..rw {
                                    let fx = ox + px;
                                    if fx < 0 || fx >= sb_x {
                                        continue;
                                    }
                                    let img_x = ((px as usize) * tw / (rw as usize)).min(tw - 1);
                                    let i = (img_y * tw + img_x) * 3;
                                    if i + 2 < thumb.rgb.len() {
                                        f.put_pixel(fx as usize, fy as usize, thumb.rgb[i], thumb.rgb[i + 1], thumb.rgb[i + 2]);
                                    }
                                }
                            }
                            drew_img = true;
                        }
                    }

                    if !drew_img && !b.text_lines.is_empty() {
                        let scale = b.font_scale.max(1);
                        let line_h = (10 * scale + 4) as i32;
                        let fg = if is_hovered_link { t.link_hover } else { b.text_color };
                        for (li, line) in b.text_lines.iter().enumerate() {
                            let ly = sy + (li as i32) * line_h + 2;
                            if ly < view_top as i32 || ly + (8 * scale as i32) > view_bot as i32 {
                                continue;
                            }
                            let tw = (line.chars().count() * 8 * scale) as i32;
                            let lx = match b.align {
                                TextAlign::Center => sx + ((bw - tw) / 2).max(0),
                                TextAlign::Right => sx + (bw - tw).max(0),
                                TextAlign::Left => sx,
                            };
                            if lx >= 0 && lx < sb_x {
                                let max_c = ((sb_x - lx) as usize) / (8 * scale);
                                let clipped = crate::ui::trunc_str(line, max_c);
                                f.draw_str_8x8(lx as usize, ly as usize, clipped, fg.0, fg.1, fg.2, scale);
                            }
                        }
                    }

                    if let Some(ref href) = b.href {
                        self.hit_links.push(HitLink {
                            x0: cx0,
                            y0: cy0,
                            x1: cx1,
                            y1: cy1,
                            href: href.clone(),
                        });
                    }
                }
            }
        } else {
        let q_lower = if self.find_open {
            String::from_utf8_lossy(&self.find_editor.buf).to_ascii_lowercase()
        } else {
            String::new()
        };
        let active_match_item = self.find_matches.get(self.find_cursor).copied();

        let mut doc_y: isize = (view_top as isize) + 14 - (scroll_y as isize);

        for item_i in 0..self.tabs[tab_idx].items.len() {
            let ih = self.tabs[tab_idx].items[item_i].height() as isize;
            if doc_y + ih < view_top as isize {
                doc_y += ih;
                continue;
            }
            if doc_y >= view_bot as isize {
                break;
            }

            let draw_y = doc_y.max(view_top as isize) as usize;
            let is_match = !q_lower.is_empty() && self.tabs[tab_idx].items[item_i].matches_query(&q_lower);
            let is_cur_match = active_match_item == Some(item_i);

            match &self.tabs[tab_idx].items[item_i] {
                DocItem::TextLine { text, style, link, indent, fg, bg, border, align, .. } => {
                    let scale = if *style == TextStyle::H1 { 2 } else { 1 };
                    let tw = text.len() * 8 * scale;
                    let content_w = fb_w.saturating_sub(56 + *indent);
                    let x = match align {
                        TextAlign::Center => 24 + *indent + content_w.saturating_sub(tw) / 2,
                        TextAlign::Right => 24 + *indent + content_w.saturating_sub(tw),
                        TextAlign::Left => 24 + *indent,
                    };
                    let is_hovered = link.is_some() && link == &self.hovered_link;

                    let box_h = 14 * scale + 2;
                    if is_match {
                        let hl = if is_cur_match { t.accent } else { t.find_hl };
                        f.fill_rect(x.saturating_sub(4), draw_y.saturating_sub(2), fb_w.saturating_sub(x + 32), box_h, hl.0, hl.1, hl.2);
                    } else if let Some(cbg) = bg {
                        f.fill_rect(20 + *indent, draw_y.saturating_sub(2), fb_w.saturating_sub(52 + *indent), box_h, cbg.0, cbg.1, cbg.2);
                    } else if *style == TextStyle::Code {
                        f.fill_rect(x.saturating_sub(6), draw_y.saturating_sub(2), fb_w.saturating_sub(x + 30), 15, t.code_bg.0, t.code_bg.1, t.code_bg.2);
                    } else if *style == TextStyle::Quote {
                        f.fill_rect(x.saturating_sub(10), draw_y.saturating_sub(2), fb_w.saturating_sub(x + 26), 16, t.quote_bg.0, t.quote_bg.1, t.quote_bg.2);
                        f.fill_rect(x.saturating_sub(10), draw_y.saturating_sub(2), 3, 16, t.quote_bar.0, t.quote_bar.1, t.quote_bar.2);
                    }

                    if let Some(cbrd) = border {
                        f.draw_rect_outline(20 + *indent, draw_y.saturating_sub(2), fb_w.saturating_sub(52 + *indent), box_h, cbrd.0, cbrd.1, cbrd.2);
                    }

                    let eff_bg = bg.unwrap_or(canvas_bg);
                    let eff_bg_light = css_lite::luminance(eff_bg) > 135;
                    let (r, g, b) = if link.is_some() {
                        if is_hovered {
                            t.link_hover
                        } else if let Some(cfg) = fg {
                            *cfg
                        } else if eff_bg_light {
                            (24, 96, 210)
                        } else {
                            t.link
                        }
                    } else if let Some(cfg) = fg {
                        *cfg
                    } else {
                        match style {
                            TextStyle::H1 => if eff_bg_light { (22, 68, 172) } else { t.h1 },
                            TextStyle::H2 => if eff_bg_light { (148, 76, 18) } else { t.h2 },
                            TextStyle::H3 => if eff_bg_light { (28, 114, 62) } else { t.h3 },
                            TextStyle::Body => if eff_bg_light { (26, 32, 46) } else { default_body_fg },
                            TextStyle::Code => t.code_fg,
                            TextStyle::Quote => default_body_fg,
                            TextStyle::Muted => t.muted,
                        }
                    };

                    f.draw_str_8x8(x, draw_y, text, r, g, b, scale);

                    if *style == TextStyle::H1 && draw_y + 20 < view_bot {
                        f.fill_rect(x, draw_y + 20, tw.min(fb_w.saturating_sub(x + 32)), 2, t.accent.0, t.accent.1, t.accent.2);
                    }

                    if let Some(href) = link {
                        let uy = (draw_y + 8 * scale + 1).min(view_bot - 1);
                        f.fill_rect(x, uy, tw, 1, r, g, b);
                        self.hit_links.push(HitLink {
                            x0: x as i32,
                            y0: draw_y as i32,
                            x1: (x + tw) as i32,
                            y1: (draw_y + 10 * scale) as i32,
                            href: href.clone(),
                        });
                    }
                }
                DocItem::NavBar { links, bg, fg, height } => {
                    let bar_bg = bg.unwrap_or(t.tab_active);
                    let bar_w = fb_w.saturating_sub(52);
                    let h_clamped = (*height).saturating_sub(4).min(view_bot.saturating_sub(draw_y));
                    if h_clamped > 4 {
                        f.fill_rect(22, draw_y, bar_w, h_clamped, bar_bg.0, bar_bg.1, bar_bg.2);
                        f.draw_rect_outline(22, draw_y, bar_w, h_clamped, t.border.0, t.border.1, t.border.2);
                    }
                    let bar_light = css_lite::luminance(bar_bg) > 135;
                    let mut nx = 30usize;
                    let mut ny = draw_y + 6;
                    for (lbl, href) in links {
                        let lw = lbl.len() * 8 + 14;
                        if nx > 30 && nx + lw > 22 + bar_w {
                            nx = 30;
                            ny += 22;
                        }
                        if ny + 12 >= view_bot {
                            break;
                        }
                        let hovered = self.hovered_link.as_deref() == Some(href.as_str());
                        let lfg = if hovered {
                            t.link_hover
                        } else if let Some(c) = fg {
                            *c
                        } else if bar_light {
                            (22, 64, 156)
                        } else {
                            (235, 242, 255)
                        };
                        f.draw_str_8x8(nx, ny, lbl, lfg.0, lfg.1, lfg.2, 1);
                        self.hit_links.push(HitLink {
                            x0: nx as i32,
                            y0: ny as i32,
                            x1: (nx + lbl.len() * 8) as i32,
                            y1: (ny + 12) as i32,
                            href: href.clone(),
                        });
                        nx += lw;
                    }
                }
                DocItem::TableRow { cells, is_header, .. } => {
                    let cols = cells.len().max(1);
                    let tbl_w = fb_w.saturating_sub(64);
                    let col_w = (tbl_w / cols).max(60);
                    let bg = if *is_header { t.tab_active } else { t.card_bg };
                    f.fill_rect(24, draw_y, tbl_w, 20, bg.0, bg.1, bg.2);
                    f.draw_rect_outline(24, draw_y, tbl_w, 20, t.border.0, t.border.1, t.border.2);
                    for (ci, cell) in cells.iter().enumerate() {
                        let cx = 24 + ci * col_w;
                        if ci > 0 {
                            f.fill_rect(cx, draw_y, 1, 20, t.border.0, t.border.1, t.border.2);
                        }
                        let max_c = col_w.saturating_sub(12) / 8;
                        let clip = if cell.len() > max_c { &cell[..max_c] } else { cell };
                        let fg = if *is_header { t.h2 } else { t.text };
                        f.draw_str_8x8(cx + 6, draw_y + 6, clip, fg.0, fg.1, fg.2, 1);
                    }
                }
                DocItem::Rule { .. } => {
                    let ry = draw_y + 7;
                    if ry < view_bot {
                        f.fill_rect(24, ry, fb_w.saturating_sub(56), 1, t.border.0, t.border.1, t.border.2);
                    }
                }
                DocItem::ImageRow { imgs, .. } => {
                    let mut ix = 24usize;
                    let iy = draw_y + 4;
                    for im in imgs {
                        let thumb = &im.thumb;
                        let hovered = self.hovered_link.as_deref() == Some(im.href.as_str());
                        for dy in 0..thumb.h {
                            let py = iy + dy;
                            if py < view_top || py >= view_bot {
                                continue;
                            }
                            let row_off = dy * thumb.w * 3;
                            for dx in 0..thumb.w {
                                if ix + dx >= fb_w.saturating_sub(16) {
                                    break;
                                }
                                let p = row_off + dx * 3;
                                f.put_pixel(ix + dx, py, thumb.rgb[p], thumb.rgb[p + 1], thumb.rgb[p + 2]);
                            }
                        }
                        if hovered && iy + thumb.h < view_bot {
                            f.draw_rect_outline(ix, iy, thumb.w, thumb.h, t.link_hover.0, t.link_hover.1, t.link_hover.2);
                        }
                        self.hit_links.push(HitLink {
                            x0: ix as i32,
                            y0: iy as i32,
                            x1: (ix + thumb.w) as i32,
                            y1: (iy + thumb.h) as i32,
                            href: im.href.clone(),
                        });
                        ix += thumb.w + 10;
                    }
                }
                DocItem::FormBox { input_idx, .. } => {
                    let idx = *input_idx;
                    if let Some(inp) = self.tabs[tab_idx].form_inputs.get(idx) {
                        let bx = 24usize;
                        let bw = 420.min(fb_w.saturating_sub(148));
                        let bh = 28usize;
                        let focused = self.focus == FocusMode::FormInput(idx);
                        draw_line_editor_box(f, bx, draw_y + 2, bw, bh, &inp.editor, &inp.placeholder, focused, &t, t.text);

                        let btn_x = bx + bw + 8;
                        let btn_w = 78usize;
                        f.fill_rect(btn_x, draw_y + 2, btn_w, bh, t.accent.0, t.accent.1, t.accent.2);
                        let lbl_x = btn_x + (btn_w.saturating_sub(inp.submit_label.len() * 8)) / 2;
                        f.draw_str_8x8(lbl_x, draw_y + 12, &inp.submit_label, 255, 255, 255, 1);

                        self.hit_forms.push(HitFormBox {
                            input_idx: idx,
                            box_x0: bx as i32,
                            box_y0: (draw_y + 2) as i32,
                            box_x1: (bx + bw) as i32,
                            box_y1: (draw_y + 2 + bh) as i32,
                            btn_x0: btn_x as i32,
                            btn_y0: (draw_y + 2) as i32,
                            btn_x1: (btn_x + btn_w) as i32,
                            btn_y1: (draw_y + 2 + bh) as i32,
                        });
                    }
                }
                DocItem::SpeedDial { .. } => {
                    let cols = 4usize;
                    let avail_w = fb_w.saturating_sub(64);
                    let gap = 12usize;
                    let card_w = ((avail_w.saturating_sub(gap * (cols - 1))) / cols).max(120);
                    let card_h = 68usize;
                    for (si, (name, desc, url, accent)) in SPEED_DIAL.iter().enumerate() {
                        let r = si / cols;
                        let c = si % cols;
                        let cx = 24 + c * (card_w + gap);
                        let cy = draw_y + 6 + r * (card_h + gap);
                        if cy + card_h > view_bot {
                            continue;
                        }
                        let hovered = self.hovered_link.as_deref() == Some(*url);
                        let bg = if hovered { t.card_hover } else { t.card_bg };
                        f.fill_rect(cx, cy, card_w, card_h, bg.0, bg.1, bg.2);
                        f.fill_rect(cx, cy, card_w, 4, accent.0, accent.1, accent.2);
                        let brd = if hovered { *accent } else { t.border };
                        f.draw_rect_outline(cx, cy, card_w, card_h, brd.0, brd.1, brd.2);

                        let max_c = card_w.saturating_sub(16) / 8;
                        let n_clip = if name.len() > max_c { &name[..max_c] } else { *name };
                        let d_clip = if desc.len() > max_c { &desc[..max_c] } else { *desc };
                        f.draw_str_8x8(cx + 10, cy + 18, n_clip, t.text.0, t.text.1, t.text.2, 1);
                        f.draw_str_8x8(cx + 10, cy + 38, d_clip, t.muted.0, t.muted.1, t.muted.2, 1);

                        self.hit_links.push(HitLink {
                            x0: cx as i32,
                            y0: cy as i32,
                            x1: (cx + card_w) as i32,
                            y1: (cy + card_h) as i32,
                            href: (*url).to_string(),
                        });
                    }
                }
            }

            doc_y += ih;
        }
        }

        // Right scrollbar track & thumb
        let sb_x = fb_w.saturating_sub(14);
        f.fill_rect(sb_x, view_top, 14, view_h, t.tab_bg.0, t.tab_bg.1, t.tab_bg.2);
        let total_h = self.tabs[tab_idx].total_h;
        if total_h > view_h && view_h > 24 {
            let thumb_h = ((view_h * view_h) / total_h).clamp(24, view_h);
            let max_s = total_h - view_h;
            let thumb_y = view_top + (scroll_y.min(max_s) * (view_h - thumb_h)) / max_s.max(1);
            f.fill_rect(sb_x + 3, thumb_y, 8, thumb_h, t.accent.0, t.accent.1, t.accent.2);
        }

        // === TOP CHROME ===
        // 1. Tab Bar
        f.fill_rect(0, 0, fb_w, TAB_H, t.tab_bg.0, t.tab_bg.1, t.tab_bg.2);
        let tab_area_w = fb_w.saturating_sub(76);
        let n_tabs = self.tabs.len().max(1);
        let tab_w = (tab_area_w / n_tabs).clamp(96, 200);
        for idx in 0..self.tabs.len() {
            let tx = 6 + idx * (tab_w + 4);
            let is_act = idx == self.active_tab;
            let bg = if is_act { t.tab_active } else { t.chrome_bg };
            f.fill_rect(tx, 4, tab_w, TAB_H - 4, bg.0, bg.1, bg.2);
            if is_act {
                f.fill_rect(tx, 4, tab_w, 2, t.accent.0, t.accent.1, t.accent.2);
            }
            let max_c = tab_w.saturating_sub(30) / 8;
            let title = &self.tabs[idx].title;
            let clip = if title.len() > max_c { &title[..max_c] } else { title };
            let fg = if is_act { t.text } else { t.muted };
            f.draw_str_8x8(tx + 8, 13, clip, fg.0, fg.1, fg.2, 1);
            f.draw_str_8x8(tx + tab_w - 16, 13, "x", t.muted.0, t.muted.1, t.muted.2, 1);
        }
        // [+] New Tab button
        let plus_x = 6 + self.tabs.len() * (tab_w + 4);
        if plus_x + 28 < fb_w - 40 {
            f.fill_rect(plus_x, 6, 24, 20, t.chrome_bg.0, t.chrome_bg.1, t.chrome_bg.2);
            f.draw_rect_outline(plus_x, 6, 24, 20, t.border.0, t.border.1, t.border.2);
            f.draw_str_8x8(plus_x + 8, 12, "+", t.text.0, t.text.1, t.text.2, 1);
        }
        // Window Close [X]
        let wx = fb_w.saturating_sub(34);
        f.fill_rect(wx, 4, 28, 22, 185, 52, 66);
        f.draw_str_8x8(wx + 10, 11, "X", 255, 255, 255, 1);

        // 2. Nav & Omnibox Bar
        f.fill_rect(0, TAB_H, fb_w, NAV_H, t.tab_active.0, t.tab_active.1, t.tab_active.2);
        let nav_y = TAB_H + 7;
        let can_back = self.tabs[tab_idx].hist_pos > 0;
        let can_fwd = self.tabs[tab_idx].hist_pos + 1 < self.tabs[tab_idx].history.len();
        let nav_btns = [
            (8usize, 28usize, "<", can_back),
            (40, 28, ">", can_fwd),
            (72, 28, "R", true),
            (104, 48, "Home", true),
        ];
        for (bx, bw, lbl, en) in nav_btns {
            let bg = if en { t.chrome_bg } else { t.tab_bg };
            f.fill_rect(bx, nav_y, bw, 24, bg.0, bg.1, bg.2);
            f.draw_rect_outline(bx, nav_y, bw, 24, t.border.0, t.border.1, t.border.2);
            let fg = if en { t.text } else { t.muted };
            f.draw_str_8x8(bx + (bw - lbl.len() * 8) / 2, nav_y + 8, lbl, fg.0, fg.1, fg.2, 1);
        }

        // Right-side utility buttons
        let save_x = fb_w.saturating_sub(50);
        let src_x = save_x.saturating_sub(42);
        let theme_x = src_x.saturating_sub(34);
        let css_x = theme_x.saturating_sub(42);
        let img_x = css_x.saturating_sub(42);
        let star_x = img_x.saturating_sub(32);
        let go_x = star_x.saturating_sub(38);

        let url_x = 158usize;
        let url_w = go_x.saturating_sub(url_x + 4);
        let cur_url = &self.tabs[tab_idx].url;
        let url_color = if cur_url.starts_with("https://") {
            (92, 214, 148)
        } else if cur_url.starts_with("arns://") {
            t.accent
        } else {
            t.text
        };
        draw_line_editor_box(
            f,
            url_x,
            nav_y,
            url_w,
            24,
            &self.url_editor,
            "Enter URL or search DuckDuckGo Lite...",
            self.focus == FocusMode::UrlBar,
            &t,
            url_color,
        );

        let is_bm = self.is_bookmarked(cur_url);
        let util_btns: [(usize, usize, &str, (u8, u8, u8), (u8, u8, u8)); 7] = [
            (go_x, 34, "Go", t.accent, (255, 255, 255)),
            (star_x, 28, "*", if is_bm { (196, 148, 32) } else { t.chrome_bg }, (255, 240, 140)),
            (img_x, 38, "IMG", if self.load_remote_imgs { (44, 128, 86) } else { t.chrome_bg }, (240, 248, 240)),
            (css_x, 38, "CSS", if self.css_enabled { (64, 108, 198) } else { t.chrome_bg }, (240, 246, 255)),
            (theme_x, 30, if self.dark_mode { "D" } else { "L" }, t.chrome_bg, t.text),
            (src_x, 38, "Src", if self.tabs[tab_idx].view_source { t.accent } else { t.chrome_bg }, t.text),
            (save_x, 44, "Save", t.chrome_bg, t.text),
        ];
        for (bx, bw, lbl, bg, fg) in util_btns {
            f.fill_rect(bx, nav_y, bw, 24, bg.0, bg.1, bg.2);
            f.draw_rect_outline(bx, nav_y, bw, 24, t.border.0, t.border.1, t.border.2);
            f.draw_str_8x8(bx + (bw.saturating_sub(lbl.len() * 8)) / 2, nav_y + 8, lbl, fg.0, fg.1, fg.2, 1);
        }

        // 3. Bookmarks Bar
        let bm_y = TAB_H + NAV_H;
        f.fill_rect(0, bm_y, fb_w, BM_H, t.chrome_bg.0, t.chrome_bg.1, t.chrome_bg.2);
        f.fill_rect(0, CHROME_H - 1, fb_w, 1, t.border.0, t.border.1, t.border.2);
        let mut bx = 10usize;
        for bm in &self.bookmarks {
            let bw = bm.label.len() * 8 + 16;
            if bx + bw >= fb_w.saturating_sub(8) {
                break;
            }
            let active_bm = bm.url == self.tabs[tab_idx].url;
            let bg = if active_bm { t.tab_active } else { t.tab_bg };
            f.fill_rect(bx, bm_y + 3, bw, 19, bg.0, bg.1, bg.2);
            f.draw_rect_outline(bx, bm_y + 3, bw, 19, t.border.0, t.border.1, t.border.2);
            let fg = if active_bm { t.accent } else { t.text };
            f.draw_str_8x8(bx + 8, bm_y + 9, &bm.label, fg.0, fg.1, fg.2, 1);
            bx += bw + 6;
        }

        // 4. Optional Find-in-Page Bar
        if self.find_open {
            f.fill_rect(0, CHROME_H, fb_w, FIND_H, t.tab_active.0, t.tab_active.1, t.tab_active.2);
            f.fill_rect(0, CHROME_H + FIND_H - 1, fb_w, 1, t.border.0, t.border.1, t.border.2);
            f.draw_str_8x8(12, CHROME_H + 11, "Find:", t.accent.0, t.accent.1, t.accent.2, 1);
            let fx = 60usize;
            let fw = 280.min(fb_w.saturating_sub(260));
            draw_line_editor_box(f, fx, CHROME_H + 4, fw, 22, &self.find_editor, "Search page...", self.focus == FocusMode::FindBar, &t, t.text);

            let cnt = if self.find_matches.is_empty() {
                String::from("0 matches")
            } else {
                format!("{}/{}", self.find_cursor + 1, self.find_matches.len())
            };
            f.draw_str_8x8(fx + fw + 12, CHROME_H + 11, &cnt, t.muted.0, t.muted.1, t.muted.2, 1);

            let close_x = fb_w.saturating_sub(30);
            let next_x = close_x.saturating_sub(50);
            let prev_x = next_x.saturating_sub(50);
            for (px, pw, pl) in [(prev_x, 46, "Prev"), (next_x, 46, "Next"), (close_x, 24, "X")] {
                f.fill_rect(px, CHROME_H + 4, pw, 22, t.chrome_bg.0, t.chrome_bg.1, t.chrome_bg.2);
                f.draw_rect_outline(px, CHROME_H + 4, pw, 22, t.border.0, t.border.1, t.border.2);
                f.draw_str_8x8(px + (pw - pl.len() * 8) / 2, CHROME_H + 11, pl, t.text.0, t.text.1, t.text.2, 1);
            }
        }

        // === BOTTOM STATUS BAR ===
        f.fill_rect(0, view_bot, fb_w, STATUS_H, t.chrome_bg.0, t.chrome_bg.1, t.chrome_bg.2);
        f.fill_rect(0, view_bot, fb_w, 1, t.border.0, t.border.1, t.border.2);
        let proto_tag = if self.tabs[tab_idx].url.starts_with("https://") {
            "[TLS 1.3]"
        } else if self.tabs[tab_idx].url.starts_with("arns://") {
            "[ARNS]"
        } else {
            "[HTTP]"
        };
        let status_line = if let Some(ref href) = self.hovered_link {
            format!("{} Link -> {}", proto_tag, href)
        } else {
            format!("{} {}  |  Tab {}/{}", proto_tag, self.tabs[tab_idx].status, self.active_tab + 1, self.tabs.len())
        };
        let max_st = fb_w.saturating_sub(20) / 8;
        let st_clip = crate::ui::trunc_str(&status_line, max_st);
        f.draw_str_8x8(10, view_bot + 8, st_clip, t.muted.0, t.muted.1, t.muted.2, 1);

        // === HD MOUSE CURSOR (via arns_ui for arrow, gold highlight on hovered links) ===
        if self.hovered_link.is_none() {
            crate::ui::draw_cursor(f, mx, my);
        } else {
            let cx = mx.max(0) as usize;
            let cy = my.max(0) as usize;
            for dy in 0..14usize {
                let span = (14 - dy).min(dy + 1);
                for dx in 0..span {
                    let is_edge = dx == 0 || dx + 1 == span || dy == 13;
                    if is_edge {
                        f.put_pixel(cx + dx, cy + dy, 0, 0, 0);
                    } else {
                        f.put_pixel(cx + dx, cy + dy, 255, 224, 90);
                    }
                }
            }
        }

        f.present();
    }
}

static STATE: Mutex<Option<BrowserState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(initial_url: &str) {
    let mut st = BrowserState {
        tabs: alloc::vec![Tab::new()],
        active_tab: 0,
        bookmarks: default_bookmarks(),
        focus: FocusMode::Page,
        url_editor: LineEditor::new(1024),
        find_open: false,
        find_editor: LineEditor::new(80),
        find_matches: Vec::new(),
        find_cursor: 0,
        dark_mode: true,
        css_enabled: true,
        load_remote_imgs: true,
        hit_links: Vec::new(),
        hit_forms: Vec::new(),
        hovered_link: None,
        dragging_scrollbar: false,
        prev_mx: -1,
        prev_my: -1,
        prev_left: false,
        dirty: true,
        pending_nav: None,
        pending_fullscreen_img: None,
    };
    st.navigate(initial_url, true);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h <= CHROME_H + STATUS_H {
        return;
    }

    let (mx, my, buttons) = mouse::state_hd();
    let scroll = mouse::take_scroll();
    let left = (buttons & 0x01) != 0;

    let mut full_img: Option<(String, Vec<u8>)> = None;
    let mut launch_video: Option<String> = None;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };
        let view_top = CHROME_H + if st.find_open { FIND_H } else { 0 };
        let view_h = fb_h.saturating_sub(view_top + STATUS_H);

        if scroll != 0 {
            let max_s = st.tab().total_h.saturating_sub(view_h);
            let cur_s = st.tab().scroll_y as isize;
            let next_s = (cur_s + (scroll as isize) * 52).clamp(0, max_s as isize) as usize;
            if next_s != st.tab().scroll_y {
                st.tab_mut().scroll_y = next_s;
                st.dirty = true;
            }
        }
        if mx != st.prev_mx || my != st.prev_my || left != st.prev_left {
            st.prev_mx = mx;
            st.prev_my = my;
            st.dirty = true;
        }
        st.handle_mouse(mx, my, left, fb_w as i32, fb_h as i32);

        if let Some((nav_url, push)) = st.pending_nav.take() {
            let path_low = nav_url.split('?').next().unwrap_or("").to_ascii_lowercase();
            let is_vid_stream = (nav_url.starts_with("http://") || nav_url.starts_with("https://"))
                && (path_low.ends_with(".mp4")
                    || path_low.ends_with(".m4v")
                    || path_low.ends_with(".mov")
                    || path_low.ends_with("/stream"));
            if is_vid_stream {
                launch_video = Some(nav_url);
            } else {
                st.navigate(&nav_url, push);
            }
        }

        if let Some(img_pair) = st.pending_fullscreen_img.take() {
            full_img = Some(img_pair);
        }

        if full_img.is_none() && launch_video.is_none() && is_active() && st.dirty {
            st.dirty = false;
            fb::with_fb(|f| st.render(f, fb_w, fb_h, mx, my));
        }
    }

    if let Some(vid_url) = launch_video {
        *STATE.lock() = None;
        ACTIVE.store(false, Ordering::Relaxed);
        crate::video::start_from_gui(&vid_url);
        return;
    }

    if !is_active() {
        *STATE.lock() = None;
        return;
    }

    if let Some((lbl, raw)) = full_img {
        *STATE.lock() = None;
        ACTIVE.store(false, Ordering::Relaxed);
        crate::viewer::start_from_bytes(&lbl, &raw);
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let (_, fb_h) = fb::dimensions();
    let ctrl = interrupts::ctrl_held();

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    let view_top = CHROME_H + if st.find_open { FIND_H } else { 0 };
    let view_h = fb_h.saturating_sub(view_top + STATUS_H);

    // Global browser shortcuts (work regardless of focus)
    if ctrl {
        match key {
            DecodedKey::Unicode('t') | DecodedKey::Unicode('T') => {
                st.new_tab("arns://home");
                return;
            }
            DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
                let idx = st.active_tab;
                st.close_tab(idx);
                if !is_active() {
                    drop(guard);
                    *STATE.lock() = None;
                }
                return;
            }
            DecodedKey::Unicode('l') | DecodedKey::Unicode('L') => {
                st.focus = FocusMode::UrlBar;
                st.url_editor.sel_anchor = Some(0);
                st.url_editor.cursor = st.url_editor.buf.len();
                st.dirty = true;
                return;
            }
            DecodedKey::Unicode('f') | DecodedKey::Unicode('F') => {
                st.find_open = true;
                st.focus = FocusMode::FindBar;
                st.find_editor.sel_anchor = Some(0);
                st.find_editor.cursor = st.find_editor.buf.len();
                st.dirty = true;
                return;
            }
            DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
                let u = st.tab().url.clone();
                st.navigate(&u, false);
                return;
            }
            DecodedKey::Unicode('\t') => {
                if st.tabs.len() > 1 {
                    st.active_tab = (st.active_tab + 1) % st.tabs.len();
                    st.focus = FocusMode::Page;
                    st.sync_url_bar();
                    st.recompute_find_matches();
                    st.dirty = true;
                }
                return;
            }
            _ => {}
        }
    }

    // Text-input focused modes (URL bar, Find bar, Form input)
    match st.focus {
        FocusMode::UrlBar => {
            match key {
                DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
                    st.focus = FocusMode::Page;
                    st.sync_url_bar();
                    st.dirty = true;
                }
                DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') => {
                    let target = String::from_utf8_lossy(&st.url_editor.buf).into_owned();
                    st.focus = FocusMode::Page;
                    st.navigate(&target, true);
                }
                _ => {
                    if st.url_editor.handle_edit_key(key) {
                        st.dirty = true;
                    }
                }
            }
            return;
        }
        FocusMode::FindBar => {
            match key {
                DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
                    st.find_open = false;
                    st.focus = FocusMode::Page;
                    st.dirty = true;
                }
                DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') => {
                    if !st.find_matches.is_empty() {
                        st.find_cursor = (st.find_cursor + 1) % st.find_matches.len();
                        st.scroll_to_find_match();
                    }
                }
                _ => {
                    if st.find_editor.handle_edit_key(key) {
                        st.recompute_find_matches();
                        st.scroll_to_find_match();
                        st.dirty = true;
                    }
                }
            }
            return;
        }
        FocusMode::FormInput(idx) => {
            match key {
                DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
                    st.focus = FocusMode::Page;
                    st.dirty = true;
                }
                DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') => {
                    st.focus = FocusMode::Page;
                    st.submit_form(idx);
                    if let Some((u, p)) = st.pending_nav.take() {
                        st.navigate(&u, p);
                    }
                }
                _ => {
                    if let Some(inp) = st.tab_mut().form_inputs.get_mut(idx) {
                        if inp.editor.handle_edit_key(key) {
                            st.dirty = true;
                        }
                    }
                }
            }
            return;
        }
        FocusMode::Page => {}
    }

    // Page-level keyboard navigation
    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            drop(guard);
            *STATE.lock() = None;
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        DecodedKey::Unicode('l') | DecodedKey::Unicode('L') | DecodedKey::Unicode('/') => {
            st.focus = FocusMode::UrlBar;
            st.url_editor.sel_anchor = Some(0);
            st.url_editor.cursor = st.url_editor.buf.len();
            st.dirty = true;
        }
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            st.navigate("arns://home", true);
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            let cur = st.tab().url.clone();
            st.navigate(&cur, false);
        }
        DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            st.dark_mode = !st.dark_mode;
            st.dirty = true;
        }
        DecodedKey::Unicode('c') | DecodedKey::Unicode('C') => {
            st.toggle_css_mode();
        }
        DecodedKey::Unicode('u') | DecodedKey::Unicode('U') => {
            st.toggle_view_source();
        }
        DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            st.save_current_to_arnsfs();
        }
        DecodedKey::Unicode('b') | DecodedKey::Unicode('B') => {
            st.toggle_bookmark();
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
            st.tab_mut().scroll_y = st.tab().scroll_y.saturating_sub(42);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode(' ') => {
            let max_s = st.tab().total_h.saturating_sub(view_h);
            st.tab_mut().scroll_y = (st.tab().scroll_y + 42).min(max_s);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            st.tab_mut().scroll_y = st.tab().scroll_y.saturating_sub(view_h.saturating_sub(48));
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            let max_s = st.tab().total_h.saturating_sub(view_h);
            st.tab_mut().scroll_y = (st.tab().scroll_y + view_h.saturating_sub(48)).min(max_s);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::Home) => {
            st.tab_mut().scroll_y = 0;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::End) => {
            st.tab_mut().scroll_y = st.tab().total_h.saturating_sub(view_h);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::Backspace) | DecodedKey::Unicode('\x08') => {
            let t = st.tab_mut();
            if t.hist_pos > 0 {
                t.hist_pos -= 1;
                let prev = t.history[t.hist_pos].clone();
                st.navigate(&prev, false);
            }
        }
        _ => {}
    }
}
