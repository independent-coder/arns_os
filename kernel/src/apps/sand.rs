use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{ac97, mouse, ramfs};

const HUD_H: usize = 52;
const CELL_SIZE: usize = 4;
const SAVE_FILE: &str = "sand.sav";

const EMPTY: u8 = 0;
const SAND: u8 = 1;
const WATER: u8 = 2;
const STONE: u8 = 3;
const WOOD: u8 = 4;
const FIRE: u8 = 5;
const STEAM: u8 = 6;
const OIL: u8 = 7;
const LAVA: u8 = 8;
const ACID: u8 = 9;
const PLANT: u8 = 10;
const GUNPOWDER: u8 = 11;
const ICE: u8 = 12;

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct ElemMeta {
    id: u8,
    name: &'static str,
    color: (u8, u8, u8),
}

const ELEMS: [ElemMeta; 12] = [
    ElemMeta { id: SAND,      name: "Sand",   color: (238, 198, 92) },
    ElemMeta { id: WATER,     name: "Water",  color: (52, 132, 248) },
    ElemMeta { id: STONE,     name: "Stone",  color: (124, 130, 144) },
    ElemMeta { id: WOOD,      name: "Wood",   color: (148, 86, 40) },
    ElemMeta { id: FIRE,      name: "Fire",   color: (252, 120, 28) },
    ElemMeta { id: STEAM,     name: "Steam",  color: (192, 204, 220) },
    ElemMeta { id: OIL,       name: "Oil",    color: (76, 56, 48) },
    ElemMeta { id: LAVA,      name: "Lava",   color: (248, 68, 24) },
    ElemMeta { id: ACID,      name: "Acid",   color: (128, 252, 56) },
    ElemMeta { id: PLANT,     name: "Plant",  color: (58, 196, 84) },
    ElemMeta { id: GUNPOWDER, name: "Powder", color: (86, 82, 92) },
    ElemMeta { id: ICE,       name: "Ice",    color: (152, 232, 252) },
];

fn elem_rgb(elem: u8, shade: u8) -> (u8, u8, u8) {
    let s = (shade & 3) as i16 - 1; // -1..2
    let base = match elem {
        SAND => (232, 192, 86),
        WATER => (48, 124, 240),
        STONE => (116, 122, 134),
        WOOD => (142, 80, 36),
        FIRE => match shade & 3 {
            0 => (255, 64, 18),
            1 => (255, 132, 24),
            2 => (255, 204, 42),
            _ => (255, 242, 110),
        },
        STEAM => (186, 198, 214),
        OIL => (68, 50, 44),
        LAVA => match shade & 3 {
            0 => (230, 44, 14),
            1 => (252, 86, 20),
            2 => (255, 136, 28),
            _ => (210, 36, 12),
        },
        ACID => (118, 246, 52),
        PLANT => (54, 184, 76),
        GUNPOWDER => (78, 74, 86),
        ICE => (148, 226, 248),
        _ => return (10, 14, 22),
    };
    let d = s * 10;
    (
        (base.0 as i16 + d).clamp(0, 255) as u8,
        (base.1 as i16 + d).clamp(0, 255) as u8,
        (base.2 as i16 + d).clamp(0, 255) as u8,
    )
}

struct SandState {
    gw: usize,
    gh: usize,
    grid: Vec<u8>,
    shade: Vec<u8>,
    selected: u8,
    brush: i32,
    paused: bool,
    inv_gravity: bool,
    rng: u64,
    frame: u32,
    sfx_cd: u8,
    status: String,
    prev_left: bool,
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
        self.shade.fill(0);
    }

    fn set_cell(&mut self, idx: usize, elem: u8) {
        self.grid[idx] = elem;
        self.shade[idx] = (self.next_rand() & 3) as u8;
    }

    fn swap_cells(&mut self, a: usize, b: usize) {
        self.grid.swap(a, b);
        self.shade.swap(a, b);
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
                if elem != EMPTY && elem != STONE && elem != WOOD && elem != ICE && elem != PLANT && r > 1 {
                    if (self.next_rand() & 3) == 0 {
                        continue;
                    }
                }
                let idx = (y as usize) * self.gw + (x as usize);
                let cur = self.grid[idx];
                let can_paint = match elem {
                    EMPTY => true,
                    STONE | WOOD | ICE | PLANT => {
                        matches!(cur, EMPTY | FIRE | STEAM | WATER | OIL)
                    }
                    FIRE => matches!(cur, EMPTY | WOOD | PLANT | OIL | GUNPOWDER),
                    _ => cur == EMPTY,
                };
                if can_paint {
                    self.set_cell(idx, elem);
                }
            }
        }
    }

    fn explode(&mut self, cx: usize, cy: usize, rad: i32) {
        let gw = self.gw as i32;
        let gh = self.gh as i32;
        for dy in -rad..=rad {
            for dx in -rad..=rad {
                if dx * dx + dy * dy <= rad * rad {
                    let nx = cx as i32 + dx;
                    let ny = cy as i32 + dy;
                    if nx >= 0 && ny >= 0 && nx < gw && ny < gh {
                        let idx = ny as usize * self.gw + nx as usize;
                        if self.grid[idx] != STONE {
                            let e = if (self.next_rand() % 3) != 0 { FIRE } else { EMPTY };
                            self.set_cell(idx, e);
                        }
                    }
                }
            }
        }
    }

    fn save(&mut self) {
        let mut out = Vec::with_capacity(4 + self.grid.len());
        out.extend_from_slice(&(self.gw as u16).to_le_bytes());
        out.extend_from_slice(&(self.gh as u16).to_le_bytes());
        out.extend_from_slice(&self.grid);
        let size = out.len();
        ramfs::write_nosync(SAVE_FILE, out);
        self.status = format!("Sauvegarde {} ({} B)", SAVE_FILE, size);
    }

    fn load(&mut self) {
        if let Some(data) = ramfs::read(SAVE_FILE) {
            if data.len() >= 4 {
                let w = u16::from_le_bytes([data[0], data[1]]) as usize;
                let h = u16::from_le_bytes([data[2], data[3]]) as usize;
                if w == self.gw && h == self.gh && data.len() >= 4 + w * h {
                    self.grid.copy_from_slice(&data[4..4 + w * h]);
                    for i in 0..self.shade.len() {
                        self.shade[i] = (self.next_rand() & 3) as u8;
                    }
                    self.status = String::from("Charge sand.sav!");
                    return;
                }
            }
        }
        self.status = String::from("Aucune sauvegarde sand.sav");
    }

    fn step_sim(&mut self) -> u8 {
        // Returns SFX event: 0=none, 1=boom, 2=sizzle(lava/fire+water), 3=acid fizz, 4=plant pop
        let gw = self.gw;
        let gh = self.gh;
        if gw < 4 || gh < 4 {
            return 0;
        }
        let mut sfx: u8 = 0;
        let flip = (self.frame & 1) == 0;
        let gdir: isize = if self.inv_gravity { -1 } else { 1 };

        let y_iter_start: isize = if gdir > 0 { gh as isize - 1 } else { 0 };
        let y_iter_end: isize = if gdir > 0 { -1 } else { gh as isize };

        let mut y_i = y_iter_start;
        while y_i != y_iter_end {
            let y = y_i as usize;
            for xi in 0..gw {
                let x = if flip { xi } else { gw - 1 - xi };
                let idx = y * gw + x;
                let elem = self.grid[idx];
                if elem == EMPTY || elem == STONE || elem == WOOD || elem == ICE {
                    continue;
                }

                let by_i = y_i + gdir;
                let has_below = by_i >= 0 && by_i < gh as isize;
                let below_y = if has_below { by_i as usize } else { y };
                let ay_i = y_i - gdir;
                let has_above = ay_i >= 0 && ay_i < gh as isize;
                let above_y = if has_above { ay_i as usize } else { y };

                match elem {
                    SAND | GUNPOWDER => {
                        if has_below {
                            let d = below_y * gw + x;
                            let bd = self.grid[d];
                            if bd == EMPTY || bd == WATER || bd == OIL || bd == ACID {
                                self.swap_cells(idx, d);
                                continue;
                            }
                            let left_first = (self.next_rand() & 1) == 0;
                            let dirs = if left_first { [-1isize, 1] } else { [1, -1] };
                            for dx in dirs {
                                let nx = x as isize + dx;
                                if nx >= 0 && nx < gw as isize {
                                    let di = below_y * gw + nx as usize;
                                    let b2 = self.grid[di];
                                    if b2 == EMPTY || b2 == WATER || b2 == OIL {
                                        self.swap_cells(idx, di);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    WATER | OIL | ACID | LAVA => {
                        // Reactions with 4-neighbors
                        let nbrs = [
                            (x.wrapping_sub(1), y),
                            (x + 1, y),
                            (x, y.wrapping_sub(1)),
                            (x, y + 1),
                        ];
                        let mut consumed = false;
                        for (nx, ny) in nbrs {
                            if nx >= gw || ny >= gh {
                                continue;
                            }
                            let ni = ny * gw + nx;
                            let ne = self.grid[ni];
                            if elem == LAVA {
                                if ne == WATER {
                                    self.set_cell(idx, STONE);
                                    self.set_cell(ni, STEAM);
                                    if sfx == 0 { sfx = 2; }
                                    consumed = true;
                                    break;
                                } else if ne == ICE {
                                    self.set_cell(ni, WATER);
                                    if sfx == 0 { sfx = 2; }
                                } else if ne == WOOD || ne == PLANT || ne == OIL {
                                    self.set_cell(ni, FIRE);
                                } else if ne == GUNPOWDER {
                                    self.explode(nx, ny, 5);
                                    sfx = 1;
                                    consumed = true;
                                    break;
                                }
                            } else if elem == ACID {
                                if (ne == STONE || ne == WOOD || ne == SAND || ne == PLANT || ne == ICE)
                                    && (self.next_rand() & 7) == 0
                                {
                                    self.set_cell(ni, EMPTY);
                                    if sfx == 0 { sfx = 3; }
                                    if (self.next_rand() & 3) == 0 {
                                        self.set_cell(idx, EMPTY);
                                        consumed = true;
                                        break;
                                    }
                                }
                            } else if elem == WATER && ne == PLANT && (self.next_rand() & 31) == 0 {
                                // Water feeds plant growth!
                                self.set_cell(idx, PLANT);
                                if sfx == 0 { sfx = 4; }
                                consumed = true;
                                break;
                            }
                        }
                        if consumed {
                            continue;
                        }

                        // Lava flows slower
                        if elem == LAVA && (self.next_rand() & 1) == 0 {
                            continue;
                        }

                        if has_below {
                            let d = below_y * gw + x;
                            let bd = self.grid[d];
                            let sinks = bd == EMPTY || (elem == WATER && bd == OIL);
                            if sinks {
                                self.swap_cells(idx, d);
                                continue;
                            }
                            let left_first = (self.next_rand() & 1) == 0;
                            let dirs = if left_first { [-1isize, 1] } else { [1, -1] };
                            let mut moved = false;
                            for dx in dirs {
                                let nx = x as isize + dx;
                                if nx >= 0 && nx < gw as isize {
                                    let di = below_y * gw + nx as usize;
                                    if self.grid[di] == EMPTY {
                                        self.swap_cells(idx, di);
                                        moved = true;
                                        break;
                                    }
                                }
                            }
                            if moved {
                                continue;
                            }
                        }
                        // Lateral flow
                        let spread = if elem == LAVA { 1 } else { 3 };
                        let dir: isize = if (self.next_rand() & 1) == 0 { -1 } else { 1 };
                        for step in 1..=spread {
                            let nx = x as isize + dir * step;
                            if nx < 0 || nx >= gw as isize {
                                break;
                            }
                            let li = y * gw + nx as usize;
                            if self.grid[li] == EMPTY {
                                self.swap_cells(idx, li);
                                break;
                            } else {
                                break;
                            }
                        }
                    }
                    FIRE => {
                        if (self.next_rand() & 7) == 0 {
                            self.set_cell(idx, EMPTY);
                            continue;
                        }
                        self.shade[idx] = (self.next_rand() & 3) as u8;
                        let nbrs = [
                            (x.wrapping_sub(1), y),
                            (x + 1, y),
                            (x, y.wrapping_sub(1)),
                            (x, y + 1),
                        ];
                        for (nx, ny) in nbrs {
                            if nx >= gw || ny >= gh {
                                continue;
                            }
                            let ni = ny * gw + nx;
                            match self.grid[ni] {
                                WATER => {
                                    self.set_cell(idx, STEAM);
                                    self.set_cell(ni, STEAM);
                                    if sfx == 0 { sfx = 2; }
                                }
                                ICE => {
                                    self.set_cell(ni, WATER);
                                    self.set_cell(idx, STEAM);
                                    if sfx == 0 { sfx = 2; }
                                }
                                WOOD | PLANT => {
                                    if (self.next_rand() & 7) == 0 {
                                        self.set_cell(ni, FIRE);
                                    }
                                }
                                OIL => {
                                    self.set_cell(ni, FIRE);
                                }
                                GUNPOWDER => {
                                    self.explode(nx, ny, 5);
                                    sfx = 1;
                                }
                                _ => {}
                            }
                        }
                        if has_above {
                            let drift = ((self.next_rand() % 3) as isize) - 1;
                            let nx = (x as isize + drift).clamp(0, gw as isize - 1) as usize;
                            let ui = above_y * gw + nx;
                            if self.grid[ui] == EMPTY {
                                self.swap_cells(idx, ui);
                            }
                        }
                    }
                    STEAM => {
                        if (self.next_rand() & 63) == 0 {
                            let nxt = if (self.next_rand() & 3) == 0 { WATER } else { EMPTY };
                            self.set_cell(idx, nxt);
                            continue;
                        }
                        if has_above {
                            let drift = ((self.next_rand() % 3) as isize) - 1;
                            let nx = (x as isize + drift).clamp(0, gw as isize - 1) as usize;
                            let ui = above_y * gw + nx;
                            if self.grid[ui] == EMPTY {
                                self.swap_cells(idx, ui);
                            }
                        }
                    }
                    _ => {}
                }
            }
            y_i -= gdir;
        }
        sfx
    }
}

static STATE: Mutex<SandState> = Mutex::new(SandState {
    gw: 0,
    gh: 0,
    grid: Vec::new(),
    shade: Vec::new(),
    selected: SAND,
    brush: 4,
    paused: false,
    inv_gravity: false,
    rng: 0x5A1D_2026_1337,
    frame: 0,
    sfx_cd: 0,
    status: String::new(),
    prev_left: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let (fb_w, fb_h) = fb::dimensions();
    let gw = (fb_w / CELL_SIZE).max(40);
    let gh = (fb_h.saturating_sub(HUD_H) / CELL_SIZE).max(30);
    {
        let mut s = STATE.lock();
        s.gw = gw;
        s.gh = gh;
        s.grid = vec![EMPTY; gw * gh];
        s.shade = vec![0; gw * gh];
        s.selected = SAND;
        s.brush = 4;
        s.paused = false;
        s.inv_gravity = false;
        s.status = String::from("12 elements | Clic gauche: Peindre | Clic droit: Gommer | Molette: Taille");
        s.prev_left = (mouse::state_hd().2 & 1) != 0;
    }
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    match key {
        DecodedKey::Unicode('\x1b' | 'q' | 'Q') | DecodedKey::RawKey(KeyCode::Escape) => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('1') => s.selected = SAND,
        DecodedKey::Unicode('2') => s.selected = WATER,
        DecodedKey::Unicode('3') => s.selected = STONE,
        DecodedKey::Unicode('4') => s.selected = WOOD,
        DecodedKey::Unicode('5') => s.selected = FIRE,
        DecodedKey::Unicode('6') => s.selected = STEAM,
        DecodedKey::Unicode('7') => s.selected = OIL,
        DecodedKey::Unicode('8') => s.selected = LAVA,
        DecodedKey::Unicode('9') => s.selected = ACID,
        DecodedKey::Unicode('0') => s.selected = PLANT,
        DecodedKey::Unicode('-') => s.selected = GUNPOWDER,
        DecodedKey::Unicode('=') => s.selected = ICE,
        DecodedKey::Unicode('[' | ',') => s.brush = (s.brush - 1).max(1),
        DecodedKey::Unicode(']' | '.') => s.brush = (s.brush + 1).min(14),
        DecodedKey::Unicode(' ') => s.paused = !s.paused,
        DecodedKey::Unicode('g' | 'G') => s.inv_gravity = !s.inv_gravity,
        DecodedKey::Unicode('c' | 'C') => {
            s.clear();
            s.status = String::from("Canvas efface.");
        }
        DecodedKey::Unicode('s' | 'S') => s.save(),
        DecodedKey::Unicode('l' | 'L') => s.load(),
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    let (mx, my, btn) = mouse::state_hd();
    let wheel = mouse::take_scroll();
    let left = (btn & 1) != 0;
    let right = (btn & 2) != 0;

    let mut sfx_evt: u8 = 0;
    {
        let mut s = STATE.lock();
        let clicked = left && !s.prev_left;
        s.prev_left = left;
        if s.sfx_cd > 0 {
            s.sfx_cd -= 1;
        }

        if wheel != 0 {
            s.brush = (s.brush + wheel as i32).clamp(1, 14);
        }

        // Toolbar click (row 1: y in 24..48)
        if clicked && my >= 24 && my < HUD_H as i32 {
            let pill_w = (fb_w.saturating_sub(16) / ELEMS.len()).max(48);
            let idx = ((mx - 8) / pill_w as i32) as usize;
            if idx < ELEMS.len() {
                s.selected = ELEMS[idx].id;
                sfx_evt = 5;
            }
        } else if my >= HUD_H as i32 {
            let gx = mx / CELL_SIZE as i32;
            let gy = (my - HUD_H as i32) / CELL_SIZE as i32;
            if left {
                let elem = s.selected;
                s.paint(gx, gy, elem);
            } else if right {
                s.paint(gx, gy, EMPTY);
            }
        }

        s.frame = s.frame.wrapping_add(1);
        if !s.paused {
            let sim_sfx = s.step_sim();
            if sim_sfx != 0 && (sim_sfx == 1 || s.sfx_cd == 0) {
                sfx_evt = sim_sfx;
                s.sfx_cd = if sim_sfx == 1 { 10 } else { 14 };
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h, mx, my));
    }

    match sfx_evt {
        1 => ac97::play_sfx(180, 45, 170, 3),   // Gunpowder boom
        2 => ac97::play_sfx(2400, 1100, 65, 3), // Lava/Fire + Water sizzle
        3 => ac97::play_sfx(580, 960, 45, 0),   // Acid corrosion fizz
        4 => ac97::play_sfx(440, 680, 35, 0),   // Plant growth pop
        5 => ac97::play_sfx(740, 920, 28, 0),   // UI element click
        _ => {}
    }
}

fn render(s: &SandState, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
    if fb_w < 320 || fb_h < 200 {
        return;
    }

    // Top HUD header + clickable 12-element toolbar
    f.fill_rect(0, 0, fb_w, HUD_H, 16, 22, 36);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);

    let grav = if s.inv_gravity { "INV" } else { "STD" };
    let st = if s.paused { "PAUSE" } else { "LIVE" };
    let hdr = format!(
        "ARNSSAND HD 2.0  [{}]  Brush:{}  Grav(G):{}  |  SPACE:Pause C:Clear S/L:Save/Load ESC:Quit",
        st, s.brush, grav
    );
    f.draw_str_8x8(10, 6, &hdr, 220, 236, 255, 1);

    let pill_w = (fb_w.saturating_sub(16) / ELEMS.len()).max(48);
    for (i, el) in ELEMS.iter().enumerate() {
        let px = 8 + i * pill_w;
        let py = 24;
        let w = pill_w.saturating_sub(4);
        let sel = s.selected == el.id;
        let bg = if sel { (42, 68, 108) } else { (24, 32, 50) };
        f.fill_rect(px, py, w, 22, bg.0, bg.1, bg.2);
        let bc = if sel { (255, 230, 80) } else { (60, 76, 104) };
        f.draw_rect_outline(px, py, w, 22, bc.0, bc.1, bc.2);
        f.fill_rect(px + 4, py + 5, 10, 12, el.color.0, el.color.1, el.color.2);
        let max_ch = (w.saturating_sub(18)) / 8;
        let lbl = if el.name.len() > max_ch { &el.name[..max_ch] } else { el.name };
        f.draw_str_8x8(px + 16, py + 7, lbl, 235, 242, 252, 1);
    }

    // Simulation grid
    for y in 0..s.gh {
        let py = HUD_H + y * CELL_SIZE;
        if py + CELL_SIZE > fb_h {
            break;
        }
        let row = y * s.gw;
        for x in 0..s.gw {
            let idx = row + x;
            let (r, g, b) = elem_rgb(s.grid[idx], s.shade[idx]);
            f.fill_rect(x * CELL_SIZE, py, CELL_SIZE, CELL_SIZE, r, g, b);
        }
    }

    // Brush cursor preview
    let cx = mx.clamp(0, fb_w as i32 - 1) as usize;
    let cy = my.clamp(0, fb_h as i32 - 1) as usize;
    if my >= HUD_H as i32 {
        let rad = (s.brush as usize) * CELL_SIZE;
        f.draw_rect_outline(
            cx.saturating_sub(rad),
            cy.saturating_sub(rad).max(HUD_H),
            rad * 2,
            rad * 2,
            255,
            255,
            255,
        );
    } else {
        f.fill_rect(cx, cy, 2, 10, 255, 255, 255);
        f.fill_rect(cx, cy, 10, 2, 255, 255, 255);
    }
}
