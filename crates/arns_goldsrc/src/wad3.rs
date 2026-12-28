//! **WAD3 & Miptex Decoder** — Pure-Rust `#![no_std]` parser for Half-Life `WAD3` archives
//! and GoldSrc embedded BSP `miptex` textures (with per-texture 256-color RGB palettes).

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Sentinel pixel value for GoldSrc `{` alpha-test cutout (palette index 255 = pure blue chroma key).
pub const TRANSPARENT_PX: u32 = 0xFF00_0000;

#[derive(Clone)]
pub struct Texture3D {
    pub width: usize,
    pub height: usize,
    pub alpha_test: bool,
    /// Row-major `0x00RRGGBB` pixels (`TRANSPARENT_PX` = skip pixel).
    pub pixels: Vec<u32>,
}

pub struct Wad3 {
    pub textures: BTreeMap<String, Texture3D>,
}

#[inline]
pub fn read_u16_le(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
pub fn read_i16_le(b: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
pub fn read_u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub fn read_i32_le(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub fn read_f32_le(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

pub fn cstr_upper(raw: &[u8]) -> String {
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let mut s = String::with_capacity(len);
    for &b in &raw[..len] {
        s.push((b as char).to_ascii_uppercase());
    }
    s
}

impl Wad3 {
    pub fn empty() -> Self {
        Self {
            textures: BTreeMap::new(),
        }
    }

    /// Parse a GoldSrc `WAD3` archive (e.g. `halflife.wad`).
    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        let mut wad = Self::empty();
        wad.merge_from(data)?;
        Ok(wad)
    }

    /// Merge all `miptex` textures from a `WAD3` archive into this collection.
    pub fn merge_from(&mut self, data: &[u8]) -> Result<usize, &'static str> {
        if data.len() < 12 {
            return Err("WAD3 too small");
        }
        if &data[0..4] != b"WAD3" {
            return Err("Invalid WAD3 magic (expected WAD3)");
        }
        let num_lumps = read_u32_le(data, 4) as usize;
        let dir_off = read_u32_le(data, 8) as usize;
        let dir_bytes = num_lumps.checked_mul(32).ok_or("WAD3 directory overflow")?;
        if dir_off.checked_add(dir_bytes).map(|e| e > data.len()).unwrap_or(true) {
            return Err("WAD3 directory out of bounds");
        }

        let mut added = 0usize;
        for i in 0..num_lumps {
            let base = dir_off + i * 32;
            let file_pos = read_u32_le(data, base) as usize;
            let disk_size = read_u32_le(data, base + 4) as usize;
            let lump_type = data[base + 12];
            let compression = data[base + 13];
            if lump_type != 0x43 || compression != 0 || disk_size < 40 {
                continue;
            }
            if let Some(lump) = data.get(file_pos..file_pos + disk_size) {
                if let Some((name, tex)) = decode_miptex(lump) {
                    self.textures.insert(name, tex);
                    added += 1;
                }
            }
        }
        Ok(added)
    }
}

/// Decode a GoldSrc `miptex` structure (40-byte header + 4 mip levels + 256-color RGB palette).
pub fn decode_miptex(data: &[u8]) -> Option<(String, Texture3D)> {
    if data.len() < 40 {
        return None;
    }
    let name = cstr_upper(&data[0..16]);
    let w = read_u32_le(data, 16) as usize;
    let h = read_u32_le(data, 20) as usize;
    let off0 = read_u32_le(data, 24) as usize;
    let off3 = read_u32_le(data, 36) as usize;

    if w == 0 || h == 0 || w > 1024 || h > 1024 || off0 == 0 {
        return None;
    }
    let mip0_len = w.checked_mul(h)?;
    if off0.checked_add(mip0_len).map(|e| e > data.len()).unwrap_or(true) {
        return None;
    }

    // Palette follows mip3: 2-byte count (256) + 256 * 3 RGB bytes
    let mip3_len = (w / 8).max(1) * (h / 8).max(1);
    let pal_hdr = if off3 > 0 {
        off3.checked_add(mip3_len)?
    } else {
        off0 + mip0_len + (mip0_len / 4) + (mip0_len / 16) + mip3_len
    };

    let mut pal = [0u32; 256];
    if pal_hdr + 2 + 768 <= data.len() {
        let pal_off = pal_hdr + 2;
        for i in 0..256 {
            let r = data[pal_off + i * 3] as u32;
            let g = data[pal_off + i * 3 + 1] as u32;
            let b = data[pal_off + i * 3 + 2] as u32;
            pal[i] = (r << 16) | (g << 8) | b;
        }
    } else {
        for i in 0..256 {
            let v = i as u32;
            pal[i] = (v << 16) | (v << 8) | v;
        }
    }

    let alpha_test = name.starts_with('{');
    let mut pixels = vec![0u32; mip0_len];
    let src = &data[off0..off0 + mip0_len];
    if alpha_test {
        for i in 0..mip0_len {
            let idx = src[i];
            pixels[i] = if idx == 255 { TRANSPARENT_PX } else { pal[idx as usize] };
        }
    } else {
        for i in 0..mip0_len {
            pixels[i] = pal[src[i] as usize];
        }
    }

    Some((name, Texture3D { width: w, height: h, alpha_test, pixels }))
}

/// Generate a crisp 64×64 procedural industrial texture when a BSP texture is external/missing.
pub fn procedural_texture(name: &str) -> Texture3D {
    let w = 64usize;
    let h = 64usize;
    let mut pixels = vec![0u32; w * h];
    let mut hash = 5381usize;
    for b in name.bytes() {
        hash = hash.wrapping_mul(33).wrapping_add(b as usize);
    }
    let is_hazard = name.contains("HAZARD") || name.contains("STRIPE");
    let is_floor = name.contains("FLOOR") || name.contains("GRATE") || name.contains("CONCRETE");
    let is_light = name.contains("LIGHT") || name.contains("CORE") || name.contains("GLOW");

    for y in 0..h {
        for x in 0..w {
            let col = if is_light {
                let dx = (x as i32 - 32).abs();
                let dy = (y as i32 - 32).abs();
                if dx < 20 && dy < 20 { 0x00FF_D880 } else { 0x0048_505A }
            } else if is_hazard {
                let stripe = ((x + y) >> 3) & 1;
                if stripe == 0 { 0x00E0_A018 } else { 0x001E_2024 }
            } else if is_floor {
                let grid = (x & 31) == 0 || (y & 31) == 0;
                let grain = (((x * 13) ^ (y * 29)) & 15) as u32;
                let base = if grid { 56 } else { 78 + grain };
                (base << 16) | ((base + 4) << 8) | (base + 10)
            } else {
                let seam = (x & 31) == 0 || (y & 31) == 0;
                let rivet = ((x & 31) == 4 || (x & 31) == 27) && ((y & 31) == 4 || (y & 31) == 27);
                let grain = (((x * 17) ^ (y * 31) ^ hash) & 15) as u32;
                let (br, bg, bb) = match hash % 4 {
                    0 => (108, 114, 122), // Brushed steel
                    1 => (126, 108, 92),  // Warm concrete
                    2 => (88, 106, 118),  // Lab panel blue-gray
                    _ => (116, 112, 102), // Industrial tan
                };
                let (r, g, b) = if seam {
                    (br / 2, bg / 2, bb / 2)
                } else if rivet {
                    ((br + 45).min(255), (bg + 45).min(255), (bb + 45).min(255))
                } else {
                    (br + grain, bg + grain, bb + grain)
                };
                (r << 16) | (g << 8) | b
            };
            pixels[y * w + x] = col;
        }
    }
    Texture3D { width: w, height: h, alpha_test: false, pixels }
}
