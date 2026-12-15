//! ArnsPlayer HD 2.0 — Studio-Grade Bare-Metal Audio Player & Real-Time Visualizer for ArnsOS.
//!
//! Features:
//! - Supports FLAC, MP3, AAC/M4A, WAV, QOA, AIFF, AU, AAZ1 (Intel HDA / AC'97 16-bit 48 kHz stereo DMA)
//! - Zero console bleed: captures any decoder stdout so nothing ever prints over the HD UI
//! - 4 live visualizer modes (V): Studio Hybrid (32 gradient bars + peak-hold caps + waveform),
//!   Oscilloscope, Mirror Pulse, and Stereo Segmented LED VU Meter
//! - Rich ID3v2 / ID3v1 / FLAC Vorbis / WAV metadata card + animated spinning vinyl disc
//! - Shuffle (S), 3-state Repeat (Off / All / One), clickable Seek & Volume sliders, Mute (M)
//! - Seamless Background Minimize (B): keeps playing in background; type `play` in shell to resume UI!

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::ui::{SplitAxis, Splitter};
use crate::{ac97, ramfs, vga_buffer};

const TOP_H: usize = 38;
const BOT_H: usize = 24;

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn is_audio_file(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".mp3")
        || l.ends_with(".flac")
        || l.ends_with(".wav")
        || l.ends_with(".aac")
        || l.ends_with(".m4a")
        || l.ends_with(".qoa")
        || l.ends_with(".aiff")
        || l.ends_with(".aif")
        || l.ends_with(".au")
        || l.ends_with(".aaz")
}

fn detect_codec_label(name: &str, data: &[u8]) -> &'static str {
    let l = name.to_ascii_lowercase();
    if data.len() >= 14 && &data[0..4] == b"AAZ1" { "AAZ1" }
    else if data.len() >= 4 && &data[0..4] == b"fLaC" { "FLAC" }
    else if data.len() >= 16 && &data[0..4] == b"qoaf" { "QOA" }
    else if data.len() >= 12 && &data[0..4] == b"FORM" && &data[8..12] == b"AIFF" { "AIFF" }
    else if data.len() >= 24 && &data[0..4] == b".snd" { "AU" }
    else if l.ends_with(".aac") || l.ends_with(".m4a") || rusty_aac::is_adts(data) || (data.len() >= 12 && &data[4..8] == b"ftyp") { "AAC" }
    else if l.ends_with(".mp3") || (data.len() >= 3 && &data[0..3] == b"ID3") || (data.len() >= 2 && data[0] == 0xFF && (data[1] & 0xE0) == 0xE0) { "MP3" }
    else { "WAV" }
}

pub fn play_audio_bytes_bg(name: &str, data: Vec<u8>) -> Result<&'static str, &'static str> {
    let codec = detect_codec_label(name, &data);
    let res = match codec {
        "AAZ1" => ac97::start_aaz_bg(name, &data),
        "FLAC" => ac97::start_flac_bg(name, &data),
        "QOA" => ac97::start_qoa_bg(name, &data),
        "AIFF" => ac97::start_aiff_bg(name, &data),
        "AU" => ac97::start_au_bg(name, &data),
        "AAC" => crate::video::start_aac_bg(name, &data),
        "MP3" => ac97::start_mp3_bg_quiet(name, data),
        _ => ac97::start_wav_bg_quiet(name, &data),
    };
    res.map(|_| codec)
}

fn play_audio_bytes_silent(name: &str, data: Vec<u8>) -> Result<&'static str, &'static str> {
    // Capture any codec println! so console text NEVER bleeds over ArnsPlayer HD!
    vga_buffer::start_capture();
    let res = play_audio_bytes_bg(name, data);
    let _ = vga_buffer::stop_capture();
    res
}

struct TrackMeta {
    title: String,
    artist: String,
    album: String,
    specs: String,
}

fn parse_track_meta(filename: &str, codec: &'static str, data: &[u8]) -> TrackMeta {
    let fallback_title = filename
        .rsplit('/')
        .next()
        .unwrap_or(filename)
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(filename)
        .to_string();
    let mut title: Option<String> = None;
    let mut artist: Option<String> = None;
    let mut album: Option<String> = None;
    let mut specs = format!("{} | 48 kHz Stereo DMA", crate::shell::fmt_size(data.len() as u64));

    if data.len() >= 42 && &data[0..4] == b"fLaC" {
        let mut pos = 4usize;
        let mut sr = 0u32;
        let mut ch = 0u32;
        let mut bps = 0u32;
        let mut total_s = 0u64;
        while pos + 4 <= data.len() {
            let hdr = data[pos];
            let last = (hdr & 0x80) != 0;
            let btype = hdr & 0x7F;
            let blen = ((data[pos + 1] as usize) << 16) | ((data[pos + 2] as usize) << 8) | (data[pos + 3] as usize);
            pos += 4;
            if pos + blen > data.len() { break; }
            let blk = &data[pos..pos + blen];
            if btype == 0 && blk.len() >= 18 {
                let (b10, b11, b12, b13) = (blk[10] as u32, blk[11] as u32, blk[12] as u32, blk[13] as u32);
                sr = (b10 << 12) | (b11 << 4) | (b12 >> 4);
                ch = ((b12 >> 1) & 7) + 1;
                bps = (((b12 & 1) << 4) | (b13 >> 4)) + 1;
                total_s = (((b13 & 0x0F) as u64) << 32)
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
        let secs = if sr > 0 { total_s / sr as u64 } else { 0 };
        specs = format!("FLAC Lossless | {} Hz | {}ch {}-bit | {:02}:{:02}", sr, ch, bps, secs / 60, secs % 60);
    } else if data.len() >= 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        let ch = u16::from_le_bytes([data[22], data[23]]);
        let sr = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
        let bps = u16::from_le_bytes([data[34], data[35]]);
        let br = (sr as u64) * (ch as u64) * ((bps / 8).max(1) as u64);
        let secs = if br > 0 { data.len().saturating_sub(44) as u64 / br } else { 0 };
        specs = format!("WAV PCM | {} Hz | {}ch {}-bit | {:02}:{:02}", sr, ch, bps, secs / 60, secs % 60);
    } else if codec == "MP3" {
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
                    let txt: String = payload[1..].iter().copied().filter(|&b| b >= 0x20 && b <= 0x7E).map(|b| b as char).collect();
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
        if data.len() >= 128 && &data[data.len() - 128..data.len() - 125] == b"TAG" {
            let tag = &data[data.len() - 128..];
            let rv1 = |s: &[u8]| -> Option<String> {
                let t: String = s.iter().copied().take_while(|&b| b != 0).filter(|&b| b >= 0x20 && b <= 0x7E).map(|b| b as char).collect();
                let tr = t.trim().to_string();
                if tr.is_empty() { None } else { Some(tr) }
            };
            if title.is_none() { title = rv1(&tag[3..33]); }
            if artist.is_none() { artist = rv1(&tag[33..63]); }
            if album.is_none() { album = rv1(&tag[63..93]); }
        }
        let secs = (data.len() as u64) / 24_000;
        specs = format!("MP3 | ~{:02}:{:02} | {}", secs / 60, secs % 60, crate::shell::fmt_size(data.len() as u64));
    }

    TrackMeta {
        title: title.unwrap_or(fallback_title),
        artist: artist.unwrap_or_else(|| String::from("Unknown Artist")),
        album: album.unwrap_or_else(|| String::from("ArnsOS Audio Library")),
        specs,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RepeatMode {
    Off = 0,
    All = 1,
    One = 2,
}

impl RepeatMode {
    fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Off => "Rep:Off",
            Self::All => "Rep:All",
            Self::One => "Rep:1",
        }
    }
}

struct PlaylistItem {
    path: String,
    size: u64,
}

struct PlayerState {
    fat_dir: Option<String>,
    ntfs_dir: Option<String>,
    playlist: Vec<PlaylistItem>,
    pl_scroll: usize,
    current_idx: usize,
    codec: &'static str,
    meta: TrackMeta,
    repeat: RepeatMode,
    shuffle: bool,
    vis_mode: u8, // 0=Studio Hybrid, 1=Oscilloscope, 2=Mirror Pulse, 3=VU Meter
    bars: [u16; 32],
    peaks: [u16; 32],
    peak_hold: [u8; 32],
    vu_level: u16,
    spin_angle: u32,
    rng: u64,
    saved_vol: u8,
    status: String,
    started_track: bool,
    prev_left: bool,
    mouse_x: i32,
    mouse_y: i32,
    v_split: Splitter,
}

static STATE: Mutex<Option<PlayerState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Returns true if a minimized background ArnsPlayer session exists and can be resumed!
pub fn has_bg_session() -> bool {
    STATE.lock().is_some()
}

/// Re-open a minimized background ArnsPlayer session without restarting the playing track!
pub fn resume_bg() -> bool {
    if STATE.lock().is_some() {
        ACTIVE.store(true, Ordering::Relaxed);
        update();
        true
    } else {
        false
    }
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::Relaxed);
    *STATE.lock() = None;
}

fn minimize_to_bg() {
    ACTIVE.store(false, Ordering::Relaxed);
    // Keep STATE alive so `play` in shell resumes right back into ArnsPlayer HD!
}

fn list_audio_in_arns(dir: &str) -> Vec<PlaylistItem> {
    let mut out: Vec<PlaylistItem> = ramfs::list_dir(dir)
        .into_iter()
        .filter(|(n, _, is_dir)| !*is_dir && is_audio_file(n))
        .map(|(n, sz, _)| PlaylistItem {
            path: if dir.is_empty() { n } else { format!("{}/{}", dir, n) },
            size: sz as u64,
        })
        .collect();
    out.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
    out
}

fn list_audio_in_fat(dir: &str) -> Vec<PlaylistItem> {
    let mut out: Vec<PlaylistItem> = crate::fat32::list_dir(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.is_dir && is_audio_file(&e.name))
        .map(|e| PlaylistItem { path: e.name, size: e.size as u64 })
        .collect();
    out.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
    out
}

fn list_audio_in_ntfs(dir: &str) -> Vec<PlaylistItem> {
    let mut out: Vec<PlaylistItem> = crate::ntfs::list_dir(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|e| !e.is_dir && is_audio_file(&e.name))
        .map(|e| PlaylistItem { path: e.name, size: e.size })
        .collect();
    out.sort_by(|a, b| a.path.to_ascii_lowercase().cmp(&b.path.to_ascii_lowercase()));
    out
}

fn next_track_index(st: &mut PlayerState, step: isize) -> usize {
    let len = st.playlist.len();
    if len <= 1 {
        return 0;
    }
    if st.shuffle && step > 0 {
        st.rng ^= st.rng << 13;
        st.rng ^= st.rng >> 7;
        st.rng ^= st.rng << 17;
        let mut pick = (st.rng as usize) % len;
        if pick == st.current_idx {
            pick = (pick + 1) % len;
        }
        return pick;
    }
    ((st.current_idx as isize + step).rem_euclid(len as isize)) as usize
}

fn load_track(st: &mut PlayerState, idx: usize) {
    if st.playlist.is_empty() {
        return;
    }
    let idx = idx % st.playlist.len();
    st.current_idx = idx;
    if idx < st.pl_scroll {
        st.pl_scroll = idx;
    }
    let name = st.playlist[idx].path.clone();

    let data_opt = if let Some(ref dir) = st.ntfs_dir {
        let full = if dir == "/" || dir.is_empty() { format!("/{}", name) } else { format!("{}/{}", dir.trim_end_matches('/'), name) };
        crate::ntfs::read_file(&full).ok()
    } else if let Some(ref dir) = st.fat_dir {
        let full = if dir == "/" || dir.is_empty() { format!("/{}", name) } else { format!("{}/{}", dir.trim_end_matches('/'), name) };
        crate::fat32::read_file(&full).ok()
    } else {
        ramfs::read(&name)
    };

    let Some(data) = data_opt else {
        st.status = format!("Error: cannot read '{}'", name);
        return;
    };
    let codec = detect_codec_label(&name, &data);
    st.meta = parse_track_meta(&name, codec, &data);
    st.codec = codec;
    ac97::stop();
    match play_audio_bytes_silent(&name, data) {
        Ok(c) => {
            st.codec = c;
            st.started_track = true;
            st.status = format!("Playing: {} ({})", st.meta.title, c);
        }
        Err(e) => {
            st.codec = "ERR";
            st.started_track = false;
            st.status = format!("Decode error: {}", e);
        }
    }
}

pub fn start_arns(path: &str) {
    // If called with no path and a background player session is already alive, resume it!
    if path.is_empty() && has_bg_session() && ac97::now_playing().is_some() {
        let _ = resume_bg();
        return;
    }

    let (dir, target) = if path.is_empty() {
        let m = list_audio_in_arns("music");
        if !m.is_empty() { (String::from("music"), None) } else { (String::new(), None) }
    } else if ramfs::is_dir(path) {
        (path.to_string(), None)
    } else {
        let d = path.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
        (d, Some(path.to_string()))
    };

    let mut playlist = list_audio_in_arns(&dir);
    if let Some(ref t) = target {
        if !playlist.iter().any(|x| x.path.eq_ignore_ascii_case(t)) {
            playlist.insert(0, PlaylistItem { path: t.clone(), size: 0 });
        }
    }
    if playlist.is_empty() {
        crate::println!("ArnsPlayer: No audio files found (MP3/FLAC/WAV/AAC/QOA/AAZ).");
        return;
    }
    let start_idx = target
        .as_ref()
        .and_then(|t| playlist.iter().position(|x| x.path.eq_ignore_ascii_case(t)))
        .unwrap_or(0);

    let mut st = PlayerState {
        fat_dir: None,
        ntfs_dir: None,
        playlist,
        pl_scroll: 0,
        current_idx: start_idx,
        codec: "PCM",
        meta: TrackMeta {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            specs: String::new(),
        },
        repeat: RepeatMode::All,
        shuffle: false,
        vis_mode: 0,
        bars: [0; 32],
        peaks: [0; 32],
        peak_hold: [0; 32],
        vu_level: 0,
        spin_angle: 0,
        rng: crate::interrupts::ticks() ^ 0xA5A5_1337,
        saved_vol: ac97::volume().max(50),
        status: String::from("Loading..."),
        started_track: false,
        prev_left: false,
        mouse_x: 400,
        mouse_y: 300,
        v_split: Splitter::new(SplitAxis::Vertical, 640, 420, 820),
    };
    load_track(&mut st, start_idx);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

pub fn start_fat32(dir: &str, name: Option<&str>) {
    if name.is_none() && has_bg_session() && ac97::now_playing().is_some() {
        let _ = resume_bg();
        return;
    }
    let mut playlist = list_audio_in_fat(dir);
    if let Some(t) = name {
        if !playlist.iter().any(|x| x.path.eq_ignore_ascii_case(t)) {
            playlist.insert(0, PlaylistItem { path: t.to_string(), size: 0 });
        }
    }
    if playlist.is_empty() {
        crate::println!("ArnsPlayer: No audio files found in FAT32 '{}'.", dir);
        return;
    }
    let start_idx = name
        .and_then(|t| playlist.iter().position(|x| x.path.eq_ignore_ascii_case(t)))
        .unwrap_or(0);

    let mut st = PlayerState {
        fat_dir: Some(dir.to_string()),
        ntfs_dir: None,
        playlist,
        pl_scroll: 0,
        current_idx: start_idx,
        codec: "PCM",
        meta: TrackMeta {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            specs: String::new(),
        },
        repeat: RepeatMode::All,
        shuffle: false,
        vis_mode: 0,
        bars: [0; 32],
        peaks: [0; 32],
        peak_hold: [0; 32],
        vu_level: 0,
        spin_angle: 0,
        rng: crate::interrupts::ticks() ^ 0x5A5A_4242,
        saved_vol: ac97::volume().max(50),
        status: String::from("Loading..."),
        started_track: false,
        prev_left: false,
        mouse_x: 400,
        mouse_y: 300,
        v_split: Splitter::new(SplitAxis::Vertical, 640, 420, 820),
    };
    load_track(&mut st, start_idx);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

pub fn start_ntfs(dir: &str, name: Option<&str>) {
    if name.is_none() && has_bg_session() && ac97::now_playing().is_some() {
        let _ = resume_bg();
        return;
    }
    let mut playlist = list_audio_in_ntfs(dir);
    if let Some(t) = name {
        if !playlist.iter().any(|x| x.path.eq_ignore_ascii_case(t)) {
            playlist.insert(0, PlaylistItem { path: t.to_string(), size: 0 });
        }
    }
    if playlist.is_empty() {
        crate::println!("ArnsPlayer: No audio files found in NTFS '{}'.", dir);
        return;
    }
    let start_idx = name
        .and_then(|t| playlist.iter().position(|x| x.path.eq_ignore_ascii_case(t)))
        .unwrap_or(0);

    let mut st = PlayerState {
        fat_dir: None,
        ntfs_dir: Some(dir.to_string()),
        playlist,
        pl_scroll: 0,
        current_idx: start_idx,
        codec: "PCM",
        meta: TrackMeta {
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            specs: String::new(),
        },
        repeat: RepeatMode::All,
        shuffle: false,
        vis_mode: 0,
        bars: [0; 32],
        peaks: [0; 32],
        peak_hold: [0; 32],
        vu_level: 0,
        spin_angle: 0,
        rng: crate::interrupts::ticks() ^ 0x5A5A_4242,
        saved_vol: ac97::volume().max(50),
        status: String::from("Loading..."),
        started_track: false,
        prev_left: false,
        mouse_x: 400,
        mouse_y: 300,
        v_split: Splitter::new(SplitAxis::Vertical, 640, 420, 820),
    };
    load_track(&mut st, start_idx);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

fn seek_delta_pct(delta: isize) {
    if let Some((cur, tot, _)) = ac97::playback_progress() {
        let step = (tot / 20).max(1) as isize; // +/- 5%
        let next = (cur as isize + delta * step).clamp(0, tot as isize) as usize;
        ac97::seek_ratio(next, tot);
    }
}

pub fn handle_key(key: DecodedKey) {
    match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q' | 'Q') => {
            ac97::stop();
            close_silent();
        }
        DecodedKey::Unicode('b' | 'B') => {
            minimize_to_bg();
        }
        DecodedKey::Unicode(' ') => {
            if ac97::now_playing().is_none() {
                if let Some(st) = STATE.lock().as_mut() {
                    let idx = st.current_idx;
                    load_track(st, idx);
                }
            } else {
                let paused = ac97::toggle_pause();
                if let Some(st) = STATE.lock().as_mut() {
                    st.status = if paused { String::from("Paused") } else { format!("Playing: {}", st.meta.title) };
                }
            }
        }
        DecodedKey::Unicode('n' | 'N') => {
            if let Some(st) = STATE.lock().as_mut() {
                let next = next_track_index(st, 1);
                load_track(st, next);
            }
        }
        DecodedKey::Unicode('p' | 'P') => {
            if let Some(st) = STATE.lock().as_mut() {
                let prev = next_track_index(st, -1);
                load_track(st, prev);
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => seek_delta_pct(1),
        DecodedKey::RawKey(KeyCode::ArrowLeft) => seek_delta_pct(-1),
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('+' | '=') => {
            ac97::set_volume((ac97::volume() + 5).min(100));
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('-' | '_') => {
            ac97::set_volume(ac97::volume().saturating_sub(5));
        }
        DecodedKey::Unicode('m' | 'M') => {
            if let Some(st) = STATE.lock().as_mut() {
                let cur_v = ac97::volume();
                if cur_v > 0 {
                    st.saved_vol = cur_v;
                    ac97::set_volume(0);
                    st.status = String::from("Muted (M to unmute)");
                } else {
                    ac97::set_volume(st.saved_vol.max(50));
                    st.status = format!("Unmuted ({}%)", ac97::volume());
                }
            }
        }
        DecodedKey::Unicode('l' | 'L') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.repeat = st.repeat.next();
            }
        }
        DecodedKey::Unicode('s' | 'S') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.shuffle = !st.shuffle;
            }
        }
        DecodedKey::Unicode('v' | 'V') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.vis_mode = (st.vis_mode + 1) % 4;
            }
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w < 320 || fb_h < 240 {
        return;
    }

    let (mx, my, buttons) = crate::mouse::state_hd();
    let left = (buttons & 1) != 0;
    let scroll = crate::mouse::take_scroll();

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    let prev_left_before = st.prev_left;
    let just_clicked = left && !prev_left_before;
    st.prev_left = left;
    st.mouse_x = mx;
    st.mouse_y = my;

    // Auto-advance when current track finishes
    if st.started_track && ac97::now_playing().is_none() && !ac97::is_paused() {
        match st.repeat {
            RepeatMode::One => {
                let idx = st.current_idx;
                load_track(st, idx);
            }
            RepeatMode::All => {
                let next = next_track_index(st, 1);
                load_track(st, next);
            }
            RepeatMode::Off => {
                if st.current_idx + 1 < st.playlist.len() {
                    let next = next_track_index(st, 1);
                    load_track(st, next);
                } else {
                    st.started_track = false;
                    st.status = String::from("Playlist finished — press Space or click a track");
                }
            }
        }
    }

    let now_t = crate::interrupts::ticks();
    let dbl_t = (crate::interrupts::TIMER_HZ / 3).max(15);
    let _ = st.v_split.update(mx, my, left, prev_left_before, 0, fb_w, TOP_H, fb_h.saturating_sub(BOT_H), now_t, dbl_t);
    let split_x = st.v_split.pos(0, fb_w);
    let seek_x = 24usize;
    let seek_w = split_x.saturating_sub(48);
    let seek_y = fb_h.saturating_sub(BOT_H + 84);
    let ctrl_y = fb_h.saturating_sub(BOT_H + 46);
    let vol_x = split_x.saturating_sub(156);
    let vol_w = 132usize;

    if scroll != 0 && (mx.max(0) as usize) >= split_x {
        if scroll > 0 && st.pl_scroll + 1 < st.playlist.len() {
            st.pl_scroll = (st.pl_scroll + 2).min(st.playlist.len().saturating_sub(1));
        } else if scroll < 0 && st.pl_scroll > 0 {
            st.pl_scroll = st.pl_scroll.saturating_sub(2);
        }
    }

    // Allow smooth click & drag on Seek bar and Volume slider!
    let ux = mx.max(0) as usize;
    let uy = my.max(0) as usize;
    if left && ux >= seek_x && ux < seek_x + seek_w && uy >= seek_y.saturating_sub(6) && uy <= seek_y + 18 {
        ac97::seek_ratio(ux - seek_x, seek_w);
    }
    if left && ux >= vol_x && ux <= vol_x + vol_w && uy >= ctrl_y && uy <= ctrl_y + 28 {
        let pct = (((ux - vol_x) * 100) / vol_w.max(1)).min(100) as u8;
        ac97::set_volume(pct);
    }

    if just_clicked {
        // Top-right buttons: [BG (B)] and [X]
        if uy < TOP_H {
            if ux >= fb_w.saturating_sub(50) {
                drop(guard);
                ac97::stop();
                close_silent();
                return;
            } else if ux >= fb_w.saturating_sub(148) && ux < fb_w.saturating_sub(58) {
                drop(guard);
                minimize_to_bg();
                return;
            }
        }
        // Transport controls
        if uy >= ctrl_y && uy < ctrl_y + 28 && ux < vol_x.saturating_sub(8) {
            if ux >= 24 && ux < 76 {
                let prev = next_track_index(st, -1);
                load_track(st, prev);
            } else if ux >= 84 && ux < 168 {
                if ac97::now_playing().is_none() {
                    let idx = st.current_idx;
                    load_track(st, idx);
                } else {
                    let paused = ac97::toggle_pause();
                    st.status = if paused { String::from("Paused") } else { format!("Playing: {}", st.meta.title) };
                }
            } else if ux >= 176 && ux < 228 {
                let next = next_track_index(st, 1);
                load_track(st, next);
            } else if ux >= 238 && ux < 312 {
                st.repeat = st.repeat.next();
            } else if ux >= 320 && ux < 388 {
                st.shuffle = !st.shuffle;
            } else if ux >= 396 && ux < 464 {
                st.vis_mode = (st.vis_mode + 1) % 4;
            }
        }
        // Playlist click
        if ux >= split_x + 8 && uy >= TOP_H + 38 && uy < fb_h.saturating_sub(BOT_H + 8) {
            let row = st.pl_scroll + (uy - (TOP_H + 38)) / 24;
            if row < st.playlist.len() {
                load_track(st, row);
            }
        }
    }

    // Live audio visualizer physics (smooth decay + peak hold caps + VU)
    let mut wave = [0i16; 128];
    ac97::copy_visualizer_samples(&mut wave);
    let playing = ac97::now_playing().is_some() && !ac97::is_paused();
    if playing {
        st.spin_angle = st.spin_angle.wrapping_add(1);
    }

    let mut peak_sum: u32 = 0;
    for b in 0..32 {
        let mut energy: u32 = 0;
        for k in 0..4 {
            energy += (wave[b * 4 + k] as i32).unsigned_abs();
        }
        let target = ((energy / 4) * 100 / 18_500).min(100) as u16;
        peak_sum += target as u32;
        if target >= st.bars[b] {
            st.bars[b] = target;
        } else {
            st.bars[b] = st.bars[b].saturating_sub(3);
        }
        if st.bars[b] >= st.peaks[b] {
            st.peaks[b] = st.bars[b];
            st.peak_hold[b] = 16;
        } else if st.peak_hold[b] > 0 {
            st.peak_hold[b] -= 1;
        } else {
            st.peaks[b] = st.peaks[b].saturating_sub(2);
        }
    }
    let avg_vu = (peak_sum / 32) as u16;
    st.vu_level = if avg_vu >= st.vu_level { avg_vu } else { st.vu_level.saturating_sub(2) };

    fb::with_fb(|f| {
        render(f, st, &wave, fb_w, fb_h, split_x, seek_x, seek_w, seek_y, ctrl_y, vol_x, vol_w);
        st.v_split.draw(f, 0, fb_w, TOP_H, fb_h.saturating_sub(BOT_H));
        crate::ui::draw_cursor(f, st.mouse_x, st.mouse_y);
    });
}

fn draw_line_fb(f: &mut Framebuffer, mut x0: i32, mut y0: i32, x1: i32, y1: i32, r: u8, g: u8, b: u8) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        if x0 >= 0 && y0 >= 0 {
            f.put_pixel(x0 as usize, y0 as usize, r, g, b);
        }
        if x0 == x1 && y0 == y1 { break; }
        let e2 = 2 * err;
        if e2 >= dy { err += dy; x0 += sx; }
        if e2 <= dx { err += dx; y0 += sy; }
    }
}

fn draw_vinyl_disc(f: &mut Framebuffer, cx: usize, cy: usize, rad: usize, spin: u32, playing: bool) {
    let r2 = (rad * rad) as isize;
    let inner2 = ((rad / 3) * (rad / 3)) as isize;
    let hole2 = 16isize;
    let ri = rad as isize;
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let d2 = dx * dx + dy * dy;
            if d2 > r2 { continue; }
            let px = (cx as isize + dx) as usize;
            let py = (cy as isize + dy) as usize;
            if d2 <= hole2 {
                f.put_pixel(px, py, 13, 17, 23);
            } else if d2 <= inner2 {
                // Center label (cyan/purple glow)
                let (lr, lg, lb) = if playing { (88, 166, 255) } else { (110, 96, 150) };
                f.put_pixel(px, py, lr, lg, lb);
            } else {
                // Grooves + subtle spinning highlight
                let ring = ((d2 as usize) / 28) & 1;
                let phase = (spin % 32) as isize;
                let gleam = (dx + dy + phase * 3).abs() < 6;
                let base = if ring == 0 { 24u8 } else { 32u8 };
                if gleam && playing {
                    f.put_pixel(px, py, base + 22, base + 28, base + 42);
                } else {
                    f.put_pixel(px, py, base, base + 2, base + 8);
                }
            }
        }
    }
}

fn draw_cursor(f: &mut Framebuffer, mx: i32, my: i32) {
    const SHAPE: [&[u8]; 14] = [
        b"X", b"XX", b"X.X", b"X..X", b"X...X", b"X....X", b"X.....X",
        b"X......X", b"X.......X", b"X.....XXXX", b"X..X..X", b"X.X X..X",
        b"XX   X..X", b"X     XX",
    ];
    let bx = mx.max(0) as usize;
    let by = my.max(0) as usize;
    for (dy, row) in SHAPE.iter().enumerate() {
        for (dx, &c) in row.iter().enumerate() {
            match c {
                b'X' => f.put_pixel(bx + dx, by + dy, 0, 0, 0),
                b'.' => f.put_pixel(bx + dx, by + dy, 255, 255, 255),
                _ => {}
            }
        }
    }
}

fn render(
    f: &mut Framebuffer,
    st: &PlayerState,
    wave: &[i16; 128],
    fb_w: usize,
    fb_h: usize,
    split_x: usize,
    seek_x: usize,
    seek_w: usize,
    seek_y: usize,
    ctrl_y: usize,
    vol_x: usize,
    vol_w: usize,
) {
    f.clear(13, 17, 23);

    // Top studio bar
    f.fill_rect(0, 0, fb_w, TOP_H, 22, 27, 34);
    f.fill_rect(0, TOP_H - 1, fb_w, 1, 48, 54, 61);
    let vis_names = ["Studio Hybrid", "Oscilloscope", "Mirror Pulse", "LED VU Meter"];
    let top_l = format!(
        "ArnsPlayer HD 2.0 | {} | Vis: {}",
        ac97::backend_name(),
        vis_names[(st.vis_mode as usize) % 4]
    );
    f.draw_str_8x8(14, 15, &top_l, 230, 237, 243, 1);

    // Top-right [BG (B)] and [X] buttons
    let bg_bx = fb_w.saturating_sub(148);
    f.fill_rect(bg_bx, 7, 86, 24, 30, 48, 76);
    f.draw_rect_outline(bg_bx, 7, 86, 24, 88, 166, 255);
    f.draw_str_8x8(bg_bx + 12, 15, "BG (B)", 215, 235, 255, 1);

    let qx = fb_w.saturating_sub(50);
    f.fill_rect(qx, 7, 40, 24, 92, 30, 38);
    f.draw_rect_outline(qx, 7, 40, 24, 247, 118, 142);
    f.draw_str_8x8(qx + 16, 15, "X", 255, 220, 226, 1);

    // Now Playing Card (Left top) with Spinning Vinyl + Rich Tags
    let card_x = 24usize;
    let card_y = TOP_H + 14;
    let card_w = split_x.saturating_sub(48);
    let card_h = 94usize;
    f.fill_rect(card_x, card_y, card_w, card_h, 18, 22, 32);
    f.draw_rect_outline(card_x, card_y, card_w, card_h, 48, 58, 82);

    let playing = ac97::now_playing().is_some() && !ac97::is_paused();
    draw_vinyl_disc(f, card_x + 48, card_y + 47, 36, st.spin_angle, playing);

    let tx = card_x + 98;
    let max_t2 = card_w.saturating_sub(112) / 16;
    let max_t1 = card_w.saturating_sub(112) / 8;
    let ttrim = if st.meta.title.len() > max_t2 { &st.meta.title[..max_t2] } else { st.meta.title.as_str() };
    f.draw_str_8x8(tx, card_y + 12, ttrim, 125, 207, 255, 2);

    let art_line = format!("{}  —  {}", st.meta.artist, st.meta.album);
    let atrim = if art_line.len() > max_t1 { &art_line[..max_t1] } else { art_line.as_str() };
    f.draw_str_8x8(tx, card_y + 38, atrim, 220, 228, 244, 1);

    let spec_line = format!("[{}]  {}", st.codec, st.meta.specs);
    let strim = if spec_line.len() > max_t1 { &spec_line[..max_t1] } else { spec_line.as_str() };
    f.draw_str_8x8(tx, card_y + 56, strim, 158, 206, 106, 1);

    let state_line = format!(
        "Track {}/{} | {} | {}",
        st.current_idx + 1,
        st.playlist.len(),
        if ac97::is_paused() { "PAUSED" } else if playing { "PLAYING" } else { "STOPPED" },
        st.status
    );
    let st_trim = if state_line.len() > max_t1 { &state_line[..max_t1] } else { state_line.as_str() };
    f.draw_str_8x8(tx, card_y + 74, st_trim, 140, 152, 180, 1);

    // Visualizer Stage
    let vx = 24usize;
    let vy = card_y + card_h + 12;
    let vw = split_x.saturating_sub(48);
    let vh = seek_y.saturating_sub(vy + 22).max(100);
    f.fill_rect(vx, vy, vw, vh, 9, 12, 18);
    f.draw_rect_outline(vx, vy, vw, vh, 44, 56, 84);

    // Subtle horizontal dB gridlines inside visualizer
    for g in 1..4 {
        let gy = vy + (vh * g) / 4;
        f.fill_rect(vx + 2, gy, vw.saturating_sub(4), 1, 20, 26, 38);
    }

    if st.vis_mode == 0 || st.vis_mode == 2 {
        let bar_slot = (vw.saturating_sub(16) / 32).max(4);
        let bar_w = bar_slot.saturating_sub(3).max(2);
        let usable_h = vh.saturating_sub(18);
        for b in 0..32 {
            let bx = vx + 8 + b * bar_slot;
            let h = ((st.bars[b] as usize) * usable_h) / 100;
            let ph = ((st.peaks[b] as usize) * usable_h) / 100;
            // Smooth cyan -> blue -> purple -> magenta color ramp
            let r = (70 + b * 5).min(247) as u8;
            let g = (210usize.saturating_sub(b * 3)).max(105) as u8;
            let bl = 250u8;
            if st.vis_mode == 2 {
                let half = h / 2;
                let mid = vy + vh / 2;
                if half > 0 {
                    f.fill_rect(bx, mid.saturating_sub(half), bar_w, half * 2, r, g, bl);
                }
                let phalf = ph / 2;
                if phalf > 2 {
                    f.fill_rect(bx, mid.saturating_sub(phalf), bar_w, 2, 255, 220, 120);
                    f.fill_rect(bx, mid + phalf, bar_w, 2, 255, 220, 120);
                }
            } else {
                if h > 0 {
                    f.fill_rect(bx, vy + vh - 6 - h, bar_w, h, r, g, bl);
                }
                if ph > 2 {
                    f.fill_rect(bx, vy + vh - 8 - ph, bar_w, 2, 255, 230, 140);
                }
            }
        }
    }

    if st.vis_mode == 0 || st.vis_mode == 1 {
        let mid_y = (vy + vh / 2) as isize;
        let amp = (vh / 3) as i32;
        let mut prev_x = vx + 4;
        let mut prev_y = mid_y as usize;
        for i in 0..128 {
            let x = vx + 4 + (i * vw.saturating_sub(8)) / 127;
            let dy = (wave[i] as i32 * amp) / 32768;
            let y = (mid_y - dy as isize).clamp(vy as isize + 2, (vy + vh - 3) as isize) as usize;
            if i > 0 {
                draw_line_fb(f, prev_x as i32, prev_y as i32, x as i32, y as i32, 158, 226, 120);
                if st.vis_mode == 1 && y + 1 < vy + vh - 2 {
                    draw_line_fb(f, prev_x as i32, prev_y as i32 + 1, x as i32, y as i32 + 1, 88, 166, 255);
                }
            }
            prev_x = x;
            prev_y = y;
        }
    }

    if st.vis_mode == 3 {
        // Segmented Stereo LED VU Meter (L & R channels)
        let segs = 28usize;
        let seg_w = (vw.saturating_sub(64) / segs).max(6);
        let lit = ((st.vu_level as usize) * segs) / 100;
        for ch_i in 0..2 {
            let ly = vy + vh / 3 + ch_i * 44;
            f.draw_str_8x8(vx + 16, ly + 8, if ch_i == 0 { "L" } else { "R" }, 200, 215, 240, 1);
            let ch_lit = if ch_i == 0 { lit } else { lit.saturating_sub((st.spin_angle as usize) & 1) };
            for s in 0..segs {
                let sx = vx + 36 + s * seg_w;
                let on = s < ch_lit;
                let (r, g, b) = if !on {
                    (22, 28, 40)
                } else if s < 18 {
                    (63, 210, 110)
                } else if s < 24 {
                    (230, 190, 70)
                } else {
                    (248, 90, 110)
                };
                f.fill_rect(sx, ly, seg_w.saturating_sub(3), 24, r, g, b);
            }
        }
    }

    // Seek Bar & Time
    let (cur, tot, is_pcm) = ac97::playback_progress().unwrap_or((0, 1, true));
    f.fill_rect(seek_x, seek_y, seek_w, 12, 22, 27, 38);
    f.draw_rect_outline(seek_x, seek_y, seek_w, 12, 56, 68, 96);
    let fill = ((cur as u64 * seek_w.saturating_sub(4) as u64) / (tot.max(1) as u64)) as usize;
    if fill > 0 {
        f.fill_rect(seek_x + 2, seek_y + 2, fill.min(seek_w.saturating_sub(4)), 8, 88, 166, 255);
    }
    let knob_x = seek_x + 2 + fill.min(seek_w.saturating_sub(8));
    f.fill_rect(knob_x, seek_y.saturating_sub(2), 6, 16, 220, 240, 255);

    let time_str = if is_pcm {
        let cur_s = cur / (48_000 * 2);
        let tot_s = tot / (48_000 * 2);
        format!("{:02}:{:02} / {:02}:{:02}", cur_s / 60, cur_s % 60, tot_s / 60, tot_s % 60)
    } else {
        let pct = ((cur as u64 * 100) / tot.max(1) as u64).min(100);
        format!("{}%  ({} / {})", pct, crate::shell::fmt_size(cur as u64), crate::shell::fmt_size(tot as u64))
    };
    f.draw_str_8x8(seek_x, seek_y - 14, &time_str, 195, 208, 232, 1);

    // Transport Controls
    let play_lbl = if ac97::is_paused() || ac97::now_playing().is_none() { "Play" } else { "Pause" };
    let shuf_lbl = if st.shuffle { "Shuf:ON" } else { "Shuf" };
    let btns: [(usize, usize, &str, bool); 6] = [
        (24, 52, "|<", false),
        (84, 84, play_lbl, playing),
        (176, 52, ">|", false),
        (238, 74, st.repeat.label(), st.repeat != RepeatMode::Off),
        (320, 68, shuf_lbl, st.shuffle),
        (396, 68, "Vis(V)", false),
    ];
    for (bx, bw, lbl, active) in btns {
        if bx + bw + 8 >= vol_x { continue; }
        let (br, bg, bb) = if active { (36, 78, 136) } else { (26, 32, 46) };
        f.fill_rect(bx, ctrl_y, bw, 28, br, bg, bb);
        f.draw_rect_outline(bx, ctrl_y, bw, 28, if active { 125 } else { 62 }, if active { 207 } else { 74 }, if active { 255 } else { 104 });
        let tx = bx + bw.saturating_sub(lbl.len() * 8) / 2;
        f.draw_str_8x8(tx, ctrl_y + 10, lbl, 232, 240, 252, 1);
    }

    // Interactive Volume Slider
    let vol = ac97::volume();
    f.draw_str_8x8(vol_x, ctrl_y - 12, &format!("Vol {}%", vol), 170, 184, 212, 1);
    f.fill_rect(vol_x, ctrl_y + 8, vol_w, 10, 22, 27, 38);
    f.draw_rect_outline(vol_x, ctrl_y + 8, vol_w, 10, 56, 68, 96);
    let vfill = ((vol as usize) * vol_w.saturating_sub(4)) / 100;
    if vfill > 0 {
        f.fill_rect(vol_x + 2, ctrl_y + 10, vfill, 6, 158, 206, 106);
    }

    // Right Scrollable Playlist Panel
    let pl_x = split_x + 8;
    let pl_y = TOP_H + 14;
    let pl_w = fb_w.saturating_sub(pl_x + 12);
    let pl_h = fb_h.saturating_sub(TOP_H + BOT_H + 24);
    f.fill_rect(pl_x, pl_y, pl_w, pl_h, 18, 22, 30);
    f.draw_rect_outline(pl_x, pl_y, pl_w, pl_h, 48, 54, 61);
    f.fill_rect(pl_x + 1, pl_y + 1, pl_w.saturating_sub(2), 24, 26, 32, 44);
    f.draw_str_8x8(pl_x + 10, pl_y + 9, &format!("Playlist ({} tracks)", st.playlist.len()), 125, 207, 255, 1);

    let max_rows = pl_h.saturating_sub(30) / 24;
    for r in 0..max_rows {
        let i = st.pl_scroll + r;
        if i >= st.playlist.len() { break; }
        let item = &st.playlist[i];
        let ry = pl_y + 28 + r * 24;
        let is_cur = i == st.current_idx;
        if is_cur {
            f.fill_rect(pl_x + 2, ry, pl_w.saturating_sub(4), 22, 36, 74, 134);
        }
        let sz_s = crate::shell::fmt_size(item.size);
        let sz_w = sz_s.len() * 8 + 10;
        let max_nc = pl_w.saturating_sub(sz_w + 20) / 8;
        let s = item.path.rsplit('/').next().unwrap_or(&item.path);
        let prefix = if is_cur && playing { "> " } else { "  " };
        let label = format!("{}{}. {}", prefix, i + 1, s);
        let ltrim = if label.len() > max_nc { &label[..max_nc] } else { label.as_str() };
        let (cr, cg, cb) = if is_cur { (255, 255, 255) } else { (198, 208, 230) };
        f.draw_str_8x8(pl_x + 8, ry + 7, ltrim, cr, cg, cb, 1);
        f.draw_str_8x8(pl_x + pl_w.saturating_sub(sz_w), ry + 7, &sz_s, 130, 144, 172, 1);
    }

    // Bottom hint bar
    let by = fb_h - BOT_H;
    f.fill_rect(0, by, fb_w, BOT_H, 22, 27, 34);
    f.fill_rect(0, by, fb_w, 1, 48, 54, 61);
    let hint = "Space:Play/Pause  <-/->:Seek  P/N:Prev/Next  S:Shuffle  L:Repeat  V:Vis  M:Mute  B:Minimize(BG, 'play' resumes)  Esc:Stop";
    let max_h = fb_w.saturating_sub(20) / 8;
    f.draw_str_8x8(10, by + 8, if hint.len() > max_h { &hint[..max_h] } else { hint }, 150, 164, 196, 1);
}
