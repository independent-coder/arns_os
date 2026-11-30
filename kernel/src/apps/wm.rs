use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{allocator, interrupts, mouse, net, ramfs, rtc};

const TOPBAR_H: usize = 24;
const DOCK_H: usize = 32;
const TITLE_H: usize = 22;
const NUM_WINS: usize = 6;
const CURSOR_W: usize = 13;
const CURSOR_H: usize = 13;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RETURN_TO_WM: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum WinKind {
    Launcher,
    Files,
    Preview,
    Terminal,
    SysMon,
    Notes,
}

#[derive(Clone, Copy)]
struct Window {
    kind: WinKind,
    title: &'static str,
    dock_label: &'static str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    min_w: i32,
    min_h: i32,
    open: bool,
    minimized: bool,
    maximized: bool,
    saved_rect: (i32, i32, i32, i32),
}

struct CachedImage {
    name: String,
    orig_w: usize,
    orig_h: usize,
    width: usize,
    height: usize,
    format: &'static str,
    rgb: Vec<u8>,
}

#[derive(Clone)]
enum PendingLaunch {
    App(&'static str),
    EditFile(String),
    ViewFile(String),
    RunScript(String),
}

struct WmState {
    initialized: bool,
    windows: [Window; NUM_WINS],
    order: [usize; NUM_WINS], // back-to-front draw order; order[NUM_WINS - 1] is focused
    dragging: Option<(usize, i32, i32)>,
    resizing: Option<(usize, i32, i32, i32, i32)>,
    prev_left: bool,
    prev_mx: i32,
    prev_my: i32,
    last_sec: u64,
    dirty: bool,
    pending_launch: Option<PendingLaunch>,
    frame: u32,
    // Files explorer state
    file_scroll: usize,
    selected_file: String,
    // Notes viewer state
    notes_file: String,
    notes_scroll: usize,
    // Image Preview window state
    preview_file: String,
    cached_img: Option<CachedImage>,
    // Windowed Terminal state
    term_lines: Vec<String>,
    term_input: String,
    // Separate cursor save/restore buffer (avoids full desktop redraw on mouse move)
    cursor_saved: [u8; CURSOR_W * CURSOR_H * 4],
    cursor_x: usize,
    cursor_y: usize,
    cursor_drawn: bool,
}

fn is_image_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".bmp")
        || lower.ends_with(".iaz")
        || lower.ends_with(".ppm")
}

impl WmState {
    fn reset(&mut self) {
        self.windows = [
            Window {
                kind: WinKind::Launcher,
                title: "Apps & Games",
                dock_label: "1:Apps",
                x: 20,
                y: 38,
                w: 205,
                h: 342,
                min_w: 190,
                min_h: 260,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (20, 38, 205, 342),
            },
            Window {
                kind: WinKind::Files,
                title: "ArnsFiles (64 MiB)",
                dock_label: "2:Files",
                x: 240,
                y: 38,
                w: 320,
                h: 270,
                min_w: 260,
                min_h: 180,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (240, 38, 320, 270),
            },
            Window {
                kind: WinKind::Preview,
                title: "Image Preview",
                dock_label: "3:Photo",
                x: 576,
                y: 38,
                w: 350,
                h: 295,
                min_w: 220,
                min_h: 180,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (576, 38, 350, 295),
            },
            Window {
                kind: WinKind::Terminal,
                title: "Desktop Terminal",
                dock_label: "4:Term",
                x: 240,
                y: 324,
                w: 500,
                h: 240,
                min_w: 300,
                min_h: 140,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (240, 324, 500, 240),
            },
            Window {
                kind: WinKind::SysMon,
                title: "System & Network",
                dock_label: "5:SysNet",
                x: 756,
                y: 348,
                w: 330,
                h: 215,
                min_w: 280,
                min_h: 190,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (756, 348, 330, 215),
            },
            Window {
                kind: WinKind::Notes,
                title: "Notes / Code Viewer",
                dock_label: "6:Notes",
                x: 160,
                y: 120,
                w: 480,
                h: 260,
                min_w: 300,
                min_h: 160,
                open: false,
                minimized: false,
                maximized: false,
                saved_rect: (160, 120, 480, 260),
            },
        ];
        self.order = [5, 4, 2, 1, 0, 3];
        self.dragging = None;
        self.resizing = None;
        self.prev_left = false;
        self.prev_mx = -1;
        self.prev_my = -1;
        self.last_sec = u64::MAX;
        self.dirty = true;
        self.pending_launch = None;
        self.frame = 0;
        self.file_scroll = 0;
        self.selected_file = String::from("readme.txt");
        self.notes_file = String::from("readme.txt");
        self.notes_scroll = 0;

        // Auto-select first image on disk for the Photo Preview window
        let first_img = ramfs::list()
            .into_iter()
            .find(|(name, _)| is_image_name(name))
            .map(|(name, _)| name)
            .unwrap_or_else(|| String::from("art.iaz"));
        self.load_preview(&first_img);

        self.term_lines.clear();
        self.term_lines
            .push(String::from("ArnsWM 2.0 Terminal — type 'help', 'ls', 'df', 'net', 'view <f>'"));
        self.term_input.clear();
        self.cursor_drawn = false;
        self.initialized = true;
    }

    fn load_preview(&mut self, name: &str) {
        self.preview_file = name.to_string();
        if let Some(c) = self.cached_img.as_ref() {
            if c.name == name {
                return;
            }
        }
        // Drop previous cached image BEFORE decoding the new one
        self.cached_img = None;
        if let Some(data) = ramfs::read(name) {
            if let Some((orig_w, orig_h, w, h, fmt, rgb)) =
                crate::viewer::decode_thumbnail(&data, 360)
            {
                self.cached_img = Some(CachedImage {
                    name: name.to_string(),
                    orig_w,
                    orig_h,
                    width: w,
                    height: h,
                    format: fmt,
                    rgb,
                });
            }
        }
    }

    fn cycle_preview(&mut self, step: isize) {
        let imgs: Vec<String> = ramfs::list()
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| is_image_name(n))
            .collect();
        if imgs.is_empty() {
            return;
        }
        let cur = imgs
            .iter()
            .position(|n| n == &self.preview_file)
            .unwrap_or(0) as isize;
        let next = (cur + step).rem_euclid(imgs.len() as isize) as usize;
        let name = imgs[next].clone();
        self.load_preview(&name);
        self.dirty = true;
    }

    fn bring_to_front(&mut self, idx: usize) {
        if let Some(pos) = self.order.iter().position(|&i| i == idx) {
            for k in pos..(NUM_WINS - 1) {
                self.order[k] = self.order[k + 1];
            }
            self.order[NUM_WINS - 1] = idx;
        }
    }

    fn toggle_maximize(&mut self, idx: usize, fb_w: i32, fb_h: i32) {
        let w = &mut self.windows[idx];
        if w.maximized {
            let (sx, sy, sw, sh) = w.saved_rect;
            w.x = sx;
            w.y = sy;
            w.w = sw;
            w.h = sh;
            w.maximized = false;
        } else {
            w.saved_rect = (w.x, w.y, w.w, w.h);
            w.x = 4;
            w.y = TOPBAR_H as i32 + 2;
            w.w = fb_w - 8;
            w.h = fb_h - (TOPBAR_H as i32 + DOCK_H as i32 + 4);
            w.maximized = true;
        }
        self.dirty = true;
    }

    fn push_term(&mut self, line: String) {
        self.term_lines.push(line);
        if self.term_lines.len() > 64 {
            self.term_lines.remove(0);
        }
    }

    fn exec_term_cmd(&mut self, raw_cmd: &str) {
        let line = raw_cmd.trim();
        self.push_term(format!("arns> {}", line));
        if line.is_empty() {
            return;
        }
        let (cmd, arg) = match line.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (line, ""),
        };

        match cmd {
            "help" => {
                self.push_term(String::from(
                    "Commands: ls, df, cat <f>, view <f>, edit <f>, run <f>, exif <f>",
                ));
                self.push_term(String::from(
                    "          net, date, uptime, mem, calc <expr>, clear, exit",
                ));
            }
            "clear" => {
                self.term_lines.clear();
            }
            "exit" | "quit" => {
                self.pending_launch = Some(PendingLaunch::App("shell"));
            }
            "ls" => {
                let files = ramfs::list();
                let mut row = String::new();
                for (name, size) in files {
                    let entry = format!("{} ({}K)  ", name, (size + 1023) / 1024);
                    if row.len() + entry.len() > 56 {
                        self.push_term(row);
                        row = entry;
                    } else {
                        row.push_str(&entry);
                    }
                }
                if !row.is_empty() {
                    self.push_term(row);
                }
            }
            "df" => {
                let (used, total, count) = ramfs::disk_usage();
                let (hu, _, ht) = allocator::stats();
                self.push_term(format!(
                    "ArnsFS ({}): {} / {} KiB ({} files)",
                    ramfs::backend_name(),
                    used / 1024,
                    total / 1024,
                    count
                ));
                self.push_term(format!("Kernel Heap: {} / {} KiB", hu / 1024, ht / 1024));
            }
            "mem" => {
                let (hu, hf, ht) = allocator::stats();
                self.push_term(format!(
                    "Heap: {} KiB used | {} KiB free | {} KiB total",
                    hu / 1024,
                    hf / 1024,
                    ht / 1024
                ));
            }
            "net" | "ifconfig" => {
                let (name, up, mac, ip, gw, dns) = net::summary();
                self.push_term(format!(
                    "NIC: {} ({}) MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                    name,
                    if up { "UP" } else { "DOWN" },
                    mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
                ));
                self.push_term(format!(
                    "IP: {}.{}.{}.{} | GW: {}.{}.{}.{} | DNS: {}.{}.{}.{}",
                    ip[0], ip[1], ip[2], ip[3], gw[0], gw[1], gw[2], gw[3], dns[0], dns[1], dns[2], dns[3]
                ));
            }
            "date" | "time" => {
                let dt = rtc::read_datetime();
                self.push_term(format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                    dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
                ));
            }
            "uptime" => {
                let t = interrupts::ticks();
                self.push_term(format!("Uptime: {}s ({} ticks)", t / interrupts::TIMER_HZ, t));
            }
            "cat" => {
                if arg.is_empty() {
                    self.push_term(String::from("Usage: cat <file>"));
                } else if let Some(data) = ramfs::read(arg) {
                    if let Ok(s) = core::str::from_utf8(&data) {
                        for l in s.lines().take(10) {
                            self.push_term(l.to_string());
                        }
                    } else {
                        self.push_term(format!("<binary file: {} bytes>", data.len()));
                    }
                } else {
                    self.push_term(format!("File not found: '{}'", arg));
                }
            }
            "view" => {
                if arg.is_empty() {
                    self.push_term(String::from("Usage: view <image>"));
                } else if is_image_name(arg) && ramfs::read(arg).is_some() {
                    self.load_preview(arg);
                    self.windows[2].open = true;
                    self.windows[2].minimized = false;
                    self.bring_to_front(2);
                    self.push_term(format!("Opened '{}' in Photo Preview window.", arg));
                } else {
                    self.pending_launch = Some(PendingLaunch::ViewFile(arg.to_string()));
                }
            }
            "edit" => {
                let f = if arg.is_empty() { "readme.txt" } else { arg };
                self.pending_launch = Some(PendingLaunch::EditFile(f.to_string()));
            }
            "run" => {
                if arg.is_empty() {
                    self.push_term(String::from("Usage: run <file.as>"));
                } else {
                    self.pending_launch = Some(PendingLaunch::RunScript(arg.to_string()));
                }
            }
            "calc" => {
                if let Some(val) = crate::grapher::eval_const(arg) {
                    let int_p = val >> 16;
                    let frac = ((val.unsigned_abs() & 0xFFFF) * 100) >> 16;
                    self.push_term(format!("= {}.{:02}", int_p, frac));
                } else {
                    self.push_term(String::from("Invalid math expression."));
                }
            }
            "rm" => {
                if ramfs::remove(arg) {
                    self.push_term(format!("Removed '{}'.", arg));
                } else {
                    self.push_term(format!("File not found: '{}'", arg));
                }
            }
            "browse" | "web" => self.pending_launch = Some(PendingLaunch::App("browse")),
            "paint" => self.pending_launch = Some(PendingLaunch::App("paint")),
            "mandel" => self.pending_launch = Some(PendingLaunch::App("mandel")),
            "breakout" => self.pending_launch = Some(PendingLaunch::App("breakout")),
            "sand" => self.pending_launch = Some(PendingLaunch::App("sand")),
            "raycast" => self.pending_launch = Some(PendingLaunch::App("raycast")),
            "fire" => self.pending_launch = Some(PendingLaunch::App("fire")),
            "matrix" => self.pending_launch = Some(PendingLaunch::App("matrix")),
            "snake" => self.pending_launch = Some(PendingLaunch::App("snake")),
            "piano" => self.pending_launch = Some(PendingLaunch::App("piano")),
            _ => {
                self.push_term(format!("Unknown desktop command '{}' (try 'help')", cmd));
            }
        }
    }

    fn open_file_in_wm(&mut self, fname: &str) {
        self.selected_file = fname.to_string();
        if is_image_name(fname) {
            self.load_preview(fname);
            self.windows[2].open = true;
            self.windows[2].minimized = false;
            self.bring_to_front(2);
        } else {
            self.notes_file = fname.to_string();
            self.notes_scroll = 0;
            self.windows[5].open = true;
            self.windows[5].minimized = false;
            self.bring_to_front(5);
        }
        self.dirty = true;
    }

    fn handle_mouse(&mut self, mx: i32, my: i32, left: bool, fb_w: i32, fb_h: i32) {
        let just_pressed = left && !self.prev_left;
        self.prev_left = left;

        if !left {
            self.dragging = None;
            self.resizing = None;
            return;
        }

        if let Some((idx, ox, oy)) = self.dragging {
            let w = &mut self.windows[idx];
            if !w.maximized {
                w.x = (mx - ox).clamp(0, (fb_w - w.w).max(0));
                w.y = (my - oy).clamp(
                    TOPBAR_H as i32,
                    (fb_h - DOCK_H as i32 - TITLE_H as i32).max(TOPBAR_H as i32),
                );
                self.dirty = true;
            }
            return;
        }

        if let Some((idx, sx, sy, sw, sh)) = self.resizing {
            let w = &mut self.windows[idx];
            if !w.maximized {
                w.w = (sw + (mx - sx)).clamp(w.min_w, fb_w - w.x);
                w.h = (sh + (my - sy)).clamp(w.min_h, fb_h - DOCK_H as i32 - w.y);
                self.dirty = true;
            }
            return;
        }

        if !just_pressed {
            return;
        }

        // 1. Bottom Dock / Taskbar click
        if my >= fb_h - DOCK_H as i32 {
            // Left "Shell" exit button
            if mx >= 8 && mx < 76 {
                self.pending_launch = Some(PendingLaunch::App("shell"));
                return;
            }
            // 6 window dock tabs starting at x = 88, each 112px wide
            for i in 0..NUM_WINS {
                let bx = 88 + (i as i32) * 114;
                if mx >= bx && mx < bx + 108 {
                    let focused = self.order[NUM_WINS - 1];
                    if self.windows[i].open && !self.windows[i].minimized && focused == i {
                        self.windows[i].minimized = true;
                    } else {
                        self.windows[i].open = true;
                        self.windows[i].minimized = false;
                        self.bring_to_front(i);
                    }
                    self.dirty = true;
                    return;
                }
            }
            return;
        }

        // 2. Check windows front-to-back
        let order_copy = self.order;
        for &idx in order_copy.iter().rev() {
            let win = self.windows[idx];
            if !win.open || win.minimized {
                continue;
            }
            if mx >= win.x && mx < win.x + win.w && my >= win.y && my < win.y + win.h {
                self.bring_to_front(idx);
                self.dirty = true;

                // Bottom-right resize grip (14x14)
                if mx >= win.x + win.w - 14 && my >= win.y + win.h - 14 {
                    self.resizing = Some((idx, mx, my, win.w, win.h));
                    return;
                }

                // Titlebar buttons: [_] minimize, [+] maximize, [X] close
                if my < win.y + TITLE_H as i32 {
                    if mx >= win.x + win.w - 20 {
                        self.windows[idx].open = false;
                        return;
                    }
                    if mx >= win.x + win.w - 40 && mx < win.x + win.w - 22 {
                        self.toggle_maximize(idx, fb_w, fb_h);
                        return;
                    }
                    if mx >= win.x + win.w - 60 && mx < win.x + win.w - 42 {
                        self.windows[idx].minimized = true;
                        return;
                    }
                    self.dragging = Some((idx, mx - win.x, my - win.y));
                    return;
                }

                // Window client area clicks
                let rel_x = mx - win.x;
                let rel_y = my - (win.y + TITLE_H as i32);

                match win.kind {
                    WinKind::Launcher => {
                        let apps: [(&str, &str); 11] = [
                            ("ArnsWeb Browser", "browse"),
                            ("ArnsPaint HD", "paint"),
                            ("Mandelbrot 256b", "mandel"),
                            ("Breakout HD", "breakout"),
                            ("Falling Sand", "sand"),
                            ("3D Raycaster", "raycast"),
                            ("DOOM Fire", "fire"),
                            ("Matrix Rain", "matrix"),
                            ("Snake Game", "snake"),
                            ("Raster GDI", "raster"),
                            ("Exit to Shell", "shell"),
                        ];
                        let ry = rel_y - 8;
                        if rel_x >= 12 && rel_x < win.w - 12 && ry >= 0 {
                            let slot = (ry / 27) as usize;
                            if slot < apps.len() && (ry % 27) < 22 {
                                self.pending_launch = Some(PendingLaunch::App(apps[slot].1));
                            }
                        }
                    }
                    WinKind::Files => {
                        let files = ramfs::list();
                        // Scroll buttons [Up] [Down] [Open] [Edit] in top toolbar (rel_y 6..26)
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 50 {
                                self.file_scroll = self.file_scroll.saturating_sub(1);
                            } else if rel_x >= 56 && rel_x < 104 {
                                if self.file_scroll + 1 < files.len() {
                                    self.file_scroll += 1;
                                }
                            } else if rel_x >= 112 && rel_x < 180 {
                                let sel = self.selected_file.clone();
                                self.open_file_in_wm(&sel);
                            } else if rel_x >= 186 && rel_x < 252 {
                                self.pending_launch =
                                    Some(PendingLaunch::EditFile(self.selected_file.clone()));
                            }
                            return;
                        }
                        // File list rows starting at rel_y = 34, 20px each
                        if rel_y >= 34 {
                            let row = ((rel_y - 34) / 20) as usize;
                            let f_idx = self.file_scroll + row;
                            if f_idx < files.len() {
                                let fname = files[f_idx].0.clone();
                                self.open_file_in_wm(&fname);
                            }
                        }
                    }
                    WinKind::Preview => {
                        // Top toolbar inside Preview: [< Prev] [Next >] [Fullscreen]
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 74 {
                                self.cycle_preview(-1);
                            } else if rel_x >= 80 && rel_x < 144 {
                                self.cycle_preview(1);
                            } else if rel_x >= 152 && rel_x < 256 && !self.preview_file.is_empty() {
                                self.pending_launch =
                                    Some(PendingLaunch::ViewFile(self.preview_file.clone()));
                            }
                        }
                    }
                    WinKind::Notes => {
                        // Top toolbar: [Up] [Down] [Edit] [Run .as]
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 50 {
                                self.notes_scroll = self.notes_scroll.saturating_sub(2);
                            } else if rel_x >= 56 && rel_x < 104 {
                                self.notes_scroll += 2;
                            } else if rel_x >= 112 && rel_x < 180 {
                                self.pending_launch =
                                    Some(PendingLaunch::EditFile(self.notes_file.clone()));
                            } else if rel_x >= 186
                                && rel_x < 268
                                && self.notes_file.ends_with(".as")
                            {
                                self.pending_launch =
                                    Some(PendingLaunch::RunScript(self.notes_file.clone()));
                            }
                        }
                    }
                    WinKind::SysMon | WinKind::Terminal => {}
                }
                return;
            }
        }
    }

    fn render(&self, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
        // Desktop background with subtle vertical gradient
        for y in TOPBAR_H..fb_h.saturating_sub(DOCK_H) {
            let t = (y - TOPBAR_H) * 20 / fb_h.max(1);
            f.fill_rect(0, y, fb_w, 1, (12 + t / 2) as u8, (18 + t) as u8, (32 + t * 2) as u8);
        }

        // Subtle cyber grid dots
        for gy in (TOPBAR_H + 24..fb_h.saturating_sub(DOCK_H)).step_by(32) {
            for gx in (24..fb_w).step_by(32) {
                f.put_pixel(gx, gy, 38, 56, 86);
            }
        }

        // Top status bar
        f.fill_rect(0, 0, fb_w, TOPBAR_H, 18, 25, 42);
        f.fill_rect(0, TOPBAR_H - 1, fb_w, 1, 56, 189, 248);
        f.draw_str_8x8(10, 8, "ArnsWM 2.0", 85, 255, 255, 1);

        let (_, net_up, _, ip, _, _) = net::summary();
        let net_badge = if net_up {
            format!("| NET: {}.{}.{}.{} | DSK: {}", ip[0], ip[1], ip[2], ip[3], ramfs::backend_name())
        } else {
            format!("| NET: DOWN | DSK: {}", ramfs::backend_name())
        };
        f.draw_str_8x8(100, 8, &net_badge, 150, 185, 220, 1);

        let dt = rtc::read_datetime();
        let (used, _, total) = allocator::stats();
        let (d_used, d_total, _) = ramfs::disk_usage();
        let right_info = format!(
            "RAM: {}/{}M | FS: {}/{}K | {:02}:{:02}:{:02} UTC",
            used / (1024 * 1024),
            total / (1024 * 1024),
            d_used / 1024,
            d_total / 1024,
            dt.hour,
            dt.minute,
            dt.second
        );
        let rx = fb_w.saturating_sub(right_info.len() * 8 + 10);
        f.draw_str_8x8(rx, 8, &right_info, 225, 240, 255, 1);

        // Draw open windows back-to-front
        let focused = self.order[NUM_WINS - 1];
        for &idx in &self.order {
            let win = self.windows[idx];
            if !win.open || win.minimized {
                continue;
            }
            let x = win.x.max(0) as usize;
            let y = win.y.max(0) as usize;
            let w = (win.w as usize).min(fb_w.saturating_sub(x));
            let h = (win.h as usize).min(fb_h.saturating_sub(y));
            if w < 40 || h < 30 {
                continue;
            }
            let is_focus = idx == focused;

            // Drop shadow
            f.fill_rect(x + 5, y + 5, w, h, 6, 9, 16);
            // Window body
            f.fill_rect(x, y, w, h, 22, 30, 46);
            // Titlebar
            if is_focus {
                f.fill_rect(x, y, w, TITLE_H, 26, 92, 148);
            } else {
                f.fill_rect(x, y, w, TITLE_H, 36, 46, 66);
            }
            // Border
            let (br, bg, bb) = if is_focus {
                (85, 220, 255)
            } else {
                (64, 80, 108)
            };
            f.draw_rect_outline(x, y, w, h, br, bg, bb);

            // Title text & [_] [+] [X] buttons
            f.draw_str_8x8(x + 8, y + 7, win.title, 255, 255, 255, 1);
            // Minimize [_]
            f.fill_rect(x + w - 58, y + 3, 16, 16, 55, 75, 105);
            f.draw_str_8x8(x + w - 54, y + 7, "_", 235, 245, 255, 1);
            // Maximize [+]
            f.fill_rect(x + w - 39, y + 3, 16, 16, 55, 95, 130);
            f.draw_str_8x8(x + w - 35, y + 7, "+", 235, 245, 255, 1);
            // Close [X]
            f.fill_rect(x + w - 20, y + 3, 16, 16, 190, 52, 62);
            f.draw_str_8x8(x + w - 16, y + 7, "X", 255, 255, 255, 1);

            // Resize grip in bottom-right corner
            for d in 0..3 {
                f.put_pixel(x + w - 4 - d * 3, y + h - 4, 130, 160, 200);
                f.put_pixel(x + w - 4, y + h - 4 - d * 3, 130, 160, 200);
            }

            let cx = x + 10;
            let cy = y + TITLE_H + 8;

            match win.kind {
                WinKind::Launcher => {
                    let labels = [
                        "ArnsWeb Browser",
                        "ArnsPaint HD",
                        "Mandelbrot 256b",
                        "Breakout HD",
                        "Falling Sand",
                        "3D Raycaster",
                        "DOOM Fire",
                        "Matrix Rain",
                        "Snake Game",
                        "Raster GDI",
                        "Exit to Shell",
                    ];
                    for (i, label) in labels.iter().enumerate() {
                        let by = cy + i * 27;
                        if by + 22 > y + h - 4 {
                            break;
                        }
                        let hovered = mx >= (x as i32 + 12)
                            && mx < (x as i32 + w as i32 - 12)
                            && my >= by as i32
                            && my < (by + 22) as i32;
                        let (r, g, b) = if hovered {
                            (46, 125, 185)
                        } else if i == 10 {
                            (70, 36, 48)
                        } else {
                            (34, 48, 72)
                        };
                        f.fill_rect(x + 12, by, w - 24, 22, r, g, b);
                        f.draw_rect_outline(x + 12, by, w - 24, 22, 80, 130, 180);
                        f.draw_str_8x8(x + 22, by + 7, label, 235, 245, 255, 1);
                    }
                }
                WinKind::Files => {
                    // Toolbar: [Up] [Down] [Open] [Edit]
                    let btns = [
                        (10usize, 40usize, "Up"),
                        (56, 48, "Down"),
                        (112, 66, "Open"),
                        (186, 64, "Edit"),
                    ];
                    for (bx, bw, lbl) in btns {
                        if bx + bw < w {
                            f.fill_rect(x + bx, y + TITLE_H + 6, bw, 20, 38, 62, 94);
                            f.draw_rect_outline(x + bx, y + TITLE_H + 6, bw, 20, 80, 130, 185);
                            f.draw_str_8x8(x + bx + 8, y + TITLE_H + 12, lbl, 235, 245, 255, 1);
                        }
                    }

                    let files = ramfs::list();
                    let list_y = y + TITLE_H + 34;
                    let max_rows = (h.saturating_sub(TITLE_H + 42)) / 20;
                    for row in 0..max_rows {
                        let f_idx = self.file_scroll + row;
                        if f_idx >= files.len() {
                            break;
                        }
                        let (ref fname, fsize) = files[f_idx];
                        let ry = list_y + row * 20;
                        let is_sel = fname == &self.selected_file;
                        if is_sel {
                            f.fill_rect(x + 8, ry, w - 16, 18, 42, 95, 145);
                        } else if row % 2 == 1 {
                            f.fill_rect(x + 8, ry, w - 16, 18, 26, 36, 54);
                        }
                        let tag = if is_image_name(fname) {
                            "[IMG]"
                        } else if fname.ends_with(".as") {
                            "[AS ]"
                        } else if fname.ends_with(".az") {
                            "[ZIP]"
                        } else {
                            "[TXT]"
                        };
                        let (tr, tg, tb) = if is_image_name(fname) {
                            (255, 190, 90)
                        } else if fname.ends_with(".as") {
                            (100, 255, 180)
                        } else {
                            (150, 200, 255)
                        };
                        f.draw_str_8x8(x + 12, ry + 5, tag, tr, tg, tb, 1);
                        let line = format!("{:<16} {:>7} B", fname, fsize);
                        let max_c = (w.saturating_sub(72)) / 8;
                        let clipped = if line.len() > max_c { &line[..max_c] } else { &line };
                        f.draw_str_8x8(x + 58, ry + 5, clipped, 235, 242, 250, 1);
                    }
                }
                WinKind::Preview => {
                    // Toolbar: [< Prev] [Next >] [Fullscreen]
                    let btns = [
                        (10usize, 62usize, "< Prev"),
                        (80, 62, "Next >"),
                        (152, 100, "Fullscreen"),
                    ];
                    for (bx, bw, lbl) in btns {
                        if bx + bw < w {
                            f.fill_rect(x + bx, y + TITLE_H + 6, bw, 20, 38, 62, 94);
                            f.draw_rect_outline(x + bx, y + TITLE_H + 6, bw, 20, 80, 130, 185);
                            f.draw_str_8x8(x + bx + 8, y + TITLE_H + 12, lbl, 235, 245, 255, 1);
                        }
                    }

                    let img_top = y + TITLE_H + 32;
                    let avail_w = w.saturating_sub(16);
                    let avail_h = h.saturating_sub(TITLE_H + 54);
                    if let Some(img) = self.cached_img.as_ref() {
                        let info = format!(
                            "{} [{} {}x{}]",
                            img.name, img.format, img.orig_w, img.orig_h
                        );
                        f.draw_str_8x8(cx, y + h - 16, &info, 175, 210, 245, 1);

                        if avail_w > 16 && avail_h > 16 && img.width > 0 && img.height > 0 {
                            let (dw, dh) = if img.width * avail_h >= img.height * avail_w {
                                (
                                    avail_w,
                                    (img.height * avail_w / img.width).max(1).min(avail_h),
                                )
                            } else {
                                (
                                    (img.width * avail_h / img.height).max(1).min(avail_w),
                                    avail_h,
                                )
                            };
                            let ox = x + 8 + (avail_w - dw) / 2;
                            let oy = img_top + (avail_h - dh) / 2;
                            for dy in 0..dh {
                                let sy = (dy * img.height) / dh;
                                let row_off = sy * img.width * 3;
                                for dx in 0..dw {
                                    let sx = (dx * img.width) / dw;
                                    let p = row_off + sx * 3;
                                    f.put_pixel(
                                        ox + dx,
                                        oy + dy,
                                        img.rgb[p],
                                        img.rgb[p + 1],
                                        img.rgb[p + 2],
                                    );
                                }
                            }
                            f.draw_rect_outline(ox, oy, dw, dh, 70, 95, 130);
                        }
                    } else {
                        f.draw_str_8x8(cx, img_top + 20, "Click any image in ArnsFiles", 160, 175, 200, 1);
                    }
                }
                WinKind::Terminal => {
                    f.fill_rect(x + 6, y + TITLE_H + 6, w - 12, h - TITLE_H - 12, 12, 16, 24);
                    f.draw_rect_outline(x + 6, y + TITLE_H + 6, w - 12, h - TITLE_H - 12, 50, 70, 95);
                    let inner_h = h.saturating_sub(TITLE_H + 24);
                    let max_lines = (inner_h / 14).saturating_sub(1).max(1);
                    let max_chars = (w.saturating_sub(24)) / 8;
                    let start = self.term_lines.len().saturating_sub(max_lines);
                    for (i, line) in self.term_lines[start..].iter().enumerate() {
                        let clipped = if line.len() > max_chars {
                            &line[..max_chars]
                        } else {
                            line
                        };
                        let (r, g, b) = if clipped.starts_with("arns>") {
                            (100, 255, 180)
                        } else {
                            (220, 232, 245)
                        };
                        f.draw_str_8x8(x + 12, y + TITLE_H + 12 + i * 14, clipped, r, g, b, 1);
                    }
                    let prompt_y = y + TITLE_H + 12 + (self.term_lines.len() - start) * 14;
                    if prompt_y + 12 < y + h - 6 {
                        let input_line = format!("arns> {}_", self.term_input);
                        let clipped = if input_line.len() > max_chars {
                            &input_line[input_line.len() - max_chars..]
                        } else {
                            &input_line
                        };
                        f.draw_str_8x8(x + 12, prompt_y, clipped, 85, 255, 255, 1);
                    }
                }
                WinKind::SysMon => {
                    let ticks = interrupts::ticks();
                    let secs = ticks / interrupts::TIMER_HZ;
                    let (used, _, total) = allocator::stats();
                    let (d_used, d_total, d_files) = ramfs::disk_usage();
                    let (nic, up, _, ip, gw, dns) = net::summary();

                    let l1 = format!("Video : {}x{} 32bpp | Uptime: {}s", fb_w, fb_h, secs);
                    let l2 = format!("Heap  : {} / {} KiB", used / 1024, total / 1024);
                    let l3 = format!(
                        "ArnsFS: {} / {} KiB ({}f, {})",
                        d_used / 1024,
                        d_total / 1024,
                        d_files,
                        ramfs::backend_name()
                    );
                    let l4 = format!("NIC   : {} ({})", nic, if up { "UP" } else { "DOWN" });
                    let l5 = format!(
                        "IPv4  : {}.{}.{}.{} | GW: {}.{}.{}.{}",
                        ip[0], ip[1], ip[2], ip[3], gw[0], gw[1], gw[2], gw[3]
                    );
                    let l6 = format!("DNS   : {}.{}.{}.{}", dns[0], dns[1], dns[2], dns[3]);

                    let max_c = (w.saturating_sub(20)) / 8;
                    for (i, line) in [l1, l2, l3, l4, l5, l6].iter().enumerate() {
                        if cy + i * 16 + 14 > y + h {
                            break;
                        }
                        let c = if line.len() > max_c { &line[..max_c] } else { line };
                        f.draw_str_8x8(cx, cy + i * 16, c, 215, 232, 248, 1);
                    }

                    // Heap & Disk bars
                    let bar_w = w.saturating_sub(20);
                    if cy + 126 < y + h && bar_w > 20 {
                        let h_fill = (used * bar_w) / total.max(1);
                        f.fill_rect(cx, cy + 102, bar_w, 10, 14, 20, 32);
                        f.fill_rect(cx, cy + 102, h_fill.max(2), 10, 56, 189, 248);
                        f.draw_rect_outline(cx, cy + 102, bar_w, 10, 75, 105, 145);

                        let d_fill = (d_used * bar_w) / d_total.max(1);
                        f.fill_rect(cx, cy + 118, bar_w, 10, 14, 20, 32);
                        f.fill_rect(cx, cy + 118, d_fill.max(2), 10, 90, 235, 150);
                        f.draw_rect_outline(cx, cy + 118, bar_w, 10, 75, 105, 145);
                    }
                }
                WinKind::Notes => {
                    // Toolbar: [Up] [Down] [Edit] [Run .as]
                    f.fill_rect(x + 10, y + TITLE_H + 6, 40, 20, 38, 62, 94);
                    f.draw_rect_outline(x + 10, y + TITLE_H + 6, 40, 20, 80, 130, 185);
                    f.draw_str_8x8(x + 18, y + TITLE_H + 12, "Up", 235, 245, 255, 1);

                    f.fill_rect(x + 56, y + TITLE_H + 6, 48, 20, 38, 62, 94);
                    f.draw_rect_outline(x + 56, y + TITLE_H + 6, 48, 20, 80, 130, 185);
                    f.draw_str_8x8(x + 64, y + TITLE_H + 12, "Down", 235, 245, 255, 1);

                    f.fill_rect(x + 112, y + TITLE_H + 6, 64, 20, 38, 62, 94);
                    f.draw_rect_outline(x + 112, y + TITLE_H + 6, 64, 20, 80, 130, 185);
                    f.draw_str_8x8(x + 124, y + TITLE_H + 12, "Edit", 235, 245, 255, 1);

                    if self.notes_file.ends_with(".as") {
                        f.fill_rect(x + 186, y + TITLE_H + 6, 78, 20, 36, 115, 78);
                        f.draw_rect_outline(x + 186, y + TITLE_H + 6, 78, 20, 90, 220, 150);
                        f.draw_str_8x8(x + 196, y + TITLE_H + 12, "Run .as", 255, 255, 255, 1);
                    }

                    f.draw_str_8x8(x + 276, y + TITLE_H + 12, &self.notes_file, 255, 220, 110, 1);

                    let text_y = y + TITLE_H + 34;
                    let max_rows = (h.saturating_sub(TITLE_H + 42)) / 15;
                    let max_chars = (w.saturating_sub(20)) / 8;
                    if let Some(data) = ramfs::read(&self.notes_file) {
                        let text = core::str::from_utf8(&data).unwrap_or("<binary file>");
                        let lines: Vec<&str> = text.lines().collect();
                        for (i, line) in lines
                            .iter()
                            .skip(self.notes_scroll)
                            .take(max_rows)
                            .enumerate()
                        {
                            let clipped = if line.len() > max_chars {
                                &line[..max_chars]
                            } else {
                                line
                            };
                            f.draw_str_8x8(cx, text_y + i * 15, clipped, 225, 235, 245, 1);
                        }
                    } else {
                        f.draw_str_8x8(cx, text_y, "(file not found)", 160, 160, 180, 1);
                    }
                }
            }
        }

        // Bottom Dock / Taskbar
        let dock_y = fb_h.saturating_sub(DOCK_H);
        f.fill_rect(0, dock_y, fb_w, DOCK_H, 16, 22, 36);
        f.fill_rect(0, dock_y, fb_w, 1, 56, 140, 200);

        // Shell exit button
        f.fill_rect(8, dock_y + 5, 68, 22, 95, 36, 48);
        f.draw_rect_outline(8, dock_y + 5, 68, 22, 185, 80, 95);
        f.draw_str_8x8(22, dock_y + 12, "Shell", 255, 235, 240, 1);

        // Window tabs in dock
        for i in 0..NUM_WINS {
            let bx = 88 + i * 114;
            if bx + 108 > fb_w {
                break;
            }
            let win = self.windows[i];
            let is_focus = win.open && !win.minimized && focused == i;
            let (r, g, b) = if is_focus {
                (36, 105, 165)
            } else if win.open && !win.minimized {
                (30, 46, 70)
            } else {
                (22, 30, 46)
            };
            f.fill_rect(bx, dock_y + 5, 108, 22, r, g, b);
            f.draw_rect_outline(bx, dock_y + 5, 108, 22, 70, 110, 155);
            f.draw_str_8x8(bx + 12, dock_y + 12, win.dock_label, 235, 245, 255, 1);
            if win.open {
                let bar_c = if is_focus { (85, 245, 255) } else { (110, 150, 190) };
                f.fill_rect(bx + 20, dock_y + 25, 68, 2, bar_c.0, bar_c.1, bar_c.2);
            }
        }
    }
}

fn draw_cursor(f: &mut Framebuffer, cx: usize, cy: usize) {
    for dy in 0..CURSOR_H {
        let span = (CURSOR_H - dy).min(dy + 1);
        for dx in 0..span {
            let is_edge = dx == 0 || dx + 1 == span || dy == CURSOR_H - 1;
            if is_edge {
                f.put_pixel(cx + dx, cy + dy, 0, 0, 0);
            } else {
                f.put_pixel(cx + dx, cy + dy, 255, 255, 255);
            }
        }
    }
}

const EMPTY_WIN: Window = Window {
    kind: WinKind::Launcher,
    title: "",
    dock_label: "",
    x: 0,
    y: 0,
    w: 0,
    h: 0,
    min_w: 0,
    min_h: 0,
    open: false,
    minimized: false,
    maximized: false,
    saved_rect: (0, 0, 0, 0),
};

static STATE: Mutex<WmState> = Mutex::new(WmState {
    initialized: false,
    windows: [EMPTY_WIN; NUM_WINS],
    order: [0, 1, 2, 3, 4, 5],
    dragging: None,
    resizing: None,
    prev_left: false,
    prev_mx: -1,
    prev_my: -1,
    last_sec: u64::MAX,
    dirty: true,
    pending_launch: None,
    frame: 0,
    file_scroll: 0,
    selected_file: String::new(),
    notes_file: String::new(),
    notes_scroll: 0,
    preview_file: String::new(),
    cached_img: None,
    term_lines: Vec::new(),
    term_input: String::new(),
    cursor_saved: [0u8; CURSOR_W * CURSOR_H * 4],
    cursor_x: 0,
    cursor_y: 0,
    cursor_drawn: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn take_return_to_wm() -> bool {
    RETURN_TO_WM.swap(false, Ordering::Relaxed)
}

pub fn resume() {
    let mut s = STATE.lock();
    if !s.initialized {
        s.reset();
    } else {
        s.dirty = true;
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn start() {
    RETURN_TO_WM.store(false, Ordering::Relaxed);
    STATE.lock().reset();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    let (raw_x, raw_y, buttons) = mouse::state();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;

    let launch = {
        let mut s = STATE.lock();
        s.frame = s.frame.wrapping_add(1);
        let cur_sec = interrupts::ticks() / interrupts::TIMER_HZ;
        let mouse_moved = mx != s.prev_mx || my != s.prev_my;
        if cur_sec != s.last_sec {
            s.last_sec = cur_sec;
            s.dirty = true;
        }
        s.handle_mouse(mx, my, left, fb_w as i32, fb_h as i32);
        let l = s.pending_launch.take();
        if l.is_none() {
            let cx = mx.max(0) as usize;
            let cy = my.max(0) as usize;
            if s.dirty {
                s.dirty = false;
                s.prev_mx = mx;
                s.prev_my = my;
                fb::with_fb(|f| {
                    s.render(f, fb_w, fb_h, mx, my);
                    f.save_rect_bytes(cx, cy, CURSOR_W, CURSOR_H, &mut s.cursor_saved);
                    draw_cursor(f, cx, cy);
                    s.cursor_x = cx;
                    s.cursor_y = cy;
                    s.cursor_drawn = true;
                });
            } else if mouse_moved {
                s.prev_mx = mx;
                s.prev_my = my;
                fb::with_fb_no_present(|f| {
                    if s.cursor_drawn {
                        let ox = s.cursor_x;
                        let oy = s.cursor_y;
                        f.restore_rect_bytes(ox, oy, CURSOR_W, CURSOR_H, &s.cursor_saved);
                        f.present_rect(ox, oy, CURSOR_W, CURSOR_H);
                    }
                    f.save_rect_bytes(cx, cy, CURSOR_W, CURSOR_H, &mut s.cursor_saved);
                    draw_cursor(f, cx, cy);
                    f.present_rect(cx, cy, CURSOR_W, CURSOR_H);
                    s.cursor_x = cx;
                    s.cursor_y = cy;
                    s.cursor_drawn = true;
                });
            }
        }
        l
    };

    if let Some(target) = launch {
        ACTIVE.store(false, Ordering::Relaxed);
        match target {
            PendingLaunch::App("shell") => {
                RETURN_TO_WM.store(false, Ordering::Relaxed);
            }
            PendingLaunch::App(app) => {
                RETURN_TO_WM.store(true, Ordering::Relaxed);
                match app {
                    "browse" => crate::browser::start("arns://home"),
                    "paint" => crate::paint::start(""),
                    "mandel" => crate::mandel::start(),
                    "breakout" => crate::breakout::start(),
                    "sand" => crate::sand::start(),
                    "raycast" => crate::raycast::start(),
                    "fire" => crate::fire::start(),
                    "matrix" => crate::matrix::start(),
                    "snake" => crate::snake::start(),
                    "raster" => crate::raster::start(),
                    "piano" => crate::piano::start(),
                    _ => {
                        RETURN_TO_WM.store(false, Ordering::Relaxed);
                    }
                }
            }
            PendingLaunch::EditFile(f) => {
                RETURN_TO_WM.store(true, Ordering::Relaxed);
                crate::editor::start(&f);
            }
            PendingLaunch::ViewFile(f) => {
                RETURN_TO_WM.store(true, Ordering::Relaxed);
                crate::viewer::start(&f);
            }
            PendingLaunch::RunScript(f) => {
                RETURN_TO_WM.store(true, Ordering::Relaxed);
                crate::vga_buffer::clear_screen();
                crate::script::run_file(&f);
                if !crate::viewer::is_active() {
                    crate::println!("\n--- Press any key to return to ArnsWM 2.0 ---");
                    crate::interrupts::wait_any_key();
                    resume();
                }
            }
        }
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    let focused = s.order[NUM_WINS - 1];
    let term_focused =
        s.windows[focused].kind == WinKind::Terminal && s.windows[focused].open && !s.windows[focused].minimized;

    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) => {
            RETURN_TO_WM.store(false, Ordering::Relaxed);
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('\t') => {
            let back = s.order[0];
            s.bring_to_front(back);
            s.dirty = true;
        }
        DecodedKey::Unicode('\n') if term_focused => {
            let cmd = s.term_input.clone();
            s.term_input.clear();
            s.exec_term_cmd(&cmd);
            s.dirty = true;
        }
        DecodedKey::Unicode('\x08') if term_focused => {
            s.term_input.pop();
            s.dirty = true;
        }
        DecodedKey::Unicode(c) if term_focused && c.is_ascii() && !c.is_ascii_control() => {
            if s.term_input.len() < 64 {
                s.term_input.push(c);
                s.dirty = true;
            }
        }
        DecodedKey::Unicode(c @ '1'..='6') if !term_focused => {
            let idx = (c as usize) - ('1' as usize);
            s.windows[idx].open = true;
            s.windows[idx].minimized = false;
            s.bring_to_front(idx);
            s.dirty = true;
        }
        DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') if !term_focused => {
            RETURN_TO_WM.store(false, Ordering::Relaxed);
            ACTIVE.store(false, Ordering::Relaxed);
        }
        _ => {}
    }
}
