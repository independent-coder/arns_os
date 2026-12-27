//! Game Boy / Game Boy Color (DMG/CGB) PPU
//! (160x144, 16 KiB dual-bank VRAM, CGB 15-bit Color Palettes, Tile Attributes, Window, 40 OAM Sprites).

use alloc::vec;
use alloc::vec::Vec;

pub const SCREEN_W: usize = 160;
pub const SCREEN_H: usize = 144;

pub type Palette = [(u8, u8, u8); 4];

pub const PALETTES: [(&str, Palette); 5] = [
    (
        "DMG Classic",
        [(224, 248, 208), (136, 192, 112), (52, 104, 86), (8, 24, 32)],
    ),
    (
        "Pocket Crisp",
        [(242, 244, 236), (176, 182, 168), (96, 102, 92), (22, 26, 22)],
    ),
    (
        "SGB Warm",
        [(252, 240, 212), (224, 152, 92), (140, 66, 54), (32, 18, 28)],
    ),
    (
        "Tokyo Night",
        [(218, 228, 255), (122, 162, 247), (56, 74, 128), (16, 18, 28)],
    ),
    (
        "Amber CRT",
        [(255, 228, 148), (218, 148, 42), (124, 68, 16), (26, 14, 6)],
    ),
];

#[derive(Clone)]
pub struct Ppu {
    /// 16 KiB VRAM: Bank 0 (`0x0000..0x2000`) + CGB Bank 1 (`0x2000..0x4000`).
    pub vram: Vec<u8>,
    pub oam: [u8; 0xA0],
    pub cgb_mode: bool,
    pub vram_bank: u8,
    pub lcdc: u8,
    pub stat: u8,
    pub scy: u8,
    pub scx: u8,
    pub ly: u8,
    pub lyc: u8,
    pub bgp: u8,
    pub obp0: u8,
    pub obp1: u8,
    pub wy: u8,
    pub wx: u8,
    // CGB color palettes (8 palettes x 4 colors x 2 bytes RGB555)
    pub bg_cram: [u8; 64],
    pub obj_cram: [u8; 64],
    pub bcps: u8,
    pub ocps: u8,
    pub opri: u8, // 0 = OAM index priority (CGB), 1 = X-coord priority (DMG)
    /// DMG 2-bit color index framebuffer (0..3).
    pub fb: Vec<u8>,
    /// CGB 24-bit RGB framebuffer (`0x00RRGGBB`).
    pub fb_rgb: Vec<u32>,
    pub frame_ready: bool,
    pub entered_hblank: bool,
    dot: u32,
    window_line: u8,
    prev_stat_line: bool,
}

impl Ppu {
    pub fn new(cgb_mode: bool) -> Self {
        Self {
            vram: vec![0u8; 0x4000],
            oam: [0; 0xA0],
            cgb_mode,
            vram_bank: 0,
            lcdc: 0x91,
            stat: 0x85,
            scy: 0,
            scx: 0,
            ly: 0,
            lyc: 0,
            bgp: 0xFC,
            obp0: 0xFF,
            obp1: 0xFF,
            wy: 0,
            wx: 0,
            bg_cram: [0xFF; 64],
            obj_cram: [0x00; 64],
            bcps: 0,
            ocps: 0,
            opri: if cgb_mode { 0 } else { 1 },
            fb: vec![0u8; SCREEN_W * SCREEN_H],
            fb_rgb: vec![0x00FFFFFFu32; SCREEN_W * SCREEN_H],
            frame_ready: false,
            entered_hblank: false,
            dot: 0,
            window_line: 0,
            prev_stat_line: false,
        }
    }

    #[inline]
    pub fn mode(&self) -> u8 {
        self.stat & 0x03
    }

    #[inline]
    pub fn read_vram(&self, addr: u16) -> u8 {
        let bank = if self.cgb_mode { (self.vram_bank & 1) as usize } else { 0 };
        self.vram[bank * 0x2000 + (addr - 0x8000) as usize]
    }

    #[inline]
    pub fn write_vram(&mut self, addr: u16, val: u8) {
        let bank = if self.cgb_mode { (self.vram_bank & 1) as usize } else { 0 };
        self.vram[bank * 0x2000 + (addr - 0x8000) as usize] = val;
    }

    #[inline]
    pub fn read_bcpd(&self) -> u8 {
        self.bg_cram[(self.bcps & 0x3F) as usize]
    }

    #[inline]
    pub fn write_bcpd(&mut self, val: u8) {
        let idx = (self.bcps & 0x3F) as usize;
        self.bg_cram[idx] = val;
        if (self.bcps & 0x80) != 0 {
            self.bcps = 0x80 | ((self.bcps.wrapping_add(1)) & 0x3F);
        }
    }

    #[inline]
    pub fn read_ocpd(&self) -> u8 {
        self.obj_cram[(self.ocps & 0x3F) as usize]
    }

    #[inline]
    pub fn write_ocpd(&mut self, val: u8) {
        let idx = (self.ocps & 0x3F) as usize;
        self.obj_cram[idx] = val;
        if (self.ocps & 0x80) != 0 {
            self.ocps = 0x80 | ((self.ocps.wrapping_add(1)) & 0x3F);
        }
    }

    #[inline]
    fn rgb555_to_u32(lo: u8, hi: u8) -> u32 {
        let c = (lo as u16) | ((hi as u16) << 8);
        let r5 = (c & 0x1F) as u32;
        let g5 = ((c >> 5) & 0x1F) as u32;
        let b5 = ((c >> 10) & 0x1F) as u32;
        let r = (r5 << 3) | (r5 >> 2);
        let g = (g5 << 3) | (g5 >> 2);
        let b = (b5 << 3) | (b5 >> 2);
        (r << 16) | (g << 8) | b
    }

    #[inline]
    fn cgb_bg_color(&self, pal: usize, cid: usize) -> u32 {
        let off = pal * 8 + cid * 2;
        Self::rgb555_to_u32(self.bg_cram[off], self.bg_cram[off + 1])
    }

    #[inline]
    fn cgb_obj_color(&self, pal: usize, cid: usize) -> u32 {
        let off = pal * 8 + cid * 2;
        Self::rgb555_to_u32(self.obj_cram[off], self.obj_cram[off + 1])
    }

    /// Advance PPU by `cycles` base (4.19 MHz) T-cycles.
    /// Returns bitmask of requested interrupts (bit 0=VBlank, bit 1=STAT).
    pub fn step(&mut self, cycles: u32) -> u8 {
        self.entered_hblank = false;

        if (self.lcdc & 0x80) == 0 {
            self.dot = 0;
            self.ly = 0;
            self.window_line = 0;
            self.stat &= !0x03;
            self.prev_stat_line = false;
            return 0;
        }

        let mut irq = 0u8;
        self.dot += cycles;

        while self.dot >= 456 {
            self.dot -= 456;
            self.ly = (self.ly + 1) % 154;
            if self.ly == 0 {
                self.window_line = 0;
            }
            if self.ly == 144 {
                irq |= 0x01; // VBlank IRQ
                self.frame_ready = true;
            }
        }

        let prev_mode = self.stat & 0x03;
        let new_mode = if self.ly >= 144 {
            1 // VBlank
        } else if self.dot < 80 {
            2 // OAM Search
        } else if self.dot < 252 {
            3 // Drawing
        } else {
            0 // HBlank
        };

        // Render scanline once when entering HBlank (mode 3 -> mode 0)
        if prev_mode != 0 && new_mode == 0 && self.ly < 144 {
            self.entered_hblank = true;
            if self.cgb_mode {
                self.render_scanline_cgb();
            } else {
                self.render_scanline_dmg();
            }
        }

        self.stat = (self.stat & 0xF8) | new_mode;
        if self.ly == self.lyc {
            self.stat |= 0x04;
        } else {
            self.stat &= !0x04;
        }

        let stat_line = ((self.stat & 0x40) != 0 && (self.stat & 0x04) != 0)
            || ((self.stat & 0x20) != 0 && new_mode == 2)
            || ((self.stat & 0x10) != 0 && new_mode == 1)
            || ((self.stat & 0x08) != 0 && new_mode == 0);

        if stat_line && !self.prev_stat_line {
            irq |= 0x02; // STAT IRQ (rising edge)
        }
        self.prev_stat_line = stat_line;
        irq
    }

    #[inline]
    fn map_palette(pal: u8, color_id: u8) -> u8 {
        (pal >> (color_id * 2)) & 0x03
    }

    fn render_scanline_dmg(&mut self) {
        let ly = self.ly as usize;
        if ly >= SCREEN_H {
            return;
        }
        let row_off = ly * SCREEN_W;
        let mut bg_color_ids = [0u8; SCREEN_W];

        let bg_en = (self.lcdc & 0x01) != 0;
        let obj_en = (self.lcdc & 0x02) != 0;
        let obj_16 = (self.lcdc & 0x04) != 0;
        let bg_map_base: usize = if (self.lcdc & 0x08) != 0 { 0x1C00 } else { 0x1800 };
        let unsigned_tiles = (self.lcdc & 0x10) != 0;
        let win_en = (self.lcdc & 0x20) != 0 && self.ly >= self.wy && self.wx <= 166;
        let win_map_base: usize = if (self.lcdc & 0x40) != 0 { 0x1C00 } else { 0x1800 };

        let mut drew_window = false;
        let wx_screen = (self.wx as i32) - 7;

        for x in 0..SCREEN_W {
            if !bg_en {
                self.fb[row_off + x] = 0;
                continue;
            }
            let use_win = win_en && (x as i32) >= wx_screen;
            let (map_base, px, py) = if use_win {
                drew_window = true;
                (
                    win_map_base,
                    ((x as i32) - wx_screen) as usize,
                    self.window_line as usize,
                )
            } else {
                (
                    bg_map_base,
                    (x + self.scx as usize) & 0xFF,
                    (ly + self.scy as usize) & 0xFF,
                )
            };

            let tile_col = px >> 3;
            let tile_row = py >> 3;
            let tile_idx = self.vram[map_base + tile_row * 32 + tile_col];
            let tile_addr = if unsigned_tiles {
                (tile_idx as usize) * 16
            } else {
                (0x1000isize + ((tile_idx as i8) as isize) * 16) as usize
            };
            let line_in_tile = (py & 7) * 2;
            let lo = self.vram[tile_addr + line_in_tile];
            let hi = self.vram[tile_addr + line_in_tile + 1];
            let bit = 7 - (px & 7);
            let cid = (((hi >> bit) & 1) << 1) | ((lo >> bit) & 1);
            bg_color_ids[x] = cid;
            self.fb[row_off + x] = Self::map_palette(self.bgp, cid);
        }

        if drew_window {
            self.window_line = self.window_line.wrapping_add(1);
        }

        // Sprites (OAM): up to 10 per scanline, sorted by X priority (lower X wins; tie -> lower OAM index)
        if obj_en {
            let sprite_h = if obj_16 { 16i32 } else { 8i32 };
            let mut sprites: [(i32, usize); 10] = [(0, 0); 10];
            let mut count = 0usize;
            for i in 0..40usize {
                let sy = (self.oam[i * 4] as i32) - 16;
                let sx = (self.oam[i * 4 + 1] as i32) - 8;
                if (ly as i32) >= sy && (ly as i32) < sy + sprite_h {
                    sprites[count] = (sx, i);
                    count += 1;
                    if count == 10 {
                        break;
                    }
                }
            }

            for i in 1..count {
                let mut j = i;
                while j > 0 && sprites[j - 1].0 > sprites[j].0 {
                    sprites.swap(j - 1, j);
                    j -= 1;
                }
            }

            for k in (0..count).rev() {
                let (sx, i) = sprites[k];
                let sy = (self.oam[i * 4] as i32) - 16;
                let mut tile = self.oam[i * 4 + 2];
                let attrs = self.oam[i * 4 + 3];
                let bg_prio = (attrs & 0x80) != 0;
                let y_flip = (attrs & 0x40) != 0;
                let x_flip = (attrs & 0x20) != 0;
                let pal = if (attrs & 0x10) != 0 { self.obp1 } else { self.obp0 };

                if obj_16 {
                    tile &= 0xFE;
                }
                let mut row = (ly as i32) - sy;
                if y_flip {
                    row = sprite_h - 1 - row;
                }
                let tile_addr = (tile as usize) * 16 + (row as usize) * 2;
                let lo = self.vram[tile_addr];
                let hi = self.vram[tile_addr + 1];

                for px in 0..8i32 {
                    let screen_x = sx + px;
                    if screen_x < 0 || screen_x >= SCREEN_W as i32 {
                        continue;
                    }
                    let bit = if x_flip { px as usize } else { (7 - px) as usize };
                    let cid = (((hi >> bit) & 1) << 1) | ((lo >> bit) & 1);
                    if cid == 0 {
                        continue; // Transparent
                    }
                    let ux = screen_x as usize;
                    if bg_prio && bg_color_ids[ux] != 0 {
                        continue;
                    }
                    self.fb[row_off + ux] = Self::map_palette(pal, cid);
                }
            }
        }
    }

    fn render_scanline_cgb(&mut self) {
        let ly = self.ly as usize;
        if ly >= SCREEN_H {
            return;
        }
        let row_off = ly * SCREEN_W;
        let mut bg_color_ids = [0u8; SCREEN_W];
        let mut bg_prio_flags = [false; SCREEN_W];

        let master_prio = (self.lcdc & 0x01) != 0;
        let obj_en = (self.lcdc & 0x02) != 0;
        let obj_16 = (self.lcdc & 0x04) != 0;
        let bg_map_base: usize = if (self.lcdc & 0x08) != 0 { 0x1C00 } else { 0x1800 };
        let unsigned_tiles = (self.lcdc & 0x10) != 0;
        let win_en = (self.lcdc & 0x20) != 0 && self.ly >= self.wy && self.wx <= 166;
        let win_map_base: usize = if (self.lcdc & 0x40) != 0 { 0x1C00 } else { 0x1800 };

        let mut drew_window = false;
        let wx_screen = (self.wx as i32) - 7;

        // In CGB mode, BG and Window are always rendered; LCDC bit 0 only controls BG-vs-OBJ priority.
        for x in 0..SCREEN_W {
            let use_win = win_en && (x as i32) >= wx_screen;
            let (map_base, px, py) = if use_win {
                drew_window = true;
                (
                    win_map_base,
                    ((x as i32) - wx_screen) as usize,
                    self.window_line as usize,
                )
            } else {
                (
                    bg_map_base,
                    (x + self.scx as usize) & 0xFF,
                    (ly + self.scy as usize) & 0xFF,
                )
            };

            let tile_col = px >> 3;
            let tile_row = py >> 3;
            let map_off = map_base + tile_row * 32 + tile_col;
            let tile_idx = self.vram[map_off];
            let tile_attr = self.vram[0x2000 + map_off];

            let bg_pal = (tile_attr & 0x07) as usize;
            let tile_bank = if (tile_attr & 0x08) != 0 { 0x2000usize } else { 0 };
            let x_flip = (tile_attr & 0x20) != 0;
            let y_flip = (tile_attr & 0x40) != 0;
            let bg_oam_prio = (tile_attr & 0x80) != 0;

            let tile_addr = if unsigned_tiles {
                (tile_idx as usize) * 16
            } else {
                (0x1000isize + ((tile_idx as i8) as isize) * 16) as usize
            };
            let tile_y = if y_flip { 7 - (py & 7) } else { py & 7 };
            let line_in_tile = tile_y * 2;
            let lo = self.vram[tile_bank + tile_addr + line_in_tile];
            let hi = self.vram[tile_bank + tile_addr + line_in_tile + 1];
            let bit = if x_flip { px & 7 } else { 7 - (px & 7) };
            let cid = (((hi >> bit) & 1) << 1) | ((lo >> bit) & 1);

            bg_color_ids[x] = cid;
            bg_prio_flags[x] = bg_oam_prio;
            self.fb_rgb[row_off + x] = self.cgb_bg_color(bg_pal, cid as usize);
        }

        if drew_window {
            self.window_line = self.window_line.wrapping_add(1);
        }

        // Sprites (OAM): up to 10 per scanline
        if obj_en {
            let sprite_h = if obj_16 { 16i32 } else { 8i32 };
            let mut sprites: [(i32, usize); 10] = [(0, 0); 10];
            let mut count = 0usize;
            for i in 0..40usize {
                let sy = (self.oam[i * 4] as i32) - 16;
                let sx = (self.oam[i * 4 + 1] as i32) - 8;
                if (ly as i32) >= sy && (ly as i32) < sy + sprite_h {
                    sprites[count] = (sx, i);
                    count += 1;
                    if count == 10 {
                        break;
                    }
                }
            }

            // CGB default (OPRI bit 0 == 0): lower OAM index always wins (already in OAM order).
            // DMG compat (OPRI bit 0 == 1): sort by X ascending.
            if (self.opri & 0x01) != 0 {
                for i in 1..count {
                    let mut j = i;
                    while j > 0 && sprites[j - 1].0 > sprites[j].0 {
                        sprites.swap(j - 1, j);
                        j -= 1;
                    }
                }
            }

            for k in (0..count).rev() {
                let (sx, i) = sprites[k];
                let sy = (self.oam[i * 4] as i32) - 16;
                let mut tile = self.oam[i * 4 + 2];
                let attrs = self.oam[i * 4 + 3];
                let oam_bg_prio = (attrs & 0x80) != 0;
                let y_flip = (attrs & 0x40) != 0;
                let x_flip = (attrs & 0x20) != 0;
                let tile_bank = if (attrs & 0x08) != 0 { 0x2000usize } else { 0 };
                let obj_pal = (attrs & 0x07) as usize;

                if obj_16 {
                    tile &= 0xFE;
                }
                let mut row = (ly as i32) - sy;
                if y_flip {
                    row = sprite_h - 1 - row;
                }
                let tile_addr = tile_bank + (tile as usize) * 16 + (row as usize) * 2;
                let lo = self.vram[tile_addr];
                let hi = self.vram[tile_addr + 1];

                for px in 0..8i32 {
                    let screen_x = sx + px;
                    if screen_x < 0 || screen_x >= SCREEN_W as i32 {
                        continue;
                    }
                    let bit = if x_flip { px as usize } else { (7 - px) as usize };
                    let cid = (((hi >> bit) & 1) << 1) | ((lo >> bit) & 1);
                    if cid == 0 {
                        continue; // Transparent
                    }
                    let ux = screen_x as usize;
                    if master_prio && bg_color_ids[ux] != 0 && (bg_prio_flags[ux] || oam_bg_prio) {
                        continue;
                    }
                    self.fb_rgb[row_off + ux] = self.cgb_obj_color(obj_pal, cid as usize);
                }
            }
        }
    }
}
