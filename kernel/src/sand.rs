use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::mouse;
use crate::vga_gfx::{self, FB_SIZE, HEIGHT, WIDTH};

const HUD_H: usize = 16;
const CELL_SIZE: usize = 2;
const GRID_W: usize = WIDTH / CELL_SIZE;               // 160
const GRID_H: usize = (HEIGHT - HUD_H) / CELL_SIZE;    // 92
const GRID_LEN: usize = GRID_W * GRID_H;

const EMPTY: u8 = 0;
const SAND: u8 = 1;
const WATER: u8 = 2;
const STONE: u8 = 3;
const WOOD: u8 = 4;
const FIRE: u8 = 5;
const STEAM: u8 = 6;

// Palette indices
const COL_BG: u8 = 0;
const COL_HUD_BG: u8 = 1;
const COL_TEXT: u8 = 2;
const COL_ACCENT: u8 = 3;
const COL_SAND_BASE: u8 = 10;  // 10..14
const COL_WATER_BASE: u8 = 20; // 20..24
const COL_STONE_BASE: u8 = 30; // 30..34
const COL_WOOD_BASE: u8 = 40;  // 40..44
const COL_FIRE_BASE: u8 = 50;  // 50..54
const COL_STEAM_BASE: u8 = 60; // 60..64

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct SandState {
    grid: Option<Box<[u8; GRID_LEN]>>,
    color: Option<Box<[u8; GRID_LEN]>>,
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
        if let Some(g) = self.grid.as_mut() {
            g.fill(EMPTY);
        }
        if let Some(c) = self.color.as_mut() {
            c.fill(COL_BG);
        }
    }

    fn color_for(&mut self, elem: u8) -> u8 {
        let v = (self.next_rand() & 3) as u8;
        match elem {
            SAND => COL_SAND_BASE + v,
            WATER => COL_WATER_BASE + v,
            STONE => COL_STONE_BASE + v,
            WOOD => COL_WOOD_BASE + v,
            FIRE => COL_FIRE_BASE + v,
            STEAM => COL_STEAM_BASE + v,
            _ => COL_BG,
        }
    }

    fn paint(&mut self, gx: i32, gy: i32, elem: u8) {
        let r = self.brush;
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy > r2 {
                    continue;
                }
                let x = gx + dx;
                let y = gy + dy;
                if x < 0 || y < 0 || x >= GRID_W as i32 || y >= GRID_H as i32 {
                    continue;
                }
                // Scatter sand/water/fire/steam slightly for a natural look
                if elem != EMPTY && elem != STONE && elem != WOOD && r > 1 {
                    if (self.next_rand() & 3) == 0 {
                        continue;
                    }
                }
                let idx = (y as usize) * GRID_W + (x as usize);
                let col = self.color_for(elem);
                if let (Some(g), Some(c)) = (self.grid.as_mut(), self.color.as_mut()) {
                    g[idx] = elem;
                    c[idx] = col;
                }
            }
        }
    }

    fn step(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        let flip = (self.frame & 1) == 0;

        // Take boxes temporarily so we can call next_rand() cleanly
        let Some(mut g) = self.grid.take() else { return };
        let Some(mut c) = self.color.take() else {
            self.grid = Some(g);
            return;
        };

        // Bottom-to-top for falling elements (Sand, Water)
        for y in (0..GRID_H).rev() {
            for xi in 0..GRID_W {
                let x = if flip { xi } else { GRID_W - 1 - xi };
                let idx = y * GRID_W + x;
                let elem = g[idx];

                if elem == SAND {
                    if y + 1 < GRID_H {
                        let below = (y + 1) * GRID_W + x;
                        if g[below] == EMPTY || g[below] == WATER {
                            g.swap(idx, below);
                            c.swap(idx, below);
                            continue;
                        }
                        let dir_left = (self.next_rand() & 1) == 0;
                        let (d1, d2) = if dir_left { (-1i32, 1i32) } else { (1i32, -1i32) };
                        for d in [d1, d2] {
                            let nx = x as i32 + d;
                            if nx >= 0 && nx < GRID_W as i32 {
                                let diag = (y + 1) * GRID_W + nx as usize;
                                if g[diag] == EMPTY || g[diag] == WATER {
                                    g.swap(idx, diag);
                                    c.swap(idx, diag);
                                    break;
                                }
                            }
                        }
                    }
                } else if elem == WATER {
                    if y + 1 < GRID_H {
                        let below = (y + 1) * GRID_W + x;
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
                            if nx >= 0 && nx < GRID_W as i32 {
                                let diag = (y + 1) * GRID_W + nx as usize;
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
                    // Flow sideways
                    let dir = if (self.next_rand() & 1) == 0 { -1i32 } else { 1i32 };
                    for d in [dir, -dir] {
                        let nx = x as i32 + d;
                        if nx >= 0 && nx < GRID_W as i32 {
                            let side = y * GRID_W + nx as usize;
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

        // Top-to-bottom for rising elements (Fire, Steam)
        for y in 0..GRID_H {
            for xi in 0..GRID_W {
                let x = if flip { xi } else { GRID_W - 1 - xi };
                let idx = y * GRID_W + x;
                let elem = g[idx];

                if elem == FIRE {
                    // Flicker color
                    c[idx] = COL_FIRE_BASE + (self.next_rand() & 3) as u8;

                    // Ignite neighboring wood or boil water
                    for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx >= 0 && nx < GRID_W as i32 && ny >= 0 && ny < GRID_H as i32 {
                            let nidx = (ny as usize) * GRID_W + (nx as usize);
                            if g[nidx] == WOOD && (self.next_rand() & 15) == 0 {
                                g[nidx] = FIRE;
                                c[nidx] = COL_FIRE_BASE;
                            } else if g[nidx] == WATER {
                                g[nidx] = STEAM;
                                c[nidx] = COL_STEAM_BASE;
                                g[idx] = EMPTY;
                                c[idx] = COL_BG;
                            }
                        }
                    }

                    if g[idx] != FIRE {
                        continue;
                    }

                    // Chance to burn out
                    if (self.next_rand() & 7) == 0 {
                        g[idx] = EMPTY;
                        c[idx] = COL_BG;
                        continue;
                    }

                    // Rise slightly
                    if y > 0 {
                        let dx = (self.next_rand() % 3) as i32 - 1;
                        let nx = (x as i32 + dx).clamp(0, GRID_W as i32 - 1) as usize;
                        let above = (y - 1) * GRID_W + nx;
                        if g[above] == EMPTY {
                            g.swap(idx, above);
                            c.swap(idx, above);
                        }
                    }
                } else if elem == STEAM {
                    if (self.next_rand() & 63) == 0 {
                        g[idx] = EMPTY;
                        c[idx] = COL_BG;
                        continue;
                    }
                    if y > 0 {
                        let dx = (self.next_rand() % 3) as i32 - 1;
                        let nx = (x as i32 + dx).clamp(0, GRID_W as i32 - 1) as usize;
                        let above = (y - 1) * GRID_W + nx;
                        if g[above] == EMPTY {
                            g.swap(idx, above);
                            c.swap(idx, above);
                        }
                    }
                }
            }
        }

        self.grid = Some(g);
        self.color = Some(c);
    }

    fn render(&self, buf: &mut [u8; FB_SIZE], mx: i32, my: i32) {
        // HUD bar
        vga_gfx::fill_rect(buf, 0, 0, WIDTH as isize, HUD_H as isize, COL_HUD_BG);

        let labels: [(u8, &str, u8); 6] = [
            (SAND, "1:SND", COL_SAND_BASE),
            (WATER, "2:WTR", COL_WATER_BASE + 1),
            (STONE, "3:STN", COL_STONE_BASE + 2),
            (WOOD, "4:WOD", COL_WOOD_BASE + 1),
            (FIRE, "5:FIR", COL_FIRE_BASE + 1),
            (STEAM, "6:STM", COL_STEAM_BASE + 2),
        ];

        let mut x = 4isize;
        for (id, label, col) in labels {
            let fg = if self.selected == id { COL_ACCENT } else { col };
            vga_gfx::draw_str_8x8(buf, x, 4, label, fg);
            x += 46;
        }
        vga_gfx::draw_str_8x8(buf, 282, 4, "C:CLR", COL_TEXT);

        // Render 2x2 cells
        if let Some(c) = self.color.as_ref() {
            for gy in 0..GRID_H {
                let py = HUD_H + gy * CELL_SIZE;
                let row0 = py * WIDTH;
                let row1 = (py + 1) * WIDTH;
                let grow = gy * GRID_W;
                for gx in 0..GRID_W {
                    let col = c[grow + gx];
                    let px = gx * CELL_SIZE;
                    buf[row0 + px] = col;
                    buf[row0 + px + 1] = col;
                    buf[row1 + px] = col;
                    buf[row1 + px + 1] = col;
                }
            }
        }

        // Draw mouse crosshair cursor
        let cx = mx as isize;
        let cy = my as isize;
        for d in -3..=3 {
            vga_gfx::put_pixel(buf, cx + d, cy, COL_TEXT);
            vga_gfx::put_pixel(buf, cx, cy + d, COL_TEXT);
        }
    }
}

static STATE: Mutex<SandState> = Mutex::new(SandState {
    grid: None,
    color: None,
    selected: SAND,
    brush: 3,
    rng: 1,
    frame: 0,
});

fn setup_palette() {
    vga_gfx::set_palette_color(COL_BG, 2, 2, 5);
    vga_gfx::set_palette_color(COL_HUD_BG, 8, 12, 22);
    vga_gfx::set_palette_color(COL_TEXT, 63, 63, 63);
    vga_gfx::set_palette_color(COL_ACCENT, 63, 63, 18);

    // Sand (warm gold/yellow)
    vga_gfx::set_palette_color(COL_SAND_BASE, 56, 46, 20);
    vga_gfx::set_palette_color(COL_SAND_BASE + 1, 60, 50, 24);
    vga_gfx::set_palette_color(COL_SAND_BASE + 2, 52, 42, 18);
    vga_gfx::set_palette_color(COL_SAND_BASE + 3, 62, 54, 28);

    // Water (blue/cyan)
    vga_gfx::set_palette_color(COL_WATER_BASE, 10, 26, 56);
    vga_gfx::set_palette_color(COL_WATER_BASE + 1, 14, 32, 62);
    vga_gfx::set_palette_color(COL_WATER_BASE + 2, 8, 22, 50);
    vga_gfx::set_palette_color(COL_WATER_BASE + 3, 18, 38, 63);

    // Stone (gray)
    vga_gfx::set_palette_color(COL_STONE_BASE, 26, 26, 28);
    vga_gfx::set_palette_color(COL_STONE_BASE + 1, 32, 32, 34);
    vga_gfx::set_palette_color(COL_STONE_BASE + 2, 22, 22, 24);
    vga_gfx::set_palette_color(COL_STONE_BASE + 3, 36, 36, 38);

    // Wood (brown)
    vga_gfx::set_palette_color(COL_WOOD_BASE, 32, 18, 8);
    vga_gfx::set_palette_color(COL_WOOD_BASE + 1, 38, 22, 10);
    vga_gfx::set_palette_color(COL_WOOD_BASE + 2, 28, 15, 6);
    vga_gfx::set_palette_color(COL_WOOD_BASE + 3, 42, 26, 12);

    // Fire (red/orange/yellow)
    vga_gfx::set_palette_color(COL_FIRE_BASE, 63, 14, 4);
    vga_gfx::set_palette_color(COL_FIRE_BASE + 1, 63, 32, 6);
    vga_gfx::set_palette_color(COL_FIRE_BASE + 2, 63, 50, 10);
    vga_gfx::set_palette_color(COL_FIRE_BASE + 3, 63, 60, 24);

    // Steam (light gray/white)
    vga_gfx::set_palette_color(COL_STEAM_BASE, 42, 44, 48);
    vga_gfx::set_palette_color(COL_STEAM_BASE + 1, 48, 50, 54);
    vga_gfx::set_palette_color(COL_STEAM_BASE + 2, 54, 56, 60);
    vga_gfx::set_palette_color(COL_STEAM_BASE + 3, 38, 40, 44);
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_gfx::enter_mode_13h();
    setup_palette();
    {
        let mut s = STATE.lock();
        if s.grid.is_none() {
            s.grid = Some(Box::new([EMPTY; GRID_LEN]));
            s.color = Some(Box::new([COL_BG; GRID_LEN]));
        } else {
            s.clear();
        }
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
    let (mx, my, buttons) = mouse::state();
    let left = (buttons & 0x01) != 0;
    let right = (buttons & 0x02) != 0;

    {
        let mut s = STATE.lock();
        if left && my < HUD_H as i32 {
            // Click on HUD to select element or clear
            if mx >= 280 {
                s.clear();
            } else {
                let slot = ((mx - 4) / 46).clamp(0, 5) as u8;
                s.selected = slot + 1;
            }
        } else if (left || right) && my >= HUD_H as i32 {
            let gx = mx / CELL_SIZE as i32;
            let gy = (my - HUD_H as i32) / CELL_SIZE as i32;
            let elem = if right { EMPTY } else { s.selected };
            s.paint(gx, gy, elem);
        }

        s.step();
        vga_gfx::with_backbuffer(|buf| {
            s.render(buf, mx, my);
        });
    }

    vga_gfx::present();
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    match key {
        DecodedKey::Unicode('\x1b') | DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            // Free heap buffers when exiting
            let mut s = STATE.lock();
            s.grid = None;
            s.color = None;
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
            s.brush = (s.brush + 1).min(10);
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('[') => {
            let mut s = STATE.lock();
            s.brush = (s.brush - 1).max(1);
        }
        _ => {}
    }
}
