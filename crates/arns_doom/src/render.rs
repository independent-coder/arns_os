//! 320×200 Pure-Rust Software Doom Renderer (`0x00RRGGBB` output).
//!
//! Supports:
//! - Front-to-back BSP traversal (real WADs) and sorted-linedef traversal (demo map)
//! - Per-column `y_top`/`y_bot` portal clipping (`1`-sided walls + `2`-sided upper/lower portals)
//! - Perspective-correct WAD wall textures + procedural fallback textures when running standalone
//! - Perspective-correct floor & ceiling flat rendering (`F_SKY1` atmospheric sky gradient)
//! - Depth-buffered billboard sprites (`Thing`s: enemies, barrels, pickups)
//! - Weapon sprite with bobbing & muzzle flash + classic status bar + automap overlay (`Tab`/`M`).

use alloc::vec::Vec;
use libm::{cosf, sinf, sqrtf};

use crate::map::{DoomMap, Sidedef, Vertex};
use crate::wad::{Texture, Wad};

pub const VIEW_W: usize = 320;
pub const VIEW_H: usize = 200;
pub const PLAY_H: usize = 168; // Bottom 32 px = classic Doom status bar
const HALF_W: f32 = (VIEW_W as f32) * 0.5;
const HALF_H: f32 = (PLAY_H as f32) * 0.5;
const FOCAL: f32 = 160.0; // 90-degree horizontal FOV at 320px
const NEAR_Z: f32 = 4.0;

pub struct Camera {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub angle: f32,
    pub bob: f32,
    pub muzzle_flash: u8,
    pub recoil: f32,
}

pub struct HudInfo<'a> {
    pub map_name: &'a str,
    pub health: i32,
    pub ammo: i32,
    pub armor: i32,
    pub kills: u32,
    pub total_kills: u32,
    pub fps: u32,
    pub automap: bool,
}

struct RenderCtx<'a> {
    wad: &'a Wad,
    map: &'a DoomMap,
    fb: &'a mut [u32],
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    cos_a: f32,
    sin_a: f32,
    y_top: [i32; VIEW_W],
    y_bot: [i32; VIEW_W],
    z_buf: Vec<f32>,
    open_cols: usize,
}

pub fn render_frame(
    wad: &Wad,
    map: &DoomMap,
    cam: &Camera,
    hud: &HudInfo<'_>,
    fb: &mut [u32],
) {
    if fb.len() < VIEW_W * VIEW_H {
        return;
    }

    // Clear sky/background for playfield
    for y in 0..PLAY_H {
        let row = y * VIEW_W;
        let col = if y < PLAY_H / 2 {
            let t = (y * 255 / (PLAY_H / 2)) as u32;
            let r = 18 + (t * 44) / 255;
            let g = 16 + (t * 24) / 255;
            let b = 28 + (t * 36) / 255;
            (r << 16) | (g << 8) | b
        } else {
            0x0014_1418
        };
        fb[row..row + VIEW_W].fill(col);
    }

    let mut ctx = RenderCtx {
        wad,
        map,
        fb,
        cam_x: cam.x,
        cam_y: cam.y,
        cam_z: cam.z + cam.bob,
        cos_a: cosf(cam.angle),
        sin_a: sinf(cam.angle),
        y_top: [0; VIEW_W],
        y_bot: [PLAY_H as i32 - 1; VIEW_W],
        z_buf: alloc::vec![1e9; VIEW_W * PLAY_H],
        open_cols: VIEW_W,
    };

    if !map.nodes.is_empty() && !map.subsectors.is_empty() && !map.segs.is_empty() {
        let root = (map.nodes.len() - 1) as u16;
        ctx.traverse_bsp(root, 0);
    } else {
        ctx.render_linedefs_sorted();
    }

    ctx.render_sprites();
    draw_weapon(ctx.fb, cam.bob, cam.recoil, cam.muzzle_flash);
    if hud.automap {
        draw_automap(ctx.fb, map, cam);
    }
    draw_status_bar(ctx.fb, hud);
}

impl<'a> RenderCtx<'a> {
    fn traverse_bsp(&mut self, node_id: u16, depth: usize) {
        if self.open_cols == 0 || depth > 96 {
            return;
        }
        if (node_id & 0x8000) != 0 {
            let ss_idx = (node_id & 0x7FFF) as usize;
            if let Some(ss) = self.map.subsectors.get(ss_idx) {
                let first = ss.first_seg as usize;
                let end = (first + ss.num_segs as usize).min(self.map.segs.len());
                for si in first..end {
                    let seg = self.map.segs[si];
                    let v1 = self.map.vertices[seg.v1];
                    let v2 = self.map.vertices[seg.v2];
                    let ld = self.map.linedefs[seg.linedef];
                    let (front_opt, back_opt) = if seg.side == 0 {
                        (ld.front, ld.back)
                    } else {
                        (ld.back, ld.front)
                    };
                    if let Some(fi) = front_opt {
                        self.render_wall_seg(v1, v2, fi, back_opt, seg.offset);
                    }
                }
            }
            return;
        }
        let Some(nd) = self.map.nodes.get(node_id as usize) else {
            return;
        };
        let cross = (self.cam_x - nd.x) * nd.dy - (self.cam_y - nd.y) * nd.dx;
        if cross >= 0.0 {
            self.traverse_bsp(nd.right_child, depth + 1);
            if self.open_cols > 0 {
                self.traverse_bsp(nd.left_child, depth + 1);
            }
        } else {
            self.traverse_bsp(nd.left_child, depth + 1);
            if self.open_cols > 0 {
                self.traverse_bsp(nd.right_child, depth + 1);
            }
        }
    }

    fn render_linedefs_sorted(&mut self) {
        let mut order: Vec<(usize, f32)> = Vec::with_capacity(self.map.linedefs.len());
        for (i, ld) in self.map.linedefs.iter().enumerate() {
            let a = self.map.vertices[ld.v1];
            let b = self.map.vertices[ld.v2];
            let d = DoomMap::dist_point_seg(self.cam_x, self.cam_y, a, b);
            order.push((i, d));
        }
        order.sort_unstable_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(core::cmp::Ordering::Equal));

        for (i, _) in order {
            if self.open_cols == 0 {
                break;
            }
            let ld = self.map.linedefs[i];
            let v1 = self.map.vertices[ld.v1];
            let v2 = self.map.vertices[ld.v2];
            // Determine which side of the linedef the camera is on
            let cross = (self.cam_x - v1.x) * (v2.y - v1.y) - (self.cam_y - v1.y) * (v2.x - v1.x);
            if cross <= 0.0 {
                if let Some(fi) = ld.front {
                    self.render_wall_seg(v1, v2, fi, ld.back, 0.0);
                }
            } else if let Some(bi) = ld.back {
                self.render_wall_seg(v2, v1, bi, ld.front, 0.0);
            }
        }
    }

    fn world_to_cam(&self, v: Vertex) -> (f32, f32) {
        let dx = v.x - self.cam_x;
        let dy = v.y - self.cam_y;
        // z = forward depth, x = right screen axis
        let z = dx * self.cos_a + dy * self.sin_a;
        let x = dx * self.sin_a - dy * self.cos_a;
        (x, z)
    }

    fn render_wall_seg(
        &mut self,
        v1: Vertex,
        v2: Vertex,
        front_sd_idx: usize,
        back_sd_idx: Option<usize>,
        seg_u_off: f32,
    ) {
        let (mut x1, mut z1) = self.world_to_cam(v1);
        let (mut x2, mut z2) = self.world_to_cam(v2);

        if z1 <= NEAR_Z && z2 <= NEAR_Z {
            return;
        }

        let seg_len = sqrtf((v2.x - v1.x) * (v2.x - v1.x) + (v2.y - v1.y) * (v2.y - v1.y));
        let mut u1 = seg_u_off;
        let mut u2 = seg_u_off + seg_len;

        // Clip against near plane z = NEAR_Z
        if z1 < NEAR_Z {
            let t = (NEAR_Z - z1) / (z2 - z1);
            x1 += (x2 - x1) * t;
            u1 += (u2 - u1) * t;
            z1 = NEAR_Z;
        } else if z2 < NEAR_Z {
            let t = (NEAR_Z - z2) / (z1 - z2);
            x2 += (x1 - x2) * t;
            u2 += (u1 - u2) * t;
            z2 = NEAR_Z;
        }

        let sx1_f = HALF_W + (x1 * FOCAL) / z1;
        let sx2_f = HALF_W + (x2 * FOCAL) / z2;
        if sx1_f >= sx2_f {
            return; // Backface or zero-width
        }
        if sx2_f < 0.0 || sx1_f >= VIEW_W as f32 {
            return;
        }

        let x_start = (sx1_f as i32).max(0) as usize;
        let x_end = (sx2_f as i32).min(VIEW_W as i32 - 1) as usize;
        let inv_dx = 1.0 / (sx2_f - sx1_f).max(1e-4);

        let f_sd: &Sidedef = &self.map.sidedefs[front_sd_idx];
        let f_sec = &self.map.sectors[f_sd.sector];
        let b_sec = back_sd_idx.map(|bi| &self.map.sectors[self.map.sidedefs[bi].sector]);

        let is_sky_ceil = f_sec.ceil_tex.starts_with("F_SKY");
        let f_ceil_rel = f_sec.ceil_h - self.cam_z;
        let f_floor_rel = f_sec.floor_h - self.cam_z;

        let mid_tex = self.wad.textures.get(&f_sd.mid_tex);
        let upper_tex = self.wad.textures.get(&f_sd.upper_tex);
        let lower_tex = self.wad.textures.get(&f_sd.lower_tex);
        let floor_flat = self.wad.flats.get(&f_sec.floor_tex).map(|v| v.as_slice());
        let ceil_flat = self.wad.flats.get(&f_sec.ceil_tex).map(|v| v.as_slice());

        let inv_z1 = 1.0 / z1;
        let inv_z2 = 1.0 / z2;
        let u1_z = u1 * inv_z1;
        let u2_z = u2 * inv_z2;

        for x in x_start..=x_end {
            if self.y_top[x] > self.y_bot[x] {
                continue;
            }
            let t = ((x as f32 - sx1_f) * inv_dx).clamp(0.0, 1.0);
            let inv_z = inv_z1 + (inv_z2 - inv_z1) * t;
            let z = 1.0 / inv_z;
            let u = (u1_z + (u2_z - u1_z) * t) * z + f_sd.x_off;

            let top_clip = self.y_top[x];
            let bot_clip = self.y_bot[x];

            let y_ceil_f = HALF_H - (f_ceil_rel * FOCAL) * inv_z;
            let y_floor_f = HALF_H - (f_floor_rel * FOCAL) * inv_z;
            let y_ceil = (y_ceil_f as i32).clamp(top_clip, bot_clip + 1);
            let y_floor = (y_floor_f as i32).clamp(top_clip - 1, bot_clip);

            // 1. Ceiling span (top_clip .. y_ceil)
            if y_ceil > top_clip && !is_sky_ceil {
                self.draw_flat_col(x, top_clip, y_ceil - 1, f_ceil_rel, f_sec.light, ceil_flat, true);
            }

            // 2. Floor span (y_floor + 1 ..= bot_clip)
            if y_floor < bot_clip {
                self.draw_flat_col(x, y_floor + 1, bot_clip, f_floor_rel, f_sec.light, floor_flat, false);
            }

            if let Some(bs) = b_sec {
                // 2-sided portal
                let b_ceil_rel = bs.ceil_h - self.cam_z;
                let b_floor_rel = bs.floor_h - self.cam_z;
                let y_bceil = ((HALF_H - (b_ceil_rel * FOCAL) * inv_z) as i32).clamp(y_ceil, bot_clip + 1);
                let y_bfloor = ((HALF_H - (b_floor_rel * FOCAL) * inv_z) as i32).clamp(top_clip - 1, y_floor);

                if bs.ceil_h < f_sec.ceil_h && y_bceil > y_ceil && !(is_sky_ceil && bs.ceil_tex.starts_with("F_SKY")) {
                    self.draw_wall_col(
                        x, y_ceil, y_bceil - 1, y_ceil_f, y_floor_f,
                        f_sec.ceil_h - f_sec.floor_h, u, f_sd.y_off, f_sec.light, z,
                        upper_tex, &f_sd.upper_tex,
                    );
                }
                if bs.floor_h > f_sec.floor_h && y_floor > y_bfloor {
                    self.draw_wall_col(
                        x, y_bfloor + 1, y_floor, y_ceil_f, y_floor_f,
                        f_sec.ceil_h - f_sec.floor_h, u, f_sd.y_off, f_sec.light, z,
                        lower_tex, &f_sd.lower_tex,
                    );
                }

                let new_top = y_ceil.max(y_bceil).max(top_clip);
                let new_bot = y_floor.min(y_bfloor).min(bot_clip);
                self.y_top[x] = new_top;
                self.y_bot[x] = new_bot;
                if new_top > new_bot {
                    self.open_cols = self.open_cols.saturating_sub(1);
                }
            } else {
                // 1-sided solid wall
                if y_floor >= y_ceil {
                    self.draw_wall_col(
                        x, y_ceil, y_floor, y_ceil_f, y_floor_f,
                        f_sec.ceil_h - f_sec.floor_h, u, f_sd.y_off, f_sec.light, z,
                        mid_tex, &f_sd.mid_tex,
                    );
                }
                self.y_top[x] = PLAY_H as i32;
                self.y_bot[x] = -1;
                self.open_cols = self.open_cols.saturating_sub(1);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_wall_col(
        &mut self,
        x: usize,
        y0: i32,
        y1: i32,
        y_ceil_f: f32,
        y_floor_f: f32,
        wall_h: f32,
        u: f32,
        v_off: f32,
        light: u8,
        z: f32,
        tex: Option<&Texture>,
        tex_name: &str,
    ) {
        let span = (y_floor_f - y_ceil_f).max(1.0);
        let v_step = wall_h / span;
        let y0c = y0.max(0) as usize;
        let y1c = y1.min(PLAY_H as i32 - 1) as usize;
        let ui = (u as i32).rem_euclid(128) as usize;

        if let Some(t) = tex {
            let tx = (u as i32).rem_euclid(t.width as i32) as usize;
            let col_base = tx * t.height;
            let mut v = (y0c as f32 - y_ceil_f) * v_step + v_off;
            for y in y0c..=y1c {
                let ty = (v as i32).rem_euclid(t.height as i32) as usize;
                let pidx = t.cols[col_base + ty];
                let idx = y * VIEW_W + x;
                self.fb[idx] = self.wad.shade_color(pidx, light, z);
                self.z_buf[idx] = z;
                v += v_step;
            }
        } else {
            // Procedural techbase wall texture when no WAD texture is present
            let theme = hash_name(tex_name);
            let mut v = (y0c as f32 - y_ceil_f) * v_step + v_off;
            for y in y0c..=y1c {
                let vi = (v as i32).rem_euclid(64) as usize;
                let border = (ui & 31) == 0 || (vi & 31) == 0;
                let rivet = ((ui & 31) == 4 || (ui & 31) == 27) && ((vi & 31) == 4 || (vi & 31) == 27);
                let base_ramp: usize = match theme % 4 {
                    0 => 20, // warm tan/stone
                    1 => 52, // tech slate metal
                    2 => 84, // crimson hell
                    _ => 148,// amber/brass
                };
                let shade = if border {
                    base_ramp
                } else if rivet {
                    base_ramp + 22
                } else {
                    base_ramp + 8 + (((ui ^ vi) >> 2) & 7)
                };
                let idx = y * VIEW_W + x;
                self.fb[idx] = self.wad.shade_color(shade as u8, light, z);
                self.z_buf[idx] = z;
                v += v_step;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_flat_col(
        &mut self,
        x: usize,
        y0: i32,
        y1: i32,
        rel_h: f32,
        light: u8,
        flat: Option<&[u8]>,
        is_ceil: bool,
    ) {
        let y0c = y0.max(0) as usize;
        let y1c = y1.min(PLAY_H as i32 - 1) as usize;
        let ray_x_cam = (x as f32 - HALF_W) / FOCAL;
        // World-space ray direction for column x
        let dir_x = self.cos_a + ray_x_cam * self.sin_a;
        let dir_y = self.sin_a - ray_x_cam * self.cos_a;

        for y in y0c..=y1c {
            let dy = (HALF_H - y as f32).abs().max(0.5);
            let dist = (rel_h.abs() * FOCAL) / dy;
            let wx = self.cam_x + dir_x * dist;
            let wy = self.cam_y + dir_y * dist;
            let fx = (wx as i32).rem_euclid(64) as usize;
            let fy = (wy as i32).rem_euclid(64) as usize;
            let pidx = if let Some(fl) = flat {
                fl[(fy << 6) | fx]
            } else if is_ceil {
                let grid = ((fx & 31) == 0 || (fy & 31) == 0) as u8;
                52 + grid * 10 + (((fx ^ fy) >> 4) as u8 & 3)
            } else {
                let tile = (((fx >> 5) ^ (fy >> 5)) & 1) as u8;
                22 + tile * 6 + (((fx & 15) == 0 || (fy & 15) == 0) as u8) * 4
            };
            let idx = y * VIEW_W + x;
            self.fb[idx] = self.wad.shade_color(pidx, light, dist);
            self.z_buf[idx] = dist;
        }
    }

    fn render_sprites(&mut self) {
        let mut list: Vec<(usize, f32, f32)> = Vec::new();
        for (i, th) in self.map.things.iter().enumerate() {
            if !th.alive {
                continue;
            }
            let (cx, cz) = self.world_to_cam(Vertex { x: th.x, y: th.y });
            if cz > NEAR_Z + 4.0 {
                list.push((i, cx, cz));
            }
        }
        // Back-to-front sort for sprites
        list.sort_unstable_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(core::cmp::Ordering::Equal));

        for (idx, cx, cz) in list {
            let th = self.map.things[idx];
            let sec = self.map.sector_at(th.x, th.y);
            let floor_h = self.map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
            let light = self.map.sectors.get(sec).map(|s| s.light).unwrap_or(180);

            let (spr_h, spr_w, body_col, eye_col, has_eyes) = match th.kind {
                3001 => (54.0, 28.0, 0x00A8_5832u32, 0x00FF_3020u32, true),  // Imp
                3004 | 9 => (52.0, 24.0, 0x006A_7A54u32, 0x00FF_D040u32, true), // Trooper / Sgt
                3002 | 58 => (56.0, 36.0, 0x00C8_5868u32, 0x00FF_FF40u32, true), // Pinky
                3005 => (58.0, 44.0, 0x00D8_2828u32, 0x0040_FF60u32, true),  // Cacodemon
                2035 => (34.0, 20.0, 0x0038_9838u32, 0x0070_FF50u32, false), // Barrel
                2014 | 2015 => (16.0, 14.0, 0x0038_B878u32, 0x0080_FFE0u32, false), // Health/Armor bonus
                2012 | 2011 | 2018 | 2019 => (18.0, 20.0, 0x00D8_D8E4u32, 0x00E0_2020u32, false), // Medkit/Armor
                2001..=2008 | 2046..=2049 => (16.0, 22.0, 0x00B8_9040u32, 0x00FF_E070u32, false), // Weapons/Ammo
                _ => (20.0, 14.0, 0x0088_8C98u32, 0x00C0_C8D8u32, false),    // Props/decor
            };

            let inv_z = 1.0 / cz;
            let sx_center = HALF_W + (cx * FOCAL) * inv_z;
            let h_px = (spr_h * FOCAL * inv_z) as i32;
            let w_px = (spr_w * FOCAL * inv_z) as i32;
            if h_px < 2 || w_px < 2 {
                continue;
            }
            let y_bot = (HALF_H - ((floor_h - self.cam_z) * FOCAL) * inv_z) as i32;
            let y_top = y_bot - h_px;
            let x0 = (sx_center as i32 - w_px / 2).max(0);
            let x1 = (sx_center as i32 + w_px / 2).min(VIEW_W as i32 - 1);
            let y0 = y_top.max(0);
            let y1 = y_bot.min(PLAY_H as i32 - 1);

            let atten = ((light as f32 / 255.0) / (1.0 + cz * 0.0028)).clamp(0.18, 1.0);
            let shade = |c: u32| -> u32 {
                let r = ((((c >> 16) & 0xFF) as f32) * atten) as u32;
                let g = ((((c >> 8) & 0xFF) as f32) * atten) as u32;
                let b = (((c & 0xFF) as f32) * atten) as u32;
                (r << 16) | (g << 8) | b
            };
            let bc = shade(body_col);
            let ec = shade(eye_col);
            let dc = shade(body_col >> 1 & 0x007F_7F7F);

            for sx in x0..=x1 {
                let nx = ((sx - (sx_center as i32 - w_px / 2)) as f32) / (w_px as f32) - 0.5;
                for sy in y0..=y1 {
                    let pidx = (sy as usize) * VIEW_W + sx as usize;
                    if cz >= self.z_buf[pidx] {
                        continue;
                    }
                    let ny = ((sy - y_top) as f32) / (h_px as f32);
                    // Rounded silhouette
                    let dx = nx * 2.0;
                    let dy = (ny - 0.45) * 1.9;
                    if dx * dx + dy * dy > 1.05 && ny < 0.85 {
                        continue;
                    }
                    let is_eye = has_eyes && ny > 0.22 && ny < 0.34 && (nx.abs() > 0.10 && nx.abs() < 0.26);
                    let col = if is_eye {
                        ec
                    } else if nx.abs() > 0.32 || ny > 0.82 {
                        dc
                    } else {
                        bc
                    };
                    self.fb[pidx] = col;
                }
            }
        }
    }
}

fn hash_name(s: &str) -> usize {
    let mut h = 5381usize;
    for b in s.bytes() {
        h = h.wrapping_mul(33).wrapping_add(b as usize);
    }
    h
}

fn draw_weapon(fb: &mut [u32], bob: f32, recoil: f32, muzzle_flash: u8) {
    let bx = (VIEW_W as i32 / 2) + (bob * 2.2) as i32;
    let by = PLAY_H as i32 + (recoil * 12.0) as i32 + (bob.abs() * 1.5) as i32;

    if muzzle_flash > 0 {
        let fy = (by - 58).max(8);
        for dy in -14i32..=14 {
            for dx in -16i32..=16 {
                let d2 = dx * dx + dy * dy;
                if d2 < 210 {
                    let px = bx + dx;
                    let py = fy + dy;
                    if px >= 0 && px < VIEW_W as i32 && py >= 0 && py < PLAY_H as i32 {
                        fb[(py as usize) * VIEW_W + px as usize] =
                            if d2 < 75 { 0x00FF_FFCC } else { 0x00FF_9922 };
                    }
                }
            }
        }
    }

    // Classic centered pistol/shotgun barrel & grip
    let barrel_w = 18i32;
    let barrel_h = 46i32;
    for dy in 0..barrel_h {
        let py = by - barrel_h + dy;
        if py < 0 || py >= PLAY_H as i32 {
            continue;
        }
        let half = (barrel_w / 2) + (dy / 10);
        for dx in -half..=half {
            let px = bx + dx;
            if px >= 0 && px < VIEW_W as i32 {
                let col = if dx.abs() <= 2 && dy < 8 {
                    0x0018_181E
                } else if dx < -half + 3 {
                    0x0078_7E8A
                } else if dx > half - 3 {
                    0x002E_323C
                } else if dy > 30 {
                    0x005A_3A24
                } else {
                    0x004E_5462
                };
                fb[(py as usize) * VIEW_W + px as usize] = col;
            }
        }
    }

    // Crosshair
    let cx = VIEW_W / 2;
    let cy = PLAY_H / 2;
    for d in -3i32..=3 {
        if d.abs() >= 1 {
            fb[cy * VIEW_W + (cx as i32 + d) as usize] = 0x0080_FF80;
            fb[(cy as i32 + d) as usize * VIEW_W + cx] = 0x0080_FF80;
        }
    }
}

fn draw_automap(fb: &mut [u32], map: &DoomMap, cam: &Camera) {
    let mw = 96usize;
    let mh = 76usize;
    let ox = VIEW_W - mw - 6;
    let oy = 6usize;
    for y in oy..oy + mh {
        let row = y * VIEW_W;
        for x in ox..ox + mw {
            fb[row + x] = 0x000A_0E16;
        }
    }
    let scale = 0.085f32;
    let cx = (ox + mw / 2) as i32;
    let cy = (oy + mh / 2) as i32;
    for ld in &map.linedefs {
        let a = map.vertices[ld.v1];
        let b = map.vertices[ld.v2];
        let x0 = cx + ((a.x - cam.x) * scale) as i32;
        let y0 = cy - ((a.y - cam.y) * scale) as i32;
        let x1 = cx + ((b.x - cam.x) * scale) as i32;
        let y1 = cy - ((b.y - cam.y) * scale) as i32;
        let col = if ld.back.is_none() { 0x00E0_4848 } else { 0x00A0_8040 };
        draw_line_clipped(fb, x0, y0, x1, y1, ox as i32, oy as i32, (ox + mw - 1) as i32, (oy + mh - 1) as i32, col);
    }
    // Player dot
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            fb[(cy + dy) as usize * VIEW_W + (cx + dx) as usize] = 0x0060_FF80;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line_clipped(
    fb: &mut [u32],
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
    col: u32,
) {
    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    for _ in 0..256 {
        if x0 >= min_x && x0 <= max_x && y0 >= min_y && y0 <= max_y {
            fb[y0 as usize * VIEW_W + x0 as usize] = col;
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn draw_status_bar(fb: &mut [u32], hud: &HudInfo<'_>) {
    for y in PLAY_H..VIEW_H {
        let row = y * VIEW_W;
        let bg = if y == PLAY_H {
            0x0078_7882
        } else if y == PLAY_H + 1 {
            0x0052_525C
        } else {
            0x0034_343C
        };
        fb[row..row + VIEW_W].fill(bg);
    }

    draw_mini_str(fb, 8, PLAY_H + 5, "AMMO", 0x00C8_C8D0);
    draw_mini_num(fb, 10, PLAY_H + 15, hud.ammo.max(0) as u32, 0x00E8_3830);

    draw_mini_str(fb, 66, PLAY_H + 5, "HEALTH", 0x00C8_C8D0);
    draw_mini_num(fb, 72, PLAY_H + 15, hud.health.max(0) as u32, 0x00E8_3830);

    draw_mini_str(fb, 134, PLAY_H + 5, "ARMOR", 0x00C8_C8D0);
    draw_mini_num(fb, 138, PLAY_H + 15, hud.armor.max(0) as u32, 0x00E8_C830);

    draw_mini_str(fb, 198, PLAY_H + 5, hud.map_name, 0x007A_A2F7);
    draw_mini_str(fb, 198, PLAY_H + 15, "KILLS", 0x00A0_A8B8);
    draw_mini_num(fb, 234, PLAY_H + 15, hud.kills, 0x0080_FF90);

    draw_mini_str(fb, 276, PLAY_H + 5, "FPS", 0x00A0_A8B8);
    draw_mini_num(fb, 276, PLAY_H + 15, hud.fps, 0x009E_CE6A);
}

fn draw_mini_num(fb: &mut [u32], x: usize, y: usize, mut n: u32, col: u32) {
    let mut buf = [0u8; 10];
    let mut len = 0usize;
    if n == 0 {
        buf[0] = b'0';
        len = 1;
    } else {
        while n > 0 && len < 10 {
            buf[len] = b'0' + (n % 10) as u8;
            n /= 10;
            len += 1;
        }
        buf[..len].reverse();
    }
    let s = core::str::from_utf8(&buf[..len]).unwrap_or("0");
    draw_mini_str(fb, x, y, s, col);
}

fn draw_mini_str(fb: &mut [u32], mut x: usize, y: usize, s: &str, col: u32) {
    for b in s.bytes() {
        let g = mini_glyph(b.to_ascii_uppercase());
        for row in 0..5usize {
            let bits = g[row];
            let py = y + row * 2;
            if py + 1 >= VIEW_H {
                break;
            }
            for col_i in 0..3usize {
                if (bits & (1 << (2 - col_i))) != 0 {
                    let px = x + col_i * 2;
                    if px + 1 < VIEW_W {
                        fb[py * VIEW_W + px] = col;
                        fb[py * VIEW_W + px + 1] = col;
                        fb[(py + 1) * VIEW_W + px] = col;
                        fb[(py + 1) * VIEW_W + px + 1] = col;
                    }
                }
            }
        }
        x += 7;
        if x + 6 >= VIEW_W {
            break;
        }
    }
}

fn mini_glyph(c: u8) -> [u8; 5] {
    match c {
        b'0' => [7, 5, 5, 5, 7],
        b'1' => [2, 6, 2, 2, 7],
        b'2' => [7, 1, 7, 4, 7],
        b'3' => [7, 1, 7, 1, 7],
        b'4' => [5, 5, 7, 1, 1],
        b'5' => [7, 4, 7, 1, 7],
        b'6' => [7, 4, 7, 5, 7],
        b'7' => [7, 1, 2, 2, 2],
        b'8' => [7, 5, 7, 5, 7],
        b'9' => [7, 5, 7, 1, 7],
        b'A' => [2, 5, 7, 5, 5],
        b'B' => [6, 5, 6, 5, 6],
        b'C' => [7, 4, 4, 4, 7],
        b'D' => [6, 5, 5, 5, 6],
        b'E' => [7, 4, 6, 4, 7],
        b'F' => [7, 4, 6, 4, 4],
        b'G' => [7, 4, 5, 5, 7],
        b'H' => [5, 5, 7, 5, 5],
        b'I' => [7, 2, 2, 2, 7],
        b'K' => [5, 5, 6, 5, 5],
        b'L' => [4, 4, 4, 4, 7],
        b'M' => [5, 7, 7, 5, 5],
        b'N' => [5, 7, 7, 7, 5],
        b'O' => [7, 5, 5, 5, 7],
        b'P' => [7, 5, 7, 4, 4],
        b'R' => [6, 5, 6, 5, 5],
        b'S' => [7, 4, 7, 1, 7],
        b'T' => [7, 2, 2, 2, 2],
        b'U' => [5, 5, 5, 5, 7],
        b'V' => [5, 5, 5, 5, 2],
        b'W' => [5, 5, 7, 7, 5],
        b'X' => [5, 5, 2, 5, 5],
        b'Y' => [5, 5, 2, 2, 2],
        b'-' => [0, 0, 7, 0, 0],
        _ => [0, 0, 0, 0, 0],
    }
}
