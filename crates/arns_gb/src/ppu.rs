//! Game Boy DMG PPU (160x144, Background, Window, 40 OAM Sprites, STAT/VBlank IRQs).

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
    pub vram: [u8; 0x2000],
    pub oam: [u8; 0xA0],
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
    pub fb: [u8; SCREEN_W * SCREEN_H],
    pub frame_ready: bool,
    dot: u32,
    window_line: u8,
    prev_stat_line: bool,
}

impl Ppu {
    pub fn new() -> Self {
        Self {
            vram: [0; 0x2000],
            oam: [0; 0xA0],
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
            fb: [0; SCREEN_W * SCREEN_H],
            frame_ready: false,
            dot: 0,
            window_line: 0,
            prev_stat_line: false,
        }
    }

    #[inline]
    pub fn mode(&self) -> u8 {
        self.stat & 0x03
    }

    /// Advance PPU by `cycles` T-cycles. Returns bitmask of requested interrupts (bit 0=VBlank, bit 1=STAT).
    pub fn step(&mut self, cycles: u32) -> u8 {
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
            self.render_scanline();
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

    fn render_scanline(&mut self) {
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

            // Stable insertion sort by X ascending (then draw back-to-front so lower X overwrites!)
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
}
