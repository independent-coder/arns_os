use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{http, mouse, ramfs};

const CHROME_H: usize = 40;
const STATUS_H: usize = 22;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextStyle {
    H1,
    H2,
    H3,
    Body,
    Code,
}

struct InlineThumb {
    orig_w: usize,
    orig_h: usize,
    w: usize,
    h: usize,
    fmt: &'static str,
    rgb: Vec<u8>,
}

enum DocItem {
    TextLine {
        text: String,
        style: TextStyle,
        link: Option<String>,
        indent: usize,
        height: usize,
    },
    Rule {
        height: usize,
    },
    Image {
        label: String,
        href: String,
        thumb: InlineThumb,
        height: usize,
    },
}

impl DocItem {
    fn height(&self) -> usize {
        match self {
            DocItem::TextLine { height, .. } => *height,
            DocItem::Rule { height } => *height,
            DocItem::Image { height, .. } => *height,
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

struct BrowserState {
    url: String,
    url_input: String,
    editing_url: bool,
    title: String,
    status: String,
    items: Vec<DocItem>,
    scroll_y: usize,
    total_h: usize,
    history: Vec<String>,
    hist_pos: usize,
    hit_links: Vec<HitLink>,
    hovered_link: Option<String>,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    dirty: bool,
    pending_nav: Option<String>,
    pending_fullscreen_img: Option<(String, Vec<u8>)>,
    last_raw_img: Option<(String, Vec<u8>)>,
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(semi) = s[i..].find(';') {
                let ent = &s[i + 1..i + semi];
                let rep = match ent {
                    "amp" => Some("&"),
                    "lt" => Some("<"),
                    "gt" => Some(">"),
                    "quot" => Some("\""),
                    "apos" | "#39" | "#039" => Some("'"),
                    "nbsp" | "#160" => Some(" "),
                    "copy" => Some("(c)"),
                    "mdash" | "#8212" => Some("--"),
                    "ndash" | "#8211" => Some("-"),
                    "rarr" => Some("->"),
                    "larr" => Some("<-"),
                    _ => None,
                };
                if let Some(r) = rep {
                    out.push_str(r);
                    i += semi + 1;
                    continue;
                }
            }
        }
        let b = bytes[i];
        if b >= 0x20 && b <= 0x7E {
            out.push(b as char);
        } else if b == b'\n' || b == b'\r' || b == b'\t' {
            out.push(' ');
        }
        i += 1;
    }
    out
}

fn extract_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let lower = tag_inner.to_ascii_lowercase();
    let pat = format!("{}=", attr_name);
    let start = lower.find(&pat)? + pat.len();
    let rest = tag_inner[start..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].trim().to_string())
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        let end = stripped.find('\'')?;
        Some(stripped[..end].trim().to_string())
    } else {
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '>')
            .unwrap_or(rest.len());
        Some(rest[..end].trim().to_string())
    }
}

fn resolve_url(base_url: &str, href: &str) -> String {
    let h = href.trim();
    if h.is_empty() || h.starts_with('#') {
        return base_url.to_string();
    }
    if h.starts_with("http://")
        || h.starts_with("https://")
        || h.starts_with("arns://")
    {
        return h.to_string();
    }
    if let Some(rest) = h.strip_prefix("//") {
        return format!("https://{}", rest);
    }
    // Extract scheme://host[:port] from base_url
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
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        return format!("{}://{}{}{}", scheme, host_port, dir, h);
    }
    h.to_string()
}

fn wrap_and_push(
    items: &mut Vec<DocItem>,
    text: &str,
    style: TextStyle,
    link: Option<String>,
    indent: usize,
    max_width_px: usize,
) {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let scale = if style == TextStyle::H1 { 2 } else { 1 };
    let char_w = 8 * scale;
    let line_h = if style == TextStyle::H1 { 24 } else { 15 };
    let avail_px = max_width_px.saturating_sub(indent);
    let max_chars = (avail_px / char_w).max(16);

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
        });
    }
}

fn parse_html_document(base_url: &str, html: &str, viewport_w: usize) -> (String, Vec<DocItem>) {
    let max_w = viewport_w.saturating_sub(44).max(200);
    let mut title = String::from("Untitled Page");
    let mut items: Vec<DocItem> = Vec::new();

    let mut cur_style = TextStyle::Body;
    let mut cur_link: Option<String> = None;
    let mut cur_indent = 0usize;
    let mut in_title = false;
    let mut skip_depth = 0usize; // inside <script>, <style>, <head> (except <title>)
    let mut buf = String::new();
    let mut title_buf = String::new();

    let flush = |items: &mut Vec<DocItem>,
                 buf: &mut String,
                 style: TextStyle,
                 link: &Option<String>,
                 indent: usize| {
        let decoded = decode_entities(buf);
        wrap_and_push(items, &decoded, style, link.clone(), indent, max_w);
        buf.clear();
    };

    let bytes = html.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Check for HTML comment <!-- ... -->
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                    continue;
                }
            }
            if let Some(close_rel) = html[i + 1..].find('>') {
                let raw_tag = html[i + 1..i + 1 + close_rel].trim();
                let is_closing = raw_tag.starts_with('/');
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
                    } else if !raw_tag.ends_with('/') {
                        skip_depth += 1;
                    }
                    i += close_rel + 2;
                    continue;
                }

                if skip_depth == 0 {
                    match tag_name.as_str() {
                        "h1" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H1 };
                        }
                        "h2" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H2 };
                        }
                        "h3" | "h4" | "th" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::H3 };
                        }
                        "pre" | "code" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            cur_style = if is_closing { TextStyle::Body } else { TextStyle::Code };
                        }
                        "p" | "div" | "section" | "article" | "header" | "footer" | "tr"
                        | "table" | "blockquote" | "ul" | "ol" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                        }
                        "br" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                        }
                        "hr" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            items.push(DocItem::Rule { height: 14 });
                        }
                        "li" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            if !is_closing {
                                cur_indent = 16;
                                buf.push_str("* ");
                            } else {
                                cur_indent = 0;
                            }
                        }
                        "a" => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            if is_closing {
                                cur_link = None;
                            } else if let Some(href) = extract_attr(clean_tag, "href") {
                                cur_link = Some(resolve_url(base_url, &href));
                            }
                        }
                        "img" if !is_closing => {
                            flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
                            if let Some(src) = extract_attr(clean_tag, "src") {
                                let alt = extract_attr(clean_tag, "alt")
                                    .unwrap_or_else(|| src.clone());
                                let full_src = resolve_url(base_url, &src);
                                // If local ArnsFS image exists, decode inline thumbnail!
                                let local_name = full_src
                                    .strip_prefix("arns://file/")
                                    .unwrap_or(src.trim_start_matches('/'));
                                if let Some(img_bytes) = ramfs::read(local_name) {
                                    if let Some((ow, oh, tw, th, fmt, rgb)) =
                                        crate::viewer::decode_thumbnail(&img_bytes, 260)
                                    {
                                        items.push(DocItem::Image {
                                            label: alt,
                                            href: full_src,
                                            thumb: InlineThumb {
                                                orig_w: ow,
                                                orig_h: oh,
                                                w: tw,
                                                h: th,
                                                fmt,
                                                rgb,
                                            },
                                            height: th + 28,
                                        });
                                        i += close_rel + 2;
                                        continue;
                                    }
                                }
                                wrap_and_push(
                                    &mut items,
                                    &format!("[IMG: {} -> Click to open]", alt),
                                    TextStyle::Body,
                                    Some(full_src),
                                    cur_indent,
                                    max_w,
                                );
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
        } else if skip_depth == 0 {
            buf.push(ch);
        }
        i += 1;
    }

    flush(&mut items, &mut buf, cur_style, &cur_link, cur_indent);
    (title, items)
}

fn build_home_portal_html() -> String {
    let mut file_links = String::new();
    for (name, size) in ramfs::list() {
        file_links.push_str(&format!(
            "<li><a href=\"arns://file/{0}\">{0}</a> ({1} B)</li>",
            name, size
        ));
    }
    format!(
        "<html><head><title>ArnsWeb Home Portal</title></head><body>\
<h1>ArnsWeb 1.0 - Native HD Browser</h1>\
<p>Welcome to ArnsOS's built-in 32-bit graphical web browser powered by custom TCP/IPv4 + TLS 1.3 (AES-128-GCM-SHA256).</p>\
<hr>\
<h2>Web Bookmarks (Click any link or type a URL above)</h2>\
<ul>\
<li><a href=\"https://example.com\">https://example.com (IANA Example Domain - HTTPS TLS 1.3)</a></li>\
<li><a href=\"http://info.cern.ch\">http://info.cern.ch (First Website in History at CERN)</a></li>\
<li><a href=\"http://neverssl.com\">http://neverssl.com (NeverSSL Test Site)</a></li>\
</ul>\
<hr>\
<h2>Local ArnsFS Files (64 MiB Storage)</h2>\
<ul>{}</ul>\
</body></html>",
        file_links
    )
}

impl BrowserState {
    fn recompute_total_h(&mut self) {
        self.total_h = self.items.iter().map(|it| it.height()).sum::<usize>() + 24;
    }

    fn navigate(&mut self, target_url: &str, push_hist: bool) {
        let mut url = target_url.trim().to_string();
        if url.is_empty() {
            url = String::from("arns://home");
        } else if !url.contains("://") {
            if ramfs::read(&url).is_some() {
                url = format!("arns://file/{}", url);
            } else {
                url = format!("https://{}", url);
            }
        }

        let (fb_w, _) = fb::dimensions();
        let vw = if fb_w > 0 { fb_w } else { 1280 };

        self.url = url.clone();
        self.url_input = url.clone();
        self.editing_url = false;
        self.scroll_y = 0;
        self.last_raw_img = None;

        if push_hist {
            if self.hist_pos + 1 < self.history.len() {
                self.history.truncate(self.hist_pos + 1);
            }
            if self.history.last() != Some(&url) {
                self.history.push(url.clone());
            }
            self.hist_pos = self.history.len().saturating_sub(1);
        }

        // 1. Built-in Home Portal
        if url == "arns://home" {
            let html = build_home_portal_html();
            let (title, items) = parse_html_document(&url, &html, vw);
            self.title = title;
            self.items = items;
            self.status = String::from("Ready (arns://home)");
            self.recompute_total_h();
            self.dirty = true;
            return;
        }

        // 2. Local ArnsFS file (arns://file/<name>)
        if let Some(fname) = url.strip_prefix("arns://file/") {
            if let Some(data) = ramfs::read(fname) {
                self.load_payload(&url, fname, "local", &data, vw);
            } else {
                self.set_error_page(&url, &format!("Local file '{}' not found in ArnsFS.", fname), vw);
            }
            return;
        }

        // 3. Remote HTTP / HTTPS (TLS 1.3) URL
        self.status = format!("Fetching {}...", url);
        self.dirty = true;
        match http::fetch_url_full(&url) {
            Ok((final_url, headers, body)) => {
                self.url = final_url.clone();
                self.url_input = final_url.clone();
                let short = final_url
                    .rsplit('/')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("remote");
                self.load_payload(&final_url, short, &headers, &body, vw);
            }
            Err(e) => {
                self.set_error_page(&url, &e, vw);
            }
        }
    }

    fn load_payload(&mut self, url: &str, label: &str, headers: &str, body: &[u8], vw: usize) {
        // Check if payload is an image (by magic bytes)
        let is_img = (body.len() >= 8 && &body[0..8] == b"\x89PNG\r\n\x1a\n")
            || (body.len() >= 2 && body[0] == 0xFF && body[1] == 0xD8)
            || (body.len() >= 4 && &body[0..4] == b"IAZ1")
            || (body.len() >= 2 && &body[0..2] == b"BM")
            || (body.len() >= 2 && &body[0..2] == b"P6");

        if is_img {
            if let Some((ow, oh, tw, th, fmt, rgb)) = crate::viewer::decode_thumbnail(body, 420) {
                self.title = format!("{} ({} {}x{})", label, fmt, ow, oh);
                self.last_raw_img = Some((label.to_string(), body.to_vec()));
                self.items.clear();
                wrap_and_push(
                    &mut self.items,
                    &format!("Image: {} [{} {}x{}, {} KiB]", label, fmt, ow, oh, body.len() / 1024),
                    TextStyle::H2,
                    None,
                    0,
                    vw - 44,
                );
                wrap_and_push(
                    &mut self.items,
                    "[Click image below to open in Fullscreen ArnsView HD with 1:1 Zoom]",
                    TextStyle::Body,
                    Some(String::from("arns://fullscreen-img")),
                    0,
                    vw - 44,
                );
                self.items.push(DocItem::Image {
                    label: label.to_string(),
                    href: String::from("arns://fullscreen-img"),
                    thumb: InlineThumb {
                        orig_w: ow,
                        orig_h: oh,
                        w: tw,
                        h: th,
                        fmt,
                        rgb,
                    },
                    height: th + 28,
                });
                self.status = format!("Loaded image {} ({} KiB)", label, body.len() / 1024);
                self.recompute_total_h();
                self.dirty = true;
                return;
            }
        }

        let text = String::from_utf8_lossy(body);
        let is_html = url.ends_with(".html")
            || url.ends_with(".htm")
            || headers.to_ascii_lowercase().contains("text/html")
            || text.contains("<html")
            || text.contains("<HTML")
            || text.contains("<body")
            || text.contains("<h1")
            || text.contains("<p>");

        if is_html {
            let (title, items) = parse_html_document(url, &text, vw);
            self.title = title;
            self.items = items;
        } else {
            self.title = label.to_string();
            self.items.clear();
            for line in text.lines() {
                wrap_and_push(&mut self.items, line, TextStyle::Code, None, 0, vw - 44);
            }
        }
        self.status = format!("Loaded {} ({} B)", url, body.len());
        self.recompute_total_h();
        self.dirty = true;
    }

    fn set_error_page(&mut self, url: &str, err: &str, vw: usize) {
        let html = format!(
            "<html><head><title>Navigation Error</title></head><body>\
<h1>Unable to load page</h1>\
<p>URL: {}</p>\
<p>Error: {}</p>\
<hr>\
<p><a href=\"arns://home\">Return to ArnsWeb Home Portal</a></p>\
</body></html>",
            url, err
        );
        let (title, items) = parse_html_document(url, &html, vw);
        self.title = title;
        self.items = items;
        self.status = format!("Error: {}", err);
        self.recompute_total_h();
        self.dirty = true;
    }

    fn handle_mouse(&mut self, mx: i32, my: i32, left: bool, fb_w: i32, fb_h: i32) {
        let just_pressed = left && !self.prev_left;
        self.prev_left = left;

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

        // Top toolbar clicks (y < CHROME_H)
        if my < CHROME_H as i32 {
            // [<] Back
            if mx >= 8 && mx < 38 {
                if self.hist_pos > 0 {
                    self.hist_pos -= 1;
                    self.pending_nav = Some(self.history[self.hist_pos].clone());
                }
                return;
            }
            // [>] Forward
            if mx >= 42 && mx < 72 {
                if self.hist_pos + 1 < self.history.len() {
                    self.hist_pos += 1;
                    self.pending_nav = Some(self.history[self.hist_pos].clone());
                }
                return;
            }
            // [R] Reload
            if mx >= 76 && mx < 106 {
                self.pending_nav = Some(self.url.clone());
                return;
            }
            // [Home]
            if mx >= 110 && mx < 162 {
                self.pending_nav = Some(String::from("arns://home"));
                return;
            }
            // URL Input Box
            if mx >= 168 && mx < fb_w - 86 {
                self.editing_url = true;
                self.dirty = true;
                return;
            }
            // [Go]
            if mx >= fb_w - 82 && mx < fb_w - 42 {
                self.editing_url = false;
                self.pending_nav = Some(self.url_input.clone());
                return;
            }
            // [X] Close
            if mx >= fb_w - 36 && mx < fb_w - 8 {
                ACTIVE.store(false, Ordering::Relaxed);
                return;
            }
            return;
        }

        self.editing_url = false;

        // Right scrollbar buttons [Up] / [Down]
        if mx >= fb_w - 18 && my >= CHROME_H as i32 && my < fb_h - STATUS_H as i32 {
            let mid = (CHROME_H as i32 + fb_h - STATUS_H as i32) / 2;
            if my < mid {
                self.scroll_y = self.scroll_y.saturating_sub(80);
            } else {
                let view_h = (fb_h as usize).saturating_sub(CHROME_H + STATUS_H);
                let max_scroll = self.total_h.saturating_sub(view_h);
                self.scroll_y = (self.scroll_y + 80).min(max_scroll);
            }
            self.dirty = true;
            return;
        }

        // Document link click
        if let Some(href) = self.hovered_link.clone() {
            if href == "arns://fullscreen-img" {
                if let Some((lbl, raw)) = self.last_raw_img.clone() {
                    self.pending_fullscreen_img = Some((lbl, raw));
                }
            } else {
                self.pending_nav = Some(href);
            }
        }
    }

    fn render(&mut self, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
        let view_top = CHROME_H;
        let view_bot = fb_h.saturating_sub(STATUS_H);
        let view_h = view_bot.saturating_sub(view_top);

        // Page background
        f.clear(15, 21, 33);

        self.hit_links.clear();
        let mut doc_y: isize = (view_top as isize) + 12 - (self.scroll_y as isize);

        for item in &self.items {
            let ih = item.height() as isize;
            if doc_y + ih < view_top as isize {
                doc_y += ih;
                continue;
            }
            if doc_y >= view_bot as isize {
                break;
            }

            let draw_y = doc_y.max(view_top as isize) as usize;
            match item {
                DocItem::TextLine {
                    text,
                    style,
                    link,
                    indent,
                    ..
                } => {
                    let x = 20 + *indent;
                    let scale = if *style == TextStyle::H1 { 2 } else { 1 };
                    let is_hovered = link.is_some() && link == &self.hovered_link;

                    let (r, g, b) = if let Some(_) = link {
                        if is_hovered {
                            (255, 230, 90)
                        } else {
                            (70, 195, 255)
                        }
                    } else {
                        match style {
                            TextStyle::H1 => (90, 240, 255),
                            TextStyle::H2 => (250, 215, 100),
                            TextStyle::H3 => (120, 245, 170),
                            TextStyle::Body => (225, 234, 245),
                            TextStyle::Code => (155, 240, 175),
                        }
                    };

                    if *style == TextStyle::Code {
                        f.fill_rect(x.saturating_sub(4), draw_y.saturating_sub(2), fb_w.saturating_sub(x + 28), 14, 22, 30, 46);
                    }

                    f.draw_str_8x8(x, draw_y, text, r, g, b, scale);

                    if let Some(href) = link {
                        let tw = text.len() * 8 * scale;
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
                DocItem::Rule { .. } => {
                    let ry = draw_y + 6;
                    if ry < view_bot {
                        f.fill_rect(20, ry, fb_w.saturating_sub(48), 1, 55, 78, 110);
                    }
                }
                DocItem::Image {
                    label,
                    href,
                    thumb,
                    ..
                } => {
                    let ix = 24usize;
                    let iy = draw_y + 4;
                    for dy in 0..thumb.h {
                        let py = iy + dy;
                        if py < view_top || py >= view_bot {
                            continue;
                        }
                        let row_off = dy * thumb.w * 3;
                        for dx in 0..thumb.w {
                            let p = row_off + dx * 3;
                            f.put_pixel(
                                ix + dx,
                                py,
                                thumb.rgb[p],
                                thumb.rgb[p + 1],
                                thumb.rgb[p + 2],
                            );
                        }
                    }
                    let cap_y = iy + thumb.h + 4;
                    if cap_y + 10 < view_bot {
                        let cap = format!("{} [{} {}x{}]", label, thumb.fmt, thumb.orig_w, thumb.orig_h);
                        f.draw_str_8x8(ix, cap_y, &cap, 150, 195, 235, 1);
                    }
                    self.hit_links.push(HitLink {
                        x0: ix as i32,
                        y0: iy as i32,
                        x1: (ix + thumb.w) as i32,
                        y1: (iy + thumb.h) as i32,
                        href: href.clone(),
                    });
                }
            }

            doc_y += ih;
        }

        // Right scrollbar track & thumb
        let sb_x = fb_w.saturating_sub(14);
        f.fill_rect(sb_x, view_top, 12, view_h, 20, 28, 44);
        if self.total_h > view_h && view_h > 24 {
            let thumb_h = ((view_h * view_h) / self.total_h).clamp(20, view_h);
            let max_s = self.total_h - view_h;
            let thumb_y = view_top + (self.scroll_y.min(max_s) * (view_h - thumb_h)) / max_s.max(1);
            f.fill_rect(sb_x + 2, thumb_y, 8, thumb_h, 70, 140, 205);
        }

        // Top Navigation Chrome Bar (drawn after content so scrolled items clip cleanly under it)
        f.fill_rect(0, 0, fb_w, CHROME_H, 24, 34, 54);
        f.fill_rect(0, CHROME_H - 1, fb_w, 1, 65, 165, 235);

        let nav_btns = [
            (8usize, 30usize, "<", self.hist_pos > 0),
            (42, 30, ">", self.hist_pos + 1 < self.history.len()),
            (76, 30, "R", true),
            (110, 52, "Home", true),
        ];
        for (bx, bw, lbl, enabled) in nav_btns {
            let (r, g, b) = if enabled { (40, 62, 94) } else { (28, 38, 56) };
            f.fill_rect(bx, 8, bw, 24, r, g, b);
            f.draw_rect_outline(bx, 8, bw, 24, 80, 125, 175);
            let tc = if enabled { 240 } else { 110 };
            f.draw_str_8x8(bx + (bw - lbl.len() * 8) / 2, 16, lbl, tc, tc, tc, 1);
        }

        // Address Bar
        let url_x = 168usize;
        let url_w = fb_w.saturating_sub(url_x + 88);
        let (ub_r, ub_g, ub_b) = if self.editing_url {
            (10, 16, 28)
        } else {
            (16, 22, 36)
        };
        f.fill_rect(url_x, 8, url_w, 24, ub_r, ub_g, ub_b);
        let (obr, obg, obb) = if self.editing_url {
            (90, 235, 255)
        } else {
            (75, 110, 155)
        };
        f.draw_rect_outline(url_x, 8, url_w, 24, obr, obg, obb);

        let shown_url = if self.editing_url {
            format!("{}_", self.url_input)
        } else {
            self.url.clone()
        };
        let max_url_chars = (url_w.saturating_sub(16)) / 8;
        let url_slice = if shown_url.len() > max_url_chars {
            &shown_url[shown_url.len() - max_url_chars..]
        } else {
            &shown_url
        };
        let (ur, ug, ub) = if shown_url.starts_with("https://") {
            (110, 250, 175)
        } else if shown_url.starts_with("arns://") {
            (255, 225, 115)
        } else {
            (230, 240, 250)
        };
        f.draw_str_8x8(url_x + 8, 16, url_slice, ur, ug, ub, 1);

        // [Go] button
        let go_x = fb_w.saturating_sub(82);
        f.fill_rect(go_x, 8, 40, 24, 34, 115, 165);
        f.draw_rect_outline(go_x, 8, 40, 24, 90, 195, 245);
        f.draw_str_8x8(go_x + 12, 16, "Go", 255, 255, 255, 1);

        // [X] Close button
        let close_x = fb_w.saturating_sub(36);
        f.fill_rect(close_x, 8, 28, 24, 185, 50, 62);
        f.draw_rect_outline(close_x, 8, 28, 24, 240, 110, 120);
        f.draw_str_8x8(close_x + 10, 16, "X", 255, 255, 255, 1);

        // Bottom Status Bar
        f.fill_rect(0, view_bot, fb_w, STATUS_H, 20, 28, 44);
        f.fill_rect(0, view_bot, fb_w, 1, 55, 95, 140);
        let status_line = if let Some(ref href) = self.hovered_link {
            format!("Link -> {}   |   Title: {}", href, self.title)
        } else {
            format!("{}   |   Title: {}   |   Click URL bar or links | Esc: Quit", self.status, self.title)
        };
        let max_st = (fb_w.saturating_sub(20)) / 8;
        let st_clipped = if status_line.len() > max_st {
            &status_line[..max_st]
        } else {
            &status_line
        };
        f.draw_str_8x8(10, view_bot + 7, st_clipped, 195, 215, 240, 1);

        // Mouse cursor
        let cx = mx.max(0) as usize;
        let cy = my.max(0) as usize;
        let is_hand = self.hovered_link.is_some();
        for dy in 0..13usize {
            let span = (13 - dy).min(dy + 1);
            for dx in 0..span {
                let is_edge = dx == 0 || dx + 1 == span || dy == 12;
                if is_edge {
                    f.put_pixel(cx + dx, cy + dy, 0, 0, 0);
                } else if is_hand {
                    f.put_pixel(cx + dx, cy + dy, 255, 230, 80);
                } else {
                    f.put_pixel(cx + dx, cy + dy, 255, 255, 255);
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
        url: String::new(),
        url_input: String::new(),
        editing_url: false,
        title: String::from("ArnsWeb"),
        status: String::new(),
        items: Vec::new(),
        scroll_y: 0,
        total_h: 0,
        history: Vec::new(),
        hist_pos: 0,
        hit_links: Vec::new(),
        hovered_link: None,
        prev_mx: -1,
        prev_my: -1,
        prev_left: false,
        dirty: true,
        pending_nav: None,
        pending_fullscreen_img: None,
        last_raw_img: None,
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

    let (raw_x, raw_y, buttons) = mouse::state();
    let scroll = mouse::take_scroll();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;

    let mut full_img: Option<(String, Vec<u8>)> = None;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };
        if scroll != 0 {
            let view_h = fb_h.saturating_sub(CHROME_H + STATUS_H);
            let max_s = st.total_h.saturating_sub(view_h);
            let next_s = (st.scroll_y as isize + (scroll as isize) * 48).clamp(0, max_s as isize) as usize;
            if next_s != st.scroll_y {
                st.scroll_y = next_s;
                st.dirty = true;
            }
        }
        if mx != st.prev_mx || my != st.prev_my || left != st.prev_left {
            st.prev_mx = mx;
            st.prev_my = my;
            st.dirty = true;
        }
        st.handle_mouse(mx, my, left, fb_w as i32, fb_h as i32);

        if let Some(nav_url) = st.pending_nav.take() {
            let push = st.history.get(st.hist_pos) != Some(&nav_url);
            st.navigate(&nav_url, push);
        }

        if let Some(img_pair) = st.pending_fullscreen_img.take() {
            full_img = Some(img_pair);
        }

        if full_img.is_none() && is_active() && st.dirty {
            st.dirty = false;
            fb::with_fb(|f| st.render(f, fb_w, fb_h, mx, my));
        }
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
    let view_h = fb_h.saturating_sub(CHROME_H + STATUS_H);

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    if st.editing_url {
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') => {
                st.editing_url = false;
                st.url_input = st.url.clone();
                st.dirty = true;
            }
            DecodedKey::Unicode('\n') => {
                let target = st.url_input.clone();
                st.editing_url = false;
                st.navigate(&target, true);
            }
            DecodedKey::Unicode('\x08') => {
                st.url_input.pop();
                st.dirty = true;
            }
            DecodedKey::Unicode(c) if c.is_ascii() && !c.is_ascii_control() => {
                if st.url_input.len() < 120 {
                    st.url_input.push(c);
                    st.dirty = true;
                }
            }
            _ => {}
        }
        return;
    }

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
            st.editing_url = true;
            st.url_input.clear();
            st.dirty = true;
        }
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            st.navigate("arns://home", true);
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            let cur = st.url.clone();
            st.navigate(&cur, false);
        }
        DecodedKey::RawKey(KeyCode::ArrowUp)
        | DecodedKey::Unicode('w')
        | DecodedKey::Unicode('W') => {
            st.scroll_y = st.scroll_y.saturating_sub(36);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown)
        | DecodedKey::Unicode('s')
        | DecodedKey::Unicode('S')
        | DecodedKey::Unicode(' ') => {
            let max_s = st.total_h.saturating_sub(view_h);
            st.scroll_y = (st.scroll_y + 36).min(max_s);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            st.scroll_y = st.scroll_y.saturating_sub(view_h.saturating_sub(40));
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            let max_s = st.total_h.saturating_sub(view_h);
            st.scroll_y = (st.scroll_y + view_h.saturating_sub(40)).min(max_s);
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::Backspace) | DecodedKey::Unicode('\x08') => {
            if st.hist_pos > 0 {
                st.hist_pos -= 1;
                let prev = st.history[st.hist_pos].clone();
                st.navigate(&prev, false);
            }
        }
        _ => {}
    }
}
