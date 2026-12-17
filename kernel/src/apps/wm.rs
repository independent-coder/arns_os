use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{allocator, interrupts, mouse, net, ramfs, rtc};

const TOPBAR_H: usize = 26;
const DOCK_H: usize = 38;
const TITLE_H: usize = 24;
const NUM_WINS: usize = 9;
const CURSOR_W: usize = 14;
const CURSOR_H: usize = 16;

const LAUNCHER_APPS: [(&str, &str); 18] = [
    ("PathTrace 3D", "pathtrace"),
    ("BlackHole", "blackhole"),
    ("ArnsGalaxy", "galaxy"),
    ("Mandelbulb", "mandelbulb"),
    ("Fluid Sim", "fluid"),
    ("ArnsGB Emu", "gb"),
    ("ByteBeat 2.0", "bytebeat"),
    ("ArnsDither", "dither"),
    ("ArnsMiner", "miner"),
    ("ArnsHasher", "hasher"),
    ("ArnsWeb 2.0", "browse"),
    ("ArnsExplorer", "explorer"),
    ("ArnsPlayer", "player"),
    ("ArnsDirStat", "dirstat"),
    ("ArnsTop htop", "htop"),
    ("ArnsPaint HD", "paint"),
    ("Seigneurie", "seigneurie"),
    ("Exit Shell", "shell"),
];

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
    AudioStudio,
    ShaderLab,
    MiniWeb,
}

#[derive(Clone, Copy)]
struct Window {
    kind: WinKind,
    title: &'static str,
    dock_label: &'static str,
    workspace: u8,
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
    ShellCmd(String),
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
    wallpaper: u8,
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
    // ArnsWM 3.0: Workspaces, Switcher HUD & Live Embedded Windows
    workspace: u8,
    switcher_until_tick: u64,
    last_anim_tick: u64,
    // AudioStudio live ByteBeat synth
    audio_playing: bool,
    audio_preset: u8,
    audio_t: u32,
    // ShaderLab live 3D/effect canvas
    shader_mode: u8,
    shader_t: u32,
    // MiniWeb live HTTPS browser
    web_url: String,
    web_lines: Vec<String>,
    web_scroll: usize,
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
                title: "Apps & Studio",
                dock_label: "1:Apps",
                workspace: 0,
                x: 16,
                y: 38,
                w: 300,
                h: 310,
                min_w: 260,
                min_h: 220,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (16, 38, 300, 310),
            },
            Window {
                kind: WinKind::Files,
                title: "ArnsFiles (5 GiB)",
                dock_label: "2:Files",
                workspace: 0,
                x: 328,
                y: 38,
                w: 320,
                h: 270,
                min_w: 260,
                min_h: 180,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (328, 38, 320, 270),
            },
            Window {
                kind: WinKind::Preview,
                title: "Image Preview",
                dock_label: "3:Photo",
                workspace: 0,
                x: 660,
                y: 38,
                w: 340,
                h: 270,
                min_w: 220,
                min_h: 180,
                open: false,
                minimized: false,
                maximized: false,
                saved_rect: (660, 38, 340, 270),
            },
            Window {
                kind: WinKind::Terminal,
                title: "Desktop Terminal",
                dock_label: "4:Term",
                workspace: 0,
                x: 16,
                y: 360,
                w: 520,
                h: 240,
                min_w: 300,
                min_h: 140,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (16, 360, 520, 240),
            },
            Window {
                kind: WinKind::SysMon,
                title: "System & SMP",
                dock_label: "5:SMP",
                workspace: 0,
                x: 548,
                y: 360,
                w: 360,
                h: 240,
                min_w: 280,
                min_h: 190,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (548, 360, 360, 240),
            },
            Window {
                kind: WinKind::Notes,
                title: "Notes / Code Viewer",
                dock_label: "6:Notes",
                workspace: 2,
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
            Window {
                kind: WinKind::AudioStudio,
                title: "Audio Studio & Scope",
                dock_label: "7:Audio",
                workspace: 0,
                x: 660,
                y: 38,
                w: 350,
                h: 270,
                min_w: 260,
                min_h: 180,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (660, 38, 350, 270),
            },
            Window {
                kind: WinKind::ShaderLab,
                title: "Live Shader Canvas",
                dock_label: "8:FX",
                workspace: 1,
                x: 24,
                y: 42,
                w: 480,
                h: 340,
                min_w: 240,
                min_h: 180,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (24, 42, 480, 340),
            },
            Window {
                kind: WinKind::MiniWeb,
                title: "ArnsWeb Mini (TLS 1.3)",
                dock_label: "9:Web",
                workspace: 1,
                x: 520,
                y: 42,
                w: 480,
                h: 380,
                min_w: 300,
                min_h: 200,
                open: true,
                minimized: false,
                maximized: false,
                saved_rect: (520, 42, 480, 380),
            },
        ];
        self.order = [5, 2, 7, 8, 4, 1, 6, 0, 3];
        self.dragging = None;
        self.resizing = None;
        self.prev_left = false;
        self.prev_mx = -1;
        self.prev_my = -1;
        self.last_sec = u64::MAX;
        self.dirty = true;
        self.pending_launch = None;
        self.frame = 0;
        self.workspace = 0;
        self.switcher_until_tick = 0;
        self.last_anim_tick = 0;
        self.audio_playing = false;
        self.audio_preset = 0;
        self.audio_t = 0;
        self.shader_mode = 0;
        self.shader_t = 0;
        self.web_url = String::from("https://example.com");
        self.web_lines = alloc::vec![
            String::from("ArnsWeb Mini — Windowed TLS 1.3 Browser"),
            String::from("Click [example.com] or [ArnsOS] above to fetch live HTTPS!"),
            String::from("Or click [Full Web] for full CSS Flexbox/Grid + JS ES2023."),
        ];
        self.web_scroll = 0;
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
            .push(String::from("ArnsWM 3.0 Compositor — [Tile] auto-tiling, F1-F3 workspaces, Tab switcher"));
        self.term_input.clear();
        self.cursor_drawn = false;
        self.initialized = true;
    }

    fn auto_tile(&mut self, fb_w: i32, fb_h: i32) {
        let gap = 8i32;
        let top = TOPBAR_H as i32 + gap;
        let desk_w = (fb_w - gap * 2).max(320);
        let desk_h = (fb_h - TOPBAR_H as i32 - DOCK_H as i32 - gap * 2).max(200);

        let mut vis: Vec<usize> = Vec::new();
        for &idx in self.order.iter().rev() {
            let w = self.windows[idx];
            if w.open && !w.minimized && w.workspace == self.workspace {
                vis.push(idx);
            }
        }
        let n = vis.len();
        if n == 0 {
            return;
        }
        if n == 1 {
            let w = &mut self.windows[vis[0]];
            w.maximized = false;
            w.x = gap;
            w.y = top;
            w.w = desk_w;
            w.h = desk_h;
        } else if n <= 3 {
            // Hyprland Master-Stack layout
            let master_w = (desk_w * 52) / 100;
            let stack_w = desk_w - master_w - gap;
            let mw = &mut self.windows[vis[0]];
            mw.maximized = false;
            mw.x = gap;
            mw.y = top;
            mw.w = master_w;
            mw.h = desk_h;
            let sc = (n - 1) as i32;
            let sh = (desk_h - gap * (sc - 1)) / sc;
            for (si, &idx) in vis[1..].iter().enumerate() {
                let sw = &mut self.windows[idx];
                sw.maximized = false;
                sw.x = gap + master_w + gap;
                sw.y = top + (si as i32) * (sh + gap);
                sw.w = stack_w;
                sw.h = sh;
            }
        } else {
            // Clean 2-column grid for 4+ windows
            let cols = 2i32;
            let rows = ((n as i32) + 1) / 2;
            let cw = (desk_w - gap) / cols;
            let ch = (desk_h - gap * (rows - 1)) / rows;
            for (i, &idx) in vis.iter().enumerate() {
                let c = (i as i32) % 2;
                let r = (i as i32) / 2;
                let w = &mut self.windows[idx];
                w.maximized = false;
                w.x = gap + c * (cw + gap);
                w.y = top + r * (ch + gap);
                w.w = cw;
                w.h = ch;
            }
        }
        self.dirty = true;
    }

    fn fetch_mini_web(&mut self, url: &str) {
        self.web_url = url.to_string();
        self.web_scroll = 0;
        self.web_lines.clear();
        if let Some(body) = crate::http::fetch_body_quiet(url, None, None) {
            let html = String::from_utf8_lossy(&body);
            // Clean HTML tag stripper into wrapped lines
            let mut in_tag = false;
            let mut in_script = false;
            let mut cur = String::new();
            let mut tag_buf = String::new();
            for ch in html.chars() {
                if ch == '<' {
                    in_tag = true;
                    tag_buf.clear();
                    continue;
                }
                if ch == '>' {
                    in_tag = false;
                    let tl = tag_buf.trim().to_ascii_lowercase();
                    if tl.starts_with("script") || tl.starts_with("style") {
                        in_script = true;
                    } else if tl.starts_with("/script") || tl.starts_with("/style") {
                        in_script = false;
                    } else if matches!(tl.as_str(), "p" | "/p" | "br" | "br/" | "/h1" | "/h2" | "/h3" | "/div" | "/li" | "/tr") {
                        let t = cur.trim().to_string();
                        if !t.is_empty() {
                            self.web_lines.push(t);
                        }
                        cur.clear();
                    }
                    continue;
                }
                if in_tag {
                    if tag_buf.len() < 16 {
                        tag_buf.push(ch);
                    }
                    continue;
                }
                if in_script {
                    continue;
                }
                if ch == '\n' || ch == '\r' || ch == '\t' {
                    if !cur.ends_with(' ') && !cur.is_empty() {
                        cur.push(' ');
                    }
                } else if ch.is_ascii() {
                    cur.push(ch);
                    if cur.len() >= 56 && ch == ' ' {
                        self.web_lines.push(cur.trim().to_string());
                        cur.clear();
                    }
                }
            }
            let tail = cur.trim().to_string();
            if !tail.is_empty() {
                self.web_lines.push(tail);
            }
            if self.web_lines.is_empty() {
                self.web_lines.push(String::from("(Empty HTML document)"));
            }
        } else {
            self.web_lines.push(format!("Failed to fetch '{}'", url));
        }
        self.dirty = true;
    }

    fn tick_live_audio(&mut self) {
        if !self.audio_playing {
            return;
        }
        // Generate ~33ms (1600 stereo frames @ 48 kHz) of live ByteBeat synth at 8 kHz -> 6x upsample
        let mut pcm = Vec::with_capacity(1600 * 2);
        for _ in 0..267 {
            let t = self.audio_t;
            self.audio_t = self.audio_t.wrapping_add(1);
            let b: u8 = match self.audio_preset {
                0 => (((t * ((t >> 10 | t >> 8) & 63 & t >> 4)) >> 1) & 0xFF) as u8, // Cyber Bass
                1 => ((t * (42 & t >> 10)) & 0xFF) as u8,                             // 42 Melody
                2 => ((t & (t >> 8)) & 0xFF) as u8,                                   // Sierpinski
                _ => ((((t * 5 & t >> 7) | (t * 3 & t >> 10)) ^ (t >> 4)) & 0xFF) as u8, // Techno Pulse
            };
            let s = ((b as i16) - 128) * 140;
            for _ in 0..6 {
                pcm.push(s);
                pcm.push(s);
            }
        }
        crate::ac97::push_live_pcm_48k(&pcm);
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
        while self.term_lines.len() > 160 {
            self.term_lines.remove(0);
        }
    }

    #[allow(dead_code)]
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
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {} ({})",
                    dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second,
                    rtc::tz_label(), rtc::tz_offset_str()
                ));
            }
            "tz" | "timezone" => {
                if arg.is_empty() {
                    self.push_term(format!("Timezone: {} ({})", rtc::tz_label(), rtc::tz_offset_str()));
                } else {
                    match rtc::set_timezone(arg, true) {
                        Ok((lbl, _)) => self.push_term(format!("Timezone set: {} ({})", lbl, rtc::tz_offset_str())),
                        Err(e) => self.push_term(format!("tz: {}", e)),
                    }
                }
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
            if let Some((idx, _, _)) = self.dragging.take() {
                // Edge window snapping on drag release!
                let desk_h = (fb_h - TOPBAR_H as i32 - DOCK_H as i32).max(160);
                if my <= TOPBAR_H as i32 + 4 {
                    self.toggle_maximize(idx, fb_w, fb_h);
                } else if mx < 16 {
                    let w = &mut self.windows[idx];
                    w.maximized = false;
                    w.x = 0;
                    w.y = TOPBAR_H as i32;
                    w.w = (fb_w / 2).max(w.min_w);
                    w.h = desk_h;
                } else if mx > fb_w - 16 {
                    let w = &mut self.windows[idx];
                    w.maximized = false;
                    let half = (fb_w / 2).max(w.min_w);
                    w.x = fb_w - half;
                    w.y = TOPBAR_H as i32;
                    w.w = half;
                    w.h = desk_h;
                }
                self.dirty = true;
            }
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

        // 0. Top bar controls: [WP] [Tile] [1] [2] [3]
        if my < TOPBAR_H as i32 {
            if mx >= 104 && mx < 146 {
                self.wallpaper = (self.wallpaper + 1) % 3;
                self.dirty = true;
            } else if mx >= 152 && mx < 204 {
                self.auto_tile(fb_w, fb_h);
            } else if mx >= 212 && mx < 236 {
                self.workspace = 0;
                self.dirty = true;
            } else if mx >= 240 && mx < 264 {
                self.workspace = 1;
                self.dirty = true;
            } else if mx >= 268 && mx < 292 {
                self.workspace = 2;
                self.dirty = true;
            }
            return;
        }

        // 1. Floating Bottom Dock / Taskbar click
        if my >= fb_h - DOCK_H as i32 {
            let tab_w = 88i32;
            let dock_total_w = 68 + 8 + (NUM_WINS as i32) * (tab_w + 4);
            let dock_x = ((fb_w - dock_total_w) / 2).max(6);
            if mx >= dock_x && mx < dock_x + 68 {
                self.pending_launch = Some(PendingLaunch::App("shell"));
                return;
            }
            for i in 0..NUM_WINS {
                let bx = dock_x + 76 + (i as i32) * (tab_w + 4);
                if mx >= bx && mx < bx + tab_w {
                    let focused = self.order[NUM_WINS - 1];
                    if self.windows[i].open
                        && !self.windows[i].minimized
                        && self.windows[i].workspace == self.workspace
                        && focused == i
                    {
                        self.windows[i].minimized = true;
                    } else {
                        if !self.windows[i].open {
                            self.windows[i].workspace = self.workspace;
                        } else {
                            self.workspace = self.windows[i].workspace;
                        }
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

        // 2. Check windows front-to-back (current workspace only)
        let order_copy = self.order;
        for &idx in order_copy.iter().rev() {
            let win = self.windows[idx];
            if !win.open || win.minimized || win.workspace != self.workspace {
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
                        let col_w = ((win.w - 28) / 2).max(90);
                        let ry = rel_y - 8;
                        if rel_x >= 10 && ry >= 0 {
                            let col = if rel_x >= 10 + col_w + 8 { 1usize } else { 0usize };
                            let row = (ry / 28) as usize;
                            let slot = row * 2 + col;
                            if slot < LAUNCHER_APPS.len() && (ry % 28) < 23 {
                                self.pending_launch = Some(PendingLaunch::App(LAUNCHER_APPS[slot].1));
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
                    WinKind::AudioStudio => {
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 68 {
                                self.audio_playing = !self.audio_playing;
                                if self.audio_playing {
                                    crate::ac97::start_live_stream("ArnsWM AudioStudio");
                                } else {
                                    crate::ac97::stop();
                                }
                            } else if rel_x >= 74 && rel_x < 138 {
                                self.audio_preset = (self.audio_preset + 1) % 4;
                                self.audio_t = 0;
                            } else if rel_x >= 144 && rel_x < 184 {
                                let v = crate::ac97::volume().saturating_sub(10);
                                crate::ac97::set_volume(v);
                            } else if rel_x >= 190 && rel_x < 230 {
                                let v = crate::ac97::volume().saturating_add(10).min(100);
                                crate::ac97::set_volume(v);
                            }
                        }
                    }
                    WinKind::ShaderLab => {
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 74 {
                                self.shader_mode = 0;
                            } else if rel_x >= 80 && rel_x < 144 {
                                self.shader_mode = 1;
                            } else if rel_x >= 150 && rel_x < 214 {
                                self.shader_mode = 2;
                            } else if rel_x >= 220 && rel_x < 284 {
                                self.shader_mode = 3;
                            }
                        }
                    }
                    WinKind::MiniWeb => {
                        if rel_y >= 6 && rel_y < 26 {
                            if rel_x >= 10 && rel_x < 102 {
                                self.fetch_mini_web("https://example.com");
                            } else if rel_x >= 108 && rel_x < 194 {
                                self.fetch_mini_web("https://httpbin.org/html");
                            } else if rel_x >= 200 && rel_x < 242 {
                                self.web_scroll = self.web_scroll.saturating_sub(3);
                            } else if rel_x >= 248 && rel_x < 292 {
                                self.web_scroll += 3;
                            } else if rel_x >= 298 && rel_x < 376 {
                                self.pending_launch = Some(PendingLaunch::App("browse"));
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
        let theme = &crate::ui::TOKYO_NIGHT;

        // 1. Modern HD Gradient Wallpaper + Cyber Dot Grid (via arns_ui::window)
        crate::ui::draw_desktop_wallpaper(f, TOPBAR_H, DOCK_H, self.wallpaper);

        // 2. Top Status Bar (via arns_ui)
        let (_, net_up, _, ip, _, _) = net::summary();
        let net_badge = if net_up {
            format!("NET:{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
        } else {
            String::from("NET:OFF")
        };
        let dt = rtc::read_datetime();
        let (used, _, total) = allocator::stats();
        let n_cpus = crate::smp::online_cpus();
        let right_info = format!(
            "{} | {}C | RAM {}/{}M | {:02}:{:02}:{:02} {}",
            net_badge,
            n_cpus,
            used / (1024 * 1024),
            total / (1024 * 1024),
            dt.hour,
            dt.minute,
            dt.second,
            rtc::tz_label()
        );
        crate::ui::draw_top_bar(f, TOPBAR_H, "ArnsWM 3.0", Some(&right_info), theme);
        // Clickable [WP], [Tile], and Virtual Workspaces [1][2][3]
        let wp_btn = crate::ui::Button::new(104, 3, 42, 20);
        wp_btn.draw(f, "WP", mx >= 104 && mx < 146 && my < TOPBAR_H as i32, theme.header, theme);
        let tile_btn = crate::ui::Button::new(152, 3, 52, 20);
        tile_btn.draw(f, "Tile", mx >= 152 && mx < 204 && my < TOPBAR_H as i32, (34, 62, 98), theme);
        for ws in 0..3u8 {
            let wx = 212 + (ws as usize) * 28;
            let active_ws = self.workspace == ws;
            let wbg = if active_ws { (46, 112, 196) } else { theme.panel };
            let lbl = match ws {
                0 => "1",
                1 => "2",
                _ => "3",
            };
            let wb = crate::ui::Button::new(wx, 3, 24, 20);
            wb.draw(f, lbl, mx >= wx as i32 && mx < (wx + 24) as i32 && my < TOPBAR_H as i32, wbg, theme);
        }

        // 3. Draw open windows back-to-front on current workspace
        let focused = self.order[NUM_WINS - 1];
        for &idx in &self.order {
            let win = self.windows[idx];
            if !win.open || win.minimized || win.workspace != self.workspace {
                continue;
            }
            let x = win.x.max(0) as usize;
            let y = win.y.max(0) as usize;
            let w = (win.w as usize).min(fb_w.saturating_sub(x));
            let h = (win.h as usize).min(fb_h.saturating_sub(y));
            if w < 48 || h < TITLE_H + 10 {
                continue;
            }
            let is_focus = idx == focused;

            crate::ui::draw_window_frame(f, x, y, w, h, TITLE_H, win.title, is_focus, theme);

            let cx = x + 10;
            let cy = y + TITLE_H + 8;

            match win.kind {
                WinKind::Launcher => {
                    let col_w = (w.saturating_sub(28) / 2).max(90);
                    for (i, (label, _)) in LAUNCHER_APPS.iter().enumerate() {
                        let col = i % 2;
                        let row = i / 2;
                        let bx = x + 10 + col * (col_w + 8);
                        let by = cy + row * 28;
                        if by + 23 > y + h - 4 || bx + col_w > x + w - 4 {
                            continue;
                        }
                        let hovered = mx >= bx as i32
                            && mx < (bx + col_w) as i32
                            && my >= by as i32
                            && my < (by + 23) as i32;
                        let bg = if i == LAUNCHER_APPS.len() - 1 {
                            (78, 32, 44)
                        } else if i < 4 {
                            (34, 46, 78) // 3D & Physics tint
                        } else {
                            theme.header
                        };
                        let btn = crate::ui::Button::new(bx, by, col_w, 23);
                        btn.draw(f, label, hovered, bg, theme);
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
                        let clipped = crate::ui::trunc_str(&line, max_c);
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
                            crate::ui::ImageView::draw_rgb24(
                                f,
                                x + 8,
                                img_top,
                                avail_w,
                                avail_h,
                                img.width,
                                img.height,
                                &img.rgb,
                                crate::ui::ImageFit::Contain,
                                false,
                            );
                            f.draw_rect_outline(x + 8, img_top, avail_w, avail_h, theme.border.0, theme.border.1, theme.border.2);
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
                        let clipped = crate::ui::trunc_str(line, max_chars);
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
                        let char_cnt = input_line.chars().count();
                        let clipped = if char_cnt > max_chars {
                            let skip = char_cnt - max_chars;
                            match input_line.char_indices().nth(skip) {
                                Some((idx, _)) => &input_line[idx..],
                                None => &input_line,
                            }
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
                        let c = crate::ui::trunc_str(line, max_c);
                        f.draw_str_8x8(cx, cy + i * 16, c, 215, 232, 248, 1);
                    }

                    // Heap & Disk bars (via arns_ui::draw_progress_bar) + Live SMP Core Strip
                    let bar_w = w.saturating_sub(20);
                    if cy + 126 < y + h && bar_w > 20 {
                        let h_pct = ((used as u128 * 100) / total.max(1) as u128).min(100) as usize;
                        crate::ui::draw_progress_bar(f, cx, cy + 102, bar_w, 10, h_pct, theme.accent, theme);
                        f.draw_rect_outline(cx, cy + 102, bar_w, 10, theme.border.0, theme.border.1, theme.border.2);

                        let d_pct = ((d_used as u128 * 100) / d_total.max(1) as u128).min(100) as usize;
                        crate::ui::draw_progress_bar(f, cx, cy + 118, bar_w, 10, d_pct, theme.success, theme);
                        f.draw_rect_outline(cx, cy + 118, bar_w, 10, theme.border.0, theme.border.1, theme.border.2);

                        // Live SMP per-core mini bars
                        let nc = crate::smp::online_cpus().min(12);
                        if cy + 150 < y + h && nc > 0 {
                            let cw = (bar_w / nc).max(16);
                            for ci in 0..nc {
                                let pct = (crate::smp::cpu_load_permille(ci) / 10).min(100) as usize;
                                let col = crate::ui::hud::load_color(pct as u64);
                                crate::ui::draw_progress_bar(f, cx + ci * cw, cy + 136, cw.saturating_sub(3), 8, pct, col, theme);
                            }
                        }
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
                            let clipped = crate::ui::trunc_str(line, max_chars);
                            f.draw_str_8x8(cx, text_y + i * 15, clipped, 225, 235, 245, 1);
                        }
                    } else {
                        f.draw_str_8x8(cx, text_y, "(file not found)", 160, 160, 180, 1);
                    }
                }
                WinKind::AudioStudio => {
                    let play_lbl = if self.audio_playing { "Stop" } else { "Play" };
                    let preset_name = match self.audio_preset {
                        0 => "Cyber",
                        1 => "42Mel",
                        2 => "Sierp",
                        _ => "Pulse",
                    };
                    let btns = [
                        (10usize, 58usize, play_lbl),
                        (74, 64, preset_name),
                        (144, 40, "Vol-"),
                        (190, 40, "Vol+"),
                    ];
                    for (bx, bw, lbl) in btns {
                        if bx + bw < w {
                            let bg = if bx == 10 && self.audio_playing { (42, 130, 82) } else { (38, 62, 94) };
                            f.fill_rect(x + bx, y + TITLE_H + 6, bw, 20, bg.0, bg.1, bg.2);
                            f.draw_rect_outline(x + bx, y + TITLE_H + 6, bw, 20, 80, 130, 185);
                            f.draw_str_8x8(x + bx + 6, y + TITLE_H + 12, lbl, 240, 248, 255, 1);
                        }
                    }
                    let vol_s = format!("{}%", crate::ac97::volume());
                    if w > 275 {
                        f.draw_str_8x8(x + 238, y + TITLE_H + 12, &vol_s, 120, 235, 255, 1);
                    }

                    // Live Oscilloscope + 16-Band Spectrum Visualizer
                    let vx = x + 10;
                    let vy = y + TITLE_H + 34;
                    let vw = w.saturating_sub(20);
                    let vh = h.saturating_sub(TITLE_H + 44);
                    if vw > 40 && vh > 40 {
                        f.fill_rect(vx, vy, vw, vh, 10, 14, 22);
                        f.draw_rect_outline(vx, vy, vw, vh, 46, 72, 108);
                        let mut samples = [0i16; 128];
                        crate::ac97::copy_visualizer_samples(&mut samples);

                        // Bottom 16-band energy bars
                        let bands = 16usize;
                        let bw = (vw.saturating_sub(8) / bands).max(3);
                        for b in 0..bands {
                            let mut acc: u32 = 0;
                            for k in 0..8 {
                                acc += samples[b * 8 + k].unsigned_abs() as u32;
                            }
                            let avg = (acc / 8).min(32767) as usize;
                            let bh = ((avg * (vh / 2)) / 24000).min(vh.saturating_sub(8));
                            let bx = vx + 4 + b * bw;
                            let by = vy + vh - 3 - bh;
                            let r = (80 + (b * 11)).min(255) as u8;
                            let g = (230usize.saturating_sub(b * 8)) as u8;
                            let bl = 255u8;
                            if bh > 0 {
                                f.fill_rect(bx, by, bw.saturating_sub(2).max(1), bh, r, g, bl);
                            }
                        }

                        // Top live waveform trace
                        let mid_y = vy + vh / 3;
                        let amp = (vh / 4).max(8) as i32;
                        for px in 0..vw.saturating_sub(4) {
                            let si = (px * 128) / vw.max(1);
                            let s = samples[si.min(127)] as i32;
                            let py = (mid_y as i32 - (s * amp) / 32768).clamp(vy as i32 + 2, (vy + vh - 2) as i32) as usize;
                            f.fill_rect(vx + 2 + px, py, 2, 2, 110, 255, 210);
                        }
                    }
                }
                WinKind::ShaderLab => {
                    let modes = [(10usize, "Plasma"), (80, "Tunnel"), (150, "Matrix"), (220, "Stars")];
                    for (mi, (bx, lbl)) in modes.iter().enumerate() {
                        if bx + 64 < w {
                            let bg = if self.shader_mode as usize == mi { (46, 112, 196) } else { (38, 52, 78) };
                            f.fill_rect(x + bx, y + TITLE_H + 6, 62, 20, bg.0, bg.1, bg.2);
                            f.draw_rect_outline(x + bx, y + TITLE_H + 6, 62, 20, 80, 130, 185);
                            f.draw_str_8x8(x + bx + 6, y + TITLE_H + 12, lbl, 240, 248, 255, 1);
                        }
                    }
                    let vx = x + 10;
                    let vy = y + TITLE_H + 34;
                    let vw = w.saturating_sub(20);
                    let vh = h.saturating_sub(TITLE_H + 44);
                    if vw > 24 && vh > 24 {
                        let t = self.shader_t as i32;
                        let step = 4usize;
                        let cw = (vw / step).max(1);
                        let ch = (vh / step).max(1);
                        match self.shader_mode {
                            0 => {
                                // Animated 2D Plasma
                                for py in 0..ch {
                                    for px in 0..cw {
                                        let a = ((px as i32 * 7 + t * 3) & 255) - 128;
                                        let b = ((py as i32 * 9 - t * 2) & 255) - 128;
                                        let c = (((px as i32 + py as i32) * 5 + t * 4) & 255) - 128;
                                        let v = (a.abs() + b.abs() + c.abs()) / 3;
                                        let r = ((v * 2) & 255) as u8;
                                        let g = (((v + t * 2) * 3 / 2) & 255) as u8;
                                        let bl = (255 - (v & 255)) as u8;
                                        f.fill_rect(vx + px * step, vy + py * step, step, step, r, g, bl);
                                    }
                                }
                            }
                            1 => {
                                // Retro 3D Cyber Tunnel
                                let cx0 = (cw / 2) as i32;
                                let cy0 = (ch / 2) as i32;
                                for py in 0..ch {
                                    for px in 0..cw {
                                        let dx = px as i32 - cx0;
                                        let dy = py as i32 - cy0;
                                        let dist = (dx * dx + dy * dy + 12) as i32;
                                        let ring = ((2400 / dist) + t * 2) & 31;
                                        let stripe = ((dx ^ dy) + t) & 15;
                                        let bright = if ring < 16 { 210 } else { 70 };
                                        let r = ((bright * (stripe + 4)) / 24).min(255) as u8;
                                        let g = (bright / 2) as u8;
                                        let bl = bright as u8;
                                        f.fill_rect(vx + px * step, vy + py * step, step, step, r, g, bl);
                                    }
                                }
                            }
                            2 => {
                                // Digital Rain / Cyber Grid
                                f.fill_rect(vx, vy, vw, vh, 6, 12, 10);
                                for col in 0..cw {
                                    let speed = 1 + ((col as i32 * 17) % 3);
                                    let head = ((t * speed + (col as i32 * 13)) as usize) % ch.max(1);
                                    for trail in 0..10usize {
                                        let row = (head + ch - (trail % ch.max(1))) % ch.max(1);
                                        let g = (255u8).saturating_sub((trail * 24) as u8);
                                        let r = if trail == 0 { 180 } else { 20 };
                                        f.fill_rect(vx + col * step, vy + row * step, step - 1, step - 1, r, g, 40);
                                    }
                                }
                            }
                            _ => {
                                // 3D Warp Starfield
                                f.fill_rect(vx, vy, vw, vh, 6, 8, 16);
                                let cx0 = (vw / 2) as i32;
                                let cy0 = (vh / 2) as i32;
                                for s in 0..90i32 {
                                    let seed = s.wrapping_mul(2654435761u32 as i32);
                                    let sx = ((seed & 0xFF) - 128) * 3;
                                    let sy = (((seed >> 8) & 0xFF) - 128) * 3;
                                    let z = 256 - (((t * 5 + s * 19) & 255));
                                    if z > 8 {
                                        let px = cx0 + (sx * 160) / z;
                                        let py = cy0 + (sy * 160) / z;
                                        if px >= 0 && py >= 0 && (px as usize) + 2 < vw && (py as usize) + 2 < vh {
                                            let br = (255 - (z * 3 / 4)).clamp(60, 255) as u8;
                                            let sz = if z < 90 { 3 } else { 2 };
                                            f.fill_rect(vx + px as usize, vy + py as usize, sz, sz, br, br, 255);
                                        }
                                    }
                                }
                            }
                        }
                        f.draw_rect_outline(vx, vy, vw, vh, 60, 95, 145);
                    }
                }
                WinKind::MiniWeb => {
                    let btns = [
                        (10usize, 92usize, "example.com"),
                        (108, 86, "httpbin"),
                        (200, 42, "Up"),
                        (248, 44, "Dn"),
                        (298, 78, "Full Web"),
                    ];
                    for (bx, bw, lbl) in btns {
                        if bx + bw < w {
                            let bg = if bx == 298 { (40, 112, 86) } else { (38, 62, 94) };
                            f.fill_rect(x + bx, y + TITLE_H + 6, bw, 20, bg.0, bg.1, bg.2);
                            f.draw_rect_outline(x + bx, y + TITLE_H + 6, bw, 20, 80, 130, 185);
                            f.draw_str_8x8(x + bx + 6, y + TITLE_H + 12, lbl, 235, 245, 255, 1);
                        }
                    }
                    let url_c = crate::ui::trunc_str(&self.web_url, (w.saturating_sub(24)) / 8);
                    f.draw_str_8x8(cx, y + TITLE_H + 30, url_c, 120, 225, 255, 1);

                    let page_y = y + TITLE_H + 44;
                    let page_h = h.saturating_sub(TITLE_H + 52);
                    if page_h > 20 {
                        f.fill_rect(x + 8, page_y, w - 16, page_h, 16, 20, 30);
                        f.draw_rect_outline(x + 8, page_y, w - 16, page_h, 55, 75, 105);
                        let max_rows = (page_h.saturating_sub(10)) / 15;
                        let max_chars = (w.saturating_sub(28)) / 8;
                        for (i, line) in self.web_lines.iter().skip(self.web_scroll).take(max_rows).enumerate() {
                            let clipped = crate::ui::trunc_str(line, max_chars);
                            let col = if i == 0 && self.web_scroll == 0 {
                                (255, 225, 120)
                            } else {
                                (220, 232, 245)
                            };
                            f.draw_str_8x8(x + 14, page_y + 6 + i * 15, clipped, col.0, col.1, col.2, 1);
                        }
                    }
                }
            }
        }

        // 4. Translucent Window Snap Preview while dragging near screen edge
        if self.dragging.is_some() {
            let desk_h = fb_h.saturating_sub(TOPBAR_H + DOCK_H);
            if my <= TOPBAR_H as i32 + 4 {
                crate::ui::draw_snap_preview(f, 2, TOPBAR_H + 2, fb_w.saturating_sub(4), desk_h.saturating_sub(4), theme);
            } else if mx < 16 {
                crate::ui::draw_snap_preview(f, 2, TOPBAR_H + 2, fb_w / 2 - 4, desk_h.saturating_sub(4), theme);
            } else if mx > fb_w as i32 - 16 {
                crate::ui::draw_snap_preview(f, fb_w / 2 + 2, TOPBAR_H + 2, fb_w / 2 - 4, desk_h.saturating_sub(4), theme);
            }
        }

        // 4b. Centered Glass Alt+Tab / Tab Window Switcher HUD
        if interrupts::ticks() < self.switcher_until_tick {
            let sw = 420usize.min(fb_w.saturating_sub(40));
            let sh = 160usize;
            let sx = (fb_w.saturating_sub(sw)) / 2;
            let sy = (fb_h.saturating_sub(sh)) / 2;
            crate::ui::gdi::fill_rect_alpha(f, sx, sy, sw, sh, (14, 18, 28), 230);
            f.draw_rect_outline(sx, sy, sw, sh, theme.border_focus.0, theme.border_focus.1, theme.border_focus.2);
            f.draw_str_8x8(sx + 14, sy + 10, "ArnsWM 3.0 Switcher (Tab to cycle)", 120, 220, 255, 1);
            let mut row = 0usize;
            for &idx in self.order.iter().rev() {
                let win = self.windows[idx];
                if !win.open || win.workspace != self.workspace {
                    continue;
                }
                let ry = sy + 30 + row * 20;
                if ry + 18 > sy + sh - 6 {
                    break;
                }
                let is_f = idx == focused;
                if is_f {
                    f.fill_rect(sx + 10, ry, sw - 20, 18, 42, 95, 165);
                }
                let lbl = format!("{}  [WS {}]", win.title, win.workspace + 1);
                f.draw_str_8x8(sx + 18, ry + 5, &lbl, 240, 248, 255, 1);
                row += 1;
            }
        }

        // 5. Floating Centered Glass Pill Dock (macOS / Hyprland style)
        let dock_y = fb_h.saturating_sub(DOCK_H);
        let tab_w = 88usize;
        let dock_inner_w = 68 + 8 + NUM_WINS * (tab_w + 4);
        let dock_x = (fb_w.saturating_sub(dock_inner_w)) / 2;
        let pill_x = dock_x.saturating_sub(8);
        let pill_w = (dock_inner_w + 16).min(fb_w);
        crate::ui::gdi::fill_rect_alpha(f, pill_x, dock_y + 2, pill_w, DOCK_H - 4, theme.bar, 228);
        f.draw_rect_outline(pill_x, dock_y + 2, pill_w, DOCK_H - 4, theme.border_focus.0, theme.border_focus.1, theme.border_focus.2);

        // Shell exit button
        let shell_btn = crate::ui::Button::new(dock_x, dock_y + 7, 68, 24);
        shell_btn.draw(f, "Shell", mx >= dock_x as i32 && mx < (dock_x + 68) as i32 && my >= dock_y as i32, (86, 32, 44), theme);

        // Window tabs in floating dock
        for i in 0..NUM_WINS {
            let bx = dock_x + 76 + i * (tab_w + 4);
            if bx + tab_w > fb_w {
                break;
            }
            let win = self.windows[i];
            let on_ws = win.workspace == self.workspace;
            let is_focus = win.open && !win.minimized && on_ws && focused == i;
            let hovered = mx >= bx as i32 && mx < (bx + tab_w) as i32 && my >= dock_y as i32;
            let bg = if is_focus {
                (44, 102, 182)
            } else if win.open && !win.minimized && on_ws {
                theme.header
            } else {
                theme.panel
            };
            let tab_btn = crate::ui::Button::new(bx, dock_y + 7, tab_w, 24);
            tab_btn.draw(f, win.dock_label, hovered, bg, theme);
            if win.open {
                let bar_c = if is_focus {
                    (110, 245, 255)
                } else if on_ws {
                    theme.border_focus
                } else {
                    theme.text_dim
                };
                f.fill_rect(bx + 18, dock_y + 32, tab_w.saturating_sub(36), 2, bar_c.0, bar_c.1, bar_c.2);
            }
        }
    }
}

fn draw_cursor(f: &mut Framebuffer, cx: usize, cy: usize) {
    crate::ui::draw_cursor(f, cx as i32, cy as i32);
}

const EMPTY_WIN: Window = Window {
    kind: WinKind::Launcher,
    title: "",
    dock_label: "",
    workspace: 0,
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
    order: [0, 1, 2, 3, 4, 5, 6, 7, 8],
    dragging: None,
    resizing: None,
    prev_left: false,
    prev_mx: -1,
    prev_my: -1,
    last_sec: u64::MAX,
    dirty: true,
    wallpaper: 0,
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
    workspace: 0,
    switcher_until_tick: 0,
    last_anim_tick: 0,
    audio_playing: false,
    audio_preset: 0,
    audio_t: 0,
    shader_mode: 0,
    shader_t: 0,
    web_url: String::new(),
    web_lines: Vec::new(),
    web_scroll: 0,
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

    let (mx, my, buttons) = mouse::state_hd();
    let left = (buttons & 0x01) != 0;

    let launch = {
        let mut s = STATE.lock();
        s.frame = s.frame.wrapping_add(1);
        let now_ticks = interrupts::ticks();
        let cur_sec = now_ticks / interrupts::TIMER_HZ;
        let mouse_moved = mx != s.prev_mx || my != s.prev_my;
        if cur_sec != s.last_sec {
            s.last_sec = cur_sec;
            s.dirty = true;
        }
        // Smooth ~30 FPS animation tick when AudioStudio (playing) or ShaderLab is visible on current workspace
        let shader_vis = s.windows[7].open && !s.windows[7].minimized && s.windows[7].workspace == s.workspace;
        let audio_vis = s.windows[6].open && !s.windows[6].minimized && s.windows[6].workspace == s.workspace && s.audio_playing;
        let anim_step = (interrupts::TIMER_HZ / 30).max(1);
        if (shader_vis || s.audio_playing) && now_ticks.wrapping_sub(s.last_anim_tick) >= anim_step {
            s.last_anim_tick = now_ticks;
            s.tick_live_audio();
            if shader_vis {
                s.shader_t = s.shader_t.wrapping_add(1);
                s.dirty = true;
            }
            if audio_vis {
                s.dirty = true;
            }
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
                    "pathtrace" => crate::pathtrace::start(),
                    "blackhole" => crate::blackhole::start(),
                    "galaxy" => crate::galaxy::start(""),
                    "mandelbulb" => crate::mandelbulb::start(),
                    "fluid" => crate::fluid::start(),
                    "gb" => crate::gb::start(""),
                    "bytebeat" => crate::bytebeat::start(""),
                    "dither" => crate::dither::start(None),
                    "miner" => crate::miner::start(""),
                    "hasher" => crate::hasher::start(""),
                    "explorer" => crate::explorer::start(""),
                    "dirstat" => crate::dirstat::start(""),
                    "player" => crate::player::start_arns(""),
                    "browse" => crate::browser::start("arns://home"),
                    "htop" => crate::htop::start(),
                    "paint" => crate::paint::start(""),
                    "sheet" => crate::sheet::start(""),
                    "fonted" => {
                        crate::fonted::run(None);
                        resume();
                    }
                    "seigneurie" => crate::seigneurie::start(),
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
                    crate::println!("\n--- Press any key to return to ArnsWM 3.0 ---");
                    crate::interrupts::wait_any_key();
                    resume();
                }
            }
            PendingLaunch::ShellCmd(cmd_line) => {
                let trimmed = cmd_line.trim();
                if trimmed == "clear" {
                    let mut s = STATE.lock();
                    s.term_lines.clear();
                    s.dirty = true;
                    ACTIVE.store(true, Ordering::Relaxed);
                } else if trimmed == "exit" || trimmed == "quit" {
                    RETURN_TO_WM.store(false, Ordering::Relaxed);
                } else if trimmed == "wm" {
                    ACTIVE.store(true, Ordering::Relaxed);
                } else {
                    crate::vga_buffer::start_capture();
                    crate::shell::run_command_line(trimmed);
                    let out = crate::vga_buffer::stop_capture();

                    let launched_app = crate::matrix::is_active()
                        || crate::fire::is_active()
                        || crate::snake::is_active()
                        || crate::gfx_demo::is_active()
                        || crate::grapher::is_active()
                        || crate::editor::is_active()
                        || crate::sand::is_active()
                        || crate::mandel::is_active()
                        || crate::breakout::is_active()
                        || crate::paint::is_active()
                        || crate::viewer::is_active()
                        || crate::browser::is_active()
                        || crate::raster::is_active()
                        || crate::raycast::is_active()
                        || crate::piano::is_active()
                        || crate::video::is_active()
                        || crate::htop::is_active()
                        || crate::sheet::is_active()
                        || crate::sortviz::is_active()
                        || crate::hex::is_active()
                        || crate::seigneurie::is_active()
                        || crate::explorer::is_active()
                        || crate::player::is_active()
                        || crate::dirstat::is_active()
                        || crate::blackhole::is_active()
                        || crate::galaxy::is_active()
                        || crate::mandelbulb::is_active()
                        || crate::fluid::is_active()
                        || crate::pathtrace::is_active()
                        || crate::gb::is_active()
                        || crate::bytebeat::is_active()
                        || crate::dither::is_active()
                        || crate::miner::is_active()
                        || crate::hasher::is_active();

                    {
                        let mut s = STATE.lock();
                        for l in out.lines() {
                            s.push_term(l.to_string());
                        }
                        s.dirty = true;
                    }

                    if launched_app {
                        RETURN_TO_WM.store(true, Ordering::Relaxed);
                    } else {
                        ACTIVE.store(true, Ordering::Relaxed);
                    }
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
            // Cycle focus through open windows on current workspace & show Switcher HUD
            let mut next_idx = None;
            for &idx in &s.order {
                let w = s.windows[idx];
                if w.open && !w.minimized && w.workspace == s.workspace {
                    next_idx = Some(idx);
                    break;
                }
            }
            if let Some(ni) = next_idx {
                s.bring_to_front(ni);
            }
            s.switcher_until_tick = interrupts::ticks() + interrupts::TIMER_HZ + (interrupts::TIMER_HZ / 2);
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F1) => {
            s.workspace = 0;
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F2) => {
            s.workspace = 1;
            s.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::F3) => {
            s.workspace = 2;
            s.dirty = true;
        }
        DecodedKey::Unicode('\n') if term_focused => {
            let cmd = s.term_input.clone();
            s.term_input.clear();
            let trimmed = cmd.trim();
            s.push_term(format!("arns> {}", trimmed));
            if !trimmed.is_empty() {
                s.pending_launch = Some(PendingLaunch::ShellCmd(cmd));
            }
            s.dirty = true;
        }
        DecodedKey::Unicode('\x08') if term_focused => {
            s.term_input.pop();
            s.dirty = true;
        }
        DecodedKey::Unicode(c) if term_focused && c.is_ascii() && !c.is_ascii_control() => {
            if s.term_input.len() < 256 {
                s.term_input.push(c);
                s.dirty = true;
            }
        }
        DecodedKey::Unicode(c @ '1'..='9') if !term_focused => {
            let idx = (c as usize) - ('1' as usize);
            if idx < NUM_WINS {
                s.windows[idx].open = true;
                s.windows[idx].minimized = false;
                s.windows[idx].workspace = s.workspace;
                s.bring_to_front(idx);
                s.dirty = true;
            }
        }
        DecodedKey::Unicode('t') | DecodedKey::Unicode('T') if !term_focused => {
            let (fb_w, fb_h) = fb::dimensions();
            s.auto_tile(fb_w as i32, fb_h as i32);
        }
        DecodedKey::Unicode('w') | DecodedKey::Unicode('W') if !term_focused => {
            s.wallpaper = (s.wallpaper + 1) % 3;
            s.dirty = true;
        }
        DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') if !term_focused => {
            RETURN_TO_WM.store(false, Ordering::Relaxed);
            ACTIVE.store(false, Ordering::Relaxed);
        }
        _ => {}
    }
}
