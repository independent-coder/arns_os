//! Pure-Rust `#![no_std]` Doom IWAD / PWAD binary parser, PLAYPAL, COLORMAP, Flats & Textures.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone)]
pub struct LumpInfo {
    pub name: [u8; 8],
    pub offset: usize,
    pub size: usize,
}

impl LumpInfo {
    pub fn name_str(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(8);
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }
}

#[derive(Clone)]
pub struct Texture {
    pub width: usize,
    pub height: usize,
    /// Column-major palette indices (`col * height + row`).
    pub cols: Vec<u8>,
}

#[derive(Clone)]
pub struct Sprite {
    pub width: usize,
    pub height: usize,
    /// Column-major palette indices (`-1` = transparent, `0..=255` = palette index).
    pub cols: Vec<i16>,
}

pub struct Wad {
    pub data: Vec<u8>,
    pub lumps: Vec<LumpInfo>,
    pub palette: [u32; 256],
    pub colormap: Vec<[u8; 256]>,
    /// Precomputed 32 light-level RGB32 palettes (`32 KiB`) for branchless O(1) pixel shading.
    pub shaded_pal: [[u32; 256]; 32],
    pub textures: BTreeMap<String, Texture>,
    pub flats: BTreeMap<String, Vec<u8>>,
    pub sprites: BTreeMap<String, Sprite>,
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

pub fn name8_to_upper(raw: &[u8]) -> String {
    let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len().min(8));
    let mut s = String::with_capacity(len);
    for &b in &raw[..len] {
        s.push((b as char).to_ascii_uppercase());
    }
    s
}

/// Default Doom-inspired 256-color palette used when running without an external WAD.
pub fn default_palette() -> [u32; 256] {
    let mut pal = [0u32; 256];
    for i in 0..256usize {
        let (r, g, b) = if i < 16 {
            // Grays
            let v = (i * 17) as u8;
            (v, v, v)
        } else if i < 48 {
            // Warm stone / brown ramp
            let t = i - 16;
            ((40 + t * 6).min(235) as u8, (30 + t * 4).min(185) as u8, (22 + t * 3).min(140) as u8)
        } else if i < 80 {
            // Tech metal / slate blue-gray
            let t = i - 48;
            ((24 + t * 5).min(210) as u8, (30 + t * 5).min(220) as u8, (38 + t * 6).min(240) as u8)
        } else if i < 112 {
            // Crimson / hell red
            let t = i - 80;
            ((48 + t * 6).min(255) as u8, (12 + t * 2).min(90) as u8, (12 + t * 2).min(80) as u8)
        } else if i < 144 {
            // Toxic nukage green
            let t = i - 112;
            ((16 + t * 3).min(120) as u8, (48 + t * 6).min(255) as u8, (16 + t * 2).min(96) as u8)
        } else if i < 176 {
            // Amber / fire / gold
            let t = i - 144;
            ((64 + t * 6).min(255) as u8, (36 + t * 5).min(210) as u8, (8 + t * 2).min(80) as u8)
        } else {
            // General RGB cube
            let k = i - 176;
            (((k * 37) & 0xFF) as u8, ((k * 73) & 0xFF) as u8, ((k * 109) & 0xFF) as u8)
        };
        pal[i] = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
    }
    pal
}

pub fn default_colormap() -> Vec<[u8; 256]> {
    let mut maps = Vec::with_capacity(32);
    for lvl in 0..32usize {
        let mut row = [0u8; 256];
        for i in 0..256usize {
            row[i] = i as u8;
        }
        let _ = lvl;
        maps.push(row);
    }
    maps
}

impl Wad {
    pub fn empty() -> Self {
        let mut wad = Self {
            data: Vec::new(),
            lumps: Vec::new(),
            palette: default_palette(),
            colormap: default_colormap(),
            shaded_pal: [[0u32; 256]; 32],
            textures: BTreeMap::new(),
            flats: BTreeMap::new(),
            sprites: BTreeMap::new(),
        };
        wad.build_shaded_pal();
        wad
    }

    pub fn parse(data: Vec<u8>) -> Result<Self, &'static str> {
        if data.len() < 12 {
            return Err("WAD file too small");
        }
        let magic = &data[0..4];
        if magic != b"IWAD" && magic != b"PWAD" {
            return Err("Invalid WAD magic (expected IWAD or PWAD)");
        }
        let num_lumps = read_u32_le(&data, 4) as usize;
        let dir_offset = read_u32_le(&data, 8) as usize;
        let dir_bytes = num_lumps.checked_mul(16).ok_or("WAD directory overflow")?;
        if dir_offset.checked_add(dir_bytes).map(|e| e > data.len()).unwrap_or(true) {
            return Err("WAD directory out of bounds");
        }

        let mut lumps = Vec::with_capacity(num_lumps);
        for i in 0..num_lumps {
            let base = dir_offset + i * 16;
            let offset = read_u32_le(&data, base) as usize;
            let size = read_u32_le(&data, base + 4) as usize;
            let mut name = [0u8; 8];
            name.copy_from_slice(&data[base + 8..base + 16]);
            if size == 0 || offset.checked_add(size).map(|e| e <= data.len()).unwrap_or(false) {
                lumps.push(LumpInfo { name, offset, size });
            }
        }

        let mut wad = Self {
            data,
            lumps,
            palette: default_palette(),
            colormap: default_colormap(),
            shaded_pal: [[0u32; 256]; 32],
            textures: BTreeMap::new(),
            flats: BTreeMap::new(),
            sprites: BTreeMap::new(),
        };

        wad.load_playpal();
        wad.load_colormap();
        wad.build_shaded_pal();
        wad.load_flats();
        wad.load_textures();
        wad.load_sprites();
        Ok(wad)
    }

    pub fn find_lump_index(&self, name: &str) -> Option<usize> {
        self.lumps.iter().position(|l| l.name_str().eq_ignore_ascii_case(name))
    }

    pub fn lump_bytes(&self, idx: usize) -> Option<&[u8]> {
        let l = self.lumps.get(idx)?;
        self.data.get(l.offset..l.offset + l.size)
    }

    pub fn find_lump_bytes(&self, name: &str) -> Option<&[u8]> {
        let idx = self.find_lump_index(name)?;
        self.lump_bytes(idx)
    }

    /// Find the index of the first valid map marker (`E1M1`, `MAP01`, etc.).
    pub fn find_first_map(&self) -> Option<String> {
        for i in 0..self.lumps.len().saturating_sub(1) {
            let next = self.lumps[i + 1].name_str();
            if next.eq_ignore_ascii_case("THINGS") {
                return Some(name8_to_upper(&self.lumps[i].name));
            }
        }
        None
    }

    /// Find the next map marker in the WAD after `current` (e.g. `E1M1` -> `E1M2`).
    pub fn find_next_map(&self, current: &str) -> Option<String> {
        let mut seen_current = false;
        for i in 0..self.lumps.len().saturating_sub(1) {
            if self.lumps[i + 1].name_str().eq_ignore_ascii_case("THINGS") {
                let name = name8_to_upper(&self.lumps[i].name);
                if seen_current {
                    return Some(name);
                }
                if name.eq_ignore_ascii_case(current) {
                    seen_current = true;
                }
            }
        }
        None
    }

    /// Find a map sub-lump (`THINGS`, `LINEDEFS`, `SIDEDEFS`, `VERTEXES`, `SEGS`, `SSECTORS`, `NODES`, `SECTORS`)
    /// relative to the map marker lump.
    pub fn find_map_sublump(&self, map_name: &str, sub: &str) -> Option<&[u8]> {
        let start = self.find_lump_index(map_name)?;
        let end = (start + 12).min(self.lumps.len());
        for i in (start + 1)..end {
            if self.lumps[i].name_str().eq_ignore_ascii_case(sub) {
                return self.lump_bytes(i);
            }
        }
        None
    }

    fn load_playpal(&mut self) {
        if let Some(idx) = self.find_lump_index("PLAYPAL") {
            let l = &self.lumps[idx];
            if l.size >= 768 {
                let off = l.offset;
                for i in 0..256 {
                    let r = self.data[off + i * 3] as u32;
                    let g = self.data[off + i * 3 + 1] as u32;
                    let b = self.data[off + i * 3 + 2] as u32;
                    self.palette[i] = (r << 16) | (g << 8) | b;
                }
            }
        }
    }

    fn load_colormap(&mut self) {
        if let Some(idx) = self.find_lump_index("COLORMAP") {
            let l = &self.lumps[idx];
            let rows = (l.size / 256).min(34);
            if rows > 0 {
                let off = l.offset;
                self.colormap.clear();
                for r in 0..rows {
                    let mut row = [0u8; 256];
                    row.copy_from_slice(&self.data[off + r * 256..off + (r + 1) * 256]);
                    self.colormap.push(row);
                }
            }
        }
    }

    fn load_flats(&mut self) {
        let mut in_flats = false;
        let mut entries: Vec<(String, usize, usize)> = Vec::new();
        for l in &self.lumps {
            let n = l.name_str();
            if n.eq_ignore_ascii_case("F_START") || n.eq_ignore_ascii_case("FF_START") {
                in_flats = true;
                continue;
            }
            if n.eq_ignore_ascii_case("F_END") || n.eq_ignore_ascii_case("FF_END") {
                in_flats = false;
                continue;
            }
            if in_flats && l.size == 4096 {
                entries.push((name8_to_upper(&l.name), l.offset, l.size));
            }
        }
        for (name, off, sz) in entries {
            if let Some(sl) = self.data.get(off..off + sz) {
                self.flats.insert(name, sl.to_vec());
            }
        }
    }

    fn load_textures(&mut self) {
        let Some(pnames_bytes) = self.find_lump_bytes("PNAMES") else {
            return;
        };
        if pnames_bytes.len() < 4 {
            return;
        }
        let pcount = read_u32_le(pnames_bytes, 0) as usize;
        if 4 + pcount * 8 > pnames_bytes.len() {
            return;
        }
        let mut pnames: Vec<String> = Vec::with_capacity(pcount);
        for i in 0..pcount {
            let off = 4 + i * 8;
            pnames.push(name8_to_upper(&pnames_bytes[off..off + 8]));
        }

        for tex_lump in ["TEXTURE1", "TEXTURE2"] {
            let Some(tb) = self.find_lump_bytes(tex_lump).map(|s| s.to_vec()) else {
                continue;
            };
            if tb.len() < 4 {
                continue;
            }
            let num_tex = read_u32_le(&tb, 0) as usize;
            if 4 + num_tex * 4 > tb.len() {
                continue;
            }
            for i in 0..num_tex {
                let toff = read_u32_le(&tb, 4 + i * 4) as usize;
                if toff + 22 > tb.len() {
                    continue;
                }
                let tname = name8_to_upper(&tb[toff..toff + 8]);
                let width = read_u16_le(&tb, toff + 12) as usize;
                let height = read_u16_le(&tb, toff + 14) as usize;
                let patch_count = read_u16_le(&tb, toff + 20) as usize;
                if width == 0 || height == 0 || width > 1024 || height > 512 {
                    continue;
                }
                let mut cols = vec![0u8; width * height];
                for p in 0..patch_count {
                    let poff = toff + 22 + p * 10;
                    if poff + 10 > tb.len() {
                        break;
                    }
                    let origin_x = read_i16_le(&tb, poff) as i32;
                    let origin_y = read_i16_le(&tb, poff + 2) as i32;
                    let patch_idx = read_u16_le(&tb, poff + 4) as usize;
                    if let Some(pname) = pnames.get(patch_idx) {
                        if let Some(pbytes) = self.find_lump_bytes(pname) {
                            blit_patch_into_texture(pbytes, origin_x, origin_y, width, height, &mut cols);
                        }
                    }
                }
                self.textures.insert(tname, Texture { width, height, cols });
            }
        }
    }

    fn load_sprites(&mut self) {
        // Load animated sprites (monsters, items, props, weapons, projectiles) from S_START..S_END
        const MONSTERS: &[&str] = &["POSS", "SPOS", "TROO", "SARG", "HEAD", "BOSS"];
        const WEAPONS: &[&str] = &["PUNG", "PISG", "PISF", "SHTG", "SHTF", "CHGG", "CHGF"];
        const EFFECTS: &[&str] = &["BAL1", "BAL2", "BEXP", "BAR1"];
        const STATIC_ITEMS: &[&str] = &[
            "BON1", "BON2", "STIM", "MEDI", "ARM1", "ARM2", "SOUL",
            "SHOT", "MGUN", "LAUN", "PLAS", "CSAW", "CLIP", "AMMO", "SHEL", "SBOX",
            "BKEY", "RKEY", "YKEY", "COLU", "CAND", "CBRA", "TBLU", "TGRN", "TRED",
            "POL1", "POL2", "POL3", "POL4", "POL5", "POL6", "SMIT",
        ];
        let mut in_sprites = false;
        let mut entries: Vec<(String, usize, usize)> = Vec::new();
        for l in &self.lumps {
            let n = l.name_str();
            if n.eq_ignore_ascii_case("S_START") || n.eq_ignore_ascii_case("SS_START") {
                in_sprites = true;
                continue;
            }
            if n.eq_ignore_ascii_case("S_END") || n.eq_ignore_ascii_case("SS_END") {
                in_sprites = false;
                continue;
            }
            if in_sprites && l.size >= 8 {
                let up = name8_to_upper(&l.name);
                let is_monster = MONSTERS.iter().any(|p| up.starts_with(p)) && {
                    let b = up.as_bytes();
                    // Front rotations (..1) or non-rotated death frames (..0)
                    b.len() >= 6 && (b[5] == b'1' || b[5] == b'0')
                };
                let is_weapon = WEAPONS.iter().any(|p| up.starts_with(p));
                let is_fx = EFFECTS.iter().any(|p| up.starts_with(p));
                let is_item = STATIC_ITEMS.iter().any(|p| up.starts_with(p))
                    && (up.ends_with("A0") || up.ends_with("A1"));
                if is_monster || is_weapon || is_fx || is_item {
                    entries.push((up, l.offset, l.size));
                }
            }
        }
        for (name, off, sz) in entries {
            if let Some(patch) = self.data.get(off..off + sz) {
                if let Some(spr) = decode_sprite_patch(patch) {
                    self.sprites.insert(name, spr);
                }
            }
        }
    }

    pub fn sprite_for_thing(&self, kind: u16) -> Option<&Sprite> {
        self.sprite_for_thing_state(kind, 0, 0)
    }

    /// Look up the WAD sprite for a thing given its state (`0`=walk/idle, `1`=attack, `2`=pain, `3`=dead/corpse, `4`=exploding) and frame index.
    pub fn sprite_for_thing_state(&self, kind: u16, anim_state: u8, frame: u8) -> Option<&Sprite> {
        let monster_prefix: Option<&str> = match kind {
            3004 => Some("POSS"),
            9 => Some("SPOS"),
            3001 => Some("TROO"),
            3002 | 58 => Some("SARG"),
            3005 => Some("HEAD"),
            3003 => Some("BOSS"),
            _ => None,
        };
        if let Some(pfx) = monster_prefix {
            let suffix: &[&str] = match anim_state {
                1 => if frame & 1 == 0 { &["E1", "F1", "A1"] } else { &["F1", "E1", "A1"] },
                2 => &["G1", "E1", "A1"],
                3 => &["L0", "M0", "N0", "K0", "J0", "I0", "H0"],
                _ => match frame & 3 {
                    0 => &["A1", "B1"],
                    1 => &["B1", "A1"],
                    2 => &["C1", "A1"],
                    _ => &["D1", "B1", "A1"],
                },
            };
            let mut key = String::with_capacity(8);
            for &s in suffix {
                key.clear();
                key.push_str(pfx);
                key.push_str(s);
                if let Some(spr) = self.sprites.get(&key) {
                    return Some(spr);
                }
            }
            return None;
        }
        if kind == 2035 {
            let candidates: &[&str] = match anim_state {
                4 => match frame {
                    0 => &["BEXPA0", "BEXPB0", "BAR1A0"],
                    1 => &["BEXPC0", "BEXPB0", "BAR1A0"],
                    _ => &["BEXPD0", "BEXPE0", "BEXPC0"],
                },
                3 => &["BEXPE0", "BEXPD0"],
                _ => if frame & 1 == 0 { &["BAR1A0"] } else { &["BAR1B0", "BAR1A0"] },
            };
            for &c in candidates {
                if let Some(s) = self.sprites.get(c) {
                    return Some(s);
                }
            }
            return None;
        }
        let candidates: &[&str] = match kind {
            2014 => &["BON1A0"],
            2015 => &["BON2A0"],
            2011 => &["STIMA0"],
            2012 => &["MEDIA0"],
            2018 => &["ARM1A0"],
            2019 => &["ARM2A0"],
            2013 => &["SOULA0"],
            2001 => &["SHOTA0"],
            2002 => &["MGUNA0"],
            2003 => &["LAUNA0"],
            2004 => &["PLASA0"],
            2005 => &["CSAWA0"],
            2007 => &["CLIPA0"],
            2048 => &["AMMOA0"],
            2008 => &["SHELA0"],
            2049 => &["SBOXA0"],
            5 => &["BKEYA0"],
            13 => &["RKEYA0"],
            6 => &["YKEYA0"],
            2028 => &["COLUA0"],
            34 => &["CANDA0"],
            35 => &["CBRAA0"],
            44 => &["TBLUA0"],
            45 => &["TGRNA0"],
            46 => &["TREDA0"],
            10 | 12 | 15 | 18 | 19 | 20 | 21 | 22 | 23 | 24 => &["POL5A0", "POSSL0"],
            _ => &[],
        };
        for &c in candidates {
            if let Some(s) = self.sprites.get(c) {
                return Some(s);
            }
        }
        None
    }

    fn build_shaded_pal(&mut self) {
        let max_row = self.colormap.len().saturating_sub(1);
        for lvl in 0..32usize {
            let row_idx = lvl.min(max_row);
            for i in 0..256usize {
                let mapped = self.colormap[row_idx][i];
                let base = self.palette[mapped as usize];
                self.shaded_pal[lvl][i] = if self.data.is_empty() {
                    let factor = (256 - (lvl * 7).min(210)) as u32;
                    let r = (((base >> 16) & 0xFF) * factor) >> 8;
                    let g = (((base >> 8) & 0xFF) * factor) >> 8;
                    let b = ((base & 0xFF) * factor) >> 8;
                    (r << 16) | (g << 8) | b
                } else {
                    base
                };
            }
        }
    }

    #[inline(always)]
    pub fn shade_row(&self, light_level: u8, dist: f32) -> &[u32; 256] {
        let base_dark = (255u16.saturating_sub(light_level as u16) >> 3) as i32;
        let dist_dark = (dist * 0.012) as i32;
        let idx = (base_dark + dist_dark).clamp(0, 31) as usize;
        &self.shaded_pal[idx]
    }

    #[inline(always)]
    pub fn shade_color(&self, pal_idx: u8, light_level: u8, dist: f32) -> u32 {
        self.shade_row(light_level, dist)[pal_idx as usize]
    }
}

fn decode_sprite_patch(patch: &[u8]) -> Option<Sprite> {
    if patch.len() < 8 {
        return None;
    }
    let pw = read_u16_le(patch, 0) as usize;
    let ph = read_u16_le(patch, 2) as usize;
    if pw == 0 || ph == 0 || pw > 512 || ph > 512 || 8 + pw * 4 > patch.len() {
        return None;
    }
    let mut cols = vec![-1i16; pw * ph];
    for cx in 0..pw {
        let col_base = cx * ph;
        let mut off = read_u32_le(patch, 8 + cx * 4) as usize;
        while off < patch.len() {
            let top_delta = patch[off];
            if top_delta == 0xFF || off + 4 > patch.len() {
                break;
            }
            let count = patch[off + 1] as usize;
            let data_start = off + 3;
            if data_start + count >= patch.len() {
                break;
            }
            for row in 0..count {
                let ty = top_delta as usize + row;
                if ty < ph {
                    cols[col_base + ty] = patch[data_start + row] as i16;
                }
            }
            off = data_start + count + 1;
        }
    }
    Some(Sprite { width: pw, height: ph, cols })
}

fn blit_patch_into_texture(
    patch: &[u8],
    origin_x: i32,
    origin_y: i32,
    tex_w: usize,
    tex_h: usize,
    cols: &mut [u8],
) {
    if patch.len() < 8 {
        return;
    }
    let pw = read_u16_le(patch, 0) as usize;
    if 8 + pw * 4 > patch.len() {
        return;
    }
    for cx in 0..pw {
        let tx = origin_x + cx as i32;
        if tx < 0 || tx >= tex_w as i32 {
            continue;
        }
        let col_base = (tx as usize) * tex_h;
        let mut off = read_u32_le(patch, 8 + cx * 4) as usize;
        while off < patch.len() {
            let top_delta = patch[off];
            if top_delta == 0xFF {
                break;
            }
            if off + 4 > patch.len() {
                break;
            }
            let count = patch[off + 1] as usize;
            let data_start = off + 3;
            if data_start + count >= patch.len() {
                break;
            }
            for row in 0..count {
                let ty = origin_y + top_delta as i32 + row as i32;
                if ty >= 0 && ty < tex_h as i32 {
                    cols[col_base + ty as usize] = patch[data_start + row];
                }
            }
            off = data_start + count + 1;
        }
    }
}
