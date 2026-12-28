//! Doom Map Geometry (Vertices, Linedefs, Sidedefs, Sectors, Things, BSP Nodes)
//! + Built-in multi-sector E1M1-style fallback map when no external `.WAD` is loaded.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use libm::sqrtf;

use crate::wad::{Wad, name8_to_upper, read_i16_le, read_u16_le};

#[derive(Clone, Copy)]
pub struct Vertex {
    pub x: f32,
    pub y: f32,
}

#[derive(Clone)]
pub struct Sector {
    pub floor_h: f32,
    pub ceil_h: f32,
    pub floor_tex: String,
    pub ceil_tex: String,
    pub light: u8,
    pub special: u16,
    pub tag: u16,
}

#[derive(Clone)]
pub struct Sidedef {
    pub x_off: f32,
    pub y_off: f32,
    pub upper_tex: String,
    pub lower_tex: String,
    pub mid_tex: String,
    pub sector: usize,
}

#[derive(Clone, Copy)]
pub struct Linedef {
    pub v1: usize,
    pub v2: usize,
    pub flags: u16,
    pub special: u16,
    pub tag: u16,
    pub front: Option<usize>,
    pub back: Option<usize>,
}

#[derive(Clone, Copy)]
pub struct Thing {
    pub x: f32,
    pub y: f32,
    pub angle_deg: f32,
    pub kind: u16,
    pub flags: u16,
    pub alive: bool,
    pub hp: i32,
    pub is_monster: bool,
    pub awake: bool,
    pub anim_state: u8, // 0=walk/idle, 1=attack, 2=pain, 3=dead/corpse, 4=exploding
    pub anim_timer: f32,
    pub attack_cd: f32,
    pub pain_timer: f32,
    pub frame: u8,
}

impl Thing {
    pub fn new(x: f32, y: f32, angle_deg: f32, kind: u16, flags: u16) -> Self {
        let (hp, is_monster) = match kind {
            3004 => (20, true),   // Zombieman
            9 => (30, true),      // Shotgun Guy
            3001 => (60, true),   // Imp
            3002 | 58 => (150, true), // Pinky / Spectre
            3005 => (400, true),  // Cacodemon
            3003 => (1000, true), // Baron of Hell
            2035 => (20, false),  // Explosive Barrel
            _ => (0, false),
        };
        Self {
            x,
            y,
            angle_deg,
            kind,
            flags,
            alive: true,
            hp,
            is_monster,
            awake: false,
            anim_state: 0,
            anim_timer: 0.0,
            attack_cd: 0.6,
            pain_timer: 0.0,
            frame: 0,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Projectile {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub vx: f32,
    pub vy: f32,
    pub vz: f32,
    pub damage: i32,
    pub from_player: bool,
    pub kind: u8, // 0 = Imp fireball (BAL1), 1 = Cacodemon plasma (BAL2)
    pub ttl: f32,
}

#[derive(Clone, Copy)]
pub struct ActiveDoor {
    pub sector: usize,
    pub state: u8, // 0=opening, 1=waiting, 2=closing
    pub target_h: f32,
    pub closed_h: f32,
    pub wait_timer: f32,
    pub stay_open: bool,
}

#[derive(Clone, Copy)]
pub struct ActiveLift {
    pub sector: usize,
    pub state: u8, // 0=lowering, 1=waiting, 2=raising
    pub low_h: f32,
    pub high_h: f32,
    pub wait_timer: f32,
}

#[derive(Clone, Copy)]
pub struct BspNode {
    pub x: f32,
    pub y: f32,
    pub dx: f32,
    pub dy: f32,
    pub right_child: u16,
    pub left_child: u16,
}

#[derive(Clone, Copy)]
pub struct Subsector {
    pub num_segs: u16,
    pub first_seg: u16,
}

#[derive(Clone, Copy)]
pub struct Seg {
    pub v1: usize,
    pub v2: usize,
    pub linedef: usize,
    pub side: u16,
    pub offset: f32,
}

pub struct DoomMap {
    pub name: String,
    pub vertices: Vec<Vertex>,
    pub sectors: Vec<Sector>,
    pub sidedefs: Vec<Sidedef>,
    pub linedefs: Vec<Linedef>,
    pub things: Vec<Thing>,
    pub segs: Vec<Seg>,
    pub subsectors: Vec<Subsector>,
    pub nodes: Vec<BspNode>,
    pub player_start: (f32, f32, f32),
}

impl DoomMap {
    pub fn from_wad(wad: &Wad, map_name: &str) -> Result<Self, &'static str> {
        let v_bytes = wad.find_map_sublump(map_name, "VERTEXES").ok_or("Missing VERTEXES")?;
        let s_bytes = wad.find_map_sublump(map_name, "SECTORS").ok_or("Missing SECTORS")?;
        let sd_bytes = wad.find_map_sublump(map_name, "SIDEDEFS").ok_or("Missing SIDEDEFS")?;
        let ld_bytes = wad.find_map_sublump(map_name, "LINEDEFS").ok_or("Missing LINEDEFS")?;
        let th_bytes = wad.find_map_sublump(map_name, "THINGS").unwrap_or(&[]);
        let seg_bytes = wad.find_map_sublump(map_name, "SEGS").unwrap_or(&[]);
        let ss_bytes = wad.find_map_sublump(map_name, "SSECTORS").unwrap_or(&[]);
        let nd_bytes = wad.find_map_sublump(map_name, "NODES").unwrap_or(&[]);

        let mut vertices = Vec::with_capacity(v_bytes.len() / 4);
        for chunk in v_bytes.chunks_exact(4) {
            vertices.push(Vertex {
                x: read_i16_le(chunk, 0) as f32,
                y: read_i16_le(chunk, 2) as f32,
            });
        }

        let mut sectors = Vec::with_capacity(s_bytes.len() / 26);
        for chunk in s_bytes.chunks_exact(26) {
            sectors.push(Sector {
                floor_h: read_i16_le(chunk, 0) as f32,
                ceil_h: read_i16_le(chunk, 2) as f32,
                floor_tex: name8_to_upper(&chunk[4..12]),
                ceil_tex: name8_to_upper(&chunk[12..20]),
                light: read_u16_le(chunk, 20).min(255) as u8,
                special: read_u16_le(chunk, 22),
                tag: read_u16_le(chunk, 24),
            });
        }

        let mut sidedefs = Vec::with_capacity(sd_bytes.len() / 30);
        for chunk in sd_bytes.chunks_exact(30) {
            let sec = read_u16_le(chunk, 28) as usize;
            sidedefs.push(Sidedef {
                x_off: read_i16_le(chunk, 0) as f32,
                y_off: read_i16_le(chunk, 2) as f32,
                upper_tex: name8_to_upper(&chunk[4..12]),
                lower_tex: name8_to_upper(&chunk[12..20]),
                mid_tex: name8_to_upper(&chunk[20..28]),
                sector: sec.min(sectors.len().saturating_sub(1)),
            });
        }

        let mut linedefs = Vec::with_capacity(ld_bytes.len() / 14);
        for chunk in ld_bytes.chunks_exact(14) {
            let v1 = read_u16_le(chunk, 0) as usize;
            let v2 = read_u16_le(chunk, 2) as usize;
            if v1 >= vertices.len() || v2 >= vertices.len() {
                continue;
            }
            let r = read_u16_le(chunk, 10);
            let l = read_u16_le(chunk, 12);
            linedefs.push(Linedef {
                v1,
                v2,
                flags: read_u16_le(chunk, 4),
                special: read_u16_le(chunk, 6),
                tag: read_u16_le(chunk, 8),
                front: if r != 0xFFFF && (r as usize) < sidedefs.len() { Some(r as usize) } else { None },
                back: if l != 0xFFFF && (l as usize) < sidedefs.len() { Some(l as usize) } else { None },
            });
        }

        let mut things = Vec::with_capacity(th_bytes.len() / 10);
        let mut player_start = (0.0f32, 0.0f32, 0.0f32);
        for chunk in th_bytes.chunks_exact(10) {
            let x = read_i16_le(chunk, 0) as f32;
            let y = read_i16_le(chunk, 2) as f32;
            let angle_deg = read_i16_le(chunk, 4) as f32;
            let kind = read_u16_le(chunk, 6);
            let flags = read_u16_le(chunk, 8);
            if kind == 1 {
                player_start = (x, y, angle_deg * core::f32::consts::PI / 180.0);
            } else if (flags & 16) == 0 {
                // Skip multiplayer-only things (flag bit 4) for authentic single-player E1M1
                things.push(Thing::new(x, y, angle_deg, kind, flags));
            }
        }

        let mut segs = Vec::with_capacity(seg_bytes.len() / 12);
        for chunk in seg_bytes.chunks_exact(12) {
            let v1 = read_u16_le(chunk, 0) as usize;
            let v2 = read_u16_le(chunk, 2) as usize;
            let linedef = read_u16_le(chunk, 6) as usize;
            let side = read_u16_le(chunk, 8);
            let offset = read_i16_le(chunk, 10) as f32;
            if v1 < vertices.len() && v2 < vertices.len() && linedef < linedefs.len() {
                segs.push(Seg { v1, v2, linedef, side, offset });
            }
        }

        let mut subsectors = Vec::with_capacity(ss_bytes.len() / 4);
        for chunk in ss_bytes.chunks_exact(4) {
            subsectors.push(Subsector {
                num_segs: read_u16_le(chunk, 0),
                first_seg: read_u16_le(chunk, 2),
            });
        }

        let mut nodes = Vec::with_capacity(nd_bytes.len() / 28);
        for chunk in nd_bytes.chunks_exact(28) {
            nodes.push(BspNode {
                x: read_i16_le(chunk, 0) as f32,
                y: read_i16_le(chunk, 2) as f32,
                dx: read_i16_le(chunk, 4) as f32,
                dy: read_i16_le(chunk, 6) as f32,
                right_child: read_u16_le(chunk, 24),
                left_child: read_u16_le(chunk, 26),
            });
        }

        Ok(Self {
            name: map_name.to_string(),
            vertices,
            sectors,
            sidedefs,
            linedefs,
            things,
            segs,
            subsectors,
            nodes,
            player_start,
        })
    }

    /// Built-in multi-sector techbase arena (works even without an external `.WAD` on disk).
    pub fn builtin_demo() -> Self {
        let vertices = alloc::vec![
            // Outer hall (sector 0: -320..320, -256..256)
            Vertex { x: -320.0, y: -256.0 }, // 0
            Vertex { x:  320.0, y: -256.0 }, // 1
            Vertex { x:  320.0, y:  256.0 }, // 2
            Vertex { x: -320.0, y:  256.0 }, // 3
            // Raised central dais (sector 1: -112..112, -96..96)
            Vertex { x: -112.0, y:  -96.0 }, // 4
            Vertex { x:  112.0, y:  -96.0 }, // 5
            Vertex { x:  112.0, y:   96.0 }, // 6
            Vertex { x: -112.0, y:   96.0 }, // 7
            // North corridor (sector 2: -96..96, 256..512)
            Vertex { x:  -96.0, y:  256.0 }, // 8
            Vertex { x:   96.0, y:  256.0 }, // 9
            Vertex { x:   96.0, y:  512.0 }, // 10
            Vertex { x:  -96.0, y:  512.0 }, // 11
            // West pillar (solid)
            Vertex { x: -240.0, y:  -48.0 }, // 12
            Vertex { x: -192.0, y:  -48.0 }, // 13
            Vertex { x: -192.0, y:   48.0 }, // 14
            Vertex { x: -240.0, y:   48.0 }, // 15
            // East pillar (solid)
            Vertex { x:  192.0, y:  -48.0 }, // 16
            Vertex { x:  240.0, y:  -48.0 }, // 17
            Vertex { x:  240.0, y:   48.0 }, // 18
            Vertex { x:  192.0, y:   48.0 }, // 19
        ];

        let sectors = alloc::vec![
            Sector {
                floor_h: 0.0,
                ceil_h: 128.0,
                floor_tex: "FLOOR4_8".to_string(),
                ceil_tex: "CEIL3_5".to_string(),
                light: 185,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_h: 18.0,
                ceil_h: 168.0,
                floor_tex: "FLAT14".to_string(),
                ceil_tex: "F_SKY1".to_string(),
                light: 225,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_h: 0.0,
                ceil_h: 96.0,
                floor_tex: "NUKAGE1".to_string(),
                ceil_tex: "CEIL3_5".to_string(),
                light: 140,
                special: 0,
                tag: 0,
            },
        ];

        let mut sidedefs = Vec::new();
        let mut linedefs = Vec::new();

        fn add_wall(
            sidedefs: &mut Vec<Sidedef>,
            linedefs: &mut Vec<Linedef>,
            v1: usize,
            v2: usize,
            sec: usize,
            tex: &str,
        ) {
            let sd = sidedefs.len();
            sidedefs.push(Sidedef {
                x_off: 0.0,
                y_off: 0.0,
                upper_tex: "-".to_string(),
                lower_tex: "-".to_string(),
                mid_tex: tex.to_string(),
                sector: sec,
            });
            linedefs.push(Linedef {
                v1,
                v2,
                flags: 1,
                special: 0,
                tag: 0,
                front: Some(sd),
                back: None,
            });
        }

        fn add_portal(
            sidedefs: &mut Vec<Sidedef>,
            linedefs: &mut Vec<Linedef>,
            v1: usize,
            v2: usize,
            s_front: usize,
            s_back: usize,
            upper: &str,
            lower: &str,
        ) {
            let f_sd = sidedefs.len();
            sidedefs.push(Sidedef {
                x_off: 0.0,
                y_off: 0.0,
                upper_tex: upper.to_string(),
                lower_tex: lower.to_string(),
                mid_tex: "-".to_string(),
                sector: s_front,
            });
            let b_sd = sidedefs.len();
            sidedefs.push(Sidedef {
                x_off: 0.0,
                y_off: 0.0,
                upper_tex: upper.to_string(),
                lower_tex: lower.to_string(),
                mid_tex: "-".to_string(),
                sector: s_back,
            });
            linedefs.push(Linedef {
                v1,
                v2,
                flags: 4,
                special: 0,
                tag: 0,
                front: Some(f_sd),
                back: Some(b_sd),
            });
        }

        // Outer walls of sector 0 (split north wall for corridor portal)
        add_wall(&mut sidedefs, &mut linedefs, 0, 1, 0, "STARTAN2");
        add_wall(&mut sidedefs, &mut linedefs, 1, 2, 0, "STARTAN2");
        add_wall(&mut sidedefs, &mut linedefs, 2, 9, 0, "STARGR1");
        add_portal(&mut sidedefs, &mut linedefs, 9, 8, 0, 2, "BIGDOOR2", "STEP2");
        add_wall(&mut sidedefs, &mut linedefs, 8, 3, 0, "STARGR1");
        add_wall(&mut sidedefs, &mut linedefs, 3, 0, 0, "STARTAN2");

        // North corridor (sector 2)
        add_wall(&mut sidedefs, &mut linedefs, 9, 10, 2, "COMPUTE1");
        add_wall(&mut sidedefs, &mut linedefs, 10, 11, 2, "EXITDOOR");
        add_wall(&mut sidedefs, &mut linedefs, 11, 8, 2, "COMPUTE1");

        // Central raised dais (sector 1)
        add_portal(&mut sidedefs, &mut linedefs, 4, 5, 0, 1, "STARBR2", "STEP2");
        add_portal(&mut sidedefs, &mut linedefs, 5, 6, 0, 1, "STARBR2", "STEP2");
        add_portal(&mut sidedefs, &mut linedefs, 6, 7, 0, 1, "STARBR2", "STEP2");
        add_portal(&mut sidedefs, &mut linedefs, 7, 4, 0, 1, "STARBR2", "STEP2");

        // Two solid pillars
        add_wall(&mut sidedefs, &mut linedefs, 12, 13, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 13, 14, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 14, 15, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 15, 12, 0, "TEKWALL1");

        add_wall(&mut sidedefs, &mut linedefs, 16, 17, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 17, 18, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 18, 19, 0, "TEKWALL1");
        add_wall(&mut sidedefs, &mut linedefs, 19, 16, 0, "TEKWALL1");

        let things = alloc::vec![
            Thing::new(0.0, 0.0, 270.0, 3001, 7),
            Thing::new(-160.0, 120.0, 270.0, 3004, 7),
            Thing::new(160.0, 120.0, 270.0, 9, 7),
            Thing::new(0.0, 380.0, 270.0, 3005, 7),
            Thing::new(-150.0, -120.0, 0.0, 2035, 7),
            Thing::new(150.0, -120.0, 0.0, 2035, 7),
            Thing::new(0.0, -160.0, 0.0, 2012, 7),
            Thing::new(-70.0, -160.0, 0.0, 2001, 7), // Shotgun pickup in demo!
        ];

        Self {
            name: "E1M1-DEMO".to_string(),
            vertices,
            sectors,
            sidedefs,
            linedefs,
            things,
            segs: Vec::new(),
            subsectors: Vec::new(),
            nodes: Vec::new(),
            player_start: (0.0, -200.0, core::f32::consts::FRAC_PI_2),
        }
    }

    /// Find the sector containing `(px, py)` via BSP traversal (when available) or nearest sidedef fallback.
    pub fn sector_at(&self, px: f32, py: f32) -> usize {
        if !self.nodes.is_empty() && !self.subsectors.is_empty() && !self.segs.is_empty() {
            let mut node_id = (self.nodes.len() - 1) as u16;
            for _ in 0..64 {
                if (node_id & 0x8000) != 0 {
                    let ss_idx = (node_id & 0x7FFF) as usize;
                    if let Some(ss) = self.subsectors.get(ss_idx) {
                        if let Some(seg) = self.segs.get(ss.first_seg as usize) {
                            if let Some(ld) = self.linedefs.get(seg.linedef) {
                                let sd_opt = if seg.side == 0 { ld.front } else { ld.back };
                                if let Some(sd) = sd_opt.and_then(|i| self.sidedefs.get(i)) {
                                    return sd.sector;
                                }
                            }
                        }
                    }
                    break;
                }
                let Some(nd) = self.nodes.get(node_id as usize) else { break; };
                let cross = (px - nd.x) * nd.dy - (py - nd.y) * nd.dx;
                node_id = if cross >= 0.0 { nd.right_child } else { nd.left_child };
            }
        }
        // Built-in demo fallback: check raised dais & north corridor bounds
        if self.name == "E1M1-DEMO" {
            if px >= -112.0 && px <= 112.0 && py >= -96.0 && py <= 96.0 {
                return 1;
            }
            if px >= -96.0 && px <= 96.0 && py >= 256.0 && py <= 512.0 {
                return 2;
            }
            return 0;
        }
        0
    }

    /// Circle-vs-linedef collision check with Doom 24-unit step-up and 56-unit headroom.
    pub fn can_move_to(&self, nx: f32, ny: f32, cur_floor: f32, radius: f32) -> bool {
        let r2 = radius * radius;
        for ld in &self.linedefs {
            let a = self.vertices[ld.v1];
            let b = self.vertices[ld.v2];
            let abx = b.x - a.x;
            let aby = b.y - a.y;
            let len2 = abx * abx + aby * aby;
            if len2 < 1e-4 {
                continue;
            }
            let t = (((nx - a.x) * abx + (ny - a.y) * aby) / len2).clamp(0.0, 1.0);
            let cx = a.x + abx * t;
            let cy = a.y + aby * t;
            let dx = nx - cx;
            let dy = ny - cy;
            if dx * dx + dy * dy < r2 {
                // Solid 1-sided or impassable flag
                if ld.back.is_none() || (ld.flags & 1) != 0 {
                    return false;
                }
                if let (Some(fi), Some(bi)) = (ld.front, ld.back) {
                    let s1 = &self.sectors[self.sidedefs[fi].sector];
                    let s2 = &self.sectors[self.sidedefs[bi].sector];
                    let high_floor = s1.floor_h.max(s2.floor_h);
                    let low_ceil = s1.ceil_h.min(s2.ceil_h);
                    if high_floor - cur_floor > 24.0 || low_ceil - high_floor < 56.0 {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Distance from `(px, py)` to segment `(a, b)`.
    #[inline]
    pub fn dist_point_seg(px: f32, py: f32, a: Vertex, b: Vertex) -> f32 {
        let abx = b.x - a.x;
        let aby = b.y - a.y;
        let len2 = abx * abx + aby * aby;
        if len2 < 1e-4 {
            return sqrtf((px - a.x) * (px - a.x) + (py - a.y) * (py - a.y));
        }
        let t = (((px - a.x) * abx + (py - a.y) * aby) / len2).clamp(0.0, 1.0);
        let dx = px - (a.x + abx * t);
        let dy = py - (a.y + aby * t);
        sqrtf(dx * dx + dy * dy)
    }

    /// True if there is an unobstructed line of sight between `(x0, y0)` and `(x1, y1)`.
    pub fn has_line_of_sight(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
        let rdx = x1 - x0;
        let rdy = y1 - y0;
        for ld in &self.linedefs {
            let blocks = if ld.back.is_none() {
                true
            } else if let (Some(fi), Some(bi)) = (ld.front, ld.back) {
                let s1 = &self.sectors[self.sidedefs[fi].sector];
                let s2 = &self.sectors[self.sidedefs[bi].sector];
                let open_top = s1.ceil_h.min(s2.ceil_h);
                let open_bot = s1.floor_h.max(s2.floor_h);
                open_top <= open_bot + 4.0
            } else {
                false
            };
            if !blocks {
                continue;
            }
            let a = self.vertices[ld.v1];
            let b = self.vertices[ld.v2];
            let sdx = b.x - a.x;
            let sdy = b.y - a.y;
            let denom = rdx * sdy - rdy * sdx;
            if denom.abs() < 1e-5 {
                continue;
            }
            let qpx = a.x - x0;
            let qpy = a.y - y0;
            let t = (qpx * sdy - qpy * sdx) / denom;
            let u = (qpx * rdy - qpy * rdx) / denom;
            if t > 0.01 && t < 0.99 && u >= 0.0 && u <= 1.0 {
                return false;
            }
        }
        true
    }

    /// Lowest ceiling height among sectors adjacent to `sector_idx` (used by Doom doors: `lowest - 4`).
    pub fn lowest_adjacent_ceiling(&self, sector_idx: usize) -> f32 {
        let mut best = f32::MAX;
        for ld in &self.linedefs {
            if let (Some(fi), Some(bi)) = (ld.front, ld.back) {
                let s1 = self.sidedefs[fi].sector;
                let s2 = self.sidedefs[bi].sector;
                if s1 == sector_idx && s2 != sector_idx {
                    best = best.min(self.sectors[s2].ceil_h);
                } else if s2 == sector_idx && s1 != sector_idx {
                    best = best.min(self.sectors[s1].ceil_h);
                }
            }
        }
        if best == f32::MAX {
            self.sectors.get(sector_idx).map(|s| s.floor_h + 128.0).unwrap_or(128.0)
        } else {
            best
        }
    }

    /// Lowest floor height among sectors adjacent to `sector_idx` (used by Doom lifts).
    pub fn lowest_adjacent_floor(&self, sector_idx: usize) -> f32 {
        let mut best = self.sectors.get(sector_idx).map(|s| s.floor_h).unwrap_or(0.0);
        for ld in &self.linedefs {
            if let (Some(fi), Some(bi)) = (ld.front, ld.back) {
                let s1 = self.sidedefs[fi].sector;
                let s2 = self.sidedefs[bi].sector;
                if s1 == sector_idx && s2 != sector_idx {
                    best = best.min(self.sectors[s2].floor_h);
                } else if s2 == sector_idx && s1 != sector_idx {
                    best = best.min(self.sectors[s1].floor_h);
                }
            }
        }
        best
    }
}
