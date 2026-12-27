use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;
use x86_64::instructions::port::Port;

use crate::interrupts;
use crate::vga_buffer::{self, Color};
use crate::{print, println};

const BUFFER_SIZE: usize = 2048; // Supports long signed HLS/CDN URLs, JWT keys & shell pipelines

/// Format a byte count automatically into human-readable units (`B`, `KiB`, `MiB`, `GiB`).
pub fn fmt_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    if bytes < KIB {
        alloc::format!("{} B", bytes)
    } else if bytes < MIB {
        let whole = bytes / KIB;
        let dec = ((bytes % KIB) * 10) / KIB;
        alloc::format!("{}.{} KiB", whole, dec)
    } else if bytes < GIB {
        let whole = bytes / MIB;
        let dec = ((bytes % MIB) * 10) / MIB;
        alloc::format!("{}.{} MiB", whole, dec)
    } else {
        let whole = bytes / GIB;
        let dec = ((bytes % GIB) * 100) / GIB;
        alloc::format!("{}.{:02} GiB", whole, dec)
    }
}

const COMMANDS: &[&str] = &[
    "aaz", "about", "ai", "append", "arnsmpeg", "audio", "bb", "beep", "bench", "bg", "breakout", "browse", "btc", "bytebeat", "calc", "cat", "cd", "clear", "color", "cpuid", "crunch", "curl",
    "date", "df", "dirstat", "dither", "ditherboy", "windirstat", "dhcp", "echo", "edit", "env", "excel", "explorer", "fat32", "fetch", "ffmpeg", "files", "fire", "fluid", "fm", "font", "fps", "ftpd", "galaxy", "space", "nebula", "gameboy", "gargantua", "gb", "getexif", "gfx", "graph", "grep", "hash", "hasher", "checksum", "head", "help", "hex", "hexdump", "history", "htop", "httpd", "httpget", "js", "keymap", "kill", "locale", "ls", "lsblk", "lspci", "lsusb", "mandel", "mandelbulb", "bulb", "smoke", "bh", "blackhole", "pathtrace", "pt",
    "matrix", "mem", "miner", "mkdir", "mkfile", "mute", "mv", "net", "nslookup", "ntfs", "paint", "panic", "piano", "ping", "play", "ps", "pwd", "raster", "raycast", "reboot", "ren", "rename", "res", "rm", "rmdir", "run", "sand", "say", "scale", "seigneurie", "service", "set", "snake", "sort", "sortviz", "sound", "spawn", "speak",
    "speedtest", "splash", "ss", "sshd", "sync", "table", "time", "timezone", "top", "torrent", "touch", "tts", "tz", "unset", "unzip", "uptime", "video", "view", "wm", "write", "zip",
    "screenshot", "sheet",
];

use core::sync::atomic::{AtomicBool, Ordering};

static READY: AtomicBool = AtomicBool::new(false);

struct Shell {
    ed: interrupts::LineEditor,
    text_color: Color,
    history: Vec<String>,
    history_nav: Option<usize>,
    env: BTreeMap<String, String>,
    in_fat32: bool,
    in_ntfs: bool,
    arns_cwd: String,
    fat_cwd: String,
    ntfs_cwd: String,
    fat_prefix: &'static str,
}

impl Shell {
    fn push_history(&mut self, cmd: &str) {
        if cmd.is_empty() {
            return;
        }
        // Évite les doublons consécutifs
        if let Some(last) = self.history.last() {
            if last == cmd {
                return;
            }
        }
        self.history.push(cmd.to_string());
    }

    fn load_history(&mut self, steps_back: usize) {
        let count = self.history.len();
        if steps_back >= count {
            return;
        }
        let entry = self.history[count - 1 - steps_back].clone();
        self.ed.set_text(entry.as_bytes());
    }

    fn expand_env(&self, input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let bytes = input.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'$' && i + 1 < bytes.len() {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                if end > start {
                    let key = &input[start..end];
                    if let Some(val) = self.env.get(key) {
                        out.push_str(val);
                    }
                    i = end;
                    continue;
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    }
}

static SHELL: Mutex<Shell> = Mutex::new(Shell {
    ed: interrupts::LineEditor::new(BUFFER_SIZE),
    text_color: Color::White,
    history: Vec::new(),
    history_nav: None,
    env: BTreeMap::new(),
    in_fat32: false,
    in_ntfs: false,
    arns_cwd: String::new(),
    fat_cwd: String::new(),
    ntfs_cwd: String::new(),
    fat_prefix: "fat",
});

fn prompt_string(shell: &Shell) -> String {
    if shell.in_ntfs {
        let rw = if crate::ntfs::is_write_allowed() { "[RW]" } else { "" };
        let vtag = if crate::ntfs::volume_count() > 1 {
            alloc::format!("ntfs{}", crate::ntfs::active_volume())
        } else {
            String::from("ntfs")
        };
        if shell.ntfs_cwd.is_empty() || shell.ntfs_cwd == "/" {
            alloc::format!("arns:/{}{}> ", vtag, rw)
        } else {
            let cwd = shell.ntfs_cwd.as_str();
            if cwd.len() <= 24 {
                alloc::format!("arns:/{}{}{}> ", vtag, rw, cwd)
            } else {
                let tail = &cwd[cwd.len() - 21..];
                alloc::format!("arns:/{}{}/...{}> ", vtag, rw, tail)
            }
        }
    } else if !shell.in_fat32 {
        if shell.arns_cwd.is_empty() {
            String::from("arns> ")
        } else if shell.arns_cwd.len() <= 24 {
            alloc::format!("arns:/{}> ", shell.arns_cwd)
        } else {
            let tail = &shell.arns_cwd[shell.arns_cwd.len() - 21..];
            alloc::format!("arns:/...{}> ", tail)
        }
    } else if shell.fat_cwd.is_empty() || shell.fat_cwd == "/" {
        alloc::format!("arns:/{}> ", shell.fat_prefix)
    } else {
        // Keep prompt compact so it never wraps and breaks redraw_input on 800x600 screens
        let cwd = shell.fat_cwd.as_str();
        if cwd.len() <= 24 {
            alloc::format!("arns:/{}{}> ", shell.fat_prefix, cwd)
        } else {
            let tail = &cwd[cwd.len() - 21..];
            alloc::format!("arns:/{}/...{}> ", shell.fat_prefix, tail)
        }
    }
}

pub fn resolve_arns_path(arg: &str) -> String {
    let cwd = SHELL.lock().arns_cwd.clone();
    crate::ramfs::normalize_path(&cwd, arg)
}

pub(crate) fn cwd_is_ntfs() -> (bool, String) {
    let s = SHELL.lock();
    if s.in_ntfs {
        let p = if s.ntfs_cwd.is_empty() {
            String::from("/")
        } else {
            s.ntfs_cwd.clone()
        };
        (true, p)
    } else {
        (false, String::new())
    }
}

fn expand_arns_cwd(pat: &str) -> Vec<String> {
    let cwd = SHELL.lock().arns_cwd.clone();
    let is_regex = pat.len() >= 2 && pat.starts_with('/') && pat.ends_with('/');
    let (dir, name_pat) = if !is_regex {
        if let Some((d, p)) = pat.rsplit_once('/') {
            let resolved = if d.is_empty() {
                String::new()
            } else {
                crate::ramfs::normalize_path(&cwd, d)
            };
            (resolved, p)
        } else {
            (cwd, pat)
        }
    } else {
        (cwd, pat)
    };
    crate::ramfs::list_dir(&dir)
        .into_iter()
        .filter(|(n, _, is_dir)| !*is_dir && match_pattern(name_pat, n))
        .map(|(n, _, _)| {
            if dir.is_empty() {
                n
            } else {
                alloc::format!("{}/{}", dir, n)
            }
        })
        .collect()
}

fn current_prompt_len() -> usize {
    prompt_string(&SHELL.lock()).len()
}

pub(crate) fn resolve_fat_path(cwd: &str, arg: &str) -> String {
    let raw = if arg.starts_with('/') {
        arg.to_string()
    } else if cwd.is_empty() || cwd == "/" {
        alloc::format!("/{}", arg)
    } else {
        alloc::format!("{}/{}", cwd.trim_end_matches('/'), arg)
    };
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if parts.is_empty() {
        String::from("/")
    } else {
        let mut out = String::new();
        for p in parts {
            out.push('/');
            out.push_str(p);
        }
        out
    }
}

pub(crate) fn cwd_is_fat32() -> (bool, String) {
    let s = SHELL.lock();
    if s.in_fat32 {
        let p = if s.fat_cwd.is_empty() {
            String::from("/")
        } else {
            s.fat_cwd.clone()
        };
        (true, p)
    } else {
        (false, String::new())
    }
}

pub fn print_prompt() {
    READY.store(true, Ordering::Relaxed);
    let (prompt, text_color) = {
        let s = SHELL.lock();
        (prompt_string(&s), s.text_color)
    };
    vga_buffer::set_color(Color::LightGreen, Color::Black);
    print!("{}", prompt);
    vga_buffer::set_color(text_color, Color::Black);
}

#[allow(dead_code)]
fn _old_print_prompt_unused() {
    READY.store(true, Ordering::Relaxed);
    let text_color = SHELL.lock().text_color;
    vga_buffer::set_color(Color::LightGreen, Color::Black);
    print!("arns> ");
    vga_buffer::set_color(text_color, Color::Black);
}

pub fn handle_key(key: DecodedKey) {
    if !READY.load(Ordering::Relaxed) {
        return;
    }
    match key {
        DecodedKey::Unicode('\n') => {
            let (line_str, had_sel, prev_bytes) = {
                let mut shell = SHELL.lock();
                let had_sel = shell.ed.selection().is_some();
                let prev_bytes = shell.ed.buf.clone();
                let s = String::from_utf8(shell.ed.buf.clone()).unwrap_or_default();
                shell.push_history(s.trim());
                shell.ed.clear();
                shell.history_nav = None;
                (s, had_sel, prev_bytes)
            };
            if had_sel {
                vga_buffer::redraw_input_selected(
                    current_prompt_len(),
                    &prev_bytes,
                    prev_bytes.len(),
                    prev_bytes.len(),
                    None,
                );
            }
            println!();
            let expanded = SHELL.lock().expand_env(line_str.trim());
            execute(expanded.trim());
            if !crate::matrix::is_active()
                && !crate::fire::is_active()
                && !crate::snake::is_active()
                && !crate::piano::is_active()
                && !crate::gfx_demo::is_active()
                && !crate::grapher::is_active()
                && !crate::raycast::is_active()
                && !crate::editor::is_active()
                && !crate::sand::is_active()
                && !crate::wm::is_active()
                && !crate::blackhole::is_active()
                && !crate::mandelbulb::is_active()
                && !crate::fluid::is_active()
                && !crate::pathtrace::is_active()
                && !crate::mandel::is_active()
                && !crate::breakout::is_active()
                && !crate::paint::is_active()
                && !crate::viewer::is_active()
                && !crate::browser::is_active()
                && !crate::htop::is_active()
                && !crate::sortviz::is_active()
                && !crate::video::is_active()
                && !crate::seigneurie::is_active()
                && !crate::gb::is_active()
                && !crate::bytebeat::is_active()
                && !crate::speak::is_active()
                && !crate::dither::is_active()
                && !crate::miner::is_active()
                && !crate::hasher::is_active()
                && !crate::explorer::is_active()
                && !crate::dirstat::is_active()
                && !crate::player::is_active()
                && !crate::raster::is_active()
                && !crate::sheet::is_active()
                && !crate::hex::is_active()
            {
                print_prompt();
            }
        }
        DecodedKey::Unicode('\t') => {
            let mut redraw: Option<(Vec<u8>, usize, usize)> = None;
            {
                let mut shell = SHELL.lock();
                if let Ok(current_owned) = core::str::from_utf8(&shell.ed.buf).map(|s| s.to_string()) {
                    let current = current_owned.as_str();
                    let prev_len = shell.ed.buf.len();
                    // For single-path commands (cd, ls, video, view, getexif, cat, play), split at the FIRST space
                    // so filenames with spaces (common on NTFS!) autocomplete seamlessly.
                    let split_arg = if let Some((first_cmd, rest)) = current.split_once(' ') {
                        let c_low = first_cmd.trim().to_ascii_lowercase();
                        if matches!(
                            c_low.as_str(),
                            "cd" | "ls" | "dir" | "video" | "playvid" | "view" | "getexif" | "exif" | "cat" | "play" | "hex" | "hexdump"
                        ) {
                            Some((first_cmd, rest))
                        } else {
                            current.rsplit_once(' ')
                        }
                    } else {
                        None
                    };
                    let completed: Option<String> = if let Some((before_last_sp, last_tok)) = split_arg {
                        let (dir_prefix, file_prefix) = match last_tok.rsplit_once('/') {
                            Some((d, f)) => (Some(d), f),
                            None => (None, last_tok),
                        };
                        let prefix_low = file_prefix.to_ascii_lowercase();
                        let entries: Vec<(String, bool)> = if dir_prefix == Some("") && last_tok.starts_with('/') {
                            // Root virtual mount points (/arns, /ntfs0..N, /fat0..N, /usb0..N, /ahciN, /nvmeN)
                            let mut mounts: Vec<(String, bool)> = alloc::vec![
                                (String::from("arns"), true),
                                (String::from("fat"), true),
                                (String::from("usb"), true),
                                (String::from("ntfs"), true),
                            ];
                            let nvols = crate::ntfs::list_volumes();
                            for (vi, label, _, _, _) in &nvols {
                                mounts.push((alloc::format!("ntfs{}", vi), true));
                                let dev_alias = if let Some(num) = label.strip_prefix("sata") {
                                    alloc::format!("ahci{}", num)
                                } else {
                                    label.clone()
                                };
                                if !mounts.iter().any(|(m, _)| m == &dev_alias) {
                                    mounts.push((dev_alias, true));
                                }
                            }
                            let fvols = crate::fat32::list_volumes();
                            let mut usb_idx = 0usize;
                            for fv in &fvols {
                                mounts.push((alloc::format!("fat{}", fv.index), true));
                                if fv.device.starts_with("usb") {
                                    mounts.push((alloc::format!("usb{}", usb_idx), true));
                                    usb_idx += 1;
                                }
                            }
                            mounts
                        } else if shell.in_ntfs {
                            let base_dir = if shell.ntfs_cwd.is_empty() { "/" } else { shell.ntfs_cwd.as_str() };
                            let target_dir = match dir_prefix {
                                Some(d) => resolve_fat_path(base_dir, if d.is_empty() { "/" } else { d }),
                                None => base_dir.to_string(),
                            };
                            crate::ntfs::list_dir(&target_dir)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|e| (e.name, e.is_dir))
                                .collect()
                        } else if shell.in_fat32 {
                            let base_dir = if shell.fat_cwd.is_empty() { "/" } else { shell.fat_cwd.as_str() };
                            let target_dir = match dir_prefix {
                                Some(d) => resolve_fat_path(base_dir, if d.is_empty() { "/" } else { d }),
                                None => base_dir.to_string(),
                            };
                            crate::fat32::list_dir(&target_dir)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|e| (e.name, e.is_dir))
                                .collect()
                        } else {
                            let target_dir = match dir_prefix {
                                Some(d) => crate::ramfs::normalize_path(&shell.arns_cwd, if d.is_empty() { "/" } else { d }),
                                None => shell.arns_cwd.clone(),
                            };
                            crate::ramfs::list_dir(&target_dir)
                                .into_iter()
                                .map(|(n, _, is_dir)| (n, is_dir))
                                .collect()
                        };
                        let matches: Vec<(&str, bool)> = entries
                            .iter()
                            .map(|(n, d)| (n.as_str(), *d))
                            .filter(|(n, _)| n.to_ascii_lowercase().starts_with(&prefix_low))
                            .collect();
                        let build_out = |name: &str, is_dir: bool| -> String {
                            let mut s = String::from(before_last_sp);
                            s.push(' ');
                            if let Some(dp) = dir_prefix {
                                s.push_str(dp);
                                s.push('/');
                            }
                            s.push_str(name);
                            if is_dir {
                                s.push('/');
                            }
                            s
                        };
                        if matches.len() == 1 {
                            Some(build_out(matches[0].0, matches[0].1))
                        } else if matches.len() > 1 {
                            let first = matches[0].0.as_bytes();
                            let mut lcp = first.len();
                            for (m, _) in &matches[1..] {
                                let mb = m.as_bytes();
                                let mut k = 0;
                                while k < lcp && k < mb.len() && first[k].eq_ignore_ascii_case(&mb[k]) {
                                    k += 1;
                                }
                                lcp = k;
                            }
                            if lcp > file_prefix.len() {
                                Some(build_out(&matches[0].0[..lcp], false))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        let matches: Vec<&str> = COMMANDS
                            .iter()
                            .copied()
                            .filter(|c| c.starts_with(current))
                            .collect();
                        if matches.len() == 1 {
                            Some(matches[0].to_string())
                        } else {
                            None
                        }
                    };
                    if let Some(new_str) = completed {
                        shell.ed.set_text(new_str.as_bytes());
                        redraw = Some((shell.ed.buf.clone(), shell.ed.cursor, prev_len));
                    }
                }
            }
            if let Some((buf, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input_selected(current_prompt_len(), &buf, cursor, prev_len, None);
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            let mut redraw: Option<(Vec<u8>, usize, usize)> = None;
            {
                let mut shell = SHELL.lock();
                let count = shell.history.len();
                if count > 0 {
                    let prev_len = shell.ed.buf.len();
                    let next = match shell.history_nav {
                        None => 0,
                        Some(n) => (n + 1).min(count - 1),
                    };
                    shell.history_nav = Some(next);
                    shell.load_history(next);
                    redraw = Some((shell.ed.buf.clone(), shell.ed.cursor, prev_len));
                }
            }
            if let Some((buf, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input_selected(current_prompt_len(), &buf, cursor, prev_len, None);
            }
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            vga_buffer::scroll_view(12);
            return;
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            vga_buffer::scroll_view(-12);
            return;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            let mut redraw: Option<(Vec<u8>, usize, usize)> = None;
            {
                let mut shell = SHELL.lock();
                if let Some(n) = shell.history_nav {
                    let prev_len = shell.ed.buf.len();
                    if n == 0 {
                        shell.history_nav = None;
                        shell.ed.set_text(b"");
                    } else {
                        let next = n - 1;
                        shell.history_nav = Some(next);
                        shell.load_history(next);
                    }
                    redraw = Some((shell.ed.buf.clone(), shell.ed.cursor, prev_len));
                }
            }
            if let Some((buf, cursor, prev_len)) = redraw {
                vga_buffer::redraw_input_selected(current_prompt_len(), &buf, cursor, prev_len, None);
            }
        }
        other => {
            vga_buffer::snap_to_bottom();
            let mut redraw: Option<(Vec<u8>, usize, usize, Option<(usize, usize)>)> = None;
            {
                let mut shell = SHELL.lock();
                let prev_len = shell.ed.buf.len();
                if shell.ed.handle_edit_key(other) {
                    shell.history_nav = None;
                    redraw = Some((
                        shell.ed.buf.clone(),
                        shell.ed.cursor,
                        prev_len,
                        shell.ed.selection(),
                    ));
                }
            }
            if let Some((buf, cursor, prev_len, sel)) = redraw {
                vga_buffer::redraw_input_selected(current_prompt_len(), &buf, cursor, prev_len, sel);
            }
        }
    }
}

pub fn remote_prompt() -> String {
    prompt_string(&SHELL.lock())
}

pub fn exec_remote(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let cmd = trimmed.split_once(' ').map(|(c, _)| c).unwrap_or(trimmed);
    if matches!(
        cmd,
        "wm" | "snake"
            | "breakout"
            | "paint"
            | "blackhole"
            | "bh"
            | "gargantua"
            | "galaxy"
            | "space"
            | "nebula"
            | "mandelbulb"
            | "bulb"
            | "fluid"
            | "smoke"
            | "pathtrace"
            | "pt"
            | "mandel"
            | "fire"
            | "matrix"
            | "raycast"
            | "sand"
            | "seigneurie"
            | "gb"
            | "gameboy"
            | "bytebeat"
            | "bb"
            | "speak"
            | "tts"
            | "dither"
            | "ditherboy"
            | "miner"
            | "btc"
            | "hasher"
            | "hash"
            | "checksum"
            | "piano"
            | "edit"
            | "sheet"
            | "excel"
            | "hex"
            | "hexdump"
            | "htop"
            | "top"
            | "sort"
            | "sortviz"
            | "video"
            | "playvid"
            | "view"
            | "raster"
            | "graph"
            | "browse"
            | "web"
            | "httpd"
            | "ftpd"
            | "sshd"
            | "gfx"
            | "clear"
    ) {
        if cmd == "clear" {
            return String::from("\x1b[2J\x1b[H");
        }
        return alloc::format!(
            "'{}' is an interactive local app/server and cannot run over SSH.\n",
            cmd
        );
    }
    let expanded = SHELL.lock().expand_env(trimmed);
    vga_buffer::start_capture();
    execute(&expanded);
    vga_buffer::stop_capture()
}

/// Execute a shell command line directly on the local console (used by ArnsScript `shell "..."`).
pub fn run_command_line(line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let expanded = SHELL.lock().expand_env(trimmed);
    execute(&expanded);
}

/// Render a clean, auto-sized ASCII box table to the console (also works over SSH).
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    if headers.is_empty() {
        return;
    }
    let ncols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(ncols) {
            if cell.len() > widths[i] {
                widths[i] = cell.len();
            }
        }
    }

    // Clamp last column if table exceeds console width
    let (screen_cols, _) = vga_buffer::dims();
    let border_overhead = 1 + ncols * 3; // '|' + " cell |" per col
    let total_w: usize = border_overhead + widths.iter().sum::<usize>();
    if total_w > screen_cols && screen_cols > border_overhead + 8 {
        let excess = total_w - screen_cols;
        let last = ncols - 1;
        widths[last] = widths[last].saturating_sub(excess).max(8);
    }

    let build_rule = |left: char, mid: char, right: char| -> String {
        let mut s = String::with_capacity(screen_cols * 3);
        s.push(left);
        for (idx, &w) in widths.iter().enumerate() {
            for _ in 0..(w + 2) {
                s.push('─');
            }
            s.push(if idx + 1 == ncols { right } else { mid });
        }
        s
    };

    let top_rule = build_rule('┌', '┬', '┐');
    let mid_rule = build_rule('├', '┼', '┤');
    let bot_rule = build_rule('└', '┴', '┘');

    // Top border
    vga_buffer::set_color(Color::Cyan, Color::Black);
    println!("{}", top_rule);

    // Header row (styled with dark blue background so headers pop!)
    print!("│");
    for (i, h) in headers.iter().enumerate() {
        let w = widths[i];
        let text = if h.len() > w { &h[..w] } else { *h };
        vga_buffer::set_color(Color::Yellow, Color::Blue);
        print!(" {:<width$} ", text, width = w);
        vga_buffer::set_color(Color::Cyan, Color::Black);
        print!("│");
    }
    println!();
    println!("{}", mid_rule);

    // Data rows
    for row in rows {
        vga_buffer::set_color(Color::Cyan, Color::Black);
        print!("│");
        for i in 0..ncols {
            let w = widths[i];
            let raw = row.get(i).map(|s| s.as_str()).unwrap_or("");
            let text = if raw.len() > w { &raw[..w] } else { raw };
            let col = if i == 0 {
                Color::LightCyan
            } else if raw == "RUNNING" {
                Color::LightGreen
            } else if raw == "STOPPED" {
                Color::DarkGray
            } else {
                Color::White
            };
            vga_buffer::set_color(col, Color::Black);
            print!(" {:<width$} ", text, width = w);
            vga_buffer::set_color(Color::Cyan, Color::Black);
            print!("│");
        }
        println!();
    }

    // Bottom border
    vga_buffer::set_color(Color::Cyan, Color::Black);
    println!("{}", bot_rule);
    vga_buffer::clear_color();
}

fn print_help_table(title: &str, entries: &[(&str, &str)]) {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== {} ===", title);
    vga_buffer::clear_color();
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|(c, d)| alloc::vec![(*c).to_string(), (*d).to_string()])
        .collect();
    print_table(&["Command", "Description"], &rows);
}

fn parse_quoted_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        if b[i] == b'"' {
            i += 1;
            let start = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            out.push(core::str::from_utf8(&b[start..i]).unwrap_or("").to_string());
            if i < b.len() && b[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            while i < b.len() && !b[i].is_ascii_whitespace() {
                i += 1;
            }
            out.push(core::str::from_utf8(&b[start..i]).unwrap_or("").to_string());
        }
    }
    out
}

/// Split a shell line on unquoted `;` or `&&`, returning `(segment, require_prev_ok)`.
fn split_chained_commands(line: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;
    let mut next_req_ok = false;

    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
            i += 1;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
            i += 1;
        } else if !in_sq && !in_dq && ch == b';' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push((seg.to_string(), next_req_ok));
            }
            next_req_ok = false;
            i += 1;
            start = i;
        } else if !in_sq && !in_dq && ch == b'&' && i + 1 < b.len() && b[i + 1] == b'&' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push((seg.to_string(), next_req_ok));
            }
            next_req_ok = true;
            i += 2;
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push((tail.to_string(), next_req_ok));
    }
    out
}

/// Split a single chained segment on unquoted `|`, returning pipeline stages.
fn split_pipeline(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let b = line.as_bytes();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut in_sq = false;
    let mut in_dq = false;

    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
        } else if !in_sq && !in_dq && ch == b'|' {
            let seg = line[start..i].trim();
            if !seg.is_empty() {
                out.push(seg.to_string());
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        out.push(tail.to_string());
    }
    out
}

/// Parse trailing unquoted `>` (overwrite) or `>>` (append) redirection from a command stage.
/// Returns `(command_without_redirect, Option<(target_path, append)>)`.
fn split_redirect(stage: &str) -> (&str, Option<(&str, bool)>) {
    let b = stage.as_bytes();
    let mut in_sq = false;
    let mut in_dq = false;
    let mut i = 0usize;
    while i < b.len() {
        let ch = b[i];
        if ch == b'\'' && !in_dq {
            in_sq = !in_sq;
        } else if ch == b'"' && !in_sq {
            in_dq = !in_dq;
        } else if !in_sq && !in_dq && ch == b'>' {
            let append = i + 1 < b.len() && b[i + 1] == b'>';
            let target_start = if append { i + 2 } else { i + 1 };
            let target = stage[target_start..].trim().trim_matches('"');
            let left = stage[..i].trim();
            if !left.is_empty() && !target.is_empty() {
                return (left, Some((target, append)));
            }
            break;
        }
        i += 1;
    }
    (stage, None)
}

fn write_redirect_output(target: &str, data: &str, append: bool) {
    let (in_fat, fat_cwd) = cwd_is_fat32();
    if let Some(sub) = target.strip_prefix("/fat/") {
        let p = resolve_fat_path("/", sub);
        let mut final_bytes = if append {
            crate::fat32::read_file(&p).unwrap_or_default()
        } else {
            Vec::new()
        };
        final_bytes.extend_from_slice(data.as_bytes());
        if let Err(e) = crate::fat32::write_file(&p, &final_bytes) {
            println!("redirect error: {}", e);
        }
    } else if in_fat {
        let p = resolve_fat_path(&fat_cwd, target);
        let mut final_bytes = if append {
            crate::fat32::read_file(&p).unwrap_or_default()
        } else {
            Vec::new()
        };
        final_bytes.extend_from_slice(data.as_bytes());
        if let Err(e) = crate::fat32::write_file(&p, &final_bytes) {
            println!("redirect error: {}", e);
        }
    } else {
        let path = resolve_arns_path(target);
        if append {
            let mut existing = crate::ramfs::read(&path).unwrap_or_default();
            existing.extend_from_slice(data.as_bytes());
            crate::ramfs::write(&path, &existing);
        } else {
            crate::ramfs::write(&path, data.as_bytes());
        }
    }
}

fn run_pipe_filter(cmd: &str, arg: &str, stdin: &str) -> bool {
    match cmd {
        "grep" => {
            let pat = arg.trim().trim_matches('"');
            if pat.is_empty() {
                println!("Usage: <cmd> | grep <pattern>");
                return true;
            }
            let pat_low = pat.to_ascii_lowercase();
            let is_re = pat.len() >= 2 && pat.starts_with('/') && pat.ends_with('/');
            for line in stdin.lines() {
                let matched = if is_re {
                    match_pattern(pat, line)
                } else {
                    line.to_ascii_lowercase().contains(&pat_low)
                };
                if matched {
                    println!("{}", line);
                }
            }
            true
        }
        "head" => {
            let n = arg.trim().trim_start_matches("-n").trim().parse::<usize>().unwrap_or(10);
            for line in stdin.lines().take(n) {
                println!("{}", line);
            }
            true
        }
        "tail" => {
            let n = arg.trim().trim_start_matches("-n").trim().parse::<usize>().unwrap_or(10);
            let lines: Vec<&str> = stdin.lines().collect();
            let start = lines.len().saturating_sub(n);
            for line in &lines[start..] {
                println!("{}", line);
            }
            true
        }
        "wc" => {
            let lines = stdin.lines().count();
            let words = stdin.split_whitespace().count();
            let bytes = stdin.len();
            if arg.trim() == "-l" {
                println!("{}", lines);
            } else {
                println!("  {} lines  {} words  {} bytes", lines, words, bytes);
            }
            true
        }
        "sort" => {
            let mut lines: Vec<&str> = stdin.lines().collect();
            if arg.trim() == "-r" {
                lines.sort_by(|a, b| b.cmp(a));
            } else {
                lines.sort();
            }
            for line in lines {
                println!("{}", line);
            }
            true
        }
        "cat" => {
            print!("{}", stdin);
            true
        }
        "tee" => {
            let target = arg.trim().trim_matches('"');
            if !target.is_empty() {
                write_redirect_output(target, stdin, false);
            }
            print!("{}", stdin);
            true
        }
        "say" => {
            let full = if arg.trim().is_empty() {
                alloc::format!("\"{}\"", stdin.replace('\n', " "))
            } else {
                alloc::format!("{} \"{}\"", arg.trim(), stdin.replace('\n', " "))
            };
            crate::speak::run_say(&full);
            true
        }
        _ => false,
    }
}

fn execute_pipeline(segment: &str) -> bool {
    let stages = split_pipeline(segment);
    if stages.is_empty() {
        return true;
    }

    let mut pipe_data: Option<String> = None;
    let last_idx = stages.len() - 1;
    let mut ok = true;

    for (idx, raw_stage) in stages.iter().enumerate() {
        let is_last = idx == last_idx;
        let (stage_cmd, redir) = if is_last {
            split_redirect(raw_stage)
        } else {
            (raw_stage.as_str(), None)
        };

        let need_capture = !is_last || redir.is_some();
        if need_capture {
            vga_buffer::start_capture();
        }

        let (cmd, arg) = match stage_cmd.split_once(' ') {
            Some((c, a)) => (c, a.trim()),
            None => (stage_cmd, ""),
        };

        if let Some(ref stdin_str) = pipe_data {
            if !run_pipe_filter(cmd, arg, stdin_str) {
                execute_single(stage_cmd);
            }
        } else {
            execute_single(stage_cmd);
        }

        if need_capture {
            let captured = vga_buffer::stop_capture();
            if captured.starts_with("Unknown command:") || captured.starts_with("File not found:") {
                ok = false;
            }
            if let Some((target, append)) = redir {
                write_redirect_output(target, &captured, append);
            } else {
                pipe_data = Some(captured);
            }
        }
    }
    ok
}

fn execute(line: &str) {
    let line = line.trim();
    if line.is_empty() {
        return;
    }
    // Check for chained commands (`;` / `&&`) or pipes/redirections (`|` / `>` / `>>`)
    let chains = split_chained_commands(line);
    if chains.len() > 1 {
        let mut prev_ok = true;
        for (seg, req_ok) in chains {
            if req_ok && !prev_ok {
                break;
            }
            prev_ok = execute_pipeline(&seg);
        }
        return;
    }
    let stages = split_pipeline(line);
    let (_, has_redir) = split_redirect(line);
    if stages.len() > 1 || has_redir.is_some() {
        let _ = execute_pipeline(line);
        return;
    }
    execute_single(line);
}

fn execute_single(line: &str) {
    let line = line.trim();
    // Background thread execution: `<cmd> &` or `bg <cmd>`
    let bg_cmd: Option<&str> = if let Some(rest) = line.strip_suffix(" &") {
        Some(rest.trim())
    } else if let Some(rest) = line.strip_prefix("bg ") {
        Some(rest.trim())
    } else {
        None
    };
    if let Some(inner) = bg_cmd {
        if inner.is_empty() {
            println!("Usage: bg <command>  or  <command> &");
            return;
        }
        let first = inner.split_once(' ').map(|(c, _)| c).unwrap_or(inner);
        if matches!(
            first,
            "wm" | "snake" | "breakout" | "paint" | "mandel" | "fire" | "matrix"
                | "raycast" | "sand" | "seigneurie" | "gb" | "gameboy" | "bytebeat" | "bb" | "speak" | "tts" | "dither" | "ditherboy" | "miner" | "btc" | "hasher" | "hash" | "checksum" | "piano" | "edit" | "sheet" | "excel"
                | "hex" | "hexdump" | "htop" | "top" | "sort" | "sortviz" | "video" | "playvid" | "view" | "raster"
                | "graph" | "browse" | "web" | "gfx" | "clear" | "reboot" | "panic"
        ) {
            println!("'{}' is an interactive/fullscreen app and cannot run in a background thread.", first);
            return;
        }
        let cmd_owned = inner.to_string();
        let label = if inner.len() > 28 { &inner[..28] } else { inner };
        let tid = crate::sched::spawn(label, move || {
            execute(&cmd_owned);
        });
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!("[bg] Started TID {} ('{}')", tid, inner);
        vga_buffer::clear_color();
        return;
    }
    if line.is_empty() {
        return;
    }

    let (cmd, arg) = match line.split_once(' ') {
        Some((c, a)) => (c, a.trim()),
        None => (line, ""),
    };

    match cmd {
        "table" => {
            let parts = parse_quoted_args(arg);
            if parts.is_empty() {
                println!("Usage: table \"Col1|Col2\" \"Val1|Val2\" ...");
                return;
            }
            let headers: Vec<&str> = parts[0].split('|').map(|s| s.trim()).collect();
            let rows: Vec<Vec<String>> = parts[1..]
                .iter()
                .map(|r| r.split('|').map(|s| s.trim().to_string()).collect())
                .collect();
            print_table(&headers, &rows);
        }
        "help" => {
            match arg {
                "sys" => print_help_table(
                    "SYSTEM & HARDWARE",
                    &[
                        ("about / fetch", "System info / Neofetch summary"),
                        ("htop / top", "ArnsTop live HD CPU/RAM/Disk & service monitor"),
                        ("ps / kill <tid>", "List live kernel threads / terminate thread"),
                        ("bg <cmd> / & / spawn", "Run command in background thread / spawn demo"),
                        ("cpuid / lspci", "CPU brand & features / PCI bus scan"),
                        ("lsblk / lsusb", "AHCI SATA, ATA & USB 2.0 EHCI drives"),
                        ("service <cmd>", "Background services (httpd|ftpd|sshd|netd|autosave)"),
                        ("df / mem", "ArnsFS disk & dynamic physical RAM heap stats"),
                        ("bench", "CPU, RAM & fixed-point cycle benchmarks"),
                        ("uptime / date / time", "Uptime, hardware RTC date/time & timezone (tz)"),
                        ("res / font / keymap", "Live display resolution, font & keyboard layout"),
                        ("clear / splash", "Clear console / show splash logo"),
                        ("panic / reboot", "Trigger panic demo / reboot system"),
                    ],
                ),
                "net" => print_help_table(
                    "NETWORKING & SERVERS",
                    &[
                        ("net / dhcp", "Ethernet NIC status / DHCP lease"),
                        ("ping / nslookup", "ICMP ping / UDP DNS lookup"),
                        ("curl / httpget", "HTTP/HTTPS (TLS 1.3) fetch (-o file)"),
                        ("speedtest [kb]", "HTTPS TLS 1.3 latency & throughput test"),
                        ("httpd [port]", "Live Web Control Center (TCP :80)"),
                        ("ftpd [port]", "RFC 959 FTP Server (TCP :21, PASV :2122)"),
                        ("sshd [port]", "Pure-Rust SSH-2 Server (TCP :22, ECDH-P256)"),
                        ("browse [url]", "ArnsWeb HD graphical HTML/HTTPS browser"),
                        ("torrent <file|url>", "BitTorrent client (BEP 3 / tracker / peer wire)"),
                    ],
                ),
                "ai" => print_help_table(
                    "LOCAL AI & LLM",
                    &[
                        ("ai / llm", "ArnsAI local GGUF/transformer inference & chat"),
                        ("speak <text>", "ArnsSpeak offline formant TTS synthesizer"),
                    ],
                ),
                "audio" => print_help_table(
                    "AUDIO & SYNTH",
                    &[
                        ("audio", "Audio subsystem status (HDA / AC'97 / PC Spk)"),
                        ("audio vol <0-100>", "Set 16-bit stereo master volume"),
                        ("audio demo / stop", "Play 16-bit synth demo / stop audio"),
                        ("play <file|stop>", "WAV / MP3 / FLAC / QOA / AIFF / AU / AAZ1"),
                        ("aaz <in.wav>", "Encode WAV to ArnsAudioZip (.aaz 4:1)"),
                        ("piano", "HD oscilloscope + 16-bit stereo synth piano"),
                        ("beep <hz> <ms>", "PC Speaker tone (sound on|off / mute)"),
                    ],
                ),
                "shell" => print_help_table(
                    "SHELL, TABLES & MATH",
                    &[
                        ("echo <text>", "Print text (supports $VAR)"),
                        ("table \"H1|H2\" ...", "Render a pixel-perfect HD table"),
                        ("set K=V / env", "Set, unset, or list environment variables"),
                        ("history", "Command history (PgUp/PgDn/Wheel scrolls)"),
                        ("color <name>", "white, cyan, green, yellow, red, pink"),
                        ("scale <1|1.5|2>", "Set HD console text scale"),
                        ("calc <expr>", "Evaluate math (e.g. calc 2^10 + 42)"),
                        ("crunch <mode>", "pi, factor, primes, fib, collatz"),
                        ("graph <expr>", "Plot f(x) in HD"),
                    ],
                ),
                "files" => print_help_table(
                    "FILES, FOLDERS & ARNSSCRIPT",
                    &[
                        ("cd <dir|/usb|/fat>", "Change directory (ArnsFS, /usb, /fat, ..)"),
                        ("pwd / mkdir / rmdir", "Show path / create or remove folders"),
                        ("mv / rename", "Move/rename files or folders (glob/regex)"),
                        ("ls [glob|/re/]", "List current folder (supports *, ?, /regex/)"),
                        ("cat / grep", "Print file(s) / regex search across files"),
                        ("touch / write / rm", "Create, write, append, mkfile, rm (glob/re)"),
                        ("edit <file>", "ArnsEdit 2.0 HD code editor (ArnsFS & FAT32)"),
                        ("hex <file> [> out]", "ArnsHex HD hex viewer & hexdump export"),
                        ("run / arns", "ArnsScript 2.0: run <f.as> [args], run -e \"code\", or REPL"),
                        ("sync", "Flush ArnsFS to AHCI/ATA disk"),
                        ("arnsmpeg / ffmpeg", "Universal media transcoder & compressor (Img/Aud/AVI/.az)"),
                        ("zip / unzip", "ArnsZip (.az) LZ77 + CRC32 (glob/regex)"),
                        ("getexif <file>", "EXIF/JPEG/PNG/BMP/IAZ/WAV/MP3/AAZ1 (glob)"),
                        ("fat32 / ntfs <cmd>", "FAT32 / NTFS admin CLI (info|mount|import|export)"),
                        ("exec <elf>", "Execute a Ring 3 x86_64 ELF user binary"),
                        ("compile <in.as> [out]", "Compile ArnsScript to native x86_64 Ring 3 ELF64"),
                        ("asm <in.asm> [out]", "Assemble x86_64 assembly to Ring 3 ELF64"),
                    ],
                ),
                "gfx" => print_help_table(
                    "GRAPHICS, WM & APPS",
                    &[
                        ("wm", "ArnsWM 2.0 native HD desktop environment"),
                        ("sheet / excel", "ArnsSheet HD spreadsheet (formulas + CSV)"),
                        ("sort [image]", "ArnsSortViz HD numbers & image sorting visualizer"),
                        ("video <file>", "ArnsVideo HD (4K/1080p30 H.264, MPEG-1, MJPEG + AAC/MP3/PCM)"),
                        ("view [file|dir]", "ArnsView 3.0 HD photo studio, gallery, filters & histogram"),
                        ("explorer / fm", "ArnsExplorer HD dual-pane file manager (ArnsFS/FAT32/NTFS)"),
                        ("play [file|stop]", "ArnsPlayer HD 2.0 audio player & real-time visualizer"),
                        ("ss / screenshot", "Super-HD PNG/JPG/IAZ/BMP screenshot (F12 / Shift+F12=JPG)"),
                        ("paint [file]", "ArnsPaint HD pixel-art (.iaz & .bmp)"),
                        ("fonted", "ArnsFontEd 8x8 bitmap font editor"),
                        ("browse [url]", "ArnsWeb HD HTML/HTTPS browser"),
                        ("raster", "ArnsRasterPlayground GDI BitBlt/PatBlt 60 FPS"),
                        ("blackhole", "General Relativity Schwarzschild Black Hole (bh / gargantua)"),
                        ("galaxy", "3D Volumetric Spiral Galaxy & Nebula Raymarcher (space / nebula)"),
                        ("mandelbulb", "3D Mandelbulb SDF Fractal Raymarcher (bulb)"),
                        ("fluid", "Real-Time Navier-Stokes Neon Fluid Simulator (smoke)"),
                        ("pathtrace", "Progressive SMP Path Tracer w/ Volumetric Godrays (pt)"),
                        ("mandel", "HD Mandelbrot fractal (128-bit & 256-bit)"),
                        ("matrix / fire", "HD Matrix rain / DOOM fire effect"),
                        ("gfx / fps", "Graphics demo / FPS overlay toggle"),
                    ],
                ),
                "games" => print_help_table(
                    "GAMES & SANDBOX",
                    &[
                        ("snake", "Classic HD Snake game"),
                        ("breakout", "HD Breakout (PS/2 Mouse / A-D)"),
                        ("raycast", "3D Wolfenstein raycaster (Q16.16 fixed-point)"),
                        ("sand", "HD Falling Sand physics sandbox"),
                        ("seigneurie", "La Seigneurie — Nouvelle-France (1665) sim"),
                        ("gb / gameboy", "ArnsGB — Pure-Rust Game Boy (DMG) emulator (.gb/.sav)"),
                        ("bytebeat / bb", "ArnsByteBeat Studio — Real-time ByteBeat synth & fractal"),
                        ("speak / tts / say", "ArnsSpeak — Pure-Rust Klatt-80 FR/EN speech & singing synth"),
                        ("dither / ditherboy", "ArnsDither — DitherBoy retro dithering & palette studio"),
                        ("miner / btc", "ArnsMiner — Multi-core SMP Bitcoin SHA-256d & Stratum miner"),
                        ("hasher / hash", "ArnsHasher — 8-algorithm file hasher, comparator & verifier"),
                        ("js <code|file.js>", "ArnsJS — Pure-Rust QuickJS ES2023+ JavaScript engine"),
                        ("piano", "HD oscilloscope + 16-bit stereo synth piano"),
                    ],
                ),
                _ => {
                    vga_buffer::set_color(Color::LightCyan, Color::Black);
                    println!("=== ArnsOS v{} Command Reference (use 'help <category>') ===", env!("CARGO_PKG_VERSION"));
                    vga_buffer::clear_color();
                    let rows = alloc::vec![
                        alloc::vec![
                            String::from("sys"),
                            String::from("about fetch cpuid lspci lsblk lsusb service df mem bench uptime date res font keymap clear reboot"),
                        ],
                        alloc::vec![
                            String::from("net"),
                            String::from("net dhcp ping nslookup curl speedtest torrent httpd ftpd sshd browse"),
                        ],
                        alloc::vec![
                            String::from("ai"),
                            String::from("ai llm (GGUF v2/v3 local LLM: AVX-512F/AVX2+FMA3/SSE2, Q4_0/Q8_0/Q4_K/Q5_K/Q6_K)"),
                        ],
                        alloc::vec![
                            String::from("audio"),
                            String::from("audio play aaz piano beep sound mute"),
                        ],
                        alloc::vec![
                            String::from("files"),
                            String::from("cd pwd mkdir rmdir mv ls cat grep touch write append rm edit hex exec run sync arnsmpeg zip unzip getexif fat32 ntfs"),
                        ],
                        alloc::vec![
                            String::from("shell"),
                            String::from("echo table set unset env history color scale calc crunch graph locale"),
                        ],
                        alloc::vec![
                            String::from("gfx"),
                            String::from("wm sheet view paint ss screenshot video raster mandel matrix fire gfx fps"),
                        ],
                        alloc::vec![
                            String::from("games"),
                            String::from("snake breakout raycast sand seigneurie gb piano"),
                        ],
                    ];
                    print_table(&["Category", "Commands"], &rows);
                }
            }
            return;
        }
        "__help_legacy" => match arg {
            "sys" => {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("--- SYSTEM ---");
                vga_buffer::clear_color();
                println!("  about           - System info");
                println!("  fetch           - Neofetch-style system summary");
                println!("  cpuid           - Show CPU vendor, brand & features");
                println!("  lspci           - Scan and list PCI devices");
                println!("  lsblk           - List AHCI SATA & ATA storage devices");
                println!("  net             - Show Ethernet NIC, IP, Gateway, DNS & ARP cache");
                println!("  ping <ip|host>  - Send ICMP Echo Requests (ARP + DNS + IPv4)");
                println!("  nslookup <host> - Resolve domain name via UDP DNS (port 53)");
                println!("  dhcp            - Request IP/GW/DNS from router via DHCP");
                println!("  curl / httpget  - Fetch HTTP/HTTPS (TLS 1.3) URL (-o file)");
                println!("  browse [url]    - ArnsWeb HD graphical HTML/HTTPS web browser");
                println!("  httpd [port]    - Start ArnsHTTPD live web server (default port 80)");
                println!("  speedtest [kb]  - Run HTTPS TLS 1.3 network latency & throughput test");
                println!("  bench           - Run CPU & RAM cycle benchmarks");
                println!("  mem             - Show kernel heap usage");
                println!("  uptime          - Show time since boot");
                println!("  date / time / tz - Show RTC date/time & set persistent timezone");
                println!("  beep <hz> <ms>  - Play a PC speaker beep");
                println!("  sound <on|off>  - Enable/disable sound (or 'mute')");
                println!("  clear / splash  - Clear screen / show splash logo");
                println!("  reboot          - Reboot the system");
            }
            "shell" => {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("--- SHELL & MATH ---");
                vga_buffer::clear_color();
                println!("  echo <text>     - Print text (supports $VAR)");
                println!("  set K=V / env   - Set or list env vars (unset K)");
                println!("  history         - Show command history (Tab completes)");
                println!("  color <name>    - white, cyan, green, yellow, red, pink");
                println!("  scale <1|1.5|2> - Set console text scale");
                println!("  calc <expr>     - Evaluate math (e.g. calc 2^10 + 42)");
                println!("  crunch <mode>   - pi, factor, primes, fib, collatz");
                println!("  graph <expr>    - Plot f(x) in Mode 13h");
            }
            "files" => {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("--- FILES (RAMFS) ---");
                vga_buffer::clear_color();
                println!("  ls [glob|/re/]  - List files (supports *, ? and /regex/)");
                println!("  df              - Show ArnsFS disk & kernel heap space usage");
                println!("  grep <re> [f]   - Regex search in files (supports *, /regex/)");
                println!("  cat <f>         - Print file contents");
                println!("  touch <f>       - Create an empty file");
                println!("  write <f> <txt> - Overwrite file with text");
                println!("  append <f> <t>  - Append text to file");
                println!("  rm <f>          - Delete a file");
                println!("  edit <f>        - Full-screen editor (F2 save, Esc quit)");
                println!("  mkfile <f> <kb> - Create a <kb> KiB file in RAMFS");
                println!("  fat32 <cmd>     - FAT32 disk access (info|mount|ls|cat|write|mkdir|rm|import|export)");
                println!("  run <file.as>   - Run an ArnsScript program (see script_doc.txt)");
                println!("  zip / unzip <f> - ArnsZip (.az) LZ77 compression + CRC32");
                println!("  getexif <file>  - Extensive EXIF/TIFF/JFIF/PNG/BMP/IAZ metadata inspector");
            }
            "gfx" => {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("--- ANIMATIONS & GFX ---");
                vga_buffer::clear_color();
                println!("  matrix          - Matrix digital rain");
                println!("  fire            - Classic DOOM fire effect");
                println!("  gfx [fire|test] - VGA Mode 13h graphics demo");
                println!("  graph <expr>    - Plot f(x) in Mode 13h");
                println!("  wm              - Native HD Window Manager (mouse + windows)");
                println!("  mandel          - Interactive HD 32-bit Mandelbrot fractal");
                println!("  fps             - Toggle FPS counter overlay in GFX apps");
                println!("  paint [file]    - ArnsPaint HD (.iaz ArnsZip + .bmp export)");
                println!("  view <file>     - ArnsView HD image viewer (PNG/JPEG/BMP/IAZ/PPM)");
                println!("  browse [url]    - ArnsWeb HD graphical HTML/HTTPS web browser");
            }
            "games" => {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("--- GAMES & SANDBOX ---");
                vga_buffer::clear_color();
                println!("  snake           - Classic Snake game");
                println!("  piano           - Playable PC speaker piano");
                println!("  raycast         - 3D Wolfenstein-style raycaster");
                println!("  sand            - Falling Sand (PS/2 Mouse + HD)");
                println!("  breakout        - HD Breakout game (PS/2 Mouse / A-D)");
            }
            _ => {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("ArnsOS Commands (use 'help <category>' for details):");
                vga_buffer::set_color(Color::Yellow, Color::Black);
                print!("  sys   : ");
                vga_buffer::clear_color();
                println!("about fetch cpuid lspci lsblk net dhcp ping nslookup curl browse httpd speedtest bench mem uptime date time beep sound mute clear splash reboot");
                vga_buffer::set_color(Color::Yellow, Color::Black);
                print!("  shell : ");
                vga_buffer::clear_color();
                println!("echo set unset env history color scale calc crunch graph");
                vga_buffer::set_color(Color::Yellow, Color::Black);
                print!("  files : ");
                vga_buffer::clear_color();
                println!("ls df grep cat touch write append rm edit mkfile run sync zip unzip getexif fat32");
                vga_buffer::set_color(Color::Yellow, Color::Black);
                print!("  gfx   : ");
                vga_buffer::clear_color();
                println!("matrix fire gfx graph wm mandel paint view browse fps");
                vga_buffer::set_color(Color::Yellow, Color::Black);
                print!("  games : ");
                vga_buffer::clear_color();
                println!("snake piano raycast sand breakout");
            }
        },
        "calc" => {
            if arg.is_empty() {
                println!("Usage: calc <expr> (e.g. calc sin(pi/2) + 2^10)");
                return;
            }
            match crate::grapher::eval_const(arg) {
                Some(val) => {
                    let neg = val < 0;
                    let abs = val.unsigned_abs();
                    let int_part = abs >> 16;
                    let frac_4 = ((abs & 0xFFFF) * 10_000 + 32_768) >> 16;

                    let sign = if neg && (int_part > 0 || frac_4 > 0) { "-" } else { "" };
                    if frac_4 == 0 {
                        println!("= {}{}", sign, int_part);
                    } else {
                        // Enlève les zéros inutiles à droite (ex: 2.5000 -> 2.5)
                        let mut f = frac_4;
                        let mut digits = 4usize;
                        while f % 10 == 0 && digits > 1 {
                            f /= 10;
                            digits -= 1;
                        }
                        match digits {
                            1 => println!("= {}{}.{:01}", sign, int_part, f),
                            2 => println!("= {}{}.{:02}", sign, int_part, f),
                            3 => println!("= {}{}.{:03}", sign, int_part, f),
                            _ => println!("= {}{}.{:04}", sign, int_part, f),
                        }
                    }
                }
                None => {
                    println!("Invalid expression: '{}'", arg);
                }
            }
        }
        "about" => {
            let (fb_w, fb_h) = crate::fb::dimensions();
            println!("ArnsOS v{} - 64-bit freestanding Rust kernel", env!("CARGO_PKG_VERSION"));
            println!(
                "Arch: x86_64 | Video: HD {}x{} 32bpp | Input: PS/2 KB+Mouse",
                fb_w, fb_h
            );
        }
        "clear" => {
            vga_buffer::clear_screen();
        }
        "uptime" => {
            let ticks = interrupts::ticks();
            let seconds = ticks / interrupts::TIMER_HZ;
            let tenths = ((ticks % interrupts::TIMER_HZ) * 10) / interrupts::TIMER_HZ;
            println!("Uptime: {}.{}s ({} ticks @ {}Hz)", seconds, tenths, ticks, interrupts::TIMER_HZ);
        }
        "echo" => {
            println!("{}", arg);
        }
        "screenshot" | "ss" => {
            let parts: Vec<&str> = arg.split_whitespace().collect();
            let def_fmt = crate::fb::screenshot_default_format();
            if parts.first().copied() == Some("help") || parts.first().copied() == Some("-h") {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== ArnsOS Super-HD Screenshot ===");
                vga_buffer::clear_color();
                println!("  screenshot                         - Capture full native HD ({})", def_fmt.label());
                println!("  screenshot png | comp              - Lossless compressed PNG (universal)");
                println!("  screenshot jpg | jpeg              - High-quality JPEG Q92 (tiny 4K files)");
                println!("  screenshot iaz                     - Lossless ArnsZip compressed IAZ1");
                println!("  screenshot raw | bmp               - Uncompressed 24-bit raw BMP");
                println!("  screenshot <file.png|.jpg|.iaz|.bmp> - Save to custom path (format from ext)");
                println!("  screenshot delay <N> [fmt]         - Wait N seconds before capturing");
                println!("  screenshot mode <png|jpg|iaz|bmp>  - Set persistent default for F12 / PrintScreen");
                println!("Global Hotkey: F12 = default format ({}) | Shift+F12 = quick JPEG Q92", def_fmt.ext().to_ascii_uppercase());
            } else if parts.first().copied() == Some("mode") {
                match parts.get(1).copied().unwrap_or("").to_ascii_lowercase().as_str() {
                    "raw" | "bmp" | "uncompressed" => {
                        crate::fb::set_screenshot_default(crate::fb::ScreenshotFormat::Bmp, true);
                        println!("Screenshot default saved: RAW uncompressed BMP (.bmp)");
                    }
                    "png" | "comp" | "compressed" => {
                        crate::fb::set_screenshot_default(crate::fb::ScreenshotFormat::Png, true);
                        println!("Screenshot default saved: Lossless PNG (.png)");
                    }
                    "jpg" | "jpeg" => {
                        crate::fb::set_screenshot_default(crate::fb::ScreenshotFormat::Jpeg, true);
                        println!("Screenshot default saved: High-quality JPEG Q92 (.jpg)");
                    }
                    "iaz" => {
                        crate::fb::set_screenshot_default(crate::fb::ScreenshotFormat::Iaz, true);
                        println!("Screenshot default saved: Lossless ArnsZip IAZ1 (.iaz)");
                    }
                    _ => {
                        println!(
                            "Current default: {} (.{}) — use: screenshot mode <png|jpg|iaz|bmp>",
                            def_fmt.label(),
                            def_fmt.ext()
                        );
                    }
                }
            } else {
                let mut delay_sec: u64 = 0;
                let mut idx = 0usize;
                if parts.first().copied() == Some("delay") {
                    delay_sec = parts.get(1).and_then(|s| s.parse::<u64>().ok()).unwrap_or(3).min(30);
                    idx = 2;
                }
                let opt = parts.get(idx).copied().unwrap_or("");
                let (fmt, custom) = match opt {
                    "" => (def_fmt, None),
                    "raw" | "bmp" | "-raw" | "--raw" | "uncompressed" => (crate::fb::ScreenshotFormat::Bmp, None),
                    "png" | "comp" | "-c" | "--compressed" => (crate::fb::ScreenshotFormat::Png, None),
                    "jpg" | "jpeg" => (crate::fb::ScreenshotFormat::Jpeg, None),
                    "iaz" => (crate::fb::ScreenshotFormat::Iaz, None),
                    name => {
                        let lower = name.to_ascii_lowercase();
                        let f = if lower.ends_with(".bmp") {
                            crate::fb::ScreenshotFormat::Bmp
                        } else if lower.ends_with(".iaz") {
                            crate::fb::ScreenshotFormat::Iaz
                        } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                            crate::fb::ScreenshotFormat::Jpeg
                        } else {
                            crate::fb::ScreenshotFormat::Png
                        };
                        (f, Some(resolve_arns_path(name)))
                    }
                };
                if delay_sec > 0 {
                    println!("Capturing in {}s...", delay_sec);
                    let target_tick = interrupts::ticks() + delay_sec * interrupts::TIMER_HZ;
                    while interrupts::ticks() < target_tick {
                        x86_64::instructions::hlt();
                    }
                }
                match crate::fb::capture_screenshot(fmt, custom.as_deref()) {
                    Ok((path, w, h, sz)) => {
                        crate::sound::play_tone(1400, 35);
                        let raw_sz = w * h * 3 + 54;
                        vga_buffer::set_color(Color::LightGreen, Color::Black);
                        println!(
                            "Screenshot saved: '{}' ({}x{} | {} | {} vs {} raw)",
                            path,
                            w,
                            h,
                            fmt.label(),
                            fmt_size(sz as u64),
                            fmt_size(raw_sz as u64)
                        );
                        vga_buffer::clear_color();
                    }
                    Err(e) => println!("screenshot: {}", e),
                }
            }
        }
        "keymap" | "locale" => {
            let a = arg.trim().to_ascii_lowercase();
            match a.as_str() {
                "" => {
                    let cur = interrupts::get_locale();
                    vga_buffer::set_color(Color::LightCyan, Color::Black);
                    println!(
                        "Active keyboard locale: [{}] {}",
                        interrupts::locale_code(cur),
                        interrupts::locale_name(cur)
                    );
                    vga_buffer::clear_color();
                    println!("Available locales:");
                    println!("  keymap us   - US QWERTY (en-US)");
                    println!("  keymap ca   - Canadian French / Quebecois (fr-CA: Shift+6='?', Shift+2='\"', Shift+3='/')");
                    println!("  keymap fr   - French AZERTY (fr-FR)");
                }
                "us" | "en" | "en-us" | "qwerty" => {
                    interrupts::set_locale(interrupts::KeyboardLocale::Us);
                    println!("Keyboard locale set to: {}", interrupts::locale_name(interrupts::KeyboardLocale::Us));
                }
                "ca" | "cf" | "qc" | "fr-ca" | "ca-fr" => {
                    interrupts::set_locale(interrupts::KeyboardLocale::Ca);
                    println!("Keyboard locale set to: {}", interrupts::locale_name(interrupts::KeyboardLocale::Ca));
                }
                "fr" | "fr-fr" | "azerty" => {
                    interrupts::set_locale(interrupts::KeyboardLocale::Fr);
                    println!("Keyboard locale set to: {}", interrupts::locale_name(interrupts::KeyboardLocale::Fr));
                }
                _ => {
                    println!("Unknown locale '{}'. Use: keymap us | ca | fr", arg.trim());
                }
            }
        }
        "crunch" => {
                crate::crunch::run(arg);
        }
        "raycast" => {
            crate::raycast::start();
        }
        "sand" => {
            crate::sand::start();
        }
        "wm" => {
            crate::wm::start();
        }
        "explorer" | "files" | "fm" => {
            let cwd = SHELL.lock().arns_cwd.clone();
            crate::explorer::start(&cwd);
        }
        "view" => {
            let mut no_limit = false;
            let mut target = arg.trim();
            for flag in ["-no_limit", "--no_limit", "-no-limit", "--no-limit", "-f"] {
                if let Some(rest) = target.strip_prefix(flag) {
                    if rest.is_empty() || rest.starts_with(' ') {
                        no_limit = true;
                        target = rest.trim();
                        break;
                    }
                } else if let Some(rest) = target.strip_suffix(flag) {
                    if rest.ends_with(' ') {
                        no_limit = true;
                        target = rest.trim();
                        break;
                    }
                }
            }
            let (in_ntfs, ntfs_cwd) = cwd_is_ntfs();
            let (in_fat, fat_cwd) = cwd_is_fat32();
            if target.is_empty() {
                if in_ntfs {
                    crate::viewer::start_gallery_ntfs(&ntfs_cwd);
                } else if in_fat {
                    crate::viewer::start_gallery_fat32(&fat_cwd);
                } else {
                    let cwd = SHELL.lock().arns_cwd.clone();
                    crate::viewer::start_gallery_arns(&cwd);
                }
            } else if target.starts_with("http://") || target.starts_with("https://") || target.starts_with("/ntfs/") || target.starts_with("/fat/") {
                crate::viewer::start_with_opts(target, no_limit);
            } else if in_ntfs {
                crate::viewer::start_from_ntfs_with_opts(&ntfs_cwd, target, no_limit);
            } else if in_fat {
                crate::viewer::start_from_fat32_with_opts(&fat_cwd, target, no_limit);
            } else {
                let path = resolve_arns_path(target);
                if crate::ramfs::is_dir(&path) {
                    crate::viewer::start_gallery_arns(&path);
                } else {
                    crate::viewer::start_with_opts(&path, no_limit);
                }
            }
        }
        "blackhole" | "bh" | "gargantua" => {
            crate::blackhole::start();
        }
        "galaxy" | "space" | "nebula" => {
            crate::galaxy::start(arg);
        }
        "mandelbulb" | "bulb" => {
            crate::mandelbulb::start();
        }
        "fluid" | "smoke" => {
            crate::fluid::start();
        }
        "pathtrace" | "pt" => {
            crate::pathtrace::start();
        }
        "mandel" => {
            crate::mandel::start();
        }
        "breakout" => {
            crate::breakout::start();
        }
        "paint" => {
            crate::paint::start(arg);
        }
        "htop" | "top" => {
            crate::htop::start();
        }
        "video" | "playvid" => {
            if arg.is_empty() {
                println!("Usage: video <file.mp4 | .m3u8 | http(s)://url> [-j <json_field>] [-r <referer>] [--origin <origin>]");
                println!("Codecs: H.265/HEVC (8/10-bit SIMD), H.264/AVC (4K & 1080p30), MPEG-1, MJPEG + AAC/MP3/PCM");
            } else {
                let toks: Vec<&str> = arg.split_whitespace().collect();
                let mut target: Option<&str> = None;
                let mut json_field: Option<&str> = None;
                let mut referer: Option<&str> = None;
                let mut origin: Option<&str> = None;
                let mut ti = 0;
                while ti < toks.len() {
                    if (toks[ti] == "-j" || toks[ti] == "--json") && ti + 1 < toks.len() {
                        json_field = Some(toks[ti + 1]);
                        ti += 2;
                    } else if (toks[ti] == "-r" || toks[ti] == "--referer") && ti + 1 < toks.len() {
                        referer = Some(toks[ti + 1]);
                        ti += 2;
                    } else if toks[ti] == "--origin" && ti + 1 < toks.len() {
                        origin = Some(toks[ti + 1]);
                        ti += 2;
                    } else if target.is_none() {
                        target = Some(toks[ti]);
                        ti += 1;
                    } else {
                        ti += 1;
                    }
                }
                let t = target.unwrap_or(arg);
                if let Some(jkey) = json_field {
                    if let Some(body) = crate::http::fetch_body_with_headers(t, origin, referer) {
                        if let Some(val) = crate::http::extract_json_field(&body, jkey) {
                            let ref_owned = referer
                                .map(|s| s.to_string())
                                .or_else(|| crate::http::origin_from_url(t).map(|o| alloc::format!("{}/", o)));
                            crate::video::start_with_headers(&val, origin, ref_owned.as_deref());
                        } else {
                            println!("ArnsVideo: JSON field '{}' not found.", jkey);
                        }
                    } else {
                        println!("ArnsVideo: Failed to fetch JSON from '{}'.", t);
                    }
                } else if t.starts_with("http://") || t.starts_with("https://") {
                    crate::video::start_with_headers(t, origin, referer);
                } else {
                    let (in_ntfs, ncwd) = cwd_is_ntfs();
                    let (in_fat, cwd) = cwd_is_fat32();
                    if in_ntfs {
                        let p = resolve_fat_path(&ncwd, t);
                        crate::video::start_in_ntfs(t, &p);
                    } else if in_fat {
                        let p = resolve_fat_path(&cwd, t);
                        crate::video::start_in_fat32(t, &p);
                    } else {
                        let p = resolve_arns_path(t);
                        crate::video::start(&p);
                    }
                }
            }
        }
        "sort" | "sortviz" => {
            let mut no_limit = false;
            let mut target = arg.trim();
            for flag in ["-no_limit", "--no_limit", "-no-limit", "--no-limit", "-f"] {
                if let Some(rest) = target.strip_prefix(flag) {
                    if rest.is_empty() || rest.starts_with(' ') {
                        no_limit = true;
                        target = rest.trim();
                        break;
                    }
                } else if let Some(rest) = target.strip_suffix(flag) {
                    if rest.ends_with(' ') {
                        no_limit = true;
                        target = rest.trim();
                        break;
                    }
                }
            }
            let (in_fat, cwd) = cwd_is_fat32();
            if in_fat && !target.is_empty() {
                let p = resolve_fat_path(&cwd, target);
                crate::sortviz::start_in_fat32(target, &p, no_limit);
            } else if target.is_empty() {
                crate::sortviz::start("", no_limit);
            } else {
                let p = resolve_arns_path(target);
                crate::sortviz::start(&p, no_limit);
            }
        }
        "ps" => {
            let (threads, switches) = crate::sched::snapshot();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!(
                "=== Kernel Threads ({} active | {} context switches) ===",
                threads.len(),
                switches
            );
            vga_buffer::clear_color();
            let rows: Vec<Vec<String>> = threads
                .into_iter()
                .map(|t| {
                    alloc::vec![
                        alloc::format!("{}", t.tid),
                        t.state.to_string(),
                        alloc::format!("{}", t.cpu_ticks),
                        if t.stack_kib == 0 {
                            String::from("boot")
                        } else {
                            alloc::format!("{} KiB", t.stack_kib)
                        },
                        alloc::format!("{}s", t.uptime_secs),
                        t.name,
                    ]
                })
                .collect();
            print_table(&["TID", "State", "Ticks", "Stack", "Uptime", "Name"], &rows);
        }
        "kill" => {
            match arg.trim().parse::<u32>() {
                Ok(tid) => match crate::sched::kill(tid) {
                    Ok(name) => {
                        vga_buffer::set_color(Color::Yellow, Color::Black);
                        println!("Terminated TID {} ('{}').", tid, name);
                        vga_buffer::clear_color();
                    }
                    Err(e) => println!("kill error: {}", e),
                },
                Err(_) => println!("Usage: kill <tid>  (run 'ps' to see thread IDs)"),
            }
        }
        "spawn" => {
            let mut parts = arg.split_whitespace();
            let mode = parts.next().unwrap_or("demo");
            match mode {
                "demo" => {
                    let count = parts
                        .next()
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(3)
                        .clamp(1, 8);
                    for i in 1..=count {
                        let name = alloc::format!("worker_{}", i);
                        let tid = crate::sched::spawn(&name, move || {
                            let end = interrupts::ticks() + interrupts::TIMER_HZ * 15;
                            let mut acc: u64 = i as u64;
                            while interrupts::ticks() < end {
                                for k in 0..80_000u64 {
                                    acc = acc.wrapping_mul(6364136223846793005).wrapping_add(k);
                                }
                                core::hint::black_box(acc);
                                crate::sched::sleep_ticks(3);
                            }
                        });
                        println!("Spawned TID {} ('{}', 15s).", tid, name);
                    }
                    println!("Tip: run 'ps' or 'htop' to watch them run preemptively!");
                }
                "burn" => {
                    let secs = parts
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(10)
                        .clamp(1, 60);
                    let name = alloc::format!("cpu_burn_{}s", secs);
                    let tid = crate::sched::spawn(&name, move || {
                        let end = interrupts::ticks() + interrupts::TIMER_HZ * secs;
                        let mut x: u64 = 1;
                        while interrupts::ticks() < end {
                            x = x.wrapping_mul(2862933555777941757).wrapping_add(3037000493);
                            core::hint::black_box(x);
                        }
                    });
                    println!("Spawned heavy CPU thread TID {} ('{}'). Shell & htop stay responsive!", tid, name);
                }
                _ => {
                    println!("Usage: spawn <demo [1-8] | burn [secs]>");
                }
            }
        }
        "fetch" => {
            print_fetch();
        }
        "panic" => {
            panic!("Manual kernel panic triggered by user!");
        }
        "ai" | "llm" => {
            crate::ai::run(arg);
        }
        "fonted" => {
            let name = arg.trim();
            crate::fonted::run(if name.is_empty() { None } else { Some(name) });
        }
        "font" => {
            let trimmed = arg.trim();
            if trimmed.is_empty() {
                println!("Active OS font: {}", crate::font::current_name());
                println!("Usage:");
                println!("  font <default|bold|cyber|retro|thin>  - Switch live OS font preset");
                println!("  font load <file.afnt|psf|fnt>         - Load custom/PSF font file");
                println!("  font edit [file.afnt]                 - Open ArnsFont Studio HD editor");
            } else if trimmed == "edit" {
                crate::fonted::run(None);
            } else if let Some(rest) = trimmed.strip_prefix("edit ") {
                crate::fonted::run(Some(rest.trim()));
            } else if let Some(path) = trimmed.strip_prefix("load ") {
                let target = path.trim().trim_matches('"').trim_matches('\'');
                let data_opt = if target.starts_with("/fat/") {
                    crate::fat32::read_file(&target[4..]).ok()
                } else {
                    let (in_fat, fcwd) = {
                        let s = SHELL.lock();
                        (s.in_fat32, s.fat_cwd.clone())
                    };
                    if in_fat {
                        crate::fat32::read_file(&resolve_fat_path(&fcwd, target)).ok()
                    } else {
                        crate::ramfs::read(&resolve_arns_path(target))
                    }
                };
                match data_opt {
                    Some(bytes) => match crate::font::decode_font_bytes(&bytes) {
                        Ok(tbl) => {
                            crate::font::apply_table(&tbl, Some(target));
                            vga_buffer::clear_screen();
                            vga_buffer::set_color(Color::LightGreen, Color::Black);
                            println!("Loaded and applied font '{}' live across ArnsOS!", target);
                            vga_buffer::clear_color();
                        }
                        Err(e) => println!("font load: {}", e),
                    },
                    None => println!("font load: file not found: '{}'", target),
                }
            } else if crate::font::apply_preset(trimmed) {
                vga_buffer::clear_screen();
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!("Switched live OS font to preset '{}'!", crate::font::current_name());
                vga_buffer::clear_color();
            } else {
                println!("Unknown font preset '{}'. Try: default, bold, cyber, retro, thin, load <file>, edit [file]", trimmed);
            }
        }
        "res" | "resolution" => {
            let trimmed = arg.trim();
            if trimmed.is_empty() {
                let (w, h) = crate::fb::dimensions();
                println!("Current resolution: {}x{} (32bpp)", w, h);
                if let Some(vram) = crate::fb::bga_vram_bytes() {
                    println!("Adapter: Bochs/QEMU VBE ({} MiB VRAM) — live switching supported!", vram / (1024 * 1024));
                    println!("Usage: res <W>x<H>  (presets: 720p, 900p, 1080p, 1440p, 4k)");
                } else {
                    println!("Adapter: Fixed BIOS/UEFI GOP framebuffer.");
                }
            } else {
                let parsed = match trimmed {
                    "720p" => Some((1280usize, 720usize)),
                    "900p" => Some((1600, 900)),
                    "1080p" => Some((1920, 1080)),
                    "1440p" => Some((2560, 1440)),
                    "4k" | "2160p" => Some((3840, 2160)),
                    _ => trimmed
                        .split_once('x')
                        .or_else(|| trimmed.split_once('X'))
                        .and_then(|(ws, hs)| Some((ws.parse::<usize>().ok()?, hs.parse::<usize>().ok()?))),
                };
                match parsed {
                    Some((w, h)) => match crate::fb::set_resolution(w, h) {
                        Ok(()) => {
                            vga_buffer::clear_screen();
                            vga_buffer::set_color(Color::LightGreen, Color::Black);
                            println!("Display resolution switched live to {}x{} (32bpp WC)!", w, h);
                            vga_buffer::clear_color();
                        }
                        Err(e) => {
                            vga_buffer::set_color(Color::LightRed, Color::Black);
                            println!("res: {}", e);
                            vga_buffer::clear_color();
                        }
                    },
                    None => println!("Usage: res <W>x<H> | res 720p | 900p | 1080p | 1440p | 4k"),
                }
            }
        }
        "torrent" => {
            crate::net::torrent::run(arg);
        }
        "asm" => {
            if arg.is_empty() {
                println!("Usage: asm <source.asm> [out.elf]");
            } else {
                let mut parts = arg.split_whitespace();
                let src_arg = parts.next().unwrap_or("");
                let out_arg = parts.next();
                let bytes_opt = if let Some(sub) = src_arg.strip_prefix("/fat/") {
                    crate::fat32::read_file(sub).ok()
                } else {
                    crate::ramfs::read(&resolve_arns_path(src_arg)).or_else(|| crate::ramfs::read(src_arg))
                };
                match bytes_opt {
                    None => {
                        vga_buffer::set_color(Color::LightRed, Color::Black);
                        println!("asm: file not found: '{}'", src_arg);
                        vga_buffer::clear_color();
                    }
                    Some(bytes) => match core::str::from_utf8(&bytes) {
                        Err(_) => {
                            vga_buffer::set_color(Color::LightRed, Color::Black);
                            println!("asm: source file is not valid UTF-8");
                            vga_buffer::clear_color();
                        }
                        Ok(src) => match arns_cc::assemble_x86_64_to_elf(src) {
                            Ok(elf) => {
                                let out_name = if let Some(o) = out_arg {
                                    resolve_arns_path(o)
                                } else {
                                    let stem = src_arg.strip_suffix(".asm").unwrap_or(src_arg);
                                    resolve_arns_path(&alloc::format!("{}.elf", stem))
                                };
                                crate::ramfs::write(&out_name, &elf);
                                vga_buffer::set_color(Color::LightGreen, Color::Black);
                                println!(
                                    "asm: OK -> '{}' ({} bytes x86_64 ELF64). Run with: exec {}",
                                    out_name,
                                    elf.len(),
                                    out_name
                                );
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("asm error: {}", e);
                                vga_buffer::clear_color();
                            }
                        },
                    },
                }
            }
        }
        "compile" => {
            if arg.is_empty() {
                println!("Usage: compile <source.as> [out.elf]");
            } else {
                let mut parts = arg.split_whitespace();
                let src_arg = parts.next().unwrap_or("");
                let out_arg = parts.next();
                let bytes_opt = if let Some(sub) = src_arg.strip_prefix("/fat/") {
                    crate::fat32::read_file(sub).ok()
                } else {
                    crate::ramfs::read(&resolve_arns_path(src_arg)).or_else(|| crate::ramfs::read(src_arg))
                };
                match bytes_opt {
                    None => {
                        vga_buffer::set_color(Color::LightRed, Color::Black);
                        println!("compile: file not found: '{}'", src_arg);
                        vga_buffer::clear_color();
                    }
                    Some(bytes) => match core::str::from_utf8(&bytes) {
                        Err(_) => {
                            vga_buffer::set_color(Color::LightRed, Color::Black);
                            println!("compile: source file is not valid UTF-8");
                            vga_buffer::clear_color();
                        }
                        Ok(src) => match arns_cc::compile_arnsscript_to_elf(src) {
                            Ok(elf) => {
                                let out_name = if let Some(o) = out_arg {
                                    resolve_arns_path(o)
                                } else {
                                    let stem = src_arg.strip_suffix(".as").unwrap_or(src_arg);
                                    resolve_arns_path(&alloc::format!("{}.elf", stem))
                                };
                                crate::ramfs::write(&out_name, &elf);
                                vga_buffer::set_color(Color::LightGreen, Color::Black);
                                println!(
                                    "compile: OK -> '{}' ({} bytes x86_64 ELF64). Run with: exec {}",
                                    out_name,
                                    elf.len(),
                                    out_name
                                );
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("compile error: {}", e);
                                vga_buffer::clear_color();
                            }
                        },
                    },
                }
            }
        }
        "exec" => {
            if arg.is_empty() {
                println!("Usage: exec <file.elf> [args...]  (or ./<file.elf> [args...])");
                println!("Built-in Ring 3 ELF64 demos: 'exec hello.elf', 'exec crash.elf'");
            } else {
                let mut parts = arg.trim().splitn(2, char::is_whitespace);
                let target = parts.next().unwrap_or("").trim();
                let elf_args = parts.next().unwrap_or("").trim();
                let data_opt = if let Some(sub) = target.strip_prefix("/fat/") {
                    crate::fat32::read_file(sub).ok()
                } else if let Some(sub) = target.strip_prefix("/ntfs/") {
                    crate::ntfs::read_file(sub).ok()
                } else {
                    let (in_fat, fcwd, in_ntfs, ncwd) = {
                        let s = SHELL.lock();
                        (s.in_fat32, s.fat_cwd.clone(), s.in_ntfs, s.ntfs_cwd.clone())
                    };
                    if in_ntfs {
                        crate::ntfs::read_file(&resolve_fat_path(&ncwd, target)).ok()
                    } else if in_fat {
                        crate::fat32::read_file(&resolve_fat_path(&fcwd, target)).ok()
                    } else {
                        crate::ramfs::read(&resolve_arns_path(target))
                    }
                };
                match data_opt {
                    Some(elf_bytes) => match crate::user::exec_elf_with_args(&elf_bytes, elf_args) {
                        Ok(code) => {
                            vga_buffer::set_color(Color::LightCyan, Color::Black);
                            println!("[Ring 3] '{}' exited with code {}", target, code);
                            vga_buffer::clear_color();
                        }
                        Err(e) => {
                            vga_buffer::set_color(Color::LightRed, Color::Black);
                            println!("[Ring 3] Failed to execute '{}': {}", target, e);
                            vga_buffer::clear_color();
                        }
                    },
                    None => println!("exec: file not found: '{}'", target),
                }
            }
        }
        "run" => {
            if arg.is_empty() {
                println!("Usage: run <script.as> [args...] | run -e \"<code>\" | arns (REPL)");
            } else if let Some(code) = arg.strip_prefix("-e ") {
                let code = code.trim();
                let unquoted = if (code.starts_with('"') && code.ends_with('"') && code.len() >= 2)
                    || (code.starts_with('\'') && code.ends_with('\'') && code.len() >= 2)
                {
                    &code[1..code.len() - 1]
                } else {
                    code
                };
                crate::script::run_source(unquoted, Vec::new());
            } else {
                let parts = parse_quoted_args(arg);
                if let Some((first, rest)) = parts.split_first() {
                    let (in_fat, fcwd) = {
                        let s = SHELL.lock();
                        (s.in_fat32, s.fat_cwd.clone())
                    };
                    let path = if first.starts_with("/fat") {
                        first.clone()
                    } else if in_fat {
                        alloc::format!("/fat{}", resolve_fat_path(&fcwd, first))
                    } else {
                        resolve_arns_path(first)
                    };
                    crate::script::run_file_with_args(&path, rest.to_vec());
                }
            }
        }
        "arns" | "script" => {
            if arg.is_empty() {
                crate::script::repl();
            } else {
                let parts = parse_quoted_args(arg);
                if let Some((first, rest)) = parts.split_first() {
                    let (in_fat, fcwd) = {
                        let s = SHELL.lock();
                        (s.in_fat32, s.fat_cwd.clone())
                    };
                    let path = if first.starts_with("/fat") {
                        first.clone()
                    } else if in_fat {
                        alloc::format!("/fat{}", resolve_fat_path(&fcwd, first))
                    } else {
                        resolve_arns_path(first)
                    };
                    crate::script::run_file_with_args(&path, rest.to_vec());
                }
            }
        }
        "sync" => {
            if !crate::ramfs::is_persistent() {
                println!("No persistent ArnsFS disk attached (RAM-only mode).");
            } else if crate::ramfs::sync() {
                println!("Synced filesystem to ATA disk (arns_disk.img).");
            } else {
                println!("Disk sync failed.");
            }
        }
        "zip" => {
            if arg.is_empty() {
                println!("Usage: zip <file|glob|/regex/>");
                return;
            }
            let targets = if is_pattern(arg) {
                expand_arns_cwd(arg)
            } else {
                alloc::vec![resolve_arns_path(arg)]
            };
            if targets.is_empty() {
                println!("No files match '{}'.", arg);
                return;
            }
            for fname in targets {
                if let Some(data) = crate::ramfs::read(&fname) {
                    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                    let compressed = crate::arnszip::compress(&data);
                    let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
                    let out_name = alloc::format!("{}.az", fname);
                    let orig = data.len();
                    let comp = compressed.len();
                    crate::ramfs::write(&out_name, &compressed);
                    let saved_pct = if orig > 0 && comp < orig {
                        ((orig - comp) * 100) / orig
                    } else {
                        0
                    };
                    println!(
                        "ArnsZip: '{}' -> '{}' ({} B -> {} B, {}% saved, {} cycles)",
                        fname, out_name, orig, comp, saved_pct, cycles
                    );
                } else {
                    println!("File not found: '{}'", fname);
                }
            }
            return;
        }
        "__zip_legacy" => {
            if arg.is_empty() {
                println!("Usage: zip <filename>");
            } else if is_pattern(arg) {
                let targets = expand_files(arg);
                if targets.is_empty() {
                    println!("No files match '{}'.", arg);
                } else {
                    for f in targets {
                        if let Some(data) = crate::ramfs::read(&f) {
                            vga_buffer::set_color(Color::LightCyan, Color::Black);
                            println!("=== {} ===", f);
                            vga_buffer::clear_color();
                            match core::str::from_utf8(&data) {
                                Ok(text) => {
                                    print!("{}", text);
                                    if !text.ends_with('\n') {
                                        println!();
                                    }
                                }
                                Err(_) => println!("<binary file: {} bytes>", data.len()),
                            }
                        }
                    }
                }
            } else if let Some(data) = crate::ramfs::read(&resolve_arns_path(arg)) {
                let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                let compressed = crate::arnszip::compress(&data);
                let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
                let out_name = alloc::format!("{}.az", arg);
                let orig = data.len();
                let comp = compressed.len();
                crate::ramfs::write(&out_name, &compressed);
                let saved_pct = if orig > 0 && comp < orig {
                    ((orig - comp) * 100) / orig
                } else {
                    0
                };
                println!(
                    "ArnsZip: '{}' -> '{}' ({} B -> {} B, {}% saved, {} cycles)",
                    arg, out_name, orig, comp, saved_pct, cycles
                );
            } else {
                println!("File not found: '{}'", arg);
            }
        }
        "unzip" => {
            if arg.is_empty() {
                println!("Usage: unzip <file.az|glob|/regex/>");
                return;
            }
            let targets = if is_pattern(arg) {
                expand_arns_cwd(arg)
            } else {
                alloc::vec![resolve_arns_path(arg)]
            };
            if targets.is_empty() {
                println!("No files match '{}'.", arg);
                return;
            }
            for fname in targets {
                if let Some(data) = crate::ramfs::read(&fname) {
                    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                    match crate::arnszip::decompress(&data) {
                        Ok(raw) => {
                            let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
                            let out_name = fname.strip_suffix(".az").unwrap_or("unzipped.bin");
                            let len = raw.len();
                            crate::ramfs::write(out_name, &raw);
                            println!(
                                "ArnsZip: '{}' -> '{}' ({} B, CRC32 OK, {} cycles)",
                                fname, out_name, len, cycles
                            );
                        }
                        Err(e) => println!("ArnsZip error ({}): {}", fname, e),
                    }
                } else {
                    println!("File not found: '{}'", fname);
                }
            }
            return;
        }
        "__unzip_legacy" => {
            if arg.is_empty() {
                println!("Usage: unzip <file.az>");
            } else if is_pattern(arg) {
                let targets = expand_files(arg);
                if targets.is_empty() {
                    println!("No files match '{}'.", arg);
                } else {
                    for f in targets {
                        if let Some(data) = crate::ramfs::read(&f) {
                            vga_buffer::set_color(Color::LightCyan, Color::Black);
                            println!("=== {} ===", f);
                            vga_buffer::clear_color();
                            match core::str::from_utf8(&data) {
                                Ok(text) => {
                                    print!("{}", text);
                                    if !text.ends_with('\n') {
                                        println!();
                                    }
                                }
                                Err(_) => println!("<binary file: {} bytes>", data.len()),
                            }
                        }
                    }
                }
            } else if let Some(data) = crate::ramfs::read(&resolve_arns_path(arg)) {
                let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                match crate::arnszip::decompress(&data) {
                    Ok(raw) => {
                        let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(t0);
                        let out_name = arg.strip_suffix(".az").unwrap_or("unzipped.bin");
                        let len = raw.len();
                        crate::ramfs::write(out_name, &raw);
                        println!(
                            "ArnsZip: '{}' -> '{}' ({} B, CRC32 OK, {} cycles)",
                            arg, out_name, len, cycles
                        );
                    }
                    Err(e) => println!("ArnsZip error: {}", e),
                }
            } else {
                println!("File not found: '{}'", arg);
            }
        }
        "mkfile" => {
            let mut parts = arg.split_whitespace();
            let name = parts.next().unwrap_or("");
            let kb = parts.next().and_then(|s| s.parse::<usize>().ok());
            match (name.is_empty(), kb) {
                (false, Some(k)) => {
                    let data = alloc::vec![b'A'; k * 1024];
                    let p = resolve_arns_path(name);
                    crate::ramfs::write(&p, &data);
                    println!("Created '{}' ({} KiB) in RAMFS.", name, k);
                }
                _ => println!("Usage: mkfile <filename> <size_in_kb>"),
            }
        }
        "fps" => {
            let on = crate::fb::toggle_fps();
            println!("FPS counter: {}", if on { "ON" } else { "OFF" });
        }
        "scale" => match arg {
            "1" => {
                vga_buffer::set_scale_half(2);
                let (c, r) = vga_buffer::dims();
                println!("Console scale set to 1 ({}x{}).", c, r);
            }
            "1.5" => {
                vga_buffer::set_scale_half(3);
                let (c, r) = vga_buffer::dims();
                println!("Console scale set to 1.5 ({}x{}).", c, r);
            }
            "2" => {
                vga_buffer::set_scale_half(4);
                let (c, r) = vga_buffer::dims();
                println!("Console scale set to 2 ({}x{}).", c, r);
            }
            _ => {
                let (c, r) = vga_buffer::dims();
                println!(
                    "Current scale: {} ({}x{}). Usage: scale <1|1.5|2>",
                    vga_buffer::get_scale_str(),
                    c,
                    r
                );
            }
        },
        "color" => {
            let new_color = match arg {
                "white" => Some(Color::White),
                "cyan" => Some(Color::LightCyan),
                "green" => Some(Color::LightGreen),
                "yellow" => Some(Color::Yellow),
                "red" => Some(Color::LightRed),
                "pink" => Some(Color::Pink),
                _ => None,
            };
            if let Some(color) = new_color {
                SHELL.lock().text_color = color;
                vga_buffer::set_color(color, Color::Black);
                println!("Color updated.");
            } else {
                println!("Usage: color <white|cyan|green|yellow|red|pink>");
            }
        }
        "cpuid" => {
            crate::sysinfo::print_cpuid();
        }
        "lspci" => {
            let devs = crate::pci::scan();
            let rows: Vec<Vec<String>> = devs
                .iter()
                .map(|d| {
                    alloc::vec![
                        alloc::format!("{:02x}:{:02x}.{}", d.bus, d.device, d.function),
                        alloc::format!("{:04x}:{:04x}", d.vendor_id, d.device_id),
                        alloc::format!("{:02x}.{:02x}.{:02x}", d.class_code, d.subclass, d.prog_if),
                        d.class_name().to_string(),
                    ]
                })
                .collect();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!("=== PCI Bus ({} devices) ===", devs.len());
            vga_buffer::clear_color();
            print_table(&["BDF", "VID:DID", "Class", "Device"], &rows);
            return;
        }
        "__lspci_legacy" => {
            let devs = crate::pci::scan();
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!("PCI Devices ({} found):", devs.len());
            vga_buffer::clear_color();
            for d in devs {
                println!(
                    "  {:02x}:{:02x}.{}  [{:04x}:{:04x}]  {:02x}.{:02x}.{:02x}  {}",
                    d.bus,
                    d.device,
                    d.function,
                    d.vendor_id,
                    d.device_id,
                    d.class_code,
                    d.subclass,
                    d.prog_if,
                    d.class_name()
                );
            }
        }
        "lsblk" => {
            let ctrls = crate::ahci::controller_count();
            let (maj, min) = crate::ahci::hba_version();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!(
                "=== Block Devices (Backend: {} | AHCI: {} v{}.{:x} | NVMe RO: {} | EHCI: {} | xHCI: {}) ===",
                crate::ramfs::backend_name(),
                ctrls,
                maj,
                min,
                crate::nvme::device_count(),
                crate::usb::controller_count(),
                crate::xhci::controller_count()
            );
            vga_buffer::clear_color();
            let mut rows: Vec<Vec<String>> = Vec::new();
            let active_idx = crate::ramfs::ahci_drive_index();
            for d in crate::ahci::list_drives() {
                let size_mib = (d.sectors * 512) / (1024 * 1024);
                let kind = if d.is_atapi { "ATAPI" } else { "SATA" };
                let tag = if active_idx == Some(d.index) { " [ArnsFS]" } else { "" };
                rows.push(alloc::vec![
                    alloc::format!("ahci{}", d.index),
                    alloc::format!("port {}", d.port),
                    kind.to_string(),
                    alloc::format!("{} MiB", size_mib),
                    alloc::format!("{}{}", d.model, tag),
                ]);
            }
            if crate::ata::probe_slave() {
                rows.push(alloc::vec![
                    String::from("ata0"),
                    String::from("slave"),
                    String::from("PIO"),
                    String::from("-"),
                    String::from("Legacy ATA slave"),
                ]);
            }
            for (idx, model, total_bytes, lba_sz) in crate::nvme::list_devices() {
                rows.push(alloc::vec![
                    alloc::format!("nvme{}", idx),
                    alloc::format!("ns1 ({}B)", lba_sz),
                    String::from("NVMe-RO"),
                    fmt_size(total_bytes),
                    alloc::format!("{} [READ-ONLY]", model),
                ]);
            }
            for u in crate::usb::list_drives() {
                let size_mib = (u.sectors * u.block_size as u64) / (1024 * 1024);
                rows.push(alloc::vec![
                    alloc::format!("usb{}", u.index),
                    alloc::format!("addr {}", u.addr),
                    String::from("USB2"),
                    alloc::format!("{} MiB", size_mib),
                    alloc::format!("{} [{:04x}:{:04x}]", u.model, u.vid, u.pid),
                ]);
            }
            if rows.is_empty() {
                println!("  (no block devices detected)");
            } else {
                print_table(&["Device", "Port", "Type", "Size", "Model"], &rows);
            }
            return;
        }
        "__lsblk_legacy" => {
            let ctrls = crate::ahci::controller_count();
            let (maj, min) = crate::ahci::hba_version();
            vga_buffer::set_color(Color::Yellow, Color::Black);
            println!(
                "Storage Backend: {} | AHCI Controllers: {} (v{}.{:x})",
                crate::ramfs::backend_name(),
                ctrls,
                maj,
                min
            );
            vga_buffer::clear_color();
            let drives = crate::ahci::list_drives();
            if drives.is_empty() {
                println!("  (no AHCI SATA drives detected)");
            } else {
                let active_idx = crate::ramfs::ahci_drive_index();
                for d in drives {
                    let size_mib = (d.sectors * 512) / (1024 * 1024);
                    let kind = if d.is_atapi { "ATAPI" } else { "SATA " };
                    let tag = if active_idx == Some(d.index) {
                        " [ArnsFS]"
                    } else {
                        ""
                    };
                    println!(
                        "  ahci{} (port {:>2})  {}  {:>7} MiB  {}{}",
                        d.index, d.port, kind, size_mib, d.model, tag
                    );
                }
            }
            if crate::ata::probe_slave() {
                println!("  ata0  (slave  )  PIO    legacy ATA slave present");
            }
            let usb_drives = crate::usb::list_drives();
            if !usb_drives.is_empty() {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!(
                    "USB Mass Storage ({} EHCI controller(s)):",
                    crate::usb::controller_count()
                );
                vga_buffer::clear_color();
                for u in usb_drives {
                    let size_mib = (u.sectors * u.block_size as u64) / (1024 * 1024);
                    println!(
                        "  usb{}  (addr {:>2})  USB2   {:>7} MiB  {} [{:04x}:{:04x}]",
                        u.index, u.addr, size_mib, u.model, u.vid, u.pid
                    );
                }
            }
            if false {
            }
        }
        "lsusb" => {
            if arg == "rescan" {
                crate::usb::init();
                let fat_n = crate::fat32::rescan();
                println!("Rescanned USB EHCI ports ({} FAT32 volume(s) total).", fat_n);
            }
            let ctrls = crate::usb::controller_count();
            let drives = crate::usb::list_drives();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!(
                "=== USB 2.0 EHCI ({} controller(s) | {} drive(s)) ===",
                ctrls,
                drives.len()
            );
            vga_buffer::clear_color();
            if drives.is_empty() {
                println!("  (no High-Speed USB Mass Storage devices detected)");
            } else {
                let rows: Vec<Vec<String>> = drives
                    .iter()
                    .map(|u| {
                        let size_mib = (u.sectors * u.block_size as u64) / (1024 * 1024);
                        alloc::vec![
                            alloc::format!("usb{}", u.index),
                            alloc::format!("{}", u.addr),
                            alloc::format!("{:04x}:{:04x}", u.vid, u.pid),
                            alloc::format!("{} MiB", size_mib),
                            u.model.clone(),
                        ]
                    })
                    .collect();
                print_table(&["Device", "Addr", "VID:PID", "Size", "Model"], &rows);
            }
            let diag = crate::usb::diagnostics();
            if !diag.is_empty() {
                vga_buffer::set_color(Color::DarkGray, Color::Black);
                for line in diag {
                    println!("  [diag] {}", line);
                }
                vga_buffer::clear_color();
            }
            if arg == "xhci-init" {
                let n = crate::xhci::takeover_and_init();
                println!("xHCI BIOS-to-OS handoff & reset complete ({} controller(s) running).", n);
            }
            let xctrls = crate::xhci::list_controllers();
            if !xctrls.is_empty() {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== USB 3.x xHCI ({} controller(s)) ===", xctrls.len());
                vga_buffer::clear_color();
                for xc in &xctrls {
                    println!(
                        "  xhci{} [{:04x}:{:04x}] v{:x}.{:02x} | {} ports | {} | {} connected | HID: {} kbd, {} mouse",
                        xc.index,
                        xc.vendor_id,
                        xc.device_id,
                        xc.hci_version >> 8,
                        xc.hci_version & 0xFF,
                        xc.max_ports,
                        if xc.os_owned { "OS-owned" } else if xc.running { "Running" } else { "Halted" },
                        xc.ports.len(),
                        xc.hid_keyboards,
                        xc.hid_mice
                    );
                    for p in &xc.ports {
                        println!(
                            "    Port {:>2}: {} ({})",
                            p.port_num,
                            p.speed,
                            if p.enabled { "Enabled" } else { "Connected" }
                        );
                    }
                }
            }
        }
        "ntfs" => {
            let trimmed = arg.trim();
            if trimmed == "-allow-write-access" {
                crate::ntfs::set_write_access(true);
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("WARNING: NVMe & NTFS write-access UNLOCKED (safe in-place overwrite only; MFT structure stays protected).");
                println!("Run 'ntfs -read-only' to re-lock write protection.");
                vga_buffer::clear_color();
            } else if trimmed == "-read-only" || trimmed == "--read-only" {
                crate::ntfs::set_write_access(false);
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!("NVMe & NTFS write protection LOCKED (100% READ-ONLY).");
                vga_buffer::clear_color();
            } else if trimmed.is_empty() || trimmed == "info" {
                let vols = crate::ntfs::list_volumes();
                let mode = if crate::ntfs::is_write_allowed() { "RW-UNLOCKED" } else { "100% READ-ONLY" };
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== NTFS Volumes [{}] ({} mounted) ===", mode, vols.len());
                vga_buffer::clear_color();
                if vols.is_empty() {
                    println!("  (no NTFS partitions detected on NVMe or AHCI SATA drives)");
                } else {
                    for (i, src, off, sz, bps) in vols {
                        println!(
                            "  [{}] {} @ +{} | {} ({}B/sec) [{}]",
                            i,
                            src,
                            fmt_size(off),
                            fmt_size(sz),
                            bps,
                            mode
                        );
                    }
                    println!("Usage: cd /ntfs | ntfs ls [path] | ntfs cat <path> | ntfs cp <src> <dst> | ntfs select <N>");
                    println!("       ntfs -allow-write-access | ntfs -read-only");
                }
            } else if let Some(rest) = trimmed.strip_prefix("select ") {
                if let Ok(idx) = rest.trim().parse::<usize>() {
                    if crate::ntfs::select_volume(idx) {
                        println!("Selected NTFS volume [{}] (READ-ONLY).", idx);
                    } else {
                        println!("ntfs: invalid volume index {}", idx);
                    }
                }
            } else if trimmed == "ls" || trimmed.starts_with("ls ") {
                let path = trimmed.strip_prefix("ls").unwrap_or("").trim().trim_matches('"');
                match crate::ntfs::list_dir(path) {
                    Ok(entries) => {
                        for e in entries {
                            if e.is_dir {
                                vga_buffer::set_color(Color::LightCyan, Color::Black);
                                println!("  <DIR>        {}/", e.name);
                                vga_buffer::clear_color();
                            } else {
                                println!("  {:>10}  {}", fmt_size(e.size), e.name);
                            }
                        }
                    }
                    Err(e) => println!("ntfs ls: {}", e),
                }
            } else if let Some(path) = trimmed.strip_prefix("cat ") {
                let p = path.trim().trim_matches('"');
                match crate::ntfs::read_file(p) {
                    Ok(data) => {
                        let show = data.len().min(65536);
                        if let Ok(s) = core::str::from_utf8(&data[..show]) {
                            println!("{}", s);
                        } else {
                            println!("(binary file, {} bytes — use 'ntfs cp' then 'hex'/'view'/'video')", data.len());
                        }
                    }
                    Err(e) => println!("ntfs cat: {}", e),
                }
            } else if let Some(rest) = trimmed.strip_prefix("cp ") {
                let parts = parse_quoted_args(rest);
                if parts.len() < 2 {
                    println!("Usage: ntfs cp \"<ntfs_path>\" <arnsfs_dest>");
                } else {
                    match crate::ntfs::read_file(&parts[0]) {
                        Ok(data) => {
                            let dest = resolve_arns_path(&parts[1]);
                            let sz = data.len();
                            crate::ramfs::write(&dest, &data);
                            vga_buffer::set_color(Color::LightGreen, Color::Black);
                            println!("Copied '{}' ({}) from NTFS [RO] -> ArnsFS '{}'", parts[0], fmt_size(sz as u64), dest);
                            vga_buffer::clear_color();
                        }
                        Err(e) => println!("ntfs cp: {}", e),
                    }
                }
            } else {
                println!("Usage: ntfs [info | select <N> | ls [path] | cat <path> | cp <src> <dst>]");
            }
        }
        "net" | "ifconfig" => {
            crate::net::print_info();
        }
        "dhcp" => {
            crate::net::dhcp();
        }
        "curl" | "httpget" => {
            crate::http::curl(arg);
        }
        "speedtest" => {
            crate::http::speedtest(arg);
        }
        "browse" | "web" => {
            crate::browser::start(arg);
        }
        "ftpd" => {
            let port = arg.trim().parse::<u16>().unwrap_or(21);
            crate::ftpd::run(port);
        }
        "sshd" => {
            let port = arg.trim().parse::<u16>().unwrap_or(22);
            crate::sshd::run(port);
        }
        "httpd" => {
            let port = arg.parse::<u16>().unwrap_or(80);
            crate::httpd::run(port);
        }
        "getexif" | "exif" => {
            if arg.is_empty() {
                println!("Usage: getexif <file> (inspects EXIF/TIFF/JFIF/SOF/PNG/BMP/IAZ metadata)");
            } else {
                let (in_ntfs, ncwd) = cwd_is_ntfs();
                let (in_fat, fcwd) = cwd_is_fat32();
                if in_ntfs {
                    let p = resolve_fat_path(&ncwd, arg);
                    match crate::ntfs::read_file_head(&p, 16 * 1024 * 1024) {
                        Ok((data, _total_sz)) => crate::exif::run_bytes(arg, &data),
                        Err(e) => println!("getexif NTFS error: {} ('{}')", e, p),
                    }
                } else if in_fat {
                    let p = resolve_fat_path(&fcwd, arg);
                    match crate::fat32::read_file(&p) {
                        Ok(data) => crate::exif::run_bytes(arg, &data),
                        Err(e) => println!("getexif FAT32 error: {} ('{}')", e, p),
                    }
                } else if is_pattern(arg) {
                    let targets = expand_files(arg);
                    if targets.is_empty() {
                        println!("No files match '{}'.", arg);
                    } else {
                        for f in targets {
                            crate::exif::run(&f);
                        }
                    }
                } else {
                    crate::exif::run(&resolve_arns_path(arg));
                }
            }
        }
        "ping" => {
            if arg.is_empty() {
                println!("Usage: ping <ip|hostname> (e.g. ping 10.0.2.2 or ping google.com)");
            } else {
                crate::net::ping(arg);
            }
        }
        "nslookup" => {
            if arg.is_empty() {
                println!("Usage: nslookup <domain> (e.g. nslookup google.com)");
            } else {
                match crate::net::dns_resolve(arg) {
                    Some(ip) => println!("{} -> {}.{}.{}.{}", arg, ip[0], ip[1], ip[2], ip[3]),
                    None => println!("DNS lookup failed for '{}'.", arg),
                }
            }
        }
        "bench" => {
            crate::sysinfo::run_bench();
        }
        "splash" => {
            crate::print_splash();
            let text_color = SHELL.lock().text_color;
            vga_buffer::set_color(text_color, Color::Black);
        }
        "graph" => {
            crate::grapher::start(arg);
        }
        "beep" => {
            let mut parts = arg.split_whitespace();
            let freq = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(440);
            let ms = parts
                .next()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(150);
            crate::sound::play_tone(freq, ms);
            println!("Beep: {} Hz for {} ms", freq, ms);
        }
        "sound" => match arg {
            "on" => {
                crate::sound::set_muted(false);
                println!("Sound enabled.");
            }
            "off" => {
                crate::sound::set_muted(true);
                println!("Sound muted.");
            }
            _ => {
                let status = if crate::sound::is_muted() { "OFF" } else { "ON" };
                println!("Sound is currently {} (usage: sound <on|off>)", status);
            }
        },
        "mute" => {
            let next = !crate::sound::is_muted();
            crate::sound::set_muted(next);
            println!("Sound {}.", if next { "muted" } else { "unmuted" });
        }
        "matrix" => {
        crate::matrix::start();
        }
        "snake" => {
            crate::snake::start();
        }
        "gfx" => {
            let mode = match arg {
                "fire" => 1,
                "test" => 2,
                _ => 0,
            };
            crate::gfx_demo::start(mode);
        }
        "fire" => {
        crate::fire::start();
        }
        "piano" => {
        crate::piano::start();
        }
        "reboot" => {
            if crate::ramfs::is_dirty() {
                println!("Syncing ArnsFS before reboot...");
                crate::ramfs::sync_if_dirty();
            }
            println!("Rebooting...");
            unsafe {
                let mut port = Port::<u8>::new(0x64);
                port.write(0xFE);
            }
        }
        "mem" => {
            let (used, free, total) = crate::allocator::stats();
            let phys_mib = crate::allocator::phys_ram_bytes() / (1024 * 1024);
            println!(
                "Heap: {} MiB ({} KiB) used | {} MiB ({} KiB) free | {} MiB total | Phys RAM: {} MiB",
                used / (1024 * 1024),
                used / 1024,
                free / (1024 * 1024),
                free / 1024,
                total / (1024 * 1024),
                phys_mib
            );
        }
        "history" => {
            let hist = SHELL.lock().history.clone();
            if hist.is_empty() {
                println!("(history is empty)");
            } else {
                for (i, entry) in hist.iter().enumerate() {
                    println!("  {:>3}  {}", i + 1, entry);
                }
            }
        }
        "aaz" => {
            if arg.is_empty() {
                println!("Usage: aaz <input.wav> [output.aaz]");
                return;
            }
            // Support quoted paths with spaces ("Bluish - Father Of Peace.wav") or unquoted names
            let (src, dst_opt): (&str, Option<&str>) = if let Some(rest) = arg.strip_prefix('"') {
                if let Some(end_q) = rest.find('"') {
                    let s = &rest[..end_q];
                    let after = rest[end_q + 1..].trim();
                    let d = if after.is_empty() {
                        None
                    } else {
                        Some(after.trim_matches('"'))
                    };
                    (s, d)
                } else {
                    (rest, None)
                }
            } else if crate::ramfs::read(arg).is_some() {
                (arg, None)
            } else {
                let mut parts = arg.split_whitespace();
                (parts.next().unwrap_or(""), parts.next())
            };
            let dst = match dst_opt {
                Some(d) => d.to_string(),
                None => {
                    let base = src.strip_suffix(".wav").unwrap_or(src);
                    alloc::format!("{}.aaz", base)
                }
            };
            if let Some(wav_data) = crate::ramfs::read(src) {
                match crate::arnsaaz::encode_wav_to_aaz(&wav_data) {
                    Ok(aaz_data) => {
                        let ratio = (aaz_data.len() as u64 * 100) / wav_data.len().max(1) as u64;
                        crate::ramfs::write(&dst, &aaz_data);
                        vga_buffer::set_color(Color::LightGreen, Color::Black);
                        println!(
                            "Encoded '{}' -> '{}' ({} KiB -> {} KiB, {}% of original)",
                            src,
                            dst,
                            wav_data.len() / 1024,
                            aaz_data.len() / 1024,
                            ratio
                        );
                        vga_buffer::clear_color();
                    }
                    Err(e) => {
                        vga_buffer::set_color(Color::LightRed, Color::Black);
                        println!("AAZ encode error: {}", e);
                        vga_buffer::clear_color();
                    }
                }
            } else {
                println!("File not found: '{}'", src);
            }
        }
        "audio" => {
            let mut parts = arg.split_whitespace();
            let sub = parts.next().unwrap_or("status");
            match sub {
                "demo" => crate::ac97::play_synth_demo(),
                "stop" => {
                    crate::ac97::stop();
                    println!("Audio playback stopped.");
                }
                "vol" | "volume" => {
                    if let Some(v) = parts.next().and_then(|s| s.parse::<u8>().ok()) {
                        let clamped = v.min(100);
                        if crate::ac97::set_volume(clamped) {
                            println!("AC'97 16-bit audio volume set to {}%.", clamped);
                        } else {
                            println!("No AC'97 16-bit audio controller detected.");
                        }
                    } else {
                        println!("Usage: audio vol <0-100>");
                    }
                }
                _ => {
                    vga_buffer::set_color(Color::LightCyan, Color::Black);
                    println!("=== ArnsOS Audio Subsystem ===");
                    vga_buffer::clear_color();
                    if crate::ac97::is_present() {
                        println!(
                            "  16-bit PCM : {} DMA (48 kHz Stereo, Volume: {}%)",
                            crate::ac97::backend_name(),
                            crate::ac97::volume()
                        );
                    } else {
                        println!("  16-bit PCM : Not detected");
                    }
                    if let Some(track) = crate::ac97::now_playing() {
                        println!("  Now Playing: {} (background)", track);
                    }
                    println!(
                        "  PC Speaker : Active (PIT Ch2, {})",
                        if crate::sound::is_muted() { "Muted" } else { "Unmuted" }
                    );
                    println!("  Commands   : audio demo | audio vol <0-100> | audio stop | play <file>");
                }
            }
        }
        "play" => {
            let trimmed = arg.trim();
            if trimmed == "stop" {
                crate::ac97::stop();
                crate::player::close_silent();
                println!("Audio playback stopped.");
            } else if trimmed.is_empty() && crate::player::has_bg_session() && crate::ac97::now_playing().is_some() {
                let _ = crate::player::resume_bg();
            } else if let Some(bg_file) = trimmed.strip_prefix("-bg ").map(|s| s.trim()) {
                let (in_ntfs, ncwd) = cwd_is_ntfs();
                let (in_fat, cwd) = cwd_is_fat32();
                let data_opt = if in_ntfs {
                    crate::ntfs::read_file(&resolve_fat_path(&ncwd, bg_file)).ok()
                } else if in_fat {
                    crate::fat32::read_file(&resolve_fat_path(&cwd, bg_file)).ok()
                } else {
                    crate::ramfs::read(&resolve_arns_path(bg_file))
                };
                if let Some(data) = data_opt {
                    match crate::player::play_audio_bytes_bg(bg_file, data) {
                        Ok(codec) => println!("Playing '{}' ({}) in background (type 'play stop' to stop).", bg_file, codec),
                        Err(e) => println!("Audio error: {}", e),
                    }
                } else {
                    println!("File not found: '{}'", bg_file);
                }
            } else {
                let (in_ntfs, ncwd) = cwd_is_ntfs();
                let (in_fat, cwd) = cwd_is_fat32();
                if in_ntfs {
                    let target = if trimmed.is_empty() { None } else { Some(trimmed) };
                    crate::player::start_ntfs(&ncwd, target);
                } else if in_fat {
                    let target = if trimmed.is_empty() { None } else { Some(trimmed) };
                    crate::player::start_fat32(&cwd, target);
                } else if trimmed.is_empty() {
                    let acwd = SHELL.lock().arns_cwd.clone();
                    crate::player::start_arns(&acwd);
                } else {
                    let p = resolve_arns_path(trimmed);
                    crate::player::start_arns(&p);
                }
            }
        }
        "raster" => {
            crate::raster::start();
            return;
        }
        "service" => {
            let mut parts = arg.split_whitespace();
            let sub = parts.next().unwrap_or("list");
            let name = parts.next().unwrap_or("");
            let extra = parts.next();
            match sub {
                "list" | "ls" => crate::services::list(),
                "start" => {
                    if name.is_empty() {
                        println!("Usage: service start <httpd|netd|autosave> [port]");
                    } else {
                        match crate::services::start(name, extra) {
                            Ok(msg) => {
                                vga_buffer::set_color(Color::LightGreen, Color::Black);
                                println!("{}", msg);
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("Error: {}", e);
                                vga_buffer::clear_color();
                            }
                        }
                    }
                }
                "stop" => {
                    if name.is_empty() {
                        println!("Usage: service stop <httpd|netd|autosave>");
                    } else {
                        match crate::services::stop(name) {
                            Ok(msg) => {
                                vga_buffer::set_color(Color::Yellow, Color::Black);
                                println!("{}", msg);
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("Error: {}", e);
                                vga_buffer::clear_color();
                            }
                        }
                    }
                }
                "restart" => {
                    if name.is_empty() {
                        println!("Usage: service restart <httpd|netd|autosave> [port]");
                    } else {
                        match crate::services::restart(name, extra) {
                            Ok(msg) => {
                                vga_buffer::set_color(Color::LightGreen, Color::Black);
                                println!("{}", msg);
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("Error: {}", e);
                                vga_buffer::clear_color();
                            }
                        }
                    }
                }
                "status" => {
                    if name.is_empty() {
                        crate::services::list();
                    } else {
                        crate::services::status(name);
                    }
                }
                _ => {
                    println!("Usage: service <list|start|stop|restart|status> [httpd|netd|autosave]");
                }
            }
        }
        "set" => {
            if let Some((k, v)) = arg.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                if key.is_empty() {
                    println!("Usage: set <KEY>=<VALUE>");
                } else {
                    SHELL.lock().env.insert(key.to_string(), val.to_string());
                    println!("{}={}", key, val);
                }
            } else {
                println!("Usage: set <KEY>=<VALUE>");
            }
        }
        "unset" => {
            if arg.is_empty() {
                println!("Usage: unset <KEY>");
            } else if SHELL.lock().env.remove(arg).is_some() {
                println!("Unset '{}'.", arg);
            } else {
                println!("Variable '{}' not found.", arg);
            }
        }
        "env" => {
            let vars: Vec<(String, String)> = SHELL
                .lock()
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if vars.is_empty() {
                println!("(no environment variables set)");
            } else {
                for (k, v) in vars {
                    println!("  {}={}", k, v);
                }
            }
        }
        "cd" => {
            let mut target = arg.trim();
            if let Some(stripped) = target.strip_suffix(" -allow-write-access") {
                crate::ntfs::set_write_access(true);
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("WARNING: NVMe & NTFS write-access UNLOCKED!");
                vga_buffer::clear_color();
                target = stripped.trim();
            }
            if target.is_empty() || target == "/" || target == "/arns" || target == "~" {
                let mut s = SHELL.lock();
                s.in_fat32 = false;
                s.in_ntfs = false;
                s.arns_cwd.clear();
                s.fat_cwd.clear();
                s.ntfs_cwd.clear();
            } else if target == "/ntfs"
                || target.starts_with("/ntfs/")
                || (target.starts_with("/ntfs")
                    && target[5..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            {
                let vcnt = crate::ntfs::volume_count();
                if vcnt == 0 {
                    println!("No NTFS volume found on NVMe or AHCI SATA drives.");
                } else {
                    let after = &target[5..];
                    let (vol_opt, sub) = if after.is_empty() || after.starts_with('/') {
                        (None, after)
                    } else {
                        let (num_str, rest) = match after.find('/') {
                            Some(i) => (&after[..i], &after[i..]),
                            None => (after, ""),
                        };
                        match num_str.parse::<usize>() {
                            Ok(n) => (Some(n), rest),
                            Err(_) => {
                                println!("Invalid NTFS volume '{}'. Available: /ntfs0 .. /ntfs{}", target, vcnt - 1);
                                return;
                            }
                        }
                    };
                    if let Some(vidx) = vol_opt {
                        if !crate::ntfs::select_volume(vidx) {
                            println!("NTFS volume {} not found (available: 0..{}). Try 'ntfs' to list volumes.", vidx, vcnt - 1);
                            return;
                        }
                    }
                    let path = if sub.is_empty() { String::from("/") } else { resolve_fat_path("/", sub) };
                    if crate::ntfs::list_dir(&path).is_ok() {
                        let mut s = SHELL.lock();
                        s.in_fat32 = false;
                        s.in_ntfs = true;
                        s.ntfs_cwd = path;
                    } else {
                        println!("Directory not found on NTFS volume {}: '{}'", crate::ntfs::active_volume(), path);
                    }
                }
            } else if target == "/usb"
                || target.starts_with("/usb/")
                || (target.starts_with("/usb")
                    && target[4..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            {
                let vols = crate::fat32::list_volumes();
                let usb_vols: Vec<_> = vols.iter().filter(|v| v.device.starts_with("usb")).collect();
                let after = &target[4..];
                let (uidx, sub) = if after.is_empty() || after.starts_with('/') {
                    (0usize, after)
                } else {
                    let (num_str, rest) = match after.find('/') {
                        Some(i) => (&after[..i], &after[i..]),
                        None => (after, ""),
                    };
                    match num_str.parse::<usize>() {
                        Ok(n) => (n, rest),
                        Err(_) => {
                            println!("Invalid USB volume '{}'.", target);
                            return;
                        }
                    }
                };
                if let Some(v) = usb_vols.get(uidx) {
                    let _ = crate::fat32::mount(v.index);
                    let path = if sub.is_empty() { String::from("/") } else { resolve_fat_path("/", sub) };
                    if crate::fat32::list_dir(&path).is_ok() {
                        let mut s = SHELL.lock();
                        s.in_fat32 = true;
                        s.in_ntfs = false;
                        s.fat_prefix = "usb";
                        s.fat_cwd = path;
                    } else {
                        println!("Directory not found on USB{}: '{}'", uidx, path);
                    }
                } else {
                    println!("No USB{} FAT32 volume found (found {}). Try 'lsusb rescan'.", uidx, usb_vols.len());
                }
            } else if target == "/fat"
                || target.starts_with("/fat/")
                || (target.starts_with("/fat")
                    && target[4..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false))
            {
                let vols = crate::fat32::list_volumes();
                if vols.is_empty() {
                    println!("No FAT32 volume found. Try 'fat32 rescan'.");
                } else {
                    let after = &target[4..];
                    let (vol_opt, sub) = if after.is_empty() || after.starts_with('/') {
                        (None, after)
                    } else {
                        let (num_str, rest) = match after.find('/') {
                            Some(i) => (&after[..i], &after[i..]),
                            None => (after, ""),
                        };
                        match num_str.parse::<usize>() {
                            Ok(n) => (Some(n), rest),
                            Err(_) => {
                                println!("Invalid FAT32 volume '{}'.", target);
                                return;
                            }
                        }
                    };
                    if let Some(fidx) = vol_opt {
                        if fidx >= vols.len() || crate::fat32::mount(vols[fidx].index).is_err() {
                            println!("FAT32 volume {} not found (available: 0..{}).", fidx, vols.len().saturating_sub(1));
                            return;
                        }
                    }
                    let path = if sub.is_empty() { String::from("/") } else { resolve_fat_path("/", sub) };
                    if crate::fat32::list_dir(&path).is_ok() {
                        let mut s = SHELL.lock();
                        s.in_fat32 = true;
                        s.in_ntfs = false;
                        s.fat_prefix = "fat";
                        s.fat_cwd = path;
                    } else {
                        println!("Directory not found on FAT32: '{}'", path);
                    }
                }
            } else if target.starts_with("/ahci") || target.starts_with("/sata") || target.starts_with("/nvme") {
                // Direct device alias navigation from `lsblk` names: /ahci0, /ahci1, /sata0, /nvme0, /nvme1...
                let stripped = &target[1..];
                let (dev_tok, sub) = match stripped.find('/') {
                    Some(i) => (&stripped[..i], &stripped[i..]),
                    None => (stripped, ""),
                };
                let ntfs_match_label = if let Some(n) = dev_tok.strip_prefix("ahci") {
                    alloc::format!("sata{}", n)
                } else {
                    dev_tok.to_string()
                };
                let path = if sub.is_empty() { String::from("/") } else { resolve_fat_path("/", sub) };
                let nvols = crate::ntfs::list_volumes();
                if let Some((vidx, _, _, _, _)) = nvols.iter().find(|(_, lbl, _, _, _)| lbl == &ntfs_match_label) {
                    let _ = crate::ntfs::select_volume(*vidx);
                    if crate::ntfs::list_dir(&path).is_ok() {
                        let mut s = SHELL.lock();
                        s.in_fat32 = false;
                        s.in_ntfs = true;
                        s.ntfs_cwd = path;
                    } else {
                        println!("Directory not found on {} (NTFS vol {}): '{}'", dev_tok, vidx, path);
                    }
                } else {
                    let fvols = crate::fat32::list_volumes();
                    if let Some(fv) = fvols.iter().find(|v| v.device == dev_tok || v.device == ntfs_match_label) {
                        let _ = crate::fat32::mount(fv.index);
                        if crate::fat32::list_dir(&path).is_ok() {
                            let mut s = SHELL.lock();
                            s.in_fat32 = true;
                            s.in_ntfs = false;
                            s.fat_prefix = "fat";
                            s.fat_cwd = path;
                        } else {
                            println!("Directory not found on {} (FAT32): '{}'", dev_tok, path);
                        }
                    } else {
                        println!("No mounted NTFS or FAT32 volume found on '{}'. Try 'ntfs' or 'fat32' to list volumes.", dev_tok);
                    }
                }
            } else {
                let (in_ntfs, ncwd) = cwd_is_ntfs();
                let (in_fat, cwd) = cwd_is_fat32();
                if in_ntfs {
                    if target == ".." && (ncwd == "/" || ncwd.is_empty()) {
                        let mut s = SHELL.lock();
                        s.in_ntfs = false;
                        s.ntfs_cwd.clear();
                    } else {
                        let next = resolve_fat_path(&ncwd, target);
                        if crate::ntfs::list_dir(&next).is_ok() {
                            SHELL.lock().ntfs_cwd = next;
                        } else {
                            println!("Directory not found on NTFS: '{}'", target);
                        }
                    }
                } else if !in_fat {
                    let cur = SHELL.lock().arns_cwd.clone();
                    let next = crate::ramfs::normalize_path(&cur, target);
                    if crate::ramfs::is_dir(&next) {
                        SHELL.lock().arns_cwd = next;
                    } else {
                        println!("Directory not found: '{}'", target);
                    }
                } else if target == ".." && (cwd == "/" || cwd.is_empty()) {
                    let mut s = SHELL.lock();
                    s.in_fat32 = false;
                    s.fat_cwd.clear();
                } else {
                    let next = resolve_fat_path(&cwd, target);
                    if crate::fat32::list_dir(&next).is_ok() {
                        SHELL.lock().fat_cwd = next;
                    } else {
                        println!("Directory not found: '{}'", target);
                    }
                }
            }
        }
        "pwd" => {
            let s = SHELL.lock();
            if s.in_ntfs {
                let mode = if crate::ntfs::is_write_allowed() { "NTFS RW-UNLOCKED" } else { "NTFS READ-ONLY" };
                if s.ntfs_cwd.is_empty() || s.ntfs_cwd == "/" {
                    println!("/ntfs ({})", mode);
                } else {
                    println!("/ntfs{} ({})", s.ntfs_cwd, mode);
                }
            } else if !s.in_fat32 {
                if s.arns_cwd.is_empty() {
                    println!("/ (ArnsFS)");
                } else {
                    println!("/{} (ArnsFS)", s.arns_cwd);
                }
            } else if s.fat_cwd.is_empty() || s.fat_cwd == "/" {
                println!("/{}", s.fat_prefix);
            } else {
                println!("/{}{}", s.fat_prefix, s.fat_cwd);
            }
        }
        "mkdir" => {
            if cwd_is_ntfs().0 {
                println!("mkdir: NTFS metadata modification is disabled for Windows safety (read-only / in-place write only).");
                return;
            }
            let (in_fat, cwd) = cwd_is_fat32();
            if arg.is_empty() {
                println!("Usage: mkdir <dir>");
            } else if in_fat {
                let p = resolve_fat_path(&cwd, arg);
                match crate::fat32::mkdir(&p) {
                    Ok(()) => println!("Created directory '{}'.", p),
                    Err(e) => println!("mkdir error: {}", e),
                }
            } else {
                let p = resolve_arns_path(arg);
                if crate::ramfs::mkdir(&p) {
                    println!("Created directory '/{}'.", p);
                } else {
                    println!("mkdir error: invalid path or already exists ('{}').", arg);
                }
            }
        }
        "rmdir" => {
            let (in_fat, cwd) = cwd_is_fat32();
            if arg.is_empty() {
                println!("Usage: rmdir <dir>");
            } else if in_fat {
                let p = resolve_fat_path(&cwd, arg);
                match crate::fat32::remove(&p) {
                    Ok(()) => println!("Removed directory '{}'.", p),
                    Err(e) => println!("rmdir error: {}", e),
                }
            } else {
                let p = resolve_arns_path(arg);
                match crate::ramfs::rmdir(&p) {
                    Ok(()) => {
                        let mut s = SHELL.lock();
                        if s.arns_cwd == p || s.arns_cwd.starts_with(&alloc::format!("{}/", p)) {
                            s.arns_cwd.clear();
                        }
                        println!("Removed directory '/{}'.", p);
                    }
                    Err(e) => println!("rmdir error: {}", e),
                }
            }
        }
        "mv" | "rename" | "ren" => {
            let (in_fat, _) = cwd_is_fat32();
            if in_fat {
                println!("mv is currently supported on ArnsFS (use 'cd /' first).");
                return;
            }
            let parts = parse_quoted_args(arg);
            if parts.len() != 2 {
                println!("Usage: mv <src|glob|/regex/> <dst>");
                return;
            }
            let src_raw = parts[0].as_str();
            let dst_raw = parts[1].as_str();
            let dst_path = resolve_arns_path(dst_raw);
            if is_pattern(src_raw) {
                if !crate::ramfs::is_dir(&dst_path) {
                    println!("mv error: target '{}' must be an existing directory for pattern move.", dst_raw);
                    return;
                }
                let matches = expand_arns_cwd(src_raw);
                if matches.is_empty() {
                    println!("No files match '{}'.", src_raw);
                    return;
                }
                let mut pairs: Vec<(String, String)> = Vec::with_capacity(matches.len());
                for m in matches {
                    let base = m.rsplit('/').next().unwrap_or(m.as_str());
                    let target = if dst_path.is_empty() {
                        base.to_string()
                    } else {
                        alloc::format!("{}/{}", dst_path, base)
                    };
                    pairs.push((m, target));
                }
                let moved = crate::ramfs::mv_many(&pairs);
                println!("Moved {} file(s) -> '/{}'.", moved, dst_path);
            } else {
                let src_path = resolve_arns_path(src_raw);
                let final_dst = if crate::ramfs::is_dir(&dst_path) {
                    let base = src_path.rsplit('/').next().unwrap_or(src_path.as_str());
                    if dst_path.is_empty() {
                        base.to_string()
                    } else {
                        alloc::format!("{}/{}", dst_path, base)
                    }
                } else {
                    dst_path
                };
                if crate::ramfs::mv(&src_path, &final_dst) {
                    println!("Moved '{}' -> '{}'.", src_path, final_dst);
                } else {
                    println!("mv error: '{}' not found or invalid destination '{}'.", src_raw, dst_raw);
                }
            }
        }
        "ls" => {
            let (in_ntfs, ncwd) = cwd_is_ntfs();
            if in_ntfs {
                let path = if arg.is_empty() {
                    ncwd
                } else if !is_pattern(arg) {
                    resolve_fat_path(&ncwd, arg)
                } else {
                    ncwd
                };
                let pat = if !arg.is_empty() && is_pattern(arg) { Some(arg) } else { None };
                match crate::ntfs::list_dir(&path) {
                    Ok(entries) => {
                        let mut count = 0usize;
                        for e in entries {
                            if let Some(p) = pat {
                                if !match_pattern(p, &e.name) {
                                    continue;
                                }
                            }
                            let dt_str = if e.mtime > 0 {
                                crate::rtc::DateTime::from_unix_secs_local(e.mtime).format_short()
                            } else {
                                String::from("---- -- -- --:--")
                            };
                            if e.is_dir {
                                vga_buffer::set_color(Color::LightCyan, Color::Black);
                                println!("  <DIR>        {}  {}/", dt_str, e.name);
                                vga_buffer::clear_color();
                            } else {
                                println!("  {:>10}   {}  {}", fmt_size(e.size), dt_str, e.name);
                            }
                            count += 1;
                        }
                        if count == 0 {
                            println!("  (empty)");
                        }
                    }
                    Err(e) => println!("ls error: {}", e),
                }
                return;
            }
            let (in_fat, cwd) = cwd_is_fat32();
            if in_fat {
                let path = if arg.is_empty() {
                    cwd
                } else if !is_pattern(arg) {
                    resolve_fat_path(&cwd, arg)
                } else {
                    cwd
                };
                let pat = if !arg.is_empty() && is_pattern(arg) { Some(arg) } else { None };
                match crate::fat32::list_dir(&path) {
                    Ok(entries) => {
                        let mut count = 0usize;
                        for e in entries {
                            if let Some(p) = pat {
                                if !match_pattern(p, &e.name) {
                                    continue;
                                }
                            }
                            let dt_str = if e.mtime > 0 {
                                crate::rtc::DateTime::from_unix_secs_local(e.mtime).format_short()
                            } else {
                                String::from("---- -- -- --:--")
                            };
                            if e.is_dir {
                                vga_buffer::set_color(Color::LightCyan, Color::Black);
                                println!("  <DIR>        {}  {}/", dt_str, e.name);
                                vga_buffer::clear_color();
                            } else {
                                println!("  {:>10}   {}  {}", fmt_size(e.size as u64), dt_str, e.name);
                            }
                            count += 1;
                        }
                        if count == 0 {
                            println!("  (empty directory)");
                        }
                    }
                    Err(e) => println!("ls error: {}", e),
                }
            } else {
                let cur_dir = SHELL.lock().arns_cwd.clone();
                let (target_dir, pat): (String, Option<&str>) = if arg.is_empty() {
                    (cur_dir, None)
                } else if !is_pattern(arg) {
                    let cand = crate::ramfs::normalize_path(&cur_dir, arg);
                    if crate::ramfs::is_dir(&cand) {
                        (cand, None)
                    } else {
                        (cur_dir, Some(arg))
                    }
                } else {
                    (cur_dir, Some(arg))
                };
                let entries = crate::ramfs::list_dir(&target_dir);
                let mut count = 0usize;
                let mut total_b = 0usize;
                for (name, size, is_dir) in entries {
                    if let Some(p) = pat {
                        if !match_pattern(p, &name) {
                            continue;
                        }
                    }
                    let full_k = crate::ramfs::normalize_path(&target_dir, &name);
                    let ts = crate::ramfs::get_mtime(&full_k);
                    let dt_str = if ts > 0 {
                        crate::rtc::DateTime::from_unix_secs_local(ts).format_short()
                    } else {
                        String::from("---- -- -- --:--")
                    };
                    if is_dir {
                        vga_buffer::set_color(Color::LightCyan, Color::Black);
                        println!("  <DIR>        {}  {}/", dt_str, name);
                        vga_buffer::clear_color();
                    } else {
                        total_b += size;
                        println!("  {:>10}   {}  {}", fmt_size(size as u64), dt_str, name);
                    }
                    count += 1;
                }
                if count == 0 {
                    if pat.is_some() {
                        println!("(no matching files)");
                    } else {
                        println!("  (empty directory)");
                    }
                } else if pat.is_some() {
                    println!("  -- {} entry(s), {} --", count, fmt_size(total_b as u64));
                }
            }
        }
        "grep" => {
            if arg.is_empty() {
                println!("Usage: grep <regex> [file|glob]  (e.g. grep \"fn |let \" *.as)");
                return;
            }
            let (pat, target) = if let Some(rest) = arg.strip_prefix('"') {
                if let Some((p, r)) = rest.split_once('"') {
                    (p, r.trim())
                } else {
                    (arg, "*")
                }
            } else if let Some((p, r)) = arg.split_once(' ') {
                (p.trim(), r.trim())
            } else {
                (arg, "*")
            };
            let target_pat = if target.is_empty() { "*" } else { target };
            let files = expand_files(target_pat);
            if files.is_empty() {
                println!("No files match '{}'.", target_pat);
                return;
            }
            let mut hits = 0usize;
            for fname in files {
                if let Some(data) = crate::ramfs::read(&fname) {
                    if let Ok(text) = core::str::from_utf8(&data) {
                        for (idx, line) in text.lines().enumerate() {
                            if regex_match(pat, line) {
                                vga_buffer::set_color(Color::LightCyan, Color::Black);
                                print!("{}:{}: ", fname, idx + 1);
                                vga_buffer::clear_color();
                                println!("{}", line);
                                hits += 1;
                            }
                        }
                    }
                }
            }
            if hits == 0 {
                println!("(no matches for /{}/)", pat);
            }
        }
        "fat32" => {
            let mut parts = arg.splitn(2, ' ');
            let sub = parts.next().unwrap_or("").trim();
            let rest = parts.next().unwrap_or("").trim();
            match sub {
                "" | "info" => {
                    let vols = crate::fat32::list_volumes();
                    vga_buffer::set_color(Color::LightCyan, Color::Black);
                    println!("=== FAT32 Volumes ({}) ===", vols.len());
                    vga_buffer::clear_color();
                    if vols.is_empty() {
                        println!("  No FAT32 partitions detected on AHCI/ATA drives.");
                        println!("  Run 'fat32 rescan' to probe again.");
                    } else {
                        for v in &vols {
                            let mark = if v.active { "*" } else { " " };
                            println!(
                                " {} [{}] {} @ LBA {}  '{}'  {} MiB ({} KiB/cluster)",
                                mark,
                                v.index,
                                v.device,
                                v.part_lba,
                                v.label,
                                v.total_bytes / (1024 * 1024),
                                (v.sectors_per_cluster as u32 * 512) / 1024
                            );
                        }
                        if let Some(free) = crate::fat32::active_free_bytes() {
                            println!("  Active volume free space: {} MiB", free / (1024 * 1024));
                        }
                    }
                    println!("  Usage: fat32 info|rescan|mount <n>|ls [path]|cat <path>|write <path> <text>|mkdir <path>|rm <path>|import <fat> [arns]|export <arns> [fat]");
                }
                "rescan" => {
                    let n = crate::fat32::rescan();
                    println!("FAT32 rescan complete: {} volume(s) found.", n);
                }
                "mount" => match rest.parse::<usize>() {
                    Ok(idx) => match crate::fat32::mount(idx) {
                        Ok(desc) => println!("Mounted FAT32 [{}]: {}", idx, desc),
                        Err(e) => println!("fat32 mount error: {}", e),
                    },
                    Err(_) => println!("Usage: fat32 mount <volume_index>"),
                },
                "ls" => {
                    let path = if rest.is_empty() { "/" } else { rest };
                    match crate::fat32::list_dir(path) {
                        Ok(entries) => {
                            let mut count = 0usize;
                            for e in entries {
                                if e.is_dir {
                                    vga_buffer::set_color(Color::LightCyan, Color::Black);
                                    println!("  <DIR>          {}/", e.name);
                                    vga_buffer::clear_color();
                                } else {
                                    println!("  {:>10} B   {}", e.size, e.name);
                                }
                                count += 1;
                            }
                            if count == 0 {
                                println!("  (empty directory)");
                            }
                        }
                        Err(e) => println!("fat32 ls error: {}", e),
                    }
                }
                "cat" => {
                    if rest.is_empty() {
                        println!("Usage: fat32 cat <path>");
                    } else {
                        match crate::fat32::read_file(rest) {
                            Ok(data) => match core::str::from_utf8(&data) {
                                Ok(s) => println!("{}", s),
                                Err(_) => println!("<binary FAT32 file, {} bytes>", data.len()),
                            },
                            Err(e) => println!("fat32 cat error: {}", e),
                        }
                    }
                }
                "write" => {
                    let mut wp = rest.splitn(2, ' ');
                    let path = wp.next().unwrap_or("").trim();
                    let text = wp.next().unwrap_or("");
                    if path.is_empty() {
                        println!("Usage: fat32 write <path> <text>");
                    } else {
                        match crate::fat32::write_file(path, text.as_bytes()) {
                            Ok(()) => println!("Wrote {} bytes to FAT32 '{}'.", text.len(), path),
                            Err(e) => println!("fat32 write error: {}", e),
                        }
                    }
                }
                "mkdir" => {
                    if rest.is_empty() {
                        println!("Usage: fat32 mkdir <path>");
                    } else {
                        match crate::fat32::mkdir(rest) {
                            Ok(()) => println!("Created FAT32 directory '{}'.", rest),
                            Err(e) => println!("fat32 mkdir error: {}", e),
                        }
                    }
                }
                "rm" => {
                    if rest.is_empty() {
                        println!("Usage: fat32 rm <path>");
                    } else {
                        match crate::fat32::remove(rest) {
                            Ok(()) => println!("Removed FAT32 '{}'.", rest),
                            Err(e) => println!("fat32 rm error: {}", e),
                        }
                    }
                }
                "import" => {
                    let mut ip = rest.splitn(2, ' ');
                    let fat_path = ip.next().unwrap_or("").trim();
                    let arns_name = ip.next().map(|s| s.trim()).filter(|s| !s.is_empty());
                    if fat_path.is_empty() {
                        println!("Usage: fat32 import <fat_path> [arns_name]");
                    } else {
                        let dst = arns_name.unwrap_or_else(|| {
                            fat_path
                                .rsplit(|c| c == '/' || c == '\\')
                                .next()
                                .unwrap_or(fat_path)
                        });
                        match crate::fat32::read_file(fat_path) {
                            Ok(data) => {
                                let len = data.len();
                                crate::ramfs::write(dst, &data);
                                println!("Imported '{}' -> ArnsFS '{}' ({} bytes).", fat_path, dst, len);
                            }
                            Err(e) => println!("fat32 import error: {}", e),
                        }
                    }
                }
                "export" => {
                    let mut ep = rest.splitn(2, ' ');
                    let arns_name = ep.next().unwrap_or("").trim();
                    let fat_path = ep.next().map(|s| s.trim()).filter(|s| !s.is_empty());
                    if arns_name.is_empty() {
                        println!("Usage: fat32 export <arns_name> [fat_path]");
                    } else if let Some(data) = crate::ramfs::read(arns_name) {
                        let dst = fat_path.unwrap_or(arns_name);
                        match crate::fat32::write_file(dst, &data) {
                            Ok(()) => println!("Exported ArnsFS '{}' -> FAT32 '{}' ({} bytes).", arns_name, dst, data.len()),
                            Err(e) => println!("fat32 export error: {}", e),
                        }
                    } else {
                        println!("ArnsFS file not found: {}", arns_name);
                    }
                }
                _ => {
                    println!("Unknown fat32 subcommand '{}'. Run 'fat32 info' for usage.", sub);
                }
            }
        }
        "df" | "dirstat" | "windirstat" => {
            if arg.trim() == "-t" || arg.trim() == "--text" {
                let (used, total, count) = crate::ramfs::disk_usage();
                let free = total.saturating_sub(used);
                let pct = ((used * 100) / total.max(1)).min(100);
                let filled = (pct * 16) / 100;
                let mut bar = [b'.'; 16];
                for b in bar.iter_mut().take(filled) {
                    *b = b'#';
                }
                let bar_str = core::str::from_utf8(&bar).unwrap_or("");

                let (h_used, h_free, h_total) = crate::allocator::stats();
                let h_pct = ((h_used * 100) / h_total.max(1)).min(100);
                let h_filled = (h_pct * 16) / 100;
                let mut h_bar = [b'.'; 16];
                for b in h_bar.iter_mut().take(h_filled) {
                    *b = b'#';
                }
                let h_bar_str = core::str::from_utf8(&h_bar).unwrap_or("");

                let rows = alloc::vec![
                    alloc::vec![
                        alloc::format!("ArnsFS ({}f)", count),
                        crate::ramfs::backend_name().to_string(),
                        alloc::format!("{} KiB", used / 1024),
                        alloc::format!("{} KiB", free / 1024),
                        alloc::format!("{} KiB", total / 1024),
                        alloc::format!("{:>3}% [{}]", pct, bar_str),
                    ],
                    alloc::vec![
                        String::from("Kernel Heap"),
                        String::from("RAM"),
                        alloc::format!("{} KiB", h_used / 1024),
                        alloc::format!("{} KiB", h_free / 1024),
                        alloc::format!("{} KiB", h_total / 1024),
                        alloc::format!("{:>3}% [{}]", h_pct, h_bar_str),
                    ],
                ];
                print_table(&["Filesystem", "Backend", "Used", "Free", "Total", "Usage"], &rows);
            } else {
                crate::dirstat::start(arg);
            }
        }
        "cat" => {
            if arg.is_empty() {
                println!("Usage: cat <filename>");
            } else if cwd_is_ntfs().0 {
                let (_, ncwd) = cwd_is_ntfs();
                match crate::ntfs::read_file(&resolve_fat_path(&ncwd, arg)) {
                    Ok(data) => match core::str::from_utf8(&data) {
                        Ok(text) => {
                            print!("{}", text);
                            if !text.ends_with('\n') {
                                println!();
                            }
                        }
                        Err(_) => println!("<binary NTFS file: {} bytes>", data.len()),
                    },
                    Err(e) => println!("cat error: {}", e),
                }
            } else if cwd_is_fat32().0 {
                let (_, cwd) = cwd_is_fat32();
                match crate::fat32::read_file(&resolve_fat_path(&cwd, arg)) {
                    Ok(data) => match core::str::from_utf8(&data) {
                        Ok(text) => {
                            print!("{}", text);
                            if !text.ends_with('\n') {
                                println!();
                            }
                        }
                        Err(_) => println!("<binary FAT32 file: {} bytes>", data.len()),
                    },
                    Err(e) => println!("cat error: {}", e),
                }
            } else if is_pattern(arg) {
                let targets = expand_files(arg);
                if targets.is_empty() {
                    println!("No files match '{}'.", arg);
                } else {
                    for f in targets {
                        if let Some(data) = crate::ramfs::read(&f) {
                            vga_buffer::set_color(Color::LightCyan, Color::Black);
                            println!("=== {} ===", f);
                            vga_buffer::clear_color();
                            match core::str::from_utf8(&data) {
                                Ok(text) => {
                                    print!("{}", text);
                                    if !text.ends_with('\n') {
                                        println!();
                                    }
                                }
                                Err(_) => println!("<binary file: {} bytes>", data.len()),
                            }
                        }
                    }
                }
            } else if let Some(data) = crate::ramfs::read(&resolve_arns_path(arg)) {
                match core::str::from_utf8(&data) {
                    Ok(text) => {
                        print!("{}", text);
                        if !text.ends_with('\n') {
                            println!();
                        }
                    }
                    Err(_) => println!("<binary file: {} bytes>", data.len()),
                }
            } else {
                println!("File not found: '{}'", arg);
            }
        }
        "write" => {
            if let Some((name, content)) = arg.split_once(' ') {
                let (in_ntfs, ncwd) = cwd_is_ntfs();
                if in_ntfs {
                    let p = resolve_fat_path(&ncwd, name.trim());
                    match crate::ntfs::write_file_inplace(&p, content.as_bytes()) {
                        Ok(()) => println!("Wrote {} bytes in-place to NTFS '{}'.", content.len(), p),
                        Err(e) => println!("write error: {}", e),
                    }
                    return;
                }
                let (in_fat, cwd) = cwd_is_fat32();
                if in_fat {
                    let p = resolve_fat_path(&cwd, name.trim());
                    match crate::fat32::write_file(&p, content.as_bytes()) {
                        Ok(()) => println!("Wrote {} bytes to '{}'.", content.len(), p),
                        Err(e) => println!("write error: {}", e),
                    }
                    return;
                }
                let p = resolve_arns_path(name.trim());
                crate::ramfs::write(&p, content.as_bytes());
                println!("Wrote {} bytes to '{}'.", content.len(), name.trim());
            } else {
                println!("Usage: write <filename> <text>");
            }
        }
        "append" => {
            if let Some((name, content)) = arg.split_once(' ') {
                let p = resolve_arns_path(name.trim());
                crate::ramfs::append(&p, content.as_bytes());
                println!("Appended {} bytes to '{}'.", content.len(), name.trim());
            } else {
                println!("Usage: append <filename> <text>");
            }
        }
        "touch" => {
            if arg.is_empty() {
                println!("Usage: touch <filename>");
            } else {
                let p = resolve_arns_path(arg);
                crate::ramfs::touch(&p);
                println!("Touched '{}'.", arg);
            }
        }
        "rm" => {
            if cwd_is_ntfs().0 {
                println!("rm: NTFS file deletion is disabled for Windows safety.");
                return;
            }
            let (in_fat, cwd) = cwd_is_fat32();
            if arg.is_empty() {
                println!("Usage: rm <filename | glob | /regex/>  (e.g. rm *.jpg)");
            } else if in_fat {
                if is_pattern(arg) {
                    match crate::fat32::list_dir(&cwd) {
                        Ok(entries) => {
                            let mut removed = 0usize;
                            for e in entries {
                                if !e.is_dir && match_pattern(arg, &e.name) {
                                    let p = resolve_fat_path(&cwd, &e.name);
                                    if crate::fat32::remove(&p).is_ok() {
                                        removed += 1;
                                    }
                                }
                            }
                            println!("Removed {} FAT32 file(s) matching '{}'.", removed, arg);
                        }
                        Err(e) => println!("rm error: {}", e),
                    }
                } else {
                    let p = resolve_fat_path(&cwd, arg);
                    match crate::fat32::remove(&p) {
                        Ok(()) => println!("Removed '{}'.", p),
                        Err(e) => println!("rm error: {}", e),
                    }
                }
            } else if is_pattern(arg) {
                let targets = expand_arns_cwd(arg);
                if targets.is_empty() {
                    println!("No files match '{}'.", arg);
                } else {
                    let removed = crate::ramfs::remove_many(&targets);
                    println!("Removed {} file(s) matching '{}'.", removed, arg);
                }
            } else {
                let p = resolve_arns_path(arg);
                if crate::ramfs::remove(&p) {
                    println!("Removed '{}'.", p);
                } else {
                    println!("File not found: '{}'", arg);
                }
            }
        }
        "hex" | "hexdump" => {
            if arg.is_empty() {
                println!("Usage: hex [-n <bytes>] <file> [> <out.txt>]");
                return;
            }
            let (left, out_opt) = match arg.split_once('>') {
                Some((l, r)) => (l.trim(), Some(r.trim())),
                None => (arg.trim(), None),
            };
            let mut limit: Option<usize> = None;
            let mut src = left;
            if let Some(rest) = src.strip_prefix("-n ") {
                if let Some((num_s, file_s)) = rest.trim().split_once(' ') {
                    if let Ok(n) = num_s.trim().parse::<usize>() {
                        limit = Some(n);
                        src = file_s.trim();
                    }
                }
            }
            let (in_fat, cwd) = cwd_is_fat32();
            if let Some(out_file) = out_opt {
                if out_file.is_empty() || src.is_empty() {
                    println!("Usage: hex [-n <bytes>] <file> > <out.txt>");
                    return;
                }
                let data_opt = if in_fat {
                    crate::fat32::read_file(&resolve_fat_path(&cwd, src)).ok()
                } else {
                    crate::ramfs::read(&resolve_arns_path(src))
                };
                if let Some(data) = data_opt {
                    let dump = crate::hex::dump_to_string(&data, limit);
                    if in_fat {
                        let p = resolve_fat_path(&cwd, out_file);
                        match crate::fat32::write_file(&p, dump.as_bytes()) {
                            Ok(()) => println!("Hexdump '{}' -> '{}' ({} B).", src, p, dump.len()),
                            Err(e) => println!("hex write error: {}", e),
                        }
                    } else {
                        let out_p = resolve_arns_path(out_file);
                        crate::ramfs::write(&out_p, dump.as_bytes());
                        println!("Hexdump '{}' -> '{}' ({} B).", src, out_p, dump.len());
                    }
                } else {
                    println!("File not found: '{}'", src);
                }
            } else if in_fat {
                let p = resolve_fat_path(&cwd, src);
                crate::hex::start_in_fat32(src, &p);
            } else {
                let p = resolve_arns_path(src);
                crate::hex::start(&p);
            }
        }
        "arnsmpeg" | "ffmpeg" => {
            let parts = parse_quoted_args(arg);
            let (in_fat, cwd) = {
                let s = SHELL.lock();
                if s.in_fat32 {
                    (true, s.fat_cwd.clone())
                } else {
                    (false, s.arns_cwd.clone())
                }
            };
            crate::arnsmpeg::run(&parts, in_fat, &cwd);
        }
        "seigneurie" => {
            crate::seigneurie::start();
        }
        "gb" | "gameboy" => {
            crate::gb::start(arg);
        }
        "bytebeat" | "bb" => {
            crate::bytebeat::start(arg);
        }
        "speak" | "tts" => {
            crate::speak::start(arg);
        }
        "say" => {
            crate::speak::run_say(arg);
        }
        "dither" | "ditherboy" => {
            let opt = if arg.is_empty() { None } else { Some(arg) };
            crate::dither::start(opt);
        }
        "miner" | "btc" => {
            crate::miner::start(arg);
        }
        "hasher" | "hash" | "checksum" => {
            crate::hasher::start(arg);
        }
        "js" => {
            if arg.is_empty() {
                println!("Usage: js <expression | file.js>");
                println!("Example: js \"[1,2,3,4].map(x => x * x).join(', ')\"");
            } else {
                let code = if arg.ends_with(".js") {
                    let resolved = resolve_arns_path(arg);
                    match crate::ramfs::read(&resolved).or_else(|| crate::ramfs::read(arg)) {
                        Some(b) => String::from_utf8_lossy(&b).into_owned(),
                        None => {
                            println!("js: file not found '{}'", arg);
                            return;
                        }
                    }
                } else {
                    arg.trim_matches('"').to_string()
                };
                let (res, logs) = arns_js::eval_with_logs(&code);
                for l in logs {
                    println!("{}", l);
                }
                match res {
                    Ok(v) => {
                        vga_buffer::set_color(Color::LightGreen, Color::Black);
                        println!("=> {}", v);
                        vga_buffer::clear_color();
                    }
                    Err(e) => {
                        vga_buffer::set_color(Color::LightRed, Color::Black);
                        println!("JS Error: {}", e);
                        vga_buffer::clear_color();
                    }
                }
            }
        }
        "sheet" | "excel" => {
            let (in_fat, cwd) = cwd_is_fat32();
            if in_fat && !arg.is_empty() {
                let p = resolve_fat_path(&cwd, arg);
                crate::sheet::start_in_fat32(arg, &p);
            } else if arg.is_empty() {
                crate::sheet::start("");
            } else {
                let p = resolve_arns_path(arg);
                crate::sheet::start(&p);
            }
        }
        "edit" => {
            if arg.is_empty() {
                println!("Usage: edit <filename>");
            } else {
                let (in_fat, cwd) = cwd_is_fat32();
                if in_fat {
                    let p = resolve_fat_path(&cwd, arg);
                    crate::editor::start_in_fat32(arg, &p);
                } else {
                    let p = resolve_arns_path(arg);
                    crate::editor::start(&p);
                }
            }
        }
        "date" => {
            let dt = crate::rtc::read_datetime();
            println!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {} ({})",
                dt.year,
                dt.month,
                dt.day,
                dt.hour,
                dt.minute,
                dt.second,
                crate::rtc::tz_label(),
                crate::rtc::tz_offset_str()
            );
        }
        "time" => {
            let dt = crate::rtc::read_datetime();
            println!(
                "{:02}:{:02}:{:02} {}",
                dt.hour,
                dt.minute,
                dt.second,
                crate::rtc::tz_label()
            );
        }
        "tz" | "timezone" => {
            let spec = arg.trim();
            if spec.is_empty() {
                let dt = crate::rtc::read_datetime();
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!(
                    "Timezone: {} ({})  |  Local: {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    crate::rtc::tz_label(),
                    crate::rtc::tz_offset_str(),
                    dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
                );
                vga_buffer::clear_color();
                println!("Usage: tz <EST|EDT|CET|PST|UTC|Montreal|Paris|-5|+1|+5:30|list>");
            } else if spec.eq_ignore_ascii_case("list") || spec == "-l" || spec == "help" {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== ArnsOS Timezones (also accepts cities & offsets like -5, +5:30) ===");
                vga_buffer::clear_color();
                for &(code, off, desc) in crate::rtc::TZ_PRESETS {
                    let sign = if off < 0 { '-' } else { '+' };
                    let a = off.unsigned_abs();
                    println!("  {:<5}  UTC{}{:02}:{:02}  {}", code, sign, a / 60, a % 60, desc);
                }
            } else {
                match crate::rtc::set_timezone(spec, true) {
                    Ok((label, _)) => {
                        let dt = crate::rtc::read_datetime();
                        vga_buffer::set_color(Color::LightGreen, Color::Black);
                        println!(
                            "Timezone saved: {} ({})  ->  {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                            label,
                            crate::rtc::tz_offset_str(),
                            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
                        );
                        vga_buffer::clear_color();
                    }
                    Err(e) => {
                        vga_buffer::set_color(Color::LightRed, Color::Black);
                        println!("tz: {}", e);
                        vga_buffer::clear_color();
                    }
                }
            }
        }
        _ => {
            if let Some(target) = cmd.strip_prefix("./") {
                if target.is_empty() {
                    println!("Usage: ./<file.elf> [args...]");
                } else {
                    let data_opt = {
                        let (in_fat, fcwd, in_ntfs, ncwd) = {
                            let s = SHELL.lock();
                            (s.in_fat32, s.fat_cwd.clone(), s.in_ntfs, s.ntfs_cwd.clone())
                        };
                        if in_ntfs {
                            crate::ntfs::read_file(&resolve_fat_path(&ncwd, target)).ok()
                        } else if in_fat {
                            crate::fat32::read_file(&resolve_fat_path(&fcwd, target)).ok()
                        } else {
                            crate::ramfs::read(&resolve_arns_path(target))
                        }
                    };
                    match data_opt {
                        Some(elf_bytes) => match crate::user::exec_elf_with_args(&elf_bytes, arg.trim()) {
                            Ok(code) => {
                                vga_buffer::set_color(Color::LightCyan, Color::Black);
                                println!("[Ring 3] '{}' exited with code {}", target, code);
                                vga_buffer::clear_color();
                            }
                            Err(e) => {
                                vga_buffer::set_color(Color::LightRed, Color::Black);
                                println!("[Ring 3] Failed to execute '{}': {}", target, e);
                                vga_buffer::clear_color();
                            }
                        },
                        None => println!("Unknown command or file: '{}'", cmd),
                    }
                }
            } else {
                println!("Unknown command: '{}' (type 'help')", cmd);
            }
        }
    }
}

fn read_cpu_brand() -> String {
    let mut bytes = [0u8; 48];
    let max_ext = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0004 {
        for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
            let r = core::arch::x86_64::__cpuid(*leaf);
            let off = i * 16;
            bytes[off..off + 4].copy_from_slice(&r.eax.to_le_bytes());
            bytes[off + 4..off + 8].copy_from_slice(&r.ebx.to_le_bytes());
            bytes[off + 8..off + 12].copy_from_slice(&r.ecx.to_le_bytes());
            bytes[off + 12..off + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
        let s = core::str::from_utf8(&bytes).unwrap_or("x86_64 CPU");
        return s.trim_matches('\0').trim().to_string();
    }
    String::from("x86_64 CPU")
}

fn print_fetch() {
    let logo: [&str; 6] = [
        r"    ___                    ____  _____ ",
        r"   /   |  _________  _____/ __ \/ ___/ ",
        r"  / /| | / ___/ __ \/ ___/ / / /\__ \  ",
        r" / ___ |/ /  / / / (__  ) /_/ /___/ /  ",
        r"/_/  |_/_/  /_/ /_/____/\____//____/   ",
        r"                                       ",
    ];
    let (fb_w, fb_h) = crate::fb::dimensions();
    let (used, _, total) = crate::allocator::stats();
    let secs = interrupts::ticks() / interrupts::TIMER_HZ;
    let dt = crate::rtc::read_datetime();
    let cpu = read_cpu_brand();
    let files = crate::ramfs::list().len();

    let info: [(&str, String); 6] = [
        ("OS     ", alloc::format!("ArnsOS v{} (x86_64 Rust)", env!("CARGO_PKG_VERSION"))),
        ("CPU    ", cpu),
        ("Video  ", alloc::format!("HD {}x{} 32bpp (Double-Buffered)", fb_w, fb_h)),
        ("Memory ", alloc::format!("{} / {} MiB Dynamic Heap ({} MiB Phys RAM)", used / (1024 * 1024), total / (1024 * 1024), crate::allocator::phys_ram_bytes() / (1024 * 1024))),
        ("Uptime ", alloc::format!("{}s | RTC {:02}:{:02}:{:02} {}", secs, dt.hour, dt.minute, dt.second, crate::rtc::tz_label())),
        ("Disk   ", alloc::format!(
            "{} files ({})",
            files,
            crate::ramfs::backend_name()
        )),
    ];

    println!();
    for i in 0..6 {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        print!("{}  ", logo[i]);
        vga_buffer::set_color(Color::Yellow, Color::Black);
        print!("{}: ", info[i].0);
        vga_buffer::set_color(Color::White, Color::Black);
        println!("{}", info[i].1);
    }

    // Color palette swatch
    print!("                                         ");
    let swatches = [
        Color::Red,
        Color::LightRed,
        Color::Yellow,
        Color::LightGreen,
        Color::LightCyan,
        Color::LightBlue,
        Color::Pink,
        Color::White,
    ];
    for c in swatches {
        vga_buffer::set_color(c, c);
        print!("   ");
    }
    vga_buffer::clear_color();
    println!("\n");
}

// --- Pure-Rust Glob (*, ?) & Regex (^, $, ., *, +, ?, [...], \d, \w, \s, |) Engine ---

fn is_pattern(s: &str) -> bool {
    s.contains('*') || s.contains('?') || (s.len() >= 2 && s.starts_with('/') && s.ends_with('/'))
}

fn glob_match(pat: &str, text: &str) -> bool {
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

fn match_pattern(pat: &str, text: &str) -> bool {
    if pat.len() >= 2 && pat.starts_with('/') && pat.ends_with('/') {
        regex_match(&pat[1..pat.len() - 1], text)
    } else {
        glob_match(pat, text)
    }
}

fn expand_files(pat: &str) -> Vec<String> {
    expand_arns_cwd(pat)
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
