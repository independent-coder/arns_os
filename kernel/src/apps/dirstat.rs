//! **ArnsDirStat** — WinDirStat-style HD Graphical Disk Usage Analyzer (`df` / `dirstat`).
//!
//! Features:
//! - Works across **ArnsFS**, **NTFS** (read-only), and **FAT32 / USB** volumes!
//! - Classic 3-pane WinDirStat layout (Tokyo Night HD):
//!   1. Top-Left: Scrollable directory/file breakdown sorted largest-first (`Enter` drill-down, `Backspace` up)
//!   2. Top-Right: Extension color legend (`.mp4`, `.mkv`, `.gguf`, `.flac`, etc. — click to highlight!)
//!   3. Bottom: **Squarified Cushion Treemap** with 3D pillow shading (works in both 32-bit & 24-bit FB!)
//! - Live mouse hover tooltip (full path, size, %, mtime), click-to-select, scroll wheel, `D`/`Del` delete on ArnsFS, `R` rescan.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::drivers::fb::Framebuffer;
use crate::ui::{
    SplitAxis, Splitter, TOKYO_NIGHT, draw_cursor, draw_panel, draw_progress_bar, draw_status_bar,
    draw_top_bar, trunc_str,
};
use crate::{fat32, fb, interrupts, mouse, ntfs, ramfs, rtc};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const TOP_BAR_H: usize = 28;
const STATUS_BAR_H: usize = 24;
const ROW_H: usize = 18;
const MAX_SCAN_FILES: usize = 4096;
const MAX_SCAN_DEPTH: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FsSource {
    ArnsFs,
    Ntfs(usize),
    Fat32,
}

#[derive(Clone)]
struct FileItem {
    full_path: String,
    rel_name: String,
    ext: String,
    size: u64,
    mtime: u64,
}

#[derive(Clone)]
struct TreeRow {
    name: String,
    full_path: String,
    size: u64,
    file_count: usize,
    is_dir: bool,
    ext: String,
    #[allow(dead_code)]
    mtime: u64,
}

#[derive(Clone)]
struct ExtStat {
    ext: String,
    size: u64,
    count: usize,
    color: (u8, u8, u8),
}

#[derive(Clone)]
struct TreemapRect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    file_idx: usize,
    color: (u8, u8, u8),
}

struct DirStatState {
    source: FsSource,
    cwd: String,
    files: Vec<FileItem>,
    rows: Vec<TreeRow>,
    exts: Vec<ExtStat>,
    rects: Vec<TreemapRect>,
    total_bytes: u64,
    disk_capacity: u64,
    selected_row: usize,
    row_scroll: usize,
    ext_scroll: usize,
    filter_ext: Option<String>,
    hovered_rect: Option<usize>,
    selected_rect: Option<usize>,
    status_msg: String,
    mx: i32,
    my: i32,
    prev_left: bool,
    last_fb_w: usize,
    last_fb_h: usize,
    v_split: Splitter,
    h_split: Splitter,
    dirty: bool,
    layout_dirty: bool,
}

static STATE: Mutex<Option<DirStatState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn ext_of(name: &str) -> String {
    if let Some((_, e)) = name.rsplit_once('.') {
        if !e.is_empty() && e.len() <= 10 && !e.contains('/') {
            return format!(".{}", e.to_ascii_lowercase());
        }
    }
    String::from("(none)")
}

fn ext_color(ext: &str) -> (u8, u8, u8) {
    match ext {
        // Video (vivid blue / cyan)
        ".mp4" | ".m4v" | ".mov" => (56, 132, 244),
        ".mkv" | ".webm" => (42, 184, 232),
        ".avi" | ".mpg" | ".mpeg" | ".h264" | ".h265" | ".hevc" => (86, 112, 230),
        // AI / Models (vivid magenta / purple)
        ".gguf" | ".bin" | ".onnx" | ".safetensors" => (186, 85, 240),
        // Audio (vivid emerald / lime)
        ".flac" | ".wav" | ".aiff" | ".aif" => (46, 204, 130),
        ".mp3" | ".aac" | ".m4a" | ".ogg" | ".qoa" | ".aaz" => (116, 214, 92),
        // Images (warm amber / orange)
        ".png" | ".webp" | ".bmp" | ".iaz" => (242, 166, 56),
        ".jpg" | ".jpeg" | ".gif" | ".ico" => (235, 118, 52),
        // Archives (coral red)
        ".zip" | ".rar" | ".7z" | ".tar" | ".gz" | ".zst" | ".xz" | ".bz2" | ".az" => (232, 78, 102),
        // Executables / Disk images
        ".elf" | ".exe" | ".dll" | ".img" | ".iso" => (216, 86, 152),
        // Code / Text / Docs
        ".rs" | ".as" | ".txt" | ".md" | ".json" | ".toml" | ".html" | ".css" | ".js" => (52, 188, 178),
        ".torrent" => (164, 198, 72),
        _ => {
            // Deterministic pleasant pastel hash for unknown extensions
            let mut h = 2166136261u32;
            for &b in ext.as_bytes() {
                h ^= b as u32;
                h = h.wrapping_mul(16777619);
            }
            let r = 80 + ((h & 0x7F) as u8);
            let g = 80 + (((h >> 8) & 0x7F) as u8);
            let b = 95 + (((h >> 16) & 0x7F) as u8);
            (r, g, b)
        }
    }
}

fn scan_ntfs_recursive(dir: &str, depth: usize, out: &mut Vec<FileItem>) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = ntfs::list_dir(dir) else { return };
    for e in entries {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let full = if dir == "/" || dir.is_empty() {
            format!("/{}", e.name)
        } else {
            format!("{}/{}", dir.trim_end_matches('/'), e.name)
        };
        if e.is_dir {
            scan_ntfs_recursive(&full, depth + 1, out);
        } else {
            let ext = ext_of(&e.name);
            out.push(FileItem {
                full_path: full,
                rel_name: e.name,
                ext,
                size: e.size,
                mtime: e.mtime,
            });
        }
    }
}

fn scan_fat_recursive(dir: &str, depth: usize, out: &mut Vec<FileItem>) {
    if depth > MAX_SCAN_DEPTH || out.len() >= MAX_SCAN_FILES {
        return;
    }
    let Ok(entries) = fat32::list_dir(dir) else { return };
    for e in entries {
        if out.len() >= MAX_SCAN_FILES {
            break;
        }
        let full = if dir == "/" || dir.is_empty() {
            format!("/{}", e.name)
        } else {
            format!("{}/{}", dir.trim_end_matches('/'), e.name)
        };
        if e.is_dir {
            scan_fat_recursive(&full, depth + 1, out);
        } else {
            let ext = ext_of(&e.name);
            out.push(FileItem {
                full_path: full,
                rel_name: e.name,
                ext,
                size: e.size as u64,
                mtime: e.mtime,
            });
        }
    }
}

fn scan_source(source: FsSource, cwd: &str) -> (Vec<FileItem>, u64) {
    let mut files = Vec::new();
    let capacity: u64 = match source {
        FsSource::ArnsFs => {
            let prefix = cwd.trim_matches('/');
            let prefix_slash = if prefix.is_empty() {
                String::new()
            } else {
                format!("{}/", prefix)
            };
            for (path, sz) in ramfs::list() {
                let rel = if prefix_slash.is_empty() {
                    path.as_str()
                } else if let Some(r) = path.strip_prefix(&prefix_slash) {
                    r
                } else {
                    continue;
                };
                if rel.is_empty() {
                    continue;
                }
                let base = rel.rsplit('/').next().unwrap_or(rel);
                let ext = ext_of(base);
                let mtime = ramfs::get_mtime(&path);
                files.push(FileItem {
                    full_path: path.clone(),
                    rel_name: rel.to_string(),
                    ext,
                    size: sz as u64,
                    mtime,
                });
            }
            ramfs::MAX_DISK_BYTES as u64
        }
        FsSource::Ntfs(vidx) => {
            let _ = ntfs::select_volume(vidx);
            let start_dir = if cwd.is_empty() { "/" } else { cwd };
            scan_ntfs_recursive(start_dir, 0, &mut files);
            ntfs::list_volumes()
                .into_iter()
                .find(|(i, _, _, _, _)| *i == vidx)
                .map(|(_, _, _, bytes, _)| bytes)
                .unwrap_or(0)
        }
        FsSource::Fat32 => {
            let start_dir = if cwd.is_empty() { "/" } else { cwd };
            scan_fat_recursive(start_dir, 0, &mut files);
            0
        }
    };
    // Largest files first (essential for squarified treemap quality!)
    files.sort_by(|a, b| b.size.cmp(&a.size));
    (files, capacity)
}

fn rebuild_aggregates(st: &mut DirStatState) {
    let mut total = 0u64;
    let mut ext_map: BTreeMap<String, (u64, usize)> = BTreeMap::new();
    // Group immediate children under `st.cwd` into directory/file rows
    let mut dir_map: BTreeMap<String, (u64, usize, String)> = BTreeMap::new();
    let mut direct_files: Vec<TreeRow> = Vec::new();

    let cwd_trim = st.cwd.trim_matches('/');
    let cwd_prefix = if cwd_trim.is_empty() {
        String::new()
    } else {
        format!("{}/", cwd_trim)
    };

    for f in &st.files {
        total = total.saturating_add(f.size);
        let e_ent = ext_map.entry(f.ext.clone()).or_insert((0, 0));
        e_ent.0 = e_ent.0.saturating_add(f.size);
        e_ent.1 += 1;

        let rel = match st.source {
            FsSource::ArnsFs => f.rel_name.as_str(),
            FsSource::Ntfs(_) | FsSource::Fat32 => {
                let p = f.full_path.trim_start_matches('/');
                if cwd_prefix.is_empty() {
                    p
                } else {
                    p.strip_prefix(&cwd_prefix).unwrap_or(p)
                }
            }
        };

        if let Some((top_dir, _)) = rel.split_once('/') {
            let full_dir = match st.source {
                FsSource::ArnsFs => {
                    if cwd_trim.is_empty() {
                        top_dir.to_string()
                    } else {
                        format!("{}/{}", cwd_trim, top_dir)
                    }
                }
                FsSource::Ntfs(_) | FsSource::Fat32 => {
                    if cwd_trim.is_empty() {
                        format!("/{}", top_dir)
                    } else {
                        format!("/{}/{}", cwd_trim, top_dir)
                    }
                }
            };
            let d_ent = dir_map
                .entry(top_dir.to_string())
                .or_insert((0, 0, full_dir));
            d_ent.0 = d_ent.0.saturating_add(f.size);
            d_ent.1 += 1;
        } else {
            direct_files.push(TreeRow {
                name: rel.to_string(),
                full_path: f.full_path.clone(),
                size: f.size,
                file_count: 1,
                is_dir: false,
                ext: f.ext.clone(),
                mtime: f.mtime,
            });
        }
    }

    let mut rows: Vec<TreeRow> = dir_map
        .into_iter()
        .map(|(name, (size, cnt, full_path))| TreeRow {
            name,
            full_path,
            size,
            file_count: cnt,
            is_dir: true,
            ext: String::from("<DIR>"),
            mtime: 0,
        })
        .collect();
    rows.extend(direct_files);
    rows.sort_by(|a, b| b.size.cmp(&a.size));

    let mut exts: Vec<ExtStat> = ext_map
        .into_iter()
        .map(|(ext, (size, count))| {
            let color = ext_color(&ext);
            ExtStat { ext, size, count, color }
        })
        .collect();
    exts.sort_by(|a, b| b.size.cmp(&a.size));

    st.total_bytes = total;
    st.rows = rows;
    st.exts = exts;
    st.selected_row = 0;
    st.row_scroll = 0;
    st.ext_scroll = 0;
    st.hovered_rect = None;
    st.selected_rect = None;
    st.layout_dirty = true;
    st.dirty = true;
}

/// Bruls–Huizing–van Wijk Squarified Treemap layout algorithm.
fn layout_squarified(
    files: &[FileItem],
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    out: &mut Vec<TreemapRect>,
) {
    out.clear();
    if rw < 4 || rh < 4 || files.is_empty() {
        return;
    }

    // Collect non-zero files (cap at 512 largest rectangles so tiny 1px slivers stay super fast!)
    let mut items: Vec<(usize, f64)> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.size > 0)
        .take(512)
        .map(|(i, f)| (i, f.size as f64))
        .collect();
    if items.is_empty() {
        return;
    }

    let total_val: f64 = items.iter().map(|(_, v)| *v).sum();
    if total_val <= 0.0 {
        return;
    }

    let mut x = rx as f64;
    let mut y = ry as f64;
    let mut w = rw as f64;
    let mut h = rh as f64;
    let mut rem_val = total_val;
    let mut idx = 0usize;

    let worst_ratio = |row: &[(usize, f64)], row_sum: f64, side: f64, scale: f64| -> f64 {
        if row.is_empty() || side <= 0.0 || row_sum <= 0.0 {
            return 1e30;
        }
        let s2 = side * side;
        let area_sum = row_sum * scale;
        let a2 = area_sum * area_sum;
        let mut worst = 0.0f64;
        for &(_, v) in row {
            let a = (v * scale).max(1e-9);
            let r1 = (s2 * a) / a2;
            let r2 = a2 / (s2 * a);
            let r = if r1 > r2 { r1 } else { r2 };
            if r > worst {
                worst = r;
            }
        }
        worst
    };

    while idx < items.len() && w >= 2.0 && h >= 2.0 && rem_val > 0.0 {
        let scale = (w * h) / rem_val;
        let horizontal = w >= h; // strip along shorter side
        let side = if horizontal { h } else { w };

        let mut row: Vec<(usize, f64)> = Vec::new();
        let mut row_sum = 0.0f64;
        let mut cur_worst = 1e30f64;

        while idx < items.len() {
            let cand = items[idx];
            let next_sum = row_sum + cand.1;
            row.push(cand);
            let next_worst = worst_ratio(&row, next_sum, side, scale);
            if row.len() == 1 || next_worst <= cur_worst {
                row_sum = next_sum;
                cur_worst = next_worst;
                idx += 1;
            } else {
                row.pop();
                break;
            }
        }

        if row.is_empty() {
            break;
        }

        let strip_area = row_sum * scale;
        let strip_thick = (strip_area / side).max(1.0);

        if horizontal {
            let sw = strip_thick.min(w);
            let mut cy = y;
            for (k, &(fidx, val)) in row.iter().enumerate() {
                let fh = if k + 1 == row.len() {
                    (y + h - cy).max(0.0)
                } else {
                    (val / row_sum) * h
                };
                let px = x as i32;
                let py = cy as i32;
                let pw = ((x + sw) as i32 - px).max(1);
                let ph = ((cy + fh) as i32 - py).max(1);
                if pw >= 2 && ph >= 2 {
                    out.push(TreemapRect {
                        x: px,
                        y: py,
                        w: pw,
                        h: ph,
                        file_idx: fidx,
                        color: ext_color(&files[fidx].ext),
                    });
                }
                cy += fh;
            }
            x += sw;
            w = (w - sw).max(0.0);
        } else {
            let sh = strip_thick.min(h);
            let mut cx = x;
            for (k, &(fidx, val)) in row.iter().enumerate() {
                let fw = if k + 1 == row.len() {
                    (x + w - cx).max(0.0)
                } else {
                    (val / row_sum) * w
                };
                let px = cx as i32;
                let py = y as i32;
                let pw = ((cx + fw) as i32 - px).max(1);
                let ph = ((y + sh) as i32 - py).max(1);
                if pw >= 2 && ph >= 2 {
                    out.push(TreemapRect {
                        x: px,
                        y: py,
                        w: pw,
                        h: ph,
                        file_idx: fidx,
                        color: ext_color(&files[fidx].ext),
                    });
                }
                cx += fw;
            }
            y += sh;
            h = (h - sh).max(0.0);
        }

        rem_val = (rem_val - row_sum).max(0.0);
    }
    let _ = &mut items;
}

/// Draw a 3D WinDirStat-style cushion-shaded rectangle (fast integer pillow lighting, 32-bit & 24-bit).
fn draw_cushion_rect(
    f: &mut Framebuffer,
    rx: i32,
    ry: i32,
    rw: i32,
    rh: i32,
    base: (u8, u8, u8),
    dimmed: bool,
    highlight: bool,
) {
    if rw <= 1 || rh <= 1 {
        return;
    }
    let fw = f.width() as i32;
    let fh = f.height() as i32;
    let x0 = rx.clamp(0, fw);
    let y0 = ry.clamp(0, fh);
    let x1 = (rx + rw).clamp(0, fw);
    let y1 = (ry + rh).clamp(0, fh);
    let cw = x1 - x0;
    let ch = y1 - y0;
    if cw <= 0 || ch <= 0 {
        return;
    }

    let (br, bg, bb) = if dimmed {
        (base.0 / 4, base.1 / 4, base.2 / 4)
    } else {
        base
    };

    // Tiny rectangles: fast solid fill with subtle border
    if cw < 5 || ch < 5 {
        f.fill_rect(x0 as usize, y0 as usize, cw as usize, ch as usize, br, bg, bb);
        if highlight {
            f.draw_rect_outline(x0 as usize, y0 as usize, cw as usize, ch as usize, 255, 255, 255);
        }
        return;
    }

    // Smooth top-left lit cushion pillow profile (integer arithmetic, zero float!)
    let inv_w = 256i32 / cw.max(1);
    let inv_h = 256i32 / ch.max(1);
    let stride = f.stride();

    if f.is_u32_fb() {
        let is_rgb = matches!(f.vram_info().5, bootloader_api::info::PixelFormat::Rgb);
        if let Some(buf) = f.backbuffer_u32_mut() {
            for py in y0..y1 {
                let ny = ((py - y0) * inv_h).min(255) - 96; // highlight peak slightly top-left
                let vy = (256 - ((ny * ny) >> 8)).clamp(90, 265);
                let row_off = (py as usize) * stride;
                for px in x0..x1 {
                    let is_edge = px == x0 || py == y0 || px == x1 - 1 || py == y1 - 1;
                    let (r, g, b) = if is_edge {
                        (br / 3, bg / 3, bb / 3)
                    } else {
                        let nx = ((px - x0) * inv_w).min(255) - 96;
                        let vx = (256 - ((nx * nx) >> 8)).clamp(90, 265);
                        let shade = (vx * vy) >> 8; // ~32..274
                        (
                            ((br as i32 * shade) >> 8).clamp(0, 255) as u8,
                            ((bg as i32 * shade) >> 8).clamp(0, 255) as u8,
                            ((bb as i32 * shade) >> 8).clamp(0, 255) as u8,
                        )
                    };
                    let pix = if is_rgb {
                        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
                    } else {
                        (b as u32) | ((g as u32) << 8) | ((r as u32) << 16)
                    };
                    buf[row_off + px as usize] = pix;
                }
            }
        }
    } else {
        for py in y0..y1 {
            let ny = ((py - y0) * inv_h).min(255) - 96;
            let vy = (256 - ((ny * ny) >> 8)).clamp(90, 265);
            for px in x0..x1 {
                let is_edge = px == x0 || py == y0 || px == x1 - 1 || py == y1 - 1;
                if is_edge {
                    f.put_pixel(px as usize, py as usize, br / 3, bg / 3, bb / 3);
                } else {
                    let nx = ((px - x0) * inv_w).min(255) - 96;
                    let vx = (256 - ((nx * nx) >> 8)).clamp(90, 265);
                    let shade = (vx * vy) >> 8;
                    f.put_pixel(
                        px as usize,
                        py as usize,
                        ((br as i32 * shade) >> 8).clamp(0, 255) as u8,
                        ((bg as i32 * shade) >> 8).clamp(0, 255) as u8,
                        ((bb as i32 * shade) >> 8).clamp(0, 255) as u8,
                    );
                }
            }
        }
    }

    if highlight {
        f.draw_rect_outline(x0 as usize, y0 as usize, cw as usize, ch as usize, 255, 255, 255);
        if cw > 4 && ch > 4 {
            f.draw_rect_outline(
                (x0 + 1) as usize,
                (y0 + 1) as usize,
                (cw - 2) as usize,
                (ch - 2) as usize,
                255,
                235,
                120,
            );
        }
    }
}

fn source_label(src: FsSource, cwd: &str) -> String {
    match src {
        FsSource::ArnsFs => {
            if cwd.is_empty() {
                String::from("ArnsFS (/)")
            } else {
                format!("ArnsFS (/{})", cwd)
            }
        }
        FsSource::Ntfs(i) => format!("NTFS{} ({})", i, if cwd.is_empty() { "/" } else { cwd }),
        FsSource::Fat32 => format!("FAT32 ({})", if cwd.is_empty() { "/" } else { cwd }),
    }
}

fn start_with(source: FsSource, cwd: String) {
    let (files, cap) = scan_source(source, &cwd);
    let mut st = DirStatState {
        source,
        cwd,
        files,
        rows: Vec::new(),
        exts: Vec::new(),
        rects: Vec::new(),
        total_bytes: 0,
        disk_capacity: cap,
        selected_row: 0,
        row_scroll: 0,
        ext_scroll: 0,
        filter_ext: None,
        hovered_rect: None,
        selected_rect: None,
        status_msg: String::from("Hover treemap blocks | Click to select | Enter:Drill | Backspace:Up | Del:Delete | Esc:Quit"),
        mx: 200,
        my: 200,
        prev_left: false,
        last_fb_w: 0,
        last_fb_h: 0,
        v_split: Splitter::new(SplitAxis::Vertical, 650, 300, 840),
        h_split: Splitter::new(SplitAxis::Horizontal, 420, 180, 760),
        dirty: true,
        layout_dirty: true,
    };
    rebuild_aggregates(&mut st);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

/// Launch ArnsDirStat on the current shell filesystem (ArnsFS, NTFS, or FAT32), or an explicit mount path.
pub fn start(arg: &str) {
    let trimmed = arg.trim();
    if trimmed.starts_with("/ntfs") {
        let vcnt = ntfs::volume_count();
        if vcnt == 0 {
            crate::println!("ArnsDirStat: No NTFS volume mounted.");
            return;
        }
        let after = &trimmed[5..];
        let (vidx, sub) = if after.is_empty() || after.starts_with('/') {
            (ntfs::active_volume(), if after.is_empty() { "/" } else { after })
        } else {
            let (ns, rest) = match after.find('/') {
                Some(i) => (&after[..i], &after[i..]),
                None => (after, "/"),
            };
            let n = ns.parse::<usize>().unwrap_or(0).min(vcnt - 1);
            (n, if rest.is_empty() { "/" } else { rest })
        };
        start_with(FsSource::Ntfs(vidx), sub.to_string());
        return;
    }
    if trimmed == "/fat" || trimmed.starts_with("/fat/") || trimmed == "/usb" || trimmed.starts_with("/usb/") {
        let sub = trimmed.split_once('/').and_then(|(_, r)| r.split_once('/')).map(|(_, s)| format!("/{}", s)).unwrap_or_else(|| String::from("/"));
        start_with(FsSource::Fat32, sub);
        return;
    }
    if trimmed == "/" || trimmed == "/arns" {
        start_with(FsSource::ArnsFs, String::new());
        return;
    }

    let (in_ntfs, ncwd) = crate::shell::cwd_is_ntfs();
    if in_ntfs {
        let dir = if trimmed.is_empty() { ncwd } else { crate::shell::resolve_fat_path(&ncwd, trimmed) };
        start_with(FsSource::Ntfs(ntfs::active_volume()), dir);
        return;
    }
    let (in_fat, fcwd) = crate::shell::cwd_is_fat32();
    if in_fat {
        let dir = if trimmed.is_empty() { fcwd } else { crate::shell::resolve_fat_path(&fcwd, trimmed) };
        start_with(FsSource::Fat32, dir);
        return;
    }
    let dir = if trimmed.is_empty() {
        String::new()
    } else {
        trimmed.trim_matches('/').to_string()
    };
    start_with(FsSource::ArnsFs, dir);
}

fn rescan(st: &mut DirStatState) {
    let (files, cap) = scan_source(st.source, &st.cwd);
    st.files = files;
    st.disk_capacity = cap;
    st.filter_ext = None;
    rebuild_aggregates(st);
}

pub fn handle_key(key: DecodedKey) {
    let mut should_close = false;
    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else { return };
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b' | 'q' | 'Q') => {
                should_close = true;
            }
            DecodedKey::RawKey(KeyCode::ArrowUp) => {
                if st.selected_row > 0 {
                    st.selected_row -= 1;
                    if st.selected_row < st.row_scroll {
                        st.row_scroll = st.selected_row;
                    }
                    st.dirty = true;
                }
            }
            DecodedKey::RawKey(KeyCode::ArrowDown) => {
                if st.selected_row + 1 < st.rows.len() {
                    st.selected_row += 1;
                    st.dirty = true;
                }
            }
            DecodedKey::Unicode('\n' | '\r') => {
                if let Some(row) = st.rows.get(st.selected_row).cloned() {
                    if row.is_dir {
                        st.cwd = row.full_path;
                        rescan(st);
                        st.status_msg = format!("Entered {}", source_label(st.source, &st.cwd));
                    }
                }
            }
            DecodedKey::Unicode('\x08') | DecodedKey::RawKey(KeyCode::Backspace) => {
                // Go up one directory
                let trimmed = st.cwd.trim_matches('/');
                if !trimmed.is_empty() {
                    let parent = match trimmed.rsplit_once('/') {
                        Some((p, _)) => match st.source {
                            FsSource::ArnsFs => p.to_string(),
                            _ => format!("/{}", p),
                        },
                        None => match st.source {
                            FsSource::ArnsFs => String::new(),
                            _ => String::from("/"),
                        },
                    };
                    st.cwd = parent;
                    rescan(st);
                    st.status_msg = format!("Up to {}", source_label(st.source, &st.cwd));
                }
            }
            DecodedKey::Unicode('r' | 'R') => {
                rescan(st);
                st.status_msg = String::from("Rescanned filesystem.");
            }
            DecodedKey::Unicode('c' | 'C') => {
                st.filter_ext = None;
                st.selected_rect = None;
                st.dirty = true;
            }
            DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::Delete) => {
                if st.source == FsSource::ArnsFs {
                    let target_path = st
                        .selected_rect
                        .and_then(|ri| st.rects.get(ri))
                        .and_then(|r| st.files.get(r.file_idx))
                        .map(|f| f.full_path.clone())
                        .or_else(|| {
                            st.rows
                                .get(st.selected_row)
                                .filter(|r| !r.is_dir)
                                .map(|r| r.full_path.clone())
                        });
                    if let Some(p) = target_path {
                        if ramfs::remove(&p) {
                            rescan(st);
                            st.status_msg = format!("Deleted '{}' from ArnsFS.", p);
                        }
                    }
                } else {
                    st.status_msg = String::from("Delete is disabled on Read-Only NTFS / FAT32 volumes.");
                    st.dirty = true;
                }
            }
            _ => {}
        }
    }
    if should_close {
        ACTIVE.store(false, Ordering::Relaxed);
        *STATE.lock() = None;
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

    let (mx, my, buttons) = mouse::state_hd();
    let scroll = mouse::take_scroll();
    let left = (buttons & 0x01) != 0;

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return };

    // Layout geometry (driven by draggable kernel ui::Splitter sashes!)
    let body_y = TOP_BAR_H;
    let body_h = fb_h.saturating_sub(TOP_BAR_H + STATUS_BAR_H);

    let now_t = interrupts::ticks();
    let dbl_t = (interrupts::TIMER_HZ / 3).max(15);
    let (h_vis, h_chg) = st.h_split.update(mx, my, left, st.prev_left, body_y, body_h, 6, fb_w.saturating_sub(6), now_t, dbl_t);
    let top_h = st.h_split.pos(body_y, body_h).saturating_sub(body_y);
    let (v_vis, _v_chg) = st.v_split.update(mx, my, left, st.prev_left, 6, fb_w.saturating_sub(12), body_y + 2, body_y + top_h.saturating_sub(2), now_t, dbl_t);
    if h_chg {
        st.layout_dirty = true;
    }
    if h_vis || v_vis {
        st.dirty = true;
    }
    let split_x = st.v_split.pos(6, fb_w.saturating_sub(12));
    let map_y = body_y + top_h + 4;
    let map_h = body_h.saturating_sub(top_h + 6);
    let sash_captured = st.h_split.is_captured() || st.v_split.is_captured();

    let visible_rows = top_h.saturating_sub(24) / ROW_H;
    if scroll != 0 {
        if (mx as usize) < split_x {
            let max_sc = st.rows.len().saturating_sub(visible_rows);
            st.row_scroll = (st.row_scroll as isize + (scroll as isize) * 3).clamp(0, max_sc as isize) as usize;
        } else {
            let max_sc = st.exts.len().saturating_sub(visible_rows);
            st.ext_scroll = (st.ext_scroll as isize + (scroll as isize) * 3).clamp(0, max_sc as isize) as usize;
        }
        st.dirty = true;
    }

    let clicked = left && !st.prev_left;
    if mx != st.mx || my != st.my {
        st.mx = mx;
        st.my = my;
        // Hit-test treemap hover
        let prev_hov = st.hovered_rect;
        st.hovered_rect = st
            .rects
            .iter()
            .position(|r| mx >= r.x && mx < r.x + r.w && my >= r.y && my < r.y + r.h);
        if st.hovered_rect != prev_hov {
            if let Some(ri) = st.hovered_rect {
                if let Some(f) = st.rects.get(ri).and_then(|r| st.files.get(r.file_idx)) {
                    let pct10 = if st.total_bytes > 0 { (f.size * 1000) / st.total_bytes } else { 0 };
                    let dt = if f.mtime > 0 {
                        rtc::DateTime::from_unix_secs(f.mtime).format_short()
                    } else {
                        String::new()
                    };
                    st.status_msg = format!(
                        "{}  |  {} ({}.{}%)  {}",
                        f.full_path,
                        crate::shell::fmt_size(f.size),
                        pct10 / 10,
                        pct10 % 10,
                        dt
                    );
                }
            }
        }
        st.dirty = true;
    }

    if clicked && !sash_captured {
        if (my as usize) >= body_y + 20 && (my as usize) < body_y + top_h {
            let rel_r = ((my as usize) - (body_y + 20)) / ROW_H;
            if (mx as usize) < split_x {
                let idx = st.row_scroll + rel_r;
                if idx < st.rows.len() {
                    if st.selected_row == idx && st.rows[idx].is_dir {
                        // Second click on selected directory -> drill down!
                        st.cwd = st.rows[idx].full_path.clone();
                        rescan(st);
                        st.status_msg = format!("Entered {}", source_label(st.source, &st.cwd));
                    } else {
                        st.selected_row = idx;
                        st.selected_rect = None;
                        st.dirty = true;
                    }
                }
            } else {
                let idx = st.ext_scroll + rel_r;
                if let Some(ex) = st.exts.get(idx) {
                    if st.filter_ext.as_deref() == Some(ex.ext.as_str()) {
                        st.filter_ext = None;
                        st.status_msg = String::from("Extension filter cleared.");
                    } else {
                        st.filter_ext = Some(ex.ext.clone());
                        st.status_msg = format!(
                            "Highlighting {} ({} files, {}) — click again or press C to clear",
                            ex.ext,
                            ex.count,
                            crate::shell::fmt_size(ex.size)
                        );
                    }
                    st.dirty = true;
                }
            }
        } else if let Some(ri) = st.hovered_rect {
            st.selected_rect = Some(ri);
            st.dirty = true;
        }
    }
    st.prev_left = left;

    // Recompute treemap AFTER any click/rescan so `st.rects` ALWAYS matches `st.files`!
    if st.layout_dirty || st.last_fb_w != fb_w || st.last_fb_h != fb_h {
        layout_squarified(
            &st.files,
            6,
            map_y as i32,
            (fb_w as i32) - 12,
            map_h as i32,
            &mut st.rects,
        );
        st.last_fb_w = fb_w;
        st.last_fb_h = fb_h;
        st.layout_dirty = false;
        st.dirty = true;
    }

    // Keep selected row visible
    if st.selected_row < st.row_scroll {
        st.row_scroll = st.selected_row;
    } else if visible_rows > 0 && st.selected_row >= st.row_scroll + visible_rows {
        st.row_scroll = st.selected_row + 1 - visible_rows;
    }

    if !st.dirty {
        return;
    }
    st.dirty = false;

    fb::with_fb(|f| {
        // Background + Top Header Bar (ArnsUI)
        f.fill_rect(0, 0, fb_w, fb_h, TOKYO_NIGHT.bg.0, TOKYO_NIGHT.bg.1, TOKYO_NIGHT.bg.2);
        let title = format!(
            "ArnsDirStat | {} | {} in {} file(s)",
            source_label(st.source, &st.cwd),
            crate::shell::fmt_size(st.total_bytes),
            st.files.len()
        );
        let cap_opt = if st.disk_capacity > 0 {
            Some(format!(
                "Cap: {} ({}%)",
                crate::shell::fmt_size(st.disk_capacity),
                ((st.total_bytes * 100) / st.disk_capacity.max(1)).min(100)
            ))
        } else {
            None
        };
        draw_top_bar(f, TOP_BAR_H, &title, cap_opt.as_deref(), &TOKYO_NIGHT);

        // Top-Left Pane: Directory / File Tree
        draw_panel(f, 6, body_y + 2, split_x.saturating_sub(10), top_h.saturating_sub(4), 16, false, &TOKYO_NIGHT);
        f.draw_str_8x8(14, body_y + 7, "Name / Folder", 169, 177, 214, 1);
        let bar_col_x = split_x.saturating_sub(210);
        let sz_col_x = split_x.saturating_sub(106);
        if bar_col_x > 160 {
            f.draw_str_8x8(bar_col_x, body_y + 7, "Usage", 169, 177, 214, 1);
        }
        f.draw_str_8x8(sz_col_x, body_y + 7, "Size", 169, 177, 214, 1);

        for vi in 0..visible_rows {
            let idx = st.row_scroll + vi;
            if idx >= st.rows.len() {
                break;
            }
            let row = &st.rows[idx];
            let ry = body_y + 20 + vi * ROW_H;
            if idx == st.selected_row {
                f.fill_rect(7, ry, split_x - 12, ROW_H, 42, 54, 86);
            } else if vi % 2 == 1 {
                f.fill_rect(7, ry, split_x - 12, ROW_H, 22, 26, 40);
            }

            let max_name_c = bar_col_x.saturating_sub(26) / 8;
            let disp = if row.is_dir {
                format!("{}/ ({})", row.name, row.file_count)
            } else {
                row.name.clone()
            };
            let trimmed = trunc_str(&disp, max_name_c);
            let (nr, ng, nb) = if row.is_dir {
                (125, 207, 255)
            } else {
                ext_color(&row.ext)
            };
            f.draw_str_8x8(14, ry + 5, trimmed, nr, ng, nb, 1);

            // Percentage bar
            if bar_col_x > 160 {
                let pct = if st.total_bytes > 0 {
                    ((row.size * 100) / st.total_bytes).min(100) as usize
                } else {
                    0
                };
                draw_progress_bar(f, bar_col_x, ry + 5, 88, 8, pct, (nr, ng, nb), &TOKYO_NIGHT);
            }

            let sz_s = format!("{:>10}", crate::shell::fmt_size(row.size));
            f.draw_str_8x8(sz_col_x, ry + 5, &sz_s, 210, 218, 240, 1);
        }

        // Top-Right Pane: Extension Legend
        let ex_x = split_x + 2;
        let ex_w = fb_w.saturating_sub(ex_x + 6);
        draw_panel(f, ex_x, body_y + 2, ex_w, top_h.saturating_sub(4), 16, false, &TOKYO_NIGHT);
        f.draw_str_8x8(ex_x + 8, body_y + 7, "Extension", 169, 177, 214, 1);
        f.draw_str_8x8(ex_x + ex_w.saturating_sub(110), body_y + 7, "Size / %", 169, 177, 214, 1);

        for vi in 0..visible_rows {
            let idx = st.ext_scroll + vi;
            if idx >= st.exts.len() {
                break;
            }
            let ex = &st.exts[idx];
            let ry = body_y + 20 + vi * ROW_H;
            let active_f = st.filter_ext.as_deref() == Some(ex.ext.as_str());
            if active_f {
                f.fill_rect(ex_x + 1, ry, ex_w.saturating_sub(2), ROW_H, 48, 60, 96);
            } else if vi % 2 == 1 {
                f.fill_rect(ex_x + 1, ry, ex_w.saturating_sub(2), ROW_H, 22, 26, 40);
            }
            // Color swatch
            f.fill_rect(ex_x + 8, ry + 4, 10, 10, ex.color.0, ex.color.1, ex.color.2);
            f.draw_rect_outline(ex_x + 8, ry + 4, 10, 10, 220, 226, 240);
            let lbl = format!("{} ({})", ex.ext, ex.count);
            let max_l = ex_w.saturating_sub(136) / 8;
            let lbl_t = trunc_str(&lbl, max_l);
            f.draw_str_8x8(ex_x + 24, ry + 5, lbl_t, 220, 226, 244, 1);

            let pct = if st.total_bytes > 0 { (ex.size * 100) / st.total_bytes } else { 0 };
            let rstr = format!("{} {:>2}%", crate::shell::fmt_size(ex.size), pct);
            let rx = ex_x + ex_w.saturating_sub(rstr.len() * 8 + 8);
            f.draw_str_8x8(rx, ry + 5, &rstr, 180, 192, 220, 1);
        }

        // Bottom Pane: Squarified Cushion Treemap
        f.fill_rect(6, map_y, fb_w - 12, map_h, 12, 14, 22);
        f.draw_rect_outline(6, map_y, fb_w - 12, map_h, 54, 64, 94);

        for (ri, r) in st.rects.iter().enumerate() {
            let Some(fitem) = st.files.get(r.file_idx) else {
                continue;
            };
            let dimmed = st
                .filter_ext
                .as_deref()
                .map(|fe| fe != fitem.ext.as_str())
                .unwrap_or(false);
            let hl = st.hovered_rect == Some(ri) || st.selected_rect == Some(ri);
            draw_cushion_rect(f, r.x, r.y, r.w, r.h, r.color, dimmed, hl);

            // Draw crisp file label inside sufficiently large blocks
            if r.w >= 68 && r.h >= 22 && !dimmed {
                let max_c = ((r.w - 8) / 8) as usize;
                let base = fitem.rel_name.rsplit('/').next().unwrap_or(&fitem.rel_name);
                let name_t = trunc_str(base, max_c);
                f.draw_str_8x8((r.x + 5) as usize, (r.y + 5) as usize, name_t, 15, 18, 28, 1);
                f.draw_str_8x8((r.x + 4) as usize, (r.y + 4) as usize, name_t, 245, 248, 255, 1);
                if r.h >= 34 {
                    let sz_t = crate::shell::fmt_size(fitem.size);
                    if sz_t.len() <= max_c {
                        f.draw_str_8x8((r.x + 4) as usize, (r.y + 15) as usize, &sz_t, 225, 232, 248, 1);
                    }
                }
            }
        }

        // Draggable split sashes (hover glow + grip dots; double-click to reset!)
        st.v_split.draw(f, 6, fb_w.saturating_sub(12), body_y + 2, body_y + top_h.saturating_sub(2));
        st.h_split.draw(f, body_y, body_h, 6, fb_w.saturating_sub(6));

        // Bottom Status Bar (ArnsUI)
        draw_status_bar(f, STATUS_BAR_H, &st.status_msg, &TOKYO_NIGHT);

        draw_cursor(f, st.mx, st.my);
    });
}
