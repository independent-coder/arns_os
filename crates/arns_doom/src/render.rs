//! Dynamic-Resolution Pure-Rust Software Doom Renderer (`320×200` up to `1920×1080`, `0x00RRGGBB`).
//!
//! Supports:
//! - Front-to-back BSP traversal (real WADs) and sorted-linedef traversal (demo map)
//! - Per-column `y_top`/`y_bot` portal clipping (`1`-sided walls + `2`-sided upper/lower portals)
//! - Perspective-correct WAD wall textures + procedural fallback textures
//! - Perspective-correct floor & ceiling flats (`F_SKY1` atmospheric sky gradient)
//! - 2D per-pixel Z-buffered real WAD sprites (`S_START`..`S_END`) + procedural fallback
//! - Real WAD pistol sprite (`PISGA0`/`PISGB0`/`PISFA0`) + scaled status bar & automap.

use alloc::vec::Vec;
use libm::{cosf, sinf, sqrtf};

use crate::WeaponKind;
use crate::map::{DoomMap, Projectile, Sidedef, Vertex};
use crate::wad::{Sprite, Texture, Wad};

pub const VIEW_W: usize = 320;
pub const VIEW_H: usize = 200;
const NEAR_Z: f32 = 4.0;

pub struct Camera {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub angle: f32,
    pub bob: f32,
    pub muzzle_flash: u8,
    pub recoil: f32,
    pub weapon: WeaponKind,
    pub damage_flash: f32,
    pub pickup_flash: f32,
}

pub struct HudInfo<'a> {
    pub map_name: &'a str,
    pub weapon_name: &'a str,
    pub health: i32,
    pub ammo: i32,
    pub armor: i32,
    pub keys: [bool; 3],
    pub kills: u32,
    pub total_kills: u32,
    pub fps: u32,
    pub automap: bool,
    pub dead: bool,
    pub level_complete: bool,
    pub msg: &'a str,
}

pub struct RenderBuffers {
    pub w: usize,
    pub play_h: usize,
    pub y_top: Vec<i32>,
    pub y_bot: Vec<i32>,
    pub z_buf: Vec<u16>,
    pub inv_dy: Vec<f32>,
}

impl RenderBuffers {
    pub fn new() -> Self {
        Self {
            w: 0,
            play_h: 0,
            y_top: Vec::new(),
            y_bot: Vec::new(),
            z_buf: Vec::new(),
            inv_dy: Vec::new(),
        }
    }

    pub fn prepare(&mut self, view_w: usize, play_h: usize, half_h: f32, focal: f32) {
        if self.w != view_w || self.play_h != play_h {
            self.w = view_w;
            self.play_h = play_h;
            self.y_top.resize(view_w, 0);
            self.y_bot.resize(view_w, play_h as i32 - 1);
            self.z_buf.resize(view_w * play_h, u16::MAX);
            self.inv_dy.resize(play_h, 0.0);
            for y in 0..play_h {
                let dy = (half_h - y as f32).abs().max(0.5);
                self.inv_dy[y] = focal / dy;
            }
        }
        self.y_top.fill(0);
        self.y_bot.fill(play_h as i32 - 1);
        self.z_buf.fill(u16::MAX);
    }
}

struct RenderCtx<'a> {
    wad: &'a Wad,
    map: &'a DoomMap,
    fb: &'a mut [u32],
    w: usize,
    h: usize,
    play_h: usize,
    half_w: f32,
    half_h: f32,
    focal: f32,
    cam_x: f32,
    cam_y: f32,
    cam_z: f32,
    cos_a: f32,
    sin_a: f32,
    y_top: &'a mut [i32],
    y_bot: &'a mut [i32],
    z_buf: &'a mut [u16],
    inv_dy: &'a [f32],
    open_cols: usize,
}

pub fn render_frame(
    wad: &Wad,
    map: &DoomMap,
    projectiles: &[Projectile],
    cam: &Camera,
    hud: &HudInfo<'_>,
    fb: &mut [u32],
) {
    let mut rbuf = RenderBuffers::new();
    render_frame_at_buffered(wad, map, projectiles, cam, hud, fb, VIEW_W, VIEW_H, &mut rbuf);
}

pub fn render_frame_at(
    wad: &Wad,
    map: &DoomMap,
    projectiles: &[Projectile],
    cam: &Camera,
    hud: &HudInfo<'_>,
    fb: &mut [u32],
    view_w: usize,
    view_h: usize,
) {
    let mut rbuf = RenderBuffers::new();
    render_frame_at_buffered(wad, map, projectiles, cam, hud, fb, view_w, view_h, &mut rbuf);
}

#[allow(clippy::too_many_arguments)]
pub fn render_frame_at_buffered(
    wad: &Wad,
    map: &DoomMap,
    projectiles: &[Projectile],
    cam: &Camera,
    hud: &HudInfo<'_>,
    fb: &mut [u32],
    view_w: usize,
    view_h: usize,
    rbuf: &mut RenderBuffers,
) {
    if view_w < 64 || view_h < 64 || fb.len() < view_w * view_h {
        return;
    }

    let play_h = ((view_h * 168) / 200).max(32);
    let half_h = (play_h as f32) * 0.5;
    let focal = (view_w as f32) * 0.5;
    rbuf.prepare(view_w, play_h, half_h, focal);

    // Draw real Doom SKY1/SKY2/SKY3 texture scrolling with camera yaw (fixed-point, zero per-pixel div)
    let half_play = (play_h / 2).max(1);
    let sky_tex = wad
        .textures
        .get("SKY1")
        .or_else(|| wad.textures.get("SKY2"))
        .or_else(|| wad.textures.get("SKY3"));
    if let Some(sky) = sky_tex {
        let sw = sky.width;
        let sh = sky.height;
        let yaw_px = ((-cam.angle) * (sw as f32) * 2.0 / core::f32::consts::TAU) as i32;
        let x_step_fp = ((sw as u32) << 16) / (view_w as u32).max(1);
        let sw_mask = if sw.is_power_of_two() { Some(sw - 1) } else { None };
        for y in 0..half_play {
            let ty = ((y * sh) / half_play).min(sh - 1);
            let row = y * view_w;
            let mut x_fp = 0u32;
            for x in 0..view_w {
                let raw_tx = yaw_px + (x_fp >> 16) as i32;
                let tx = match sw_mask {
                    Some(m) => (raw_tx as usize) & m,
                    None => raw_tx.rem_euclid(sw as i32) as usize,
                };
                let pidx = sky.cols[tx * sh + ty];
                fb[row + x] = wad.palette[pidx as usize];
                x_fp = x_fp.wrapping_add(x_step_fp);
            }
        }
        for y in half_play..play_h {
            let row = y * view_w;
            fb[row..row + view_w].fill(0x0014_1418);
        }
    } else {
        for y in 0..play_h {
            let row = y * view_w;
            let col = if y < half_play {
                let t = (y * 255 / half_play) as u32;
                let r = 18 + (t * 44) / 255;
                let g = 16 + (t * 24) / 255;
                let b = 28 + (t * 36) / 255;
                (r << 16) | (g << 8) | b
            } else {
                0x0014_1418
            };
            fb[row..row + view_w].fill(col);
        }
    }

    let mut ctx = RenderCtx {
        wad,
        map,
        fb,
        w: view_w,
        h: view_h,
        play_h,
        half_w: (view_w as f32) * 0.5,
        half_h,
        focal,
        cam_x: cam.x,
        cam_y: cam.y,
        cam_z: cam.z + cam.bob,
        cos_a: cosf(cam.angle),
        sin_a: sinf(cam.angle),
        y_top: &mut rbuf.y_top,
        y_bot: &mut rbuf.y_bot,
        z_buf: &mut rbuf.z_buf,
        inv_dy: &rbuf.inv_dy,
        open_cols: view_w,
    };

    if !map.nodes.is_empty() && !map.subsectors.is_empty() && !map.segs.is_empty() {
        let root = (map.nodes.len() - 1) as u16;
        ctx.traverse_bsp(root, 0);
    } else {
        ctx.render_linedefs_sorted();
    }

    ctx.render_sprites(projectiles);
    let w = ctx.w;
    let h = ctx.h;
    if !hud.dead {
        draw_weapon(ctx.fb, w, play_h, wad, cam);
    }
    if cam.damage_flash > 0.02 || cam.pickup_flash > 0.02 {
        apply_screen_tint(ctx.fb, w, play_h, cam.damage_flash, cam.pickup_flash);
    }
    crate::hud::draw_doom_hud(ctx.fb, w, h, play_h, map, cam, hud);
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

        let sx1_f = self.half_w + (x1 * self.focal) / z1;
        let sx2_f = self.half_w + (x2 * self.focal) / z2;
        if sx1_f >= sx2_f || sx2_f < 0.0 || sx1_f >= self.w as f32 {
            return;
        }

        let x_start = (sx1_f as i32).max(0) as usize;
        let x_end = (sx2_f as i32).min(self.w as i32 - 1) as usize;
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

            let y_ceil_f = self.half_h - (f_ceil_rel * self.focal) * inv_z;
            let y_floor_f = self.half_h - (f_floor_rel * self.focal) * inv_z;
            let y_ceil = (y_ceil_f as i32).clamp(top_clip, bot_clip + 1);
            let y_floor = (y_floor_f as i32).clamp(top_clip - 1, bot_clip);

            if y_ceil > top_clip && !is_sky_ceil {
                self.draw_flat_col(x, top_clip, y_ceil - 1, f_ceil_rel, f_sec.light, ceil_flat, true);
            }
            if y_floor < bot_clip {
                self.draw_flat_col(x, y_floor + 1, bot_clip, f_floor_rel, f_sec.light, floor_flat, false);
            }

            if let Some(bs) = b_sec {
                let b_ceil_rel = bs.ceil_h - self.cam_z;
                let b_floor_rel = bs.floor_h - self.cam_z;
                let y_bceil = ((self.half_h - (b_ceil_rel * self.focal) * inv_z) as i32).clamp(y_ceil, bot_clip + 1);
                let y_bfloor = ((self.half_h - (b_floor_rel * self.focal) * inv_z) as i32).clamp(top_clip - 1, y_floor);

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
                if y_floor >= y_ceil {
                    self.draw_wall_col(
                        x, y_ceil, y_floor, y_ceil_f, y_floor_f,
                        f_sec.ceil_h - f_sec.floor_h, u, f_sd.y_off, f_sec.light, z,
                        mid_tex, &f_sd.mid_tex,
                    );
                }
                self.y_top[x] = self.play_h as i32;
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
        let y1c = y1.min(self.play_h as i32 - 1) as usize;
        if y0c > y1c {
            return;
        }
        let w = self.w;
        // Precompute shaded palette & u16 depth ONCE per wall column!
        let pal = self.wad.shade_row(light, z);
        let z16 = (z as u32).min(65534) as u16;
        let mut idx = y0c * w + x;

        if let Some(t) = tex {
            let th = t.height;
            let tx = (u as i32).rem_euclid(t.width as i32) as usize;
            let col = &t.cols[tx * th..tx * th + th];
            let mut v_fp = (((y0c as f32 - y_ceil_f) * v_step + v_off) * 65536.0) as i32;
            let v_step_fp = (v_step * 65536.0) as i32;
            if th.is_power_of_two() {
                let mask = th - 1;
                for _ in y0c..=y1c {
                    let ty = ((v_fp >> 16) as usize) & mask;
                    self.fb[idx] = pal[col[ty] as usize];
                    self.z_buf[idx] = z16;
                    idx += w;
                    v_fp = v_fp.wrapping_add(v_step_fp);
                }
            } else {
                let th_i = th as i32;
                for _ in y0c..=y1c {
                    let ty = (v_fp >> 16).rem_euclid(th_i) as usize;
                    self.fb[idx] = pal[col[ty] as usize];
                    self.z_buf[idx] = z16;
                    idx += w;
                    v_fp = v_fp.wrapping_add(v_step_fp);
                }
            }
        } else {
            let ui = (u as i32 & 127) as usize;
            let theme = hash_name(tex_name);
            let base_ramp: usize = match theme % 4 {
                0 => 20,
                1 => 52,
                2 => 84,
                _ => 148,
            };
            let mut v_fp = (((y0c as f32 - y_ceil_f) * v_step + v_off) * 65536.0) as i32;
            let v_step_fp = (v_step * 65536.0) as i32;
            for _ in y0c..=y1c {
                let vi = ((v_fp >> 16) as usize) & 63;
                let border = (ui & 31) == 0 || (vi & 31) == 0;
                let rivet = ((ui & 31) == 4 || (ui & 31) == 27) && ((vi & 31) == 4 || (vi & 31) == 27);
                let shade = if border {
                    base_ramp
                } else if rivet {
                    base_ramp + 22
                } else {
                    base_ramp + 8 + (((ui ^ vi) >> 2) & 7)
                };
                self.fb[idx] = pal[shade];
                self.z_buf[idx] = z16;
                idx += w;
                v_fp = v_fp.wrapping_add(v_step_fp);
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
        let y1c = y1.min(self.play_h as i32 - 1) as usize;
        if y0c > y1c {
            return;
        }
        let ray_x_cam = (x as f32 - self.half_w) / self.focal;
        let dir_x = self.cos_a + ray_x_cam * self.sin_a;
        let dir_y = self.sin_a - ray_x_cam * self.cos_a;
        let rel_h_abs = rel_h.abs();
        let base_dark = (255u16.saturating_sub(light as u16) >> 3) as i32;
        let w = self.w;
        let cam_x = self.cam_x;
        let cam_y = self.cam_y;
        let shaded_pal = &self.wad.shaded_pal;
        let inv_dy = self.inv_dy;
        let mut idx = y0c * w + x;

        if let Some(fl) = flat {
            for y in y0c..=y1c {
                let dist = rel_h_abs * inv_dy[y];
                let fx = ((cam_x + dir_x * dist) as i32 & 63) as usize;
                let fy = ((cam_y + dir_y * dist) as i32 & 63) as usize;
                let pidx = fl[(fy << 6) | fx] as usize;
                let cmap_idx = (base_dark + (dist * 0.012) as i32).clamp(0, 31) as usize;
                self.fb[idx] = shaded_pal[cmap_idx][pidx];
                self.z_buf[idx] = (dist as u32).min(65534) as u16;
                idx += w;
            }
        } else {
            for y in y0c..=y1c {
                let dist = rel_h_abs * inv_dy[y];
                let fx = ((cam_x + dir_x * dist) as i32 & 63) as usize;
                let fy = ((cam_y + dir_y * dist) as i32 & 63) as usize;
                let pidx = if is_ceil {
                    let grid = ((fx & 31) == 0 || (fy & 31) == 0) as usize;
                    52 + grid * 10 + (((fx ^ fy) >> 4) & 3)
                } else {
                    let tile = (((fx >> 5) ^ (fy >> 5)) & 1) as usize;
                    22 + tile * 6 + (((fx & 15) == 0 || (fy & 15) == 0) as usize) * 4
                };
                let cmap_idx = (base_dark + (dist * 0.012) as i32).clamp(0, 31) as usize;
                self.fb[idx] = shaded_pal[cmap_idx][pidx];
                self.z_buf[idx] = (dist as u32).min(65534) as u16;
                idx += w;
            }
        }
    }

    fn render_sprites(&mut self, projectiles: &[Projectile]) {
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
        list.sort_unstable_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(core::cmp::Ordering::Equal));

        let w = self.w;
        let play_h = self.play_h;

        for (idx, cx, cz) in list {
            let th = self.map.things[idx];
            let sec = self.map.sector_at(th.x, th.y);
            let floor_h = self.map.sectors.get(sec).map(|s| s.floor_h).unwrap_or(0.0);
            let light = self.map.sectors.get(sec).map(|s| s.light).unwrap_or(180);

            let inv_z = 1.0 / cz;
            let cz16 = (cz as u32).min(65534) as u16;
            let sx_center = self.half_w + (cx * self.focal) * inv_z;
            let y_bot = (self.half_h - ((floor_h - self.cam_z) * self.focal) * inv_z) as i32;

            // Real WAD animated sprite path!
            if let Some(spr) = self.wad.sprite_for_thing_state(th.kind, th.anim_state, th.frame) {
                let spr_h = spr.height as f32;
                let spr_w = spr.width as f32;
                let h_px = (spr_h * self.focal * inv_z) as i32;
                let w_px = (spr_w * self.focal * inv_z) as i32;
                if h_px < 2 || w_px < 2 {
                    continue;
                }
                let y_top = y_bot - h_px;
                let x_left = sx_center as i32 - w_px / 2;
                let x0 = x_left.max(0);
                let x1 = (x_left + w_px - 1).min(w as i32 - 1);
                let y0 = y_top.max(0);
                let y1 = (y_bot - 1).min(play_h as i32 - 1);
                if x0 > x1 || y0 > y1 {
                    continue;
                }
                let pal = self.wad.shade_row(light, cz);
                let y_step_fp = ((spr.height as u32) << 16) / (h_px as u32).max(1);
                let y_start_fp = ((y0 - y_top) as u32).wrapping_mul(y_step_fp);

                for sx in x0..=x1 {
                    let tx = (((sx - x_left) as usize) * spr.width) / (w_px as usize).max(1);
                    let col_base = tx.min(spr.width - 1) * spr.height;
                    let mut pidx = (y0 as usize) * w + sx as usize;
                    let mut ty_fp = y_start_fp;
                    for _ in y0..=y1 {
                        if cz16 < self.z_buf[pidx] {
                            let ty = ((ty_fp >> 16) as usize).min(spr.height - 1);
                            let c = spr.cols[col_base + ty];
                            if c >= 0 {
                                self.fb[pidx] = pal[c as usize];
                            }
                        }
                        pidx += w;
                        ty_fp = ty_fp.wrapping_add(y_step_fp);
                    }
                }
                continue;
            }

            // Procedural fallback sprite (used in built-in demo map)
            let is_dead = th.anim_state == 3;
            let (mut spr_h, spr_w, body_col, eye_col, has_eyes) = match th.kind {
                3001 => (54.0, 28.0, 0x00A8_5832u32, 0x00FF_3020u32, true),
                3004 | 9 => (52.0, 24.0, 0x006A_7A54u32, 0x00FF_D040u32, true),
                3002 | 58 => (56.0, 36.0, 0x00C8_5868u32, 0x00FF_FF40u32, true),
                3005 => (58.0, 44.0, 0x00D8_2828u32, 0x0040_FF60u32, true),
                2035 => (34.0, 20.0, 0x0038_9838u32, 0x0070_FF50u32, false),
                2014 | 2015 => (16.0, 14.0, 0x0038_B878u32, 0x0080_FFE0u32, false),
                2012 | 2011 | 2018 | 2019 => (18.0, 20.0, 0x00D8_D8E4u32, 0x00E0_2020u32, false),
                2001..=2008 | 2046..=2049 => (16.0, 22.0, 0x00B8_9040u32, 0x00FF_E070u32, false),
                _ => (20.0, 14.0, 0x0088_8C98u32, 0x00C0_C8D8u32, false),
            };
            if is_dead {
                spr_h = 12.0;
            }

            let h_px = (spr_h * self.focal * inv_z) as i32;
            let w_px = (spr_w * self.focal * inv_z) as i32;
            if h_px < 2 || w_px < 2 {
                continue;
            }
            let y_top = y_bot - h_px;
            let x0 = (sx_center as i32 - w_px / 2).max(0);
            let x1 = (sx_center as i32 + w_px / 2).min(w as i32 - 1);
            let y0 = y_top.max(0);
            let y1 = y_bot.min(play_h as i32 - 1);

            let atten = ((light as f32 / 255.0) / (1.0 + cz * 0.0028)).clamp(0.18, 1.0);
            let shade = |c: u32| -> u32 {
                let r = ((((c >> 16) & 0xFF) as f32) * atten) as u32;
                let g = ((((c >> 8) & 0xFF) as f32) * atten) as u32;
                let b = (((c & 0xFF) as f32) * atten) as u32;
                (r << 16) | (g << 8) | b
            };
            let bc = if th.anim_state == 2 { 0x00FF_4040 } else { shade(body_col) };
            let ec = shade(eye_col);
            let dc = shade(body_col >> 1 & 0x007F_7F7F);

            for sx in x0..=x1 {
                let nx = ((sx - (sx_center as i32 - w_px / 2)) as f32) / (w_px as f32) - 0.5;
                for sy in y0..=y1 {
                    let pidx = (sy as usize) * w + sx as usize;
                    if cz16 >= self.z_buf[pidx] {
                        continue;
                    }
                    let ny = ((sy - y_top) as f32) / (h_px as f32);
                    let dx = nx * 2.0;
                    let dy = (ny - 0.45) * 1.9;
                    if dx * dx + dy * dy > 1.05 && ny < 0.85 {
                        continue;
                    }
                    let is_eye = !is_dead && has_eyes && ny > 0.22 && ny < 0.34 && (nx.abs() > 0.10 && nx.abs() < 0.26);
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

        // Render flying 3D projectiles (Imp fireballs / Cacodemon plasma)
        for p in projectiles {
            let (cx, cz) = self.world_to_cam(Vertex { x: p.x, y: p.y });
            if cz <= NEAR_Z + 4.0 {
                continue;
            }
            let inv_z = 1.0 / cz;
            let cz16 = (cz as u32).min(65534) as u16;
            let sx_center = (self.half_w + (cx * self.focal) * inv_z) as i32;
            let sy_center = (self.half_h - ((p.z - self.cam_z) * self.focal) * inv_z) as i32;
            let spr_name = if p.kind == 0 { "BAL1A0" } else { "BAL2A0" };
            if let Some(spr) = self.wad.sprites.get(spr_name) {
                let h_px = ((spr.height as f32) * self.focal * inv_z) as i32;
                let w_px = ((spr.width as f32) * self.focal * inv_z) as i32;
                if h_px < 2 || w_px < 2 {
                    continue;
                }
                let x_left = sx_center - w_px / 2;
                let y_top = sy_center - h_px / 2;
                let x0 = x_left.max(0);
                let x1 = (x_left + w_px - 1).min(w as i32 - 1);
                let y0 = y_top.max(0);
                let y1 = (y_top + h_px - 1).min(play_h as i32 - 1);
                for sx in x0..=x1 {
                    let tx = (((sx - x_left) as usize) * spr.width) / (w_px as usize).max(1);
                    let col_base = tx.min(spr.width - 1) * spr.height;
                    for sy in y0..=y1 {
                        let pidx = (sy as usize) * w + sx as usize;
                        if cz16 >= self.z_buf[pidx] {
                            continue;
                        }
                        let ty = (((sy - y_top) as usize) * spr.height) / (h_px as usize).max(1);
                        let c = spr.cols[col_base + ty.min(spr.height - 1)];
                        if c >= 0 {
                            self.fb[pidx] = self.wad.palette[c as usize];
                        }
                    }
                }
            } else {
                let r_px = (9.0 * self.focal * inv_z) as i32;
                if r_px < 2 {
                    continue;
                }
                let core_col = if p.kind == 0 { 0x00FF_EE55 } else { 0x00FF_66EE };
                let rim_col = if p.kind == 0 { 0x00FF_4411 } else { 0x00AA_22CC };
                for dy in -r_px..=r_px {
                    let sy = sy_center + dy;
                    if sy < 0 || sy >= play_h as i32 {
                        continue;
                    }
                    for dx in -r_px..=r_px {
                        let sx = sx_center + dx;
                        if sx < 0 || sx >= w as i32 {
                            continue;
                        }
                        let d2 = dx * dx + dy * dy;
                        if d2 <= r_px * r_px {
                            let pidx = (sy as usize) * w + sx as usize;
                            if cz16 < self.z_buf[pidx] {
                                self.fb[pidx] = if d2 * 3 <= r_px * r_px { core_col } else { rim_col };
                            }
                        }
                    }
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

fn blit_hud_sprite(fb: &mut [u32], w: usize, play_h: usize, wad: &Wad, spr: &Sprite, cx: i32, y_bot: i32, scale: usize) {
    let dw = (spr.width * scale) as i32;
    let dh = (spr.height * scale) as i32;
    let x0 = cx - dw / 2;
    let y0 = y_bot - dh;
    for dx in 0..dw {
        let px = x0 + dx;
        if px < 0 || px >= w as i32 {
            continue;
        }
        let tx = (dx as usize) / scale;
        let col_base = tx.min(spr.width - 1) * spr.height;
        for dy in 0..dh {
            let py = y0 + dy;
            if py < 0 || py >= play_h as i32 {
                continue;
            }
            let ty = (dy as usize) / scale;
            let c = spr.cols[col_base + ty.min(spr.height - 1)];
            if c >= 0 {
                fb[(py as usize) * w + px as usize] = wad.palette[c as usize];
            }
        }
    }
}

fn draw_weapon(fb: &mut [u32], w: usize, play_h: usize, wad: &Wad, cam: &Camera) {
    let ui_scale = (w / 320).max(1);
    let bx = (w as i32 / 2) + (cam.bob * 2.2 * ui_scale as f32) as i32;
    let by = play_h as i32 + (cam.recoil * 10.0 * ui_scale as f32) as i32 + (cam.bob.abs() * 1.5 * ui_scale as f32) as i32;

    let (idle_spr, fire_spr, flash_spr) = match cam.weapon {
        WeaponKind::Fist => ("PUNGA0", "PUNGB0", ""),
        WeaponKind::Pistol => ("PISGA0", "PISGB0", "PISFA0"),
        WeaponKind::Shotgun => ("SHTGA0", "SHTGB0", "SHTFA0"),
        WeaponKind::Chaingun => ("CHGGA0", "CHGGB0", "CHGFA0"),
    };
    let spr_name = if cam.muzzle_flash > 0 { fire_spr } else { idle_spr };

    if let Some(spr) = wad.sprites.get(spr_name).or_else(|| wad.sprites.get(idle_spr)) {
        if cam.muzzle_flash > 0 && !flash_spr.is_empty() {
            if let Some(flash) = wad.sprites.get(flash_spr) {
                blit_hud_sprite(
                    fb,
                    w,
                    play_h,
                    wad,
                    flash,
                    bx,
                    by - (spr.height * ui_scale) as i32 + 14 * ui_scale as i32,
                    ui_scale,
                );
            }
        }
        blit_hud_sprite(fb, w, play_h, wad, spr, bx, by, ui_scale);
    } else {
        if cam.muzzle_flash > 0 {
            let fy = (by - 58 * ui_scale as i32).max(8);
            let r_px = 14 * ui_scale as i32;
            for dy in -r_px..=r_px {
                for dx in -r_px..=r_px {
                    let d2 = dx * dx + dy * dy;
                    if d2 < r_px * r_px {
                        let px = bx + dx;
                        let py = fy + dy;
                        if px >= 0 && px < w as i32 && py >= 0 && py < play_h as i32 {
                            fb[(py as usize) * w + px as usize] =
                                if d2 < (r_px * r_px) / 3 { 0x00FF_FFCC } else { 0x00FF_9922 };
                        }
                    }
                }
            }
        }

        let barrel_w = match cam.weapon {
            WeaponKind::Fist => 26,
            WeaponKind::Shotgun => 24,
            WeaponKind::Chaingun => 30,
            WeaponKind::Pistol => 18,
        } * ui_scale as i32;
        let barrel_h = 46 * ui_scale as i32;
        for dy in 0..barrel_h {
            let py = by - barrel_h + dy;
            if py < 0 || py >= play_h as i32 {
                continue;
            }
            let half = (barrel_w / 2) + (dy / 10);
            for dx in -half..=half {
                let px = bx + dx;
                if px >= 0 && px < w as i32 {
                    let col = if dx.abs() <= 2 * ui_scale as i32 && dy < 8 * ui_scale as i32 {
                        0x0018_181E
                    } else if dx < -half + 3 * ui_scale as i32 {
                        0x0078_7E8A
                    } else if dx > half - 3 * ui_scale as i32 {
                        0x002E_323C
                    } else if dy > 30 * ui_scale as i32 {
                        0x005A_3A24
                    } else {
                        0x004E_5462
                    };
                    fb[(py as usize) * w + px as usize] = col;
                }
            }
        }
    }

    // Crosshair
    let cx = w / 2;
    let cy = play_h / 2;
    let ch = (3 * ui_scale as i32).min(10);
    for d in -ch..=ch {
        if d.abs() >= ui_scale as i32 {
            fb[cy * w + (cx as i32 + d) as usize] = 0x0080_FF80;
            fb[(cy as i32 + d) as usize * w + cx] = 0x0080_FF80;
        }
    }
}

fn apply_screen_tint(fb: &mut [u32], w: usize, play_h: usize, damage: f32, pickup: f32) {
    let dr = (damage * 140.0).min(140.0) as u32;
    let pr = (pickup * 75.0).min(75.0) as u32;
    let pg = (pickup * 60.0).min(60.0) as u32;
    let len = (w * play_h).min(fb.len());
    for p in &mut fb[..len] {
        let c = *p;
        let r = (((c >> 16) & 0xFF) + dr + pr).min(255);
        let g = (((c >> 8) & 0xFF) + pg).min(255);
        let b = (c & 0xFF).saturating_sub(dr / 3);
        *p = (r << 16) | (g << 8) | b;
    }
}
