//! ArnsFont — Global Lock-Free 8x8 Font Engine, Presets, and AFNT / PSF1 / PSF2 Loader.
//!
//! Changing the active font instantly updates the entire OS (HD console, ArnsWM, ArnsEdit,
//! ArnsTop, ArnsVideo, ArnsTorrent, ArnsHex, etc.) with zero lock contention.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use font8x8::{BASIC_FONTS, LATIN_FONTS, UnicodeFonts};
use spin::Mutex;

pub const AFNT_MAGIC: &[u8; 8] = b"AFNT01\0\0";

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static ACTIVE_GLYPHS: [AtomicU64; 128] = [const { AtomicU64::new(0) }; 128];
static ACTIVE_NAME: Mutex<&'static str> = Mutex::new("default");
static CUSTOM_NAME: Mutex<Option<String>> = Mutex::new(None);

#[inline]
fn pack_glyph(g: [u8; 8]) -> u64 {
    u64::from_le_bytes(g)
}

#[inline]
fn unpack_glyph(v: u64) -> [u8; 8] {
    v.to_le_bytes()
}

pub fn init() {
    if INITIALIZED.swap(true, Ordering::SeqCst) {
        return;
    }
    load_default_table();
}

fn default_glyph_for(ch: u8) -> [u8; 8] {
    BASIC_FONTS.get(ch as char).unwrap_or([0u8; 8])
}

fn load_default_table() {
    for i in 0..128usize {
        ACTIVE_GLYPHS[i].store(pack_glyph(default_glyph_for(i as u8)), Ordering::Relaxed);
    }
    *ACTIVE_NAME.lock() = "default";
    *CUSTOM_NAME.lock() = None;
}

/// Fast lock-free glyph lookup used by `fb.rs` and `vga_buffer.rs`.
#[inline]
pub fn get_glyph(ch: char) -> [u8; 8] {
    if !INITIALIZED.load(Ordering::Relaxed) {
        init();
    }
    let code = ch as u32;
    if code < 128 {
        unpack_glyph(ACTIVE_GLYPHS[code as usize].load(Ordering::Relaxed))
    } else {
        let mapped = match ch {
            '’' | '‘' => '\'',
            '“' | '”' => '"',
            '—' | '–' => '-',
            'œ' => 'e',
            'Œ' => 'E',
            other => other,
        };
        if (mapped as u32) < 128 {
            unpack_glyph(ACTIVE_GLYPHS[mapped as usize].load(Ordering::Relaxed))
        } else {
            LATIN_FONTS
                .get(mapped)
                .or_else(|| BASIC_FONTS.get(mapped))
                .unwrap_or([0u8; 8])
        }
    }
}

pub fn current_name() -> String {
    if let Some(ref s) = *CUSTOM_NAME.lock() {
        return s.clone();
    }
    (*ACTIVE_NAME.lock()).to_string()
}

/// Snapshot all 128 ASCII glyphs for editing in ArnsFont Studio.
pub fn snapshot_table() -> [[u8; 8]; 128] {
    if !INITIALIZED.load(Ordering::Relaxed) {
        init();
    }
    let mut out = [[0u8; 8]; 128];
    for i in 0..128 {
        out[i] = unpack_glyph(ACTIVE_GLYPHS[i].load(Ordering::Relaxed));
    }
    out
}

/// Apply a complete 128-glyph table to the live OS immediately.
pub fn apply_table(table: &[[u8; 8]; 128], label: Option<&str>) {
    INITIALIZED.store(true, Ordering::SeqCst);
    for i in 0..128 {
        ACTIVE_GLYPHS[i].store(pack_glyph(table[i]), Ordering::Relaxed);
    }
    if let Some(name) = label {
        *CUSTOM_NAME.lock() = Some(name.to_string());
    }
}

/// Generate one of the built-in font preset tables.
pub fn build_preset(name: &str) -> Option<[[u8; 8]; 128]> {
    let mut t = [[0u8; 8]; 128];
    for i in 0..128usize {
        t[i] = default_glyph_for(i as u8);
    }
    match name {
        "default" => Some(t),
        "bold" => {
            for g in t.iter_mut().skip(33) {
                for row in g.iter_mut() {
                    // Thicken strokes horizontally while avoiding solid blobs
                    let shifted = (*row << 1) & 0xFE;
                    *row |= shifted;
                }
            }
            Some(t)
        }
        "cyber" | "italic" => {
            for g in t.iter_mut().skip(33) {
                // Slant top rows right (+1) and bottom rows left (-1) in LSB-first bit order
                g[0] = g[0].wrapping_shl(1);
                g[1] = g[1].wrapping_shl(1);
                g[2] = g[2].wrapping_shl(1);
                g[5] = g[5] >> 1;
                g[6] = g[6] >> 1;
                g[7] = g[7] >> 1;
            }
            Some(t)
        }
        "retro" => {
            for g in t.iter_mut().skip(33) {
                // Retro arcade: subtle drop-emphasis on bottom rows + bold top
                let mut out = *g;
                for r in 0..8 {
                    if r < 4 {
                        out[r] |= (g[r] << 1) & 0xFE;
                    }
                    if r > 0 && (r % 2 == 1) {
                        out[r] |= g[r - 1] & 0x7F;
                    }
                }
                *g = out;
            }
            Some(t)
        }
        "thin" => {
            for g in t.iter_mut().skip(33) {
                // Thin out double-wide horizontal strokes (keep leading edge bit)
                for row in g.iter_mut() {
                    let prev = *row;
                    let thinned = prev & !(prev << 1);
                    if thinned != 0 {
                        *row = thinned;
                    }
                }
            }
            Some(t)
        }
        _ => None,
    }
}

pub fn apply_preset(name: &str) -> bool {
    let Some(t) = build_preset(name) else {
        return false;
    };
    let canon: &'static str = match name {
        "bold" => "bold",
        "cyber" | "italic" => "cyber",
        "retro" => "retro",
        "thin" => "thin",
        _ => "default",
    };
    INITIALIZED.store(true, Ordering::SeqCst);
    for i in 0..128 {
        ACTIVE_GLYPHS[i].store(pack_glyph(t[i]), Ordering::Relaxed);
    }
    *ACTIVE_NAME.lock() = canon;
    *CUSTOM_NAME.lock() = None;
    true
}

/// Serialize a 128-glyph table to ArnsFont (`.afnt`) binary format (1032 bytes).
pub fn encode_afnt(table: &[[u8; 8]; 128]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + 128 * 8);
    out.extend_from_slice(AFNT_MAGIC);
    for g in table.iter() {
        out.extend_from_slice(g);
    }
    out
}

/// Decode ArnsFont (`.afnt`), Linux PSF1 (`.psf`), Linux PSF2 (`.psf`), or raw 1024-byte 8x8 bitmap font.
pub fn decode_font_bytes(data: &[u8]) -> Result<[[u8; 8]; 128], &'static str> {
    // 1. ArnsFont (.afnt)
    if data.len() >= 8 + 128 * 8 && &data[0..8] == AFNT_MAGIC {
        let mut t = [[0u8; 8]; 128];
        for i in 0..128 {
            t[i].copy_from_slice(&data[8 + i * 8..8 + (i + 1) * 8]);
        }
        return Ok(t);
    }

    // 2. Linux PSF1 (magic 0x36 0x04)
    if data.len() >= 4 && data[0] == 0x36 && data[1] == 0x04 {
        let charsize = data[3] as usize;
        if charsize == 0 || data.len() < 4 + 128 * charsize {
            return Err("Invalid PSF1 font size");
        }
        let mut t = [[0u8; 8]; 128];
        for i in 0..128 {
            let g_off = 4 + i * charsize;
            for r in 0..8 {
                let src_r = (r * charsize) / 8;
                // PSF is MSB-first; font8x8/ArnsFont is LSB-first -> reverse_bits()
                t[i][r] = data[g_off + src_r].reverse_bits();
            }
        }
        return Ok(t);
    }

    // 3. Linux PSF2 (magic 0x72 0xB5 0x4A 0x86)
    if data.len() >= 32 && data[0..4] == [0x72, 0xB5, 0x4A, 0x86] {
        let hdr_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
        let num_glyphs = u32::from_le_bytes(data[16..20].try_into().unwrap()) as usize;
        let bytes_per_glyph = u32::from_le_bytes(data[20..24].try_into().unwrap()) as usize;
        let height = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
        let width = u32::from_le_bytes(data[28..32].try_into().unwrap()) as usize;
        if height == 0 || width == 0 || bytes_per_glyph == 0 || num_glyphs < 128 {
            return Err("Invalid PSF2 header");
        }
        let row_stride = (width + 7) / 8;
        if hdr_size + 128 * bytes_per_glyph > data.len() || row_stride == 0 {
            return Err("Truncated PSF2 font");
        }
        let mut t = [[0u8; 8]; 128];
        for i in 0..128 {
            let g_off = hdr_size + i * bytes_per_glyph;
            for r in 0..8 {
                let src_r = (r * height) / 8;
                let row_off = g_off + src_r * row_stride;
                if row_off < data.len() {
                    t[i][r] = data[row_off].reverse_bits();
                }
            }
        }
        return Ok(t);
    }

    // 4. Raw 1024-byte (128x8) or 2048-byte (256x8) VGA/BIOS 8x8 font (MSB-first)
    if data.len() == 1024 || data.len() == 2048 {
        let mut t = [[0u8; 8]; 128];
        for i in 0..128 {
            for r in 0..8 {
                t[i][r] = data[i * 8 + r].reverse_bits();
            }
        }
        return Ok(t);
    }

    Err("Unsupported font format (supported: .afnt, Linux PSF1/PSF2 .psf, raw 8x8 .fnt)")
}
