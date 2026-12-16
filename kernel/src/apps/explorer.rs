//! ArnsExplorer — HD Dual-Pane Graphical File Manager for ArnsOS (ArnsFS / FAT32 / NTFS).
//!
//! Features:
//! - Side-by-side dual panes with independent drive tabs (`ArnsFS`, `FAT32`, `NTFS`)
//! - Live Preview Bar: cached image thumbnails, text/code snippets, and binary magic header info
//! - Click-and-Drag between panes to copy files across filesystems (`NTFS -> ArnsFS`, `ArnsFS <-> FAT32`)
//! - Seamless app launching & return: opening images (`view`), videos (`video`), text (`edit`),
//!   or binaries (`hex`) returns straight back to ArnsExplorer when you press `Esc`!

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::ramfs;
use crate::ui::{SplitAxis, Splitter};

const TOP_H: usize = 38;
const PREVIEW_H: usize = 108;
const BOT_H: usize = 26;
const PANE_HDR_H: usize = 52;
const ROW_H: usize = 20;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RETURN_TO_EXPLORER: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum FsKind {
    ArnsFs,
    Fat32,
    Ntfs,
}

impl FsKind {
    fn label(self) -> &'static str {
        match self {
            Self::ArnsFs => "ArnsFS",
            Self::Fat32 => "FAT32",
            Self::Ntfs => "NTFS",
        }
    }
}

#[derive(Clone)]
struct Entry {
    name: String,
    size: u64,
    is_dir: bool,
    is_parent: bool,
}

enum PreviewData {
    None,
    Dir { count: usize },
    Image {
        orig_w: usize,
        orig_h: usize,
        tw: usize,
        th: usize,
        format: &'static str,
        rgb: Vec<u8>,
    },
    Text { lines: Vec<String> },
    Audio {
        codec: &'static str,
        title: Option<String>,
        artist: Option<String>,
        album: Option<String>,
        specs: String,
    },
    Binary { kind: &'static str, hex_head: String },
}

struct PreviewCache {
    key: String, // "fs:full_path"
    title: String,
    meta: String,
    data: PreviewData,
}

struct Pane {
    fs: FsKind,
    cwd: String,
    entries: Vec<Entry>,
    selected: usize,
    scroll: usize,
}

impl Pane {
    fn new(fs: FsKind, cwd: &str) -> Self {
        let mut p = Self {
            fs,
            cwd: cwd.to_string(),
            entries: Vec::new(),
            selected: 0,
            scroll: 0,
        };
        p.refresh();
        p
    }

    fn refresh(&mut self) {
        let mut list: Vec<Entry> = Vec::new();
        let at_root = self.cwd.is_empty() || self.cwd == "/";
        if !at_root {
            list.push(Entry {
                name: String::from(".."),
                size: 0,
                is_dir: true,
                is_parent: true,
            });
        }

        match self.fs {
            FsKind::ArnsFs => {
                let mut raw = ramfs::list_dir(&self.cwd);
                raw.sort_by(|a, b| {
                    b.2.cmp(&a.2)
                        .then_with(|| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()))
                });
                for (name, size, is_dir) in raw {
                    list.push(Entry { name, size: size as u64, is_dir, is_parent: false });
                }
            }
            FsKind::Fat32 => {
                let dir = if self.cwd.is_empty() { "/" } else { self.cwd.as_str() };
                let mut raw = crate::fat32::list_dir(dir).unwrap_or_default();
                raw.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                });
                for e in raw {
                    if e.name == "." || e.name == ".." {
                        continue;
                    }
                    list.push(Entry { name: e.name, size: e.size as u64, is_dir: e.is_dir, is_parent: false });
                }
            }
            FsKind::Ntfs => {
                let dir = if self.cwd.is_empty() { "/" } else { self.cwd.as_str() };
                let mut raw = crate::ntfs::list_dir(dir).unwrap_or_default();
                raw.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
                });
                for e in raw {
                    if e.name == "." || e.name == ".." {
                        continue;
                    }
                    list.push(Entry { name: e.name, size: e.size, is_dir: e.is_dir, is_parent: false });
                }
            }
        }

        self.entries = list;
        if self.selected >= self.entries.len() {
            self.selected = self.entries.len().saturating_sub(1);
        }
        if self.scroll > self.selected {
            self.scroll = self.selected;
        }
    }

    fn full_path(&self, name: &str) -> String {
        match self.fs {
            FsKind::ArnsFs => {
                if self.cwd.is_empty() {
                    name.to_string()
                } else {
                    format!("{}/{}", self.cwd.trim_end_matches('/'), name)
                }
            }
            FsKind::Fat32 | FsKind::Ntfs => {
                if self.cwd.is_empty() || self.cwd == "/" {
                    format!("/{}", name)
                } else {
                    format!("{}/{}", self.cwd.trim_end_matches('/'), name)
                }
            }
        }
    }

    fn go_up(&mut self) {
        if self.cwd.is_empty() || self.cwd == "/" {
            return;
        }
        match self.fs {
            FsKind::ArnsFs => {
                self.cwd = match self.cwd.rsplit_once('/') {
                    Some((p, _)) => p.to_string(),
                    None => String::new(),
                };
            }
            FsKind::Fat32 | FsKind::Ntfs => {
                let trimmed = self.cwd.trim_end_matches('/');
                self.cwd = match trimmed.rsplit_once('/') {
                    Some(("", _)) | None => String::from("/"),
                    Some((p, _)) => p.to_string(),
                };
            }
        }
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    fn enter_dir(&mut self, name: &str) {
        self.cwd = self.full_path(name);
        self.selected = 0;
        self.scroll = 0;
        self.refresh();
    }

    fn display_path(&self) -> String {
        match self.fs {
            FsKind::ArnsFs => {
                if self.cwd.is_empty() { String::from("arns:/") } else { format!("arns:/{}", self.cwd) }
            }
            FsKind::Fat32 => {
                if self.cwd.is_empty() || self.cwd == "/" { String::from("/fat/") } else { format!("/fat{}", self.cwd) }
            }
            FsKind::Ntfs => {
                if self.cwd.is_empty() || self.cwd == "/" { String::from("/ntfs/ [RO]") } else { format!("/ntfs{} [RO]", self.cwd) }
            }
        }
    }
}

struct DragOp {
    src_pane: usize,
    entry_idx: usize,
    name: String,
    start_x: i32,
    start_y: i32,
    active: bool, // becomes true once dragged > 8px
}

struct ExplorerState {
    panes: [Pane; 2],
    active_pane: usize,
    preview: PreviewCache,
    status_msg: String,
    status_is_err: bool,
    // Mouse & Drag-and-Drop
    drag: Option<DragOp>,
    last_click_tick: u64,
    last_click_pane: usize,
    last_click_row: usize,
    prev_left: bool,
    mouse_x: i32,
    mouse_y: i32,
    cursor_saved: bool,
    saved_x: usize,
    saved_y: usize,
    saved_patch: [u8; 26 * 26 * 4],
    v_split: Splitter,
    dirty: bool,
}

static STATE: Mutex<Option<ExplorerState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn take_return_to_explorer() -> bool {
    RETURN_TO_EXPLORER.swap(false, Ordering::Relaxed)
}

pub fn resume() {
    if let Some(st) = STATE.lock().as_mut() {
        st.panes[0].refresh();
        st.panes[1].refresh();
        st.preview.key.clear();
        st.drag = None;
        st.prev_left = false;
        st.cursor_saved = false;
        st.dirty = true;
        ACTIVE.store(true, Ordering::Relaxed);
    }
    update();
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::Relaxed);
    RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
    *STATE.lock() = None;
}

pub fn start(initial_arns_dir: &str) {
    let left = Pane::new(FsKind::ArnsFs, initial_arns_dir);
    let right_fs = if !crate::ntfs::list_dir("/").unwrap_or_default().is_empty() {
        FsKind::Ntfs
    } else if !crate::fat32::list_dir("/").unwrap_or_default().is_empty() {
        FsKind::Fat32
    } else {
        FsKind::ArnsFs
    };
    let right = Pane::new(right_fs, if right_fs == FsKind::ArnsFs { "pics" } else { "/" });

    RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
    *STATE.lock() = Some(ExplorerState {
        panes: [left, right],
        active_pane: 0,
        preview: PreviewCache {
            key: String::new(),
            title: String::new(),
            meta: String::new(),
            data: PreviewData::None,
        },
        status_msg: String::from("Ready — Drag files between panes to copy | Dbl-Click/Enter: Open | F5: Copy | F7: Mkdir | Del: Delete"),
        status_is_err: false,
        drag: None,
        last_click_tick: 0,
        last_click_pane: 0,
        last_click_row: usize::MAX,
        prev_left: false,
        mouse_x: 400,
        mouse_y: 300,
        cursor_saved: false,
        saved_x: 0,
        saved_y: 0,
        saved_patch: [0; 26 * 26 * 4],
        v_split: Splitter::new(SplitAxis::Vertical, 500, 240, 760),
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

fn is_img_ext(lower: &str) -> bool {
    lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
        || lower.ends_with(".webp") || lower.ends_with(".gif") || lower.ends_with(".qoi")
        || lower.ends_with(".bmp") || lower.ends_with(".tga") || lower.ends_with(".ico")
        || lower.ends_with(".iaz") || lower.ends_with(".ppm")
}

fn is_vid_ext(lower: &str) -> bool {
    lower.ends_with(".mp4") || lower.ends_with(".mov") || lower.ends_with(".m4v")
        || lower.ends_with(".mkv") || lower.ends_with(".webm")
        || lower.ends_with(".h265") || lower.ends_with(".hevc") || lower.ends_with(".h264")
        || lower.ends_with(".avi") || lower.ends_with(".mpg")
}

fn is_text_ext(lower: &str) -> bool {
    lower.ends_with(".txt") || lower.ends_with(".as") || lower.ends_with(".rs")
        || lower.ends_with(".md") || lower.ends_with(".toml") || lower.ends_with(".json")
        || lower.ends_with(".csv") || lower.ends_with(".cfg") || lower.ends_with(".log")
}

fn parse_audio_preview(lower: &str, data: &[u8]) -> PreviewData {
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;

    // 1. FLAC (STREAMINFO + VORBIS_COMMENT)
    if data.len() >= 42 && &data[0..4] == b"fLaC" {
        let mut pos = 4usize;
        let mut sr = 0u32;
        let mut ch = 0u32;
        let mut bps = 0u32;
        let mut total_samples = 0u64;
        while pos + 4 <= data.len() {
            let hdr = data[pos];
            let last = (hdr & 0x80) != 0;
            let btype = hdr & 0x7F;
            let blen = ((data[pos + 1] as usize) << 16) | ((data[pos + 2] as usize) << 8) | (data[pos + 3] as usize);
            pos += 4;
            if pos + blen > data.len() { break; }
            let blk = &data[pos..pos + blen];
            if btype == 0 && blk.len() >= 18 {
                let b10 = blk[10] as u32;
                let b11 = blk[11] as u32;
                let b12 = blk[12] as u32;
                let b13 = blk[13] as u32;
                sr = (b10 << 12) | (b11 << 4) | (b12 >> 4);
                ch = ((b12 >> 1) & 7) + 1;
                bps = (((b12 & 1) << 4) | (b13 >> 4)) + 1;
                total_samples = (((b13 & 0x0F) as u64) << 32)
                    | ((blk[14] as u64) << 24)
                    | ((blk[15] as u64) << 16)
                    | ((blk[16] as u64) << 8)
                    | (blk[17] as u64);
            } else if btype == 4 && blk.len() >= 8 {
                let vlen = u32::from_le_bytes([blk[0], blk[1], blk[2], blk[3]]) as usize;
                let mut vp = 4 + vlen;
                if vp + 4 <= blk.len() {
                    let count = u32::from_le_bytes([blk[vp], blk[vp + 1], blk[vp + 2], blk[vp + 3]]) as usize;
                    vp += 4;
                    for _ in 0..count.min(32) {
                        if vp + 4 > blk.len() { break; }
                        let clen = u32::from_le_bytes([blk[vp], blk[vp + 1], blk[vp + 2], blk[vp + 3]]) as usize;
                        vp += 4;
                        if vp + clen > blk.len() { break; }
                        if let Ok(s) = core::str::from_utf8(&blk[vp..vp + clen]) {
                            if let Some((k, v)) = s.split_once('=') {
                                match k.to_ascii_uppercase().as_str() {
                                    "TITLE" => title = Some(v.trim().to_string()),
                                    "ARTIST" => artist = Some(v.trim().to_string()),
                                    "ALBUM" => album = Some(v.trim().to_string()),
                                    _ => {}
                                }
                            }
                        }
                        vp += clen;
                    }
                }
            }
            pos += blen;
            if last { break; }
        }
        let secs = if sr > 0 { total_samples / sr as u64 } else { 0 };
        let specs = format!("{} Hz | {} ch | {}-bit | {:02}:{:02}", sr, ch, bps, secs / 60, secs % 60);
        return PreviewData::Audio { codec: "FLAC", title, artist, album, specs };
    }

    // 2. WAV (RIFF WAVE)
    if data.len() >= 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        let ch = u16::from_le_bytes([data[22], data[23]]);
        let sr = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
        let bps = u16::from_le_bytes([data[34], data[35]]);
        let byte_rate = (sr as u64) * (ch as u64) * ((bps / 8).max(1) as u64);
        let secs = if byte_rate > 0 { data.len().saturating_sub(44) as u64 / byte_rate } else { 0 };
        let specs = format!("{} Hz | {} ch | {}-bit PCM | {:02}:{:02}", sr, ch, bps, secs / 60, secs % 60);
        return PreviewData::Audio { codec: "WAV", title, artist, album, specs };
    }

    // 3. MP3 (ID3v2 + ID3v1 fallback)
    if lower.ends_with(".mp3") || (data.len() >= 10 && &data[0..3] == b"ID3") {
        if data.len() >= 10 && &data[0..3] == b"ID3" {
            let tag_size = (((data[6] as usize) & 0x7F) << 21)
                | (((data[7] as usize) & 0x7F) << 14)
                | (((data[8] as usize) & 0x7F) << 7)
                | ((data[9] as usize) & 0x7F);
            let end = (10 + tag_size).min(data.len());
            let mut pos = 10usize;
            while pos + 10 <= end {
                let id = &data[pos..pos + 4];
                if id[0] == 0 { break; }
                let fsz = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
                pos += 10;
                if fsz == 0 || pos + fsz > end { break; }
                let payload = &data[pos..pos + fsz];
                if payload.len() >= 2 && (payload[0] == 0 || payload[0] == 3) {
                    let txt: String = payload[1..]
                        .iter()
                        .copied()
                        .filter(|&b| b >= 0x20 && b <= 0x7E)
                        .map(|b| b as char)
                        .collect();
                    let t = txt.trim().to_string();
                    if !t.is_empty() {
                        match id {
                            b"TIT2" => title = Some(t),
                            b"TPE1" => artist = Some(t),
                            b"TALB" => album = Some(t),
                            _ => {}
                        }
                    }
                }
                pos += fsz;
            }
        }
        // ID3v1 fallback at EOF (last 128 bytes starting with "TAG")
        if data.len() >= 128 && &data[data.len() - 128..data.len() - 125] == b"TAG" {
            let tag = &data[data.len() - 128..];
            let read_v1 = |s: &[u8]| -> Option<String> {
                let txt: String = s.iter().copied().take_while(|&b| b != 0).filter(|&b| b >= 0x20 && b <= 0x7E).map(|b| b as char).collect();
                let t = txt.trim().to_string();
                if t.is_empty() { None } else { Some(t) }
            };
            if title.is_none() { title = read_v1(&tag[3..33]); }
            if artist.is_none() { artist = read_v1(&tag[33..63]); }
            if album.is_none() { album = read_v1(&tag[63..93]); }
        }
        let approx_secs = (data.len() as u64) / 24_000; // ~192 kbps estimate
        let specs = format!("MPEG Layer III | ~{:02}:{:02} | {}", approx_secs / 60, approx_secs % 60, crate::shell::fmt_size(data.len() as u64));
        return PreviewData::Audio { codec: "MP3", title, artist, album, specs };
    }

    // 4. AAZ1 / QOA / AAC / AIFF / AU
    let codec = if data.len() >= 4 && &data[0..4] == b"AAZ1" { "AAZ1" }
        else if data.len() >= 4 && &data[0..4] == b"qoaf" { "QOA" }
        else if lower.ends_with(".aac") || lower.ends_with(".m4a") { "AAC" }
        else if lower.ends_with(".aiff") || lower.ends_with(".aif") { "AIFF" }
        else { "AUDIO" };
    let specs = format!("{} | 16-bit 48 kHz Stereo DMA", crate::shell::fmt_size(data.len() as u64));
    PreviewData::Audio { codec, title, artist, album, specs }
}

fn read_pane_file(pane: &Pane, name: &str) -> Result<Vec<u8>, String> {
    let path = pane.full_path(name);
    match pane.fs {
        FsKind::ArnsFs => ramfs::read(&path).ok_or_else(|| format!("Cannot read '{}'", path)),
        FsKind::Fat32 => crate::fat32::read_file(&path).map_err(|e| format!("FAT32: {}", e)),
        FsKind::Ntfs => crate::ntfs::read_file(&path).map_err(|e| format!("NTFS: {}", e)),
    }
}

fn write_pane_file(pane: &Pane, name: &str, data: &[u8]) -> Result<(), String> {
    let path = pane.full_path(name);
    match pane.fs {
        FsKind::ArnsFs => {
            ramfs::write(&path, data);
            Ok(())
        }
        FsKind::Fat32 => crate::fat32::write_file(&path, data).map_err(|e| format!("FAT32: {}", e)),
        FsKind::Ntfs => Err(String::from("NTFS is Read-Only protected")),
    }
}

fn update_preview_if_needed(st: &mut ExplorerState) {
    let p = &st.panes[st.active_pane];
    let Some(entry) = p.entries.get(p.selected).cloned() else {
        st.preview.key.clear();
        st.preview.data = PreviewData::None;
        return;
    };
    let full = p.full_path(&entry.name);
    let key = format!("{}:{}", p.fs.label(), full);
    if st.preview.key == key {
        return;
    }

    st.preview.key = key;
    st.preview.title = entry.name.clone();
    st.preview.meta = if entry.is_dir {
        format!("Directory | {}", p.fs.label())
    } else {
        format!("{} | {}", crate::shell::fmt_size(entry.size), p.fs.label())
    };

    if entry.is_dir {
        let count = if entry.is_parent {
            0
        } else {
            match p.fs {
                FsKind::ArnsFs => ramfs::list_dir(&full).len(),
                FsKind::Fat32 => crate::fat32::list_dir(&full).map(|v| v.len()).unwrap_or(0),
                FsKind::Ntfs => crate::ntfs::list_dir(&full).map(|v| v.len()).unwrap_or(0),
            }
        };
        st.preview.data = PreviewData::Dir { count };
        return;
    }

    let lower = entry.name.to_ascii_lowercase();
    // Cap preview read to 12 MiB so huge videos/GGUFs don't lag selection
    if entry.size > 12 * 1024 * 1024 {
        let kind = if lower.ends_with(".gguf") {
            "GGUF LLM Model (run with: ai <file>)"
        } else if is_vid_ext(&lower) {
            "HD Video (Enter / Double-Click to play)"
        } else {
            "Large Binary File"
        };
        st.preview.data = PreviewData::Binary {
            kind,
            hex_head: format!("File size: {} (too large for inline preview)", crate::shell::fmt_size(entry.size)),
        };
        return;
    }

    let Ok(bytes) = read_pane_file(p, &entry.name) else {
        st.preview.data = PreviewData::Binary {
            kind: "Unreadable File",
            hex_head: String::from("(unable to read file bytes)"),
        };
        return;
    };

    if is_img_ext(&lower) {
        if let Some((ow, oh, tw, th, fmt, rgb)) = crate::viewer::decode_thumbnail(&bytes, 136) {
            st.preview.meta = format!("{} {}x{} | {} | {}", fmt, ow, oh, crate::shell::fmt_size(entry.size), p.fs.label());
            st.preview.data = PreviewData::Image { orig_w: ow, orig_h: oh, tw, th, format: fmt, rgb };
            return;
        }
    }

    if crate::player::is_audio_file(&lower) {
        st.preview.data = parse_audio_preview(&lower, &bytes);
        return;
    }

    if is_text_ext(&lower) || (bytes.len() <= 65536 && bytes.iter().take(128).all(|&b| b == b'\n' || b == b'\r' || b == b'\t' || (b >= 0x20 && b <= 0x7E))) {
        let txt = core::str::from_utf8(&bytes[..bytes.len().min(2048)]).unwrap_or("");
        let lines: Vec<String> = txt.lines().take(5).map(|l| l.replace('\t', "  ")).collect();
        st.preview.data = PreviewData::Text { lines };
        return;
    }

    let kind = if bytes.starts_with(b"\x7fELF") {
        "ELF64 Ring 3 Executable (Enter to run)"
    } else if bytes.starts_with(b"GGUF") {
        "GGUF Transformer Model (ArnsAI)"
    } else if is_vid_ext(&lower) {
        "Video Stream (Enter to play in ArnsVideo)"
    } else if lower.ends_with(".mp3") || lower.ends_with(".flac") || lower.ends_with(".wav") || lower.ends_with(".aaz") {
        "Audio File (play <file>)"
    } else if lower.ends_with(".torrent") {
        "BitTorrent Metainfo (torrent <file>)"
    } else {
        "Binary File (Enter to inspect in ArnsHex)"
    };
    let mut hex = String::from("Hex: ");
    for &b in bytes.iter().take(16) {
        hex.push_str(&format!("{:02X} ", b));
    }
    st.preview.data = PreviewData::Binary { kind, hex_head: hex };
}

fn copy_entry_between_panes(src_i: usize, entry_idx: usize, dst_i: usize) {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };
    let Some(entry) = st.panes[src_i].entries.get(entry_idx).cloned() else { return; };
    if entry.is_dir {
        st.status_msg = String::from("Copy: select a file (directory copy not supported yet)");
        st.status_is_err = true;
        st.dirty = true;
        return;
    }
    match read_pane_file(&st.panes[src_i], &entry.name) {
        Ok(bytes) => {
            let sz = bytes.len();
            match write_pane_file(&st.panes[dst_i], &entry.name, &bytes) {
                Ok(()) => {
                    st.panes[dst_i].refresh();
                    st.status_msg = format!(
                        "Copied '{}' ({}) -> {}",
                        entry.name,
                        crate::shell::fmt_size(sz as u64),
                        st.panes[dst_i].display_path()
                    );
                    st.status_is_err = false;
                }
                Err(e) => {
                    st.status_msg = format!("Copy failed: {}", e);
                    st.status_is_err = true;
                }
            }
        }
        Err(e) => {
            st.status_msg = format!("Read failed: {}", e);
            st.status_is_err = true;
        }
    }
    st.dirty = true;
}

fn copy_selected_to_other_pane() {
    let (src_i, idx) = match STATE.lock().as_ref() {
        Some(st) => (st.active_pane, st.panes[st.active_pane].selected),
        None => return,
    };
    copy_entry_between_panes(src_i, idx, 1 - src_i);
}

fn delete_selected() {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };
    let p = &mut st.panes[st.active_pane];
    let Some(entry) = p.entries.get(p.selected).cloned() else { return; };
    if entry.is_parent {
        return;
    }
    let full = p.full_path(&entry.name);
    let res: Result<(), String> = match p.fs {
        FsKind::ArnsFs => {
            if entry.is_dir {
                ramfs::rmdir(&full).map_err(|e| e.to_string())
            } else {
                ramfs::remove(&full);
                Ok(())
            }
        }
        FsKind::Fat32 => crate::fat32::remove(&full).map_err(|e| format!("FAT32: {}", e)),
        FsKind::Ntfs => Err(String::from("NTFS is Read-Only protected")),
    };
    match res {
        Ok(()) => {
            p.refresh();
            st.preview.key.clear();
            st.status_msg = format!("Deleted '{}'", entry.name);
            st.status_is_err = false;
        }
        Err(e) => {
            st.status_msg = format!("Delete failed: {}", e);
            st.status_is_err = true;
        }
    }
    st.dirty = true;
}

fn create_new_folder() {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };
    let p = &mut st.panes[st.active_pane];
    let seq = (crate::interrupts::ticks() % 900) + 100;
    let name = format!("folder_{}", seq);
    let full = p.full_path(&name);
    match p.fs {
        FsKind::ArnsFs => {
            ramfs::mkdir(&full);
            p.refresh();
            st.status_msg = format!("Created folder '{}'", name);
            st.status_is_err = false;
        }
        FsKind::Fat32 => match crate::fat32::mkdir(&full) {
            Ok(()) => {
                p.refresh();
                st.status_msg = format!("Created FAT32 folder '{}'", name);
                st.status_is_err = false;
            }
            Err(e) => {
                st.status_msg = format!("Mkdir failed: {}", e);
                st.status_is_err = true;
            }
        },
        FsKind::Ntfs => {
            st.status_msg = String::from("NTFS is Read-Only protected");
            st.status_is_err = true;
        }
    }
    st.dirty = true;
}

fn open_selected() {
    let action: Option<(FsKind, String, String)> = {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else { return; };
        let p = &mut st.panes[st.active_pane];
        let Some(entry) = p.entries.get(p.selected).cloned() else { return; };
        if entry.is_parent {
            p.go_up();
            st.dirty = true;
            return;
        }
        if entry.is_dir {
            p.enter_dir(&entry.name);
            st.dirty = true;
            return;
        }
        Some((p.fs, p.cwd.clone(), entry.name))
    };

    let Some((fs, dir, name)) = action else { return; };
    let lower = name.to_ascii_lowercase();
    let full_arns = if dir.is_empty() { name.clone() } else { format!("{}/{}", dir.trim_end_matches('/'), name) };

    let launch_fullscreen = is_img_ext(&lower)
        || (is_vid_ext(&lower) && fs == FsKind::ArnsFs)
        || (crate::player::is_audio_file(&lower) && fs != FsKind::Ntfs)
        || (is_text_ext(&lower) && fs == FsKind::ArnsFs)
        || (fs == FsKind::ArnsFs && !lower.ends_with(".elf"));

    if launch_fullscreen {
        // Suspend Explorer (keep STATE intact!) and return to Explorer when child app exits!
        ACTIVE.store(false, Ordering::Relaxed);
        RETURN_TO_EXPLORER.store(true, Ordering::Relaxed);

        if is_img_ext(&lower) {
            match fs {
                FsKind::ArnsFs => crate::viewer::start(&full_arns),
                FsKind::Fat32 => crate::viewer::start_from_fat32(&dir, &name),
                FsKind::Ntfs => crate::viewer::start_from_ntfs_with_opts(&dir, &name, false),
            }
            if !crate::viewer::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        } else if is_vid_ext(&lower) {
            crate::video::start_from_gui(&full_arns);
            if !crate::video::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        } else if crate::player::is_audio_file(&lower) {
            match fs {
                FsKind::ArnsFs => crate::player::start_arns(&full_arns),
                FsKind::Fat32 => crate::player::start_fat32(&dir, Some(&name)),
                FsKind::Ntfs => {}
            }
            if !crate::player::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        } else if lower.ends_with(".gb") || lower.ends_with(".gbc") {
            let gb_path = match fs {
                FsKind::ArnsFs => full_arns.clone(),
                FsKind::Fat32 => format!("/fat/{}", crate::shell::resolve_fat_path(&dir, &name)),
                FsKind::Ntfs => format!("/ntfs/{}", crate::shell::resolve_fat_path(&dir, &name)),
            };
            crate::gb::start(&gb_path);
            if !crate::gb::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        } else if is_text_ext(&lower) {
            crate::editor::start(&full_arns);
            if !crate::editor::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        } else {
            crate::hex::start(&full_arns);
            if !crate::hex::is_active() {
                RETURN_TO_EXPLORER.store(false, Ordering::Relaxed);
                resume();
            }
        }
        return;
    }

    if lower.ends_with(".elf") && fs == FsKind::ArnsFs {
        close_silent();
        crate::vga_buffer::redraw_all();
        if let Some(bytes) = ramfs::read(&full_arns) {
            let _ = crate::user::exec_elf(&bytes);
        }
        crate::shell::print_prompt();
        return;
    }

    if let Some(st) = STATE.lock().as_mut() {
        st.status_msg = format!("Drag '{}' to ArnsFS pane (or press F5) to open this file type", name);
        st.status_is_err = false;
        st.dirty = true;
    }
}

pub fn handle_key(key: DecodedKey) {
    match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q' | 'Q') => {
            // main.rs handles redraw_all() + print_prompt() cleanly once on exit!
            close_silent();
        }
        DecodedKey::Unicode('\t') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.active_pane = 1 - st.active_pane;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('k' | 'K') => {
            if let Some(st) = STATE.lock().as_mut() {
                let p = &mut st.panes[st.active_pane];
                if p.selected > 0 {
                    p.selected -= 1;
                    if p.selected < p.scroll { p.scroll = p.selected; }
                    st.dirty = true;
                }
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('j' | 'J') => {
            if let Some(st) = STATE.lock().as_mut() {
                let (_, fb_h) = fb::dimensions();
                let vis = fb_h.saturating_sub(TOP_H + PREVIEW_H + BOT_H + PANE_HDR_H + 16) / ROW_H;
                let p = &mut st.panes[st.active_pane];
                if p.selected + 1 < p.entries.len() {
                    p.selected += 1;
                    if vis > 0 && p.selected >= p.scroll + vis {
                        p.scroll = p.selected + 1 - vis;
                    }
                    st.dirty = true;
                }
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('\x08') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.panes[st.active_pane].go_up();
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('\n') => open_selected(),
        DecodedKey::RawKey(KeyCode::F5) | DecodedKey::Unicode('c' | 'C') => copy_selected_to_other_pane(),
        DecodedKey::RawKey(KeyCode::F7) | DecodedKey::Unicode('n' | 'N') => create_new_folder(),
        DecodedKey::RawKey(KeyCode::Delete) | DecodedKey::Unicode('\x7f') => delete_selected(),
        DecodedKey::Unicode('r' | 'R') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.panes[0].refresh();
                st.panes[1].refresh();
                st.preview.key.clear();
                st.status_msg = String::from("Refreshed both panes.");
                st.status_is_err = false;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('1') => switch_active_fs(FsKind::ArnsFs),
        DecodedKey::Unicode('2') => switch_active_fs(FsKind::Fat32),
        DecodedKey::Unicode('3') => switch_active_fs(FsKind::Ntfs),
        _ => {}
    }
}

fn switch_active_fs(fs: FsKind) {
    if let Some(st) = STATE.lock().as_mut() {
        let p = &mut st.panes[st.active_pane];
        p.fs = fs;
        p.cwd = if fs == FsKind::ArnsFs { String::new() } else { String::from("/") };
        p.selected = 0;
        p.scroll = 0;
        p.refresh();
        st.status_msg = format!("Switched pane {} to {}", st.active_pane + 1, fs.label());
        st.status_is_err = false;
        st.dirty = true;
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h <= TOP_H + PREVIEW_H + BOT_H + PANE_HDR_H {
        return;
    }

    let (mx, my, buttons) = crate::mouse::state_hd();
    let left = (buttons & 1) != 0;
    let scroll = crate::mouse::take_scroll();
    let now = crate::interrupts::ticks();

    let mut deferred_open = false;
    let mut deferred_copy = false;
    let mut deferred_drag_drop: Option<(usize, usize, usize)> = None;
    let mut deferred_mkdir = false;
    let mut deferred_del = false;
    let mut deferred_close = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else { return; };

        let prev_left = st.prev_left;
        let just_pressed = left && !prev_left;
        let just_released = !left && prev_left;
        st.prev_left = left;

        let panes_bottom = fb_h.saturating_sub(PREVIEW_H + BOT_H + 6);
        let now_t = crate::interrupts::ticks();
        let dbl_t = (crate::interrupts::TIMER_HZ / 3).max(15);
        let (v_vis, _v_chg) = st.v_split.update(mx, my, left, prev_left, 8, fb_w.saturating_sub(16), TOP_H + 6, panes_bottom, now_t, dbl_t);
        if v_vis {
            st.dirty = true;
        }
        let mid_x = st.v_split.pos(8, fb_w.saturating_sub(16));
        let ux = mx.max(0) as usize;
        let uy = my.max(0) as usize;

        if scroll != 0 {
            let p_idx = if ux < mid_x { 0 } else { 1 };
            let p = &mut st.panes[p_idx];
            if scroll > 0 && p.scroll + 1 < p.entries.len() {
                p.scroll = (p.scroll + 3).min(p.entries.len().saturating_sub(1));
                st.dirty = true;
            } else if scroll < 0 && p.scroll > 0 {
                p.scroll = p.scroll.saturating_sub(3);
                st.dirty = true;
            }
        }

        // Track active click-and-drag movement
        if left {
            if let Some(ref mut d) = st.drag {
                let dist = (mx - d.start_x).abs() + (my - d.start_y).abs();
                if dist > 8 {
                    if !d.active {
                        d.active = true;
                        st.dirty = true;
                    } else if mx != st.mouse_x || my != st.mouse_y {
                        st.dirty = true;
                    }
                }
            }
        }

        // Drop dragged file onto opposite pane!
        if just_released {
            if let Some(d) = st.drag.take() {
                if d.active {
                    let target_pane = if ux < mid_x { 0 } else { 1 };
                    if target_pane != d.src_pane && uy >= TOP_H && uy < panes_bottom {
                        deferred_drag_drop = Some((d.src_pane, d.entry_idx, target_pane));
                    }
                    st.dirty = true;
                }
            }
        }

        if just_pressed {
            if uy < TOP_H {
                let rx = fb_w.saturating_sub(ux);
                if rx <= 54 {
                    deferred_close = true;
                } else if rx <= 140 {
                    st.panes[0].refresh();
                    st.panes[1].refresh();
                    st.preview.key.clear();
                    st.status_msg = String::from("Refreshed both panes.");
                    st.status_is_err = false;
                    st.dirty = true;
                } else if rx <= 228 {
                    deferred_del = true;
                } else if rx <= 324 {
                    deferred_mkdir = true;
                } else if rx <= 426 {
                    deferred_copy = true;
                }
            } else if uy < panes_bottom {
                let p_idx = if ux < mid_x { 0 } else { 1 };
                st.active_pane = p_idx;
                let pane_x = if p_idx == 0 { 8 } else { mid_x + 4 };
                let rel_x = ux.saturating_sub(pane_x);
                let rel_y = uy.saturating_sub(TOP_H + 6);

                if rel_y >= 4 && rel_y < 28 {
                    let new_fs = if rel_x >= 8 && rel_x < 78 {
                        Some(FsKind::ArnsFs)
                    } else if rel_x >= 84 && rel_x < 146 {
                        Some(FsKind::Fat32)
                    } else if rel_x >= 152 && rel_x < 214 {
                        Some(FsKind::Ntfs)
                    } else {
                        None
                    };
                    if let Some(fs) = new_fs {
                        let p = &mut st.panes[p_idx];
                        p.fs = fs;
                        p.cwd = if fs == FsKind::ArnsFs { String::new() } else { String::from("/") };
                        p.selected = 0;
                        p.scroll = 0;
                        p.refresh();
                    }
                    st.dirty = true;
                } else if rel_y >= PANE_HDR_H {
                    let row_i = (rel_y - PANE_HDR_H) / ROW_H;
                    let idx = st.panes[p_idx].scroll + row_i;
                    if let Some(entry) = st.panes[p_idx].entries.get(idx).cloned() {
                        let is_dbl = st.last_click_pane == p_idx
                            && st.last_click_row == idx
                            && now.wrapping_sub(st.last_click_tick) < crate::interrupts::TIMER_HZ / 2;
                        st.panes[p_idx].selected = idx;
                        st.last_click_pane = p_idx;
                        st.last_click_row = idx;
                        st.last_click_tick = now;
                        st.dirty = true;
                        if is_dbl {
                            deferred_open = true;
                        } else if !entry.is_dir {
                            st.drag = Some(DragOp {
                                src_pane: p_idx,
                                entry_idx: idx,
                                name: entry.name,
                                start_x: mx,
                                start_y: my,
                                active: false,
                            });
                        }
                    }
                }
            }
        }
    }

    if deferred_close {
        close_silent();
        return;
    }
    if let Some((src_p, idx, dst_p)) = deferred_drag_drop {
        copy_entry_between_panes(src_p, idx, dst_p);
    }
    if deferred_copy { copy_selected_to_other_pane(); }
    if deferred_mkdir { create_new_folder(); }
    if deferred_del { delete_selected(); }
    if deferred_open { open_selected(); return; }

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    if st.dirty {
        st.dirty = false;
        st.mouse_x = mx;
        st.mouse_y = my;
        update_preview_if_needed(st);
        fb::with_fb(|f| {
            render(f, st, fb_w, fb_h);
            let px = (st.mouse_x.max(0) as usize).saturating_sub(2).min(fb_w.saturating_sub(1));
            let py = (st.mouse_y.max(0) as usize).saturating_sub(2).min(fb_h.saturating_sub(1));
            f.save_rect_bytes(px, py, 26, 26, &mut st.saved_patch);
            st.saved_x = px;
            st.saved_y = py;
            st.cursor_saved = true;
            draw_cursor(f, st.mouse_x, st.mouse_y);
        });
    } else if mx != st.mouse_x || my != st.mouse_y {
        st.mouse_x = mx;
        st.mouse_y = my;
        fb::with_fb_no_present(|f| {
            if st.cursor_saved {
                f.restore_rect_bytes(st.saved_x, st.saved_y, 26, 26, &st.saved_patch);
                f.present_rect(st.saved_x, st.saved_y, 26, 26);
            }
            let px = (mx.max(0) as usize).saturating_sub(2).min(fb_w.saturating_sub(1));
            let py = (my.max(0) as usize).saturating_sub(2).min(fb_h.saturating_sub(1));
            f.save_rect_bytes(px, py, 26, 26, &mut st.saved_patch);
            st.saved_x = px;
            st.saved_y = py;
            st.cursor_saved = true;
            draw_cursor(f, mx, my);
            f.present_rect(px, py, 26, 26);
        });
    }
}

fn draw_cursor(f: &mut Framebuffer, mx: i32, my: i32) {
    crate::ui::draw_cursor(f, mx, my);
}

fn render_preview_bar(f: &mut Framebuffer, st: &ExplorerState, fb_w: usize, py: usize) {
    let px = 8usize;
    let pw = fb_w.saturating_sub(16);
    let ph = PREVIEW_H;
    f.fill_rect(px, py, pw, ph, 18, 22, 30);
    f.draw_rect_outline(px, py, pw, ph, 48, 54, 61);

    let mut text_x = px + 14;
    if let PreviewData::Image { tw, th, ref rgb, .. } = st.preview.data {
        let box_x = px + 8;
        let box_y = py + 6;
        let box_w = 136usize;
        let box_h = ph.saturating_sub(12);
        f.fill_rect(box_x, box_y, box_w, box_h, 10, 12, 18);
        f.draw_rect_outline(box_x, box_y, box_w, box_h, 58, 70, 96);
        if tw > 0 && th > 0 {
            let (dw, dh) = if tw * box_h >= th * box_w {
                (box_w, (th * box_w / tw).max(1).min(box_h))
            } else {
                ((tw * box_h / th).max(1).min(box_w), box_h)
            };
            let ox = box_x + (box_w - dw) / 2;
            let oy = box_y + (box_h - dh) / 2;
            for dy in 0..dh {
                let sy = (dy * th) / dh;
                for dx in 0..dw {
                    let sx = (dx * tw) / dw;
                    let p = (sy * tw + sx) * 3;
                    if p + 2 < rgb.len() {
                        f.put_pixel(ox + dx, oy + dy, rgb[p], rgb[p + 1], rgb[p + 2]);
                    }
                }
            }
        }
        text_x = box_x + box_w + 14;
    }

    let max_c = (px + pw).saturating_sub(text_x + 10) / 8;
    let hdr = format!("Preview: {}  [{}]", st.preview.title, st.preview.meta);
    let htrim = if hdr.len() > max_c { &hdr[..max_c] } else { hdr.as_str() };
    f.draw_str_8x8(text_x, py + 10, htrim, 125, 207, 255, 1);

    match &st.preview.data {
        PreviewData::None => {
            f.draw_str_8x8(text_x, py + 32, "Select a file to preview.", 120, 132, 156, 1);
        }
        PreviewData::Dir { count } => {
            let s = if *count > 0 {
                format!("Folder containing {} item(s) — Press Enter or Double-Click to open", count)
            } else {
                String::from("Parent / Empty folder")
            };
            let st_trim = if s.len() > max_c { &s[..max_c] } else { s.as_str() };
            f.draw_str_8x8(text_x, py + 34, st_trim, 195, 208, 232, 1);
        }
        PreviewData::Image { orig_w, orig_h, format, .. } => {
            let s1 = format!("Format: {} | Resolution: {} x {}", format, orig_w, orig_h);
            let s2 = "Press Enter or Double-Click to open in ArnsView 3.0 (Esc returns here!)";
            let s3 = "Tip: Drag this file onto the other pane to copy it.";
            f.draw_str_8x8(text_x, py + 34, if s1.len() > max_c { &s1[..max_c] } else { &s1 }, 220, 228, 245, 1);
            f.draw_str_8x8(text_x, py + 54, if s2.len() > max_c { &s2[..max_c] } else { s2 }, 158, 206, 106, 1);
            f.draw_str_8x8(text_x, py + 74, if s3.len() > max_c { &s3[..max_c] } else { s3 }, 140, 152, 178, 1);
        }
        PreviewData::Text { lines } => {
            for (i, line) in lines.iter().enumerate() {
                let ltrim = if line.len() > max_c { &line[..max_c] } else { line.as_str() };
                f.draw_str_8x8(text_x, py + 28 + i * 14, ltrim, 210, 218, 238, 1);
            }
        }
        PreviewData::Audio { codec, title, artist, album, specs } => {
            let line1 = format!(
                "Codec: {}  |  {}",
                codec, specs
            );
            let t_str = title.as_deref().unwrap_or("(no title tag)");
            let a_str = artist.as_deref().unwrap_or("Unknown Artist");
            let al_str = album.as_deref().unwrap_or("");
            let line2 = if al_str.is_empty() {
                format!("Track: {} — {}", t_str, a_str)
            } else {
                format!("Track: {} — {}  [{}]", t_str, a_str, al_str)
            };
            let line3 = "Press Enter or Double-Click to play in ArnsPlayer HD (Esc returns here!)";
            f.draw_str_8x8(text_x, py + 32, if line1.len() > max_c { &line1[..max_c] } else { &line1 }, 187, 154, 247, 1);
            f.draw_str_8x8(text_x, py + 52, if line2.len() > max_c { &line2[..max_c] } else { &line2 }, 230, 237, 248, 1);
            f.draw_str_8x8(text_x, py + 74, if line3.len() > max_c { &line3[..max_c] } else { line3 }, 158, 206, 106, 1);
        }
        PreviewData::Binary { kind, hex_head } => {
            f.draw_str_8x8(text_x, py + 34, if kind.len() > max_c { &kind[..max_c] } else { kind }, 224, 175, 104, 1);
            f.draw_str_8x8(text_x, py + 56, if hex_head.len() > max_c { &hex_head[..max_c] } else { hex_head }, 150, 162, 188, 1);
        }
    }
}

fn render(f: &mut Framebuffer, st: &ExplorerState, fb_w: usize, fb_h: usize) {
    f.clear(13, 17, 23);

    // Top bar
    f.fill_rect(0, 0, fb_w, TOP_H, 22, 27, 34);
    f.fill_rect(0, TOP_H - 1, fb_w, 1, 48, 54, 61);
    f.draw_str_8x8(14, 15, "ArnsExplorer HD | Dual-Pane File Manager", 230, 237, 243, 1);

    let btns: [(&str, usize, usize, (u8, u8, u8)); 5] = [
        ("Copy (F5)", 424, 96, (36, 78, 56)),
        ("Mkdir(F7)", 322, 90, (32, 46, 74)),
        ("Del", 226, 82, (74, 34, 42)),
        ("Refresh", 138, 80, (32, 38, 50)),
        ("X", 52, 40, (92, 30, 38)),
    ];
    for (lbl, r_off, w, (br, bg, bb)) in btns {
        let bx = fb_w.saturating_sub(r_off);
        f.fill_rect(bx, 7, w, 24, br, bg, bb);
        f.draw_rect_outline(bx, 7, w, 24, 88, 102, 128);
        let tx = bx + w.saturating_sub(lbl.len() * 8) / 2;
        f.draw_str_8x8(tx, 15, lbl, 235, 242, 252, 1);
    }

    let mid_x = st.v_split.pos(8, fb_w.saturating_sub(16));
    let pane_y = TOP_H + 6;
    let preview_y = fb_h.saturating_sub(PREVIEW_H + BOT_H + 4);
    let pane_h = preview_y.saturating_sub(pane_y + 6);

    let drag_target = st.drag.as_ref().and_then(|d| {
        if d.active {
            let ux = st.mouse_x.max(0) as usize;
            let tp = if ux < mid_x { 0 } else { 1 };
            if tp != d.src_pane { Some(tp) } else { None }
        } else {
            None
        }
    });

    for p_idx in 0..2 {
        let px = if p_idx == 0 { 8 } else { mid_x + 4 };
        let pw = if p_idx == 0 {
            mid_x.saturating_sub(12)
        } else {
            fb_w.saturating_sub(mid_x + 12)
        }
        .max(120);
        let active = st.active_pane == p_idx;
        let is_drop_target = drag_target == Some(p_idx);
        let pane = &st.panes[p_idx];

        f.fill_rect(px, pane_y, pw, pane_h, 18, 22, 30);
        let (or, og, ob) = if is_drop_target {
            (63, 185, 80)
        } else if active {
            (88, 166, 255)
        } else {
            (48, 54, 61)
        };
        f.draw_rect_outline(px, pane_y, pw, pane_h, or, og, ob);
        if is_drop_target && pw > 2 && pane_h > 2 {
            f.draw_rect_outline(px + 1, pane_y + 1, pw - 2, pane_h - 2, 63, 185, 80);
        }

        // Drive tabs
        let tabs = [
            (FsKind::ArnsFs, 8usize, 70usize),
            (FsKind::Fat32, 84usize, 62usize),
            (FsKind::Ntfs, 152usize, 62usize),
        ];
        for (kind, tx, tw) in tabs {
            let sel = pane.fs == kind;
            let (tr, tg, tb) = if sel { (38, 72, 130) } else { (28, 33, 44) };
            f.fill_rect(px + tx, pane_y + 5, tw, 22, tr, tg, tb);
            f.draw_rect_outline(
                px + tx,
                pane_y + 5,
                tw,
                22,
                if sel { 88 } else { 52 },
                if sel { 166 } else { 60 },
                if sel { 255 } else { 76 },
            );
            f.draw_str_8x8(
                px + tx + 8,
                pane_y + 12,
                kind.label(),
                if sel { 255 } else { 170 },
                if sel { 255 } else { 180 },
                if sel { 255 } else { 200 },
                1,
            );
        }

        // Current path bar
        let pstr = pane.display_path();
        let max_pc = pw.saturating_sub(18) / 8;
        let ptrim = if pstr.len() > max_pc { &pstr[..max_pc] } else { pstr.as_str() };
        f.fill_rect(px + 1, pane_y + 30, pw - 2, 20, 24, 30, 42);
        f.draw_str_8x8(px + 8, pane_y + 36, ptrim, 125, 207, 255, 1);

        // File entries
        let list_y = pane_y + PANE_HDR_H;
        let vis_rows = pane_h.saturating_sub(PANE_HDR_H + 4) / ROW_H;
        if pane.entries.is_empty() {
            f.draw_str_8x8(px + 12, list_y + 10, "(empty or not mounted)", 110, 120, 140, 1);
        } else {
            for r in 0..vis_rows {
                let idx = pane.scroll + r;
                if idx >= pane.entries.len() {
                    break;
                }
                let e = &pane.entries[idx];
                let ry = list_y + r * ROW_H;
                let is_sel = idx == pane.selected;
                if is_sel {
                    let (sr, sg, sb) = if active { (36, 74, 134) } else { (32, 40, 56) };
                    f.fill_rect(px + 2, ry, pw.saturating_sub(4), ROW_H, sr, sg, sb);
                }

                let size_str = if e.is_dir {
                    String::from("<DIR>")
                } else {
                    crate::shell::fmt_size(e.size)
                };
                let size_w = size_str.len() * 8 + 12;
                let name_max_c = pw.saturating_sub(size_w + 22) / 8;
                let disp_name = if e.is_dir && !e.is_parent {
                    format!("{}/", e.name)
                } else {
                    e.name.clone()
                };
                let ntrim = if disp_name.len() > name_max_c { &disp_name[..name_max_c] } else { disp_name.as_str() };
                let (nr, ng, nb) = if e.is_dir {
                    (125, 207, 255)
                } else if is_sel {
                    (255, 255, 255)
                } else {
                    (218, 226, 244)
                };
                f.draw_str_8x8(px + 10, ry + 6, ntrim, nr, ng, nb, 1);
                let sx = px + pw.saturating_sub(size_str.len() * 8 + 10);
                f.draw_str_8x8(sx, ry + 6, &size_str, 140, 152, 178, 1);
            }
        }
    }

    // Draggable vertical splitter between left & right panes
    st.v_split.draw(f, 8, fb_w.saturating_sub(16), pane_y, pane_y + pane_h);

    // Live Preview Bar
    render_preview_bar(f, st, fb_w, preview_y);

    // Bottom status bar
    let by = fb_h - BOT_H;
    f.fill_rect(0, by, fb_w, BOT_H, 22, 27, 34);
    f.fill_rect(0, by, fb_w, 1, 48, 54, 61);
    let (mr, mg, mb) = if st.status_is_err { (248, 118, 142) } else { (158, 206, 106) };
    let max_m = fb_w.saturating_sub(20) / 8;
    let mtrim = if st.status_msg.len() > max_m { &st.status_msg[..max_m] } else { st.status_msg.as_str() };
    f.draw_str_8x8(10, by + 9, mtrim, mr, mg, mb, 1);

    // Floating Drag-and-Drop ghost pill
    if let Some(ref d) = st.drag {
        if d.active {
            let lbl = format!("Copy: {}", d.name);
            let dw = (lbl.len() * 8 + 18).min(280);
            let dx = (st.mouse_x.max(0) as usize + 16).min(fb_w.saturating_sub(dw + 4));
            let dy = (st.mouse_y.max(0) as usize + 12).min(fb_h.saturating_sub(30));
            f.fill_rect(dx, dy, dw, 24, 24, 62, 46);
            f.draw_rect_outline(dx, dy, dw, 24, 63, 185, 80);
            let max_dl = dw.saturating_sub(14) / 8;
            let ltrim = if lbl.len() > max_dl { &lbl[..max_dl] } else { lbl.as_str() };
            f.draw_str_8x8(dx + 8, dy + 8, ltrim, 230, 255, 235, 1);
        }
    }
}
