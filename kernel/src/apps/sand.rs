use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::mouse;

const HUD_H: usize = 24;
const CELL_SIZE: usize = 4;

const EMPTY: u8 = 0;
const SAND: u8 = 1;
const WATER: u8 = 2;
const STONE: u8 = 3;
const WOOD: u8 = 4;
const FIRE: u8 = 5;
const STEAM: u8 = 6;

static ACTIVE: AtomicBool = AtomicBool::new(false);

const PALETTE: [(u8, u8, u8); 28] = [
    (8, 10, 18),    // 0: empty bg
    (224, 184, 80), // 1..4: sand
    (240, 200, 96),
    (208, 168, 72),
    (248, 216, 112),
    (40, 104, 224), // 5..8: water
    (56, 128, 248),
    (32, 88, 200),
    (72, 152, 252),
    (104, 104, 112), // 9..12: stone
    (128, 128, 136),
    (88, 88, 96),
    (144, 144, 152),
    (128, 72, 32), // 13..16: wood
    (152, 88, 40),
    (112, 60, 24),
    (168, 104, 48),
    (252, 56, 16), // 17..20: fire
    (252, 128, 24),
    (252, 200, 40),
    (252, 240, 96),
    (168, 176, 192), // 21..24: steam
    (192, 200, 216),
    (216, 224, 240),
    (152, 160, 176),
    (255, 255, 255), // 25: white
    (255, 255, 72),  // 26: accent
    (20, 28, 46),    // 27: hud bg
];

struct SandState {
    gw: usize,
    gh: usize,
    grid: Vec<u8>,
    color: Vec<u8>,
    selected: u8,
    brush: i32,
    rng: u64,
    frame: u32,
}

impl SandState {
    fn next_rand(&mut self) -> u64 {
        let mut x = self.rng;
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    fn clear(&mut self) {
        self.grid.fill(EMPTY);
        self.color.fill(0);
    }

    fn color_for(&mut self, elem: u8) -> u8 {
        let v = (self.next_rand() & 3) as u8;
        match elem {
            SAND => 1 + v,
            WATER => 5 + v,
            STONE => 9 + v,
            WOOD => 13 + v,
            FIRE => 17 + v,
            STEAM => 21 + v,
            _ => 0,
        }
    }

    fn paint(&mut self, gx: i32, gy: i32, elem: u8) {
        let r = self.brush;
        let r2 = r * r;
        let gw = self.gw as i32;
        let gh = self.gh as i32;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy > r2 {
                    continue;
                }
                let x = gx + dx;
                let y = gy + dy;
                if x < 0 || y < 0 || x >= gw || y >= gh {
                    continue;
                }
                if elem != EMPTY && elem != STONE && elem != WOOD && r > 1 {
                    if (self.next_rand() & 3) == 0 {
                        continue;
                    }
                }
                let idx = (y as usize) * self.gw + (x as usize);
                let col = self.color_for(elem);
                self.grid[idx] = elem;
                self.color[idx] = col;
            }
        }
    }

    fn step(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        let flip = (self.frame & 1) == 0;
        let gw = self.gw;
        let gh = self.gh;
        if gw == 0 || gh == 0 {
            return;
        }

        let mut g = core::mem::take(&mut self.grid);
        let mut c = core::mem::take(&mut self.color);

        // Falling elements (Sand, Water)
        for y in (0..gh).rev() {
            for xi in 0..gw {
                let x = if flip { xi } else { gw - 1 - xi };
                let idx = y * gw + x;
                let elem = g[idx];

                if elem == SAND {
                    if y + 1 < gh {
                        let below = (y + 1) * gw + x;
                        if g[below] == EMPTY || g[below] == WATER {
                            g.swap(idx, below);
                            c.swap(idx, below);
                            continue;
                        }
                        let dir_left = (self.next_rand() & 1) == 0;
                        let (d1, d2) = if dir_left { (-1i32, 1i32) } else { (1i32, -1i32) };
                        for d in [d1, d2] {
                            let nx = x as i32 + d;
                            if nx >= 0 && nx < gw as i32 {
                                let diag = (y + 1) * gw + nx as usize;
                                if g[diag] == EMPTY || g[diag] == WATER {
                                    g.swap(idx, diag);
                                    c.swap(idx, diag);
                                    break;
                                }
                            }
                        }
                    }
                } else if elem == WATER {
                    if y + 1 < gh {
                        let below = (y + 1) * gw + x;
                        if g[below] == EMPTY {
                            g.swap(idx, below);
                            c.swap(idx, below);
                            continue;
                        }
                        let dir_left = (self.next_rand() & 1) == 0;
                        let (d1, d2) = if dir_left { (-1i32, 1i32) } else { (1i32, -1i32) };
                        let mut moved = false;
                        for d in [d1, d2] {
                            let nx = x as i32 + d;
                            if nx >= 0 && nx < gw as i32 {
                                let diag = (y + 1) * gw + nx as usize;
                                if g[diag] == EMPTY {
                                    g.swap(idx, diag);
                                    c.swap(idx, diag);
                                    moved = true;
                                    break;
                                }
                            }
                        }
                        if moved {
                            continue;
                        }
                    }
                    let dir = if (self.next_rand() & 1) == 0 { -1i32 } else { 1i32 };
                    for d in [dir, -dir] {
                        let nx = x as i32 + d;
                        if nx >= 0 && nx < gw as i32 {
                            let side = y * gw + nx as usize;
                            if g[side] == EMPTY {
                                g.swap(idx, side);
                                c.swap(idx, side);
                                break;
                            }
                        }
                    }
                }
            }
        }

        // Rising elements (Fire, Steam)
        for y in 0..gh {
            for xi in 0..gw {
                let x = if flip { xi } else { gw - 1 - xi };
                let idx = y * gw + x;
                let elem = g[idx];

                if elem == FIRE {
                    c[idx] = 17 + (self.next_rand() & 3) as u8;
                    for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx >= 0 && nx < gw as i32 && ny >= 0 && ny < gh as i32 {
                            let nidx = (ny as usize) * gw + (nx as usize);
                            if g[nidx] == WOOD && (self.next_rand() & 15) == 0 {
                                g[nidx] = FIRE;
                                c[nidx] = 17;
                            } else if g[nidx] == WATER {
                                g[nidx] = STEAM;
                                c[nidx] = 21;
                                g[idx] = EMPTY;
                                c[idx] = 0;
                            }
                        }
                    }
                    if g[idx] != FIRE {
                        continue;
                    }
                    if (self.next_rand() & 7) == 0 {
                        g[idx] = EMPTY;
                        c[idx] = 0;
                        continue;
                    }
                    if y > 0 {
                        let dx = (self.next_rand() % 3) as i32 - 1;
                        let nx = (x as i32 + dx).clamp(0, gw as i32 - 1) as usize;
                        let above = (y - 1) * gw + nx;
                        if g[above] == EMPTY {
                            g.swap(idx, above);
                            c.swap(idx, above);
                        }
                    }
                } else if elem == STEAM {
                    if (self.next_rand() & 63) == 0 {
                        g[idx] = EMPTY;
                        c[idx] = 0;
                        continue;
                    }
                    if y > 0 {
                        let dx = (self.next_rand() % 3) as i32 - 1;
                        let nx = (x as i32 + dx).clamp(0, gw as i32 - 1) as usize;
                        let above = (y - 1) * gw + nx;
                        if g[above] == EMPTY {
                            g.swap(idx, above);
                            c.swap(idx, above);
                        }
                    }
                }
            }
        }

        self.grid = g;
        self.color = c;
    }

    fn render(&self, f: &mut Framebuffer, fb_w: usize, mx: i32, my: i32) {
        // HD HUD bar
        f.fill_rect(0, 0, fb_w, HUD_H, 20, 28, 46);
        f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);

        let labels: [(u8, &str, (u8, u8, u8)); 6] = [
            (SAND, "1:SAND", PALETTE[1]),
            (WATER, "2:WATER", PALETTE[6]),
            (STONE, "3:STONE", PALETTE[10]),
            (WOOD, "4:WOOD", PALETTE[14]),
            (FIRE, "5:FIRE", PALETTE[18]),
            (STEAM, "6:STEAM", PALETTE[22]),
        ];

        let mut x = 8usize;
        for (id, label, col) in labels {
            let (r, g, b) = if self.selected == id { (255, 255, 90) } else { col };
            if self.selected == id {
                f.fill_rect(x - 4, 3, label.len() * 8 + 8, 17, 36, 56, 88);
            }
            f.draw_str_8x8(x, 8, label, r, g, b, 1);
            x += 78;
        }
        let info = format!("Brush:{} (+/-) | C:Clear | Esc:Quit", self.brush);
        f.draw_str_8x8(x + 8, 8, &info, 190, 210, 230, 1);

        // Render cells directly into u32 backbuffer by rows
        let mut pal32 = [0u32; 28];
        for i in 0..28 {
            let (r, g, b) = PALETTE[i];
            pal32[i] = f.pack_rgb(r, g, b);
        }
        let stride = f.stride();
        let fb_h = f.height();
        let row_px = (self.gw * CELL_SIZE).min(fb_w);
        if let Some(buf) = f.backbuffer_u32_mut() {
            for gy in 0..self.gh {
                let py = HUD_H + gy * CELL_SIZE;
                if py >= fb_h {
                    break;
                }
                let grow = gy * self.gw;
                let base = py * stride;
                let mut dx = 0usize;
                for gx in 0..self.gw {
                    let cidx = (self.color[grow + gx] as usize).min(27);
                    let px = pal32[cidx];
                    let end = (dx + CELL_SIZE).min(row_px);
                    buf[base + dx..base + end].fill(px);
                    dx += CELL_SIZE;
                }
                for dy in 1..CELL_SIZE {
                    if py + dy >= fb_h {
                        break;
                    }
                    let dst = (py + dy) * stride;
                    buf.copy_within(base..base + row_px, dst);
                }
            }
        } else {
            for gy in 0..self.gh {
                let py = HUD_H + gy * CELL_SIZE;
                let grow = gy * self.gw;
                for gx in 0..self.gw {
                    let (r, g, b) = PALETTE[self.color[grow + gx] as usize];
                    f.fill_rect(gx * CELL_SIZE, py, CELL_SIZE, CELL_SIZE, r, g, b);
                }
            }
        }

        // Crosshair cursor
        let cx = mx.max(0) as usize;
        let cy = my.max(0) as usize;
        for d in 0..=8usize {
            if cx + d >= 4 {
                f.put_pixel(cx + d - 4, cy, 255, 255, 255);
            }
            if cy + d >= 4 {
                f.put_pixel(cx, cy + d - 4, 255, 255, 255);
            }
        }

        fb::tick_and_draw_fps(f);
    }
}

static STATE: Mutex<SandState> = Mutex::new(SandState {
    gw: 0,
    gh: 0,
    grid: Vec::new(),
    color: Vec::new(),
    selected: SAND,
    brush: 3,
    rng: 1,
    frame: 0,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let (fb_w, fb_h) = fb::dimensions();
    let gw = (fb_w / CELL_SIZE).max(1);
    let gh = (fb_h.saturating_sub(HUD_H) / CELL_SIZE).max(1);
    let len = gw * gh;
    {
        let mut s = STATE.lock();
        s.gw = gw;
        s.gh = gh;
        s.grid = vec![EMPTY; len];
        s.color = vec![0; len];
        s.selected = SAND;
        s.brush = 3;
        s.rng = crate::interrupts::ticks() ^ 0xA5A5_5A5A;
    }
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
    let (raw_x, raw_y, buttons) = mouse::state();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;
    let right = (buttons & 0x02) != 0;

    let mut s = STATE.lock();
    if left && my < HUD_H as i32 {
        let slot = ((mx - 4) / 78).clamp(0, 5) as u8;
        if mx < 8 + 6 * 78 {
            s.selected = slot + 1;
        }
    } else if (left || right) && my >= HUD_H as i32 {
        let gx = mx / CELL_SIZE as i32;
        let gy = (my - HUD_H as i32) / CELL_SIZE as i32;
        let elem = if right { EMPTY } else { s.selected };
        s.paint(gx, gy, elem);
    }

    s.step();
    fb::with_fb(|f| s.render(f, fb_w, mx, my));
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    match key {
        DecodedKey::Unicode('\x1b')
        | DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            let mut s = STATE.lock();
            s.grid = Vec::new();
            s.color = Vec::new();
        }
        DecodedKey::Unicode('1') => STATE.lock().selected = SAND,
        DecodedKey::Unicode('2') => STATE.lock().selected = WATER,
        DecodedKey::Unicode('3') => STATE.lock().selected = STONE,
        DecodedKey::Unicode('4') => STATE.lock().selected = WOOD,
        DecodedKey::Unicode('5') => STATE.lock().selected = FIRE,
        DecodedKey::Unicode('6') => STATE.lock().selected = STEAM,
        DecodedKey::Unicode('c') | DecodedKey::Unicode('C') => STATE.lock().clear(),
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') | DecodedKey::Unicode(']') => {
            let mut s = STATE.lock();
            s.brush = (s.brush + 1).min(12);
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('[') => {
            let mut s = STATE.lock();
            s.brush = (s.brush - 1).max(1);
        }
        _ => {}
    }
}
