//! **GoldSrc True-3D Software Polygon Rasterizer** (`0x00RRGGBB`, dynamic resolution up to 1080p).
//!
//! Features:
//! - Real GoldSrc BSP v30 **PVS (Potentially Visible Set)** culling (`LUMP_VISIBILITY` RLE)
//! - **Bilinear 24-bit RGB lightmap filtering** (smooth Half-Life lighting, no blocky texels)
//! - 16-pixel perspective-correct span subdivision (Quake/GoldSrc software trick)
//! - **Lock-free SMP band-parallel rasterization** (`prepare_frame_tris` + `raster_band` + `finish_frame_overlay`)
//! - Persistent `RenderBuffers` (zero per-frame allocations) + dynamic HEV flashlight + Crowbar viewmodel.

use alloc::vec::Vec;
use libm::{cosf, sinf};

use crate::HlWeapon;
use crate::bsp::{BspMap, Vec3};
use crate::mdl::{ModelBank, StudioModel};
use crate::wad3::{TRANSPARENT_PX, Texture3D};

pub const VIEW_W: usize = 480;
pub const VIEW_H: usize = 270;
const NEAR_Z: f32 = 6.0;
const MAX_POLY_VERTS: usize = 32;

#[derive(Clone, Copy)]
pub struct Camera3D {
    pub pos: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub bob: f32,
    pub swing: f32,
    pub weapon: HlWeapon,
    pub muzzle_flash: u8,
    pub damage_flash: f32,
    pub pickup_flash: f32,
    pub flashlight: bool,
}

pub struct Hud3D<'a> {
    pub map_name: &'a str,
    pub weapon_name: &'a str,
    pub ammo: i32,
    pub health: i32,
    pub suit: i32,
    pub kills: u32,
    pub noclip: bool,
    pub flashlight: bool,
    pub dead: bool,
    pub faces_drawn: u32,
    pub total_faces: u32,
    pub fps: u32,
    pub pos: Vec3,
    pub msg: &'a str,
}

#[derive(Clone, Copy, Default)]
pub struct ScreenVert {
    pub sx: f32,
    pub sy: f32,
    pub inv_z: f32,
    pub u_z: f32,
    pub v_z: f32,
    pub lu_z: f32,
    pub lv_z: f32,
}

#[derive(Clone, Copy)]
pub struct ProjectedTri {
    pub v0: ScreenVert,
    pub v1: ScreenVert,
    pub v2: ScreenVert,
    pub min_y: i32,
    pub max_y: i32,
    pub face_idx: usize,
    pub rendermode: u8,
    pub renderamt: u8,
}

#[derive(Clone, Copy)]
pub struct MdlProjectedTri {
    pub v0: ScreenVert,
    pub v1: ScreenVert,
    pub v2: ScreenVert,
    pub min_y: i32,
    pub max_y: i32,
    pub model_idx: usize,
    pub tex_idx: usize,
    pub shade: u8,
}

pub struct RenderBuffers {
    pub w: usize,
    pub play_h: usize,
    /// Quantized `inv_z` depth buffer (`0` = far/empty, `65535` = near).
    pub z_buf: Vec<u16>,
    /// Reusable PVS face list (zero allocations per frame).
    pub pvs_faces: Vec<usize>,
    /// Generation-tagged deduplication array for PVS faces.
    pub seen_mark: Vec<u32>,
    pub frame_gen: u32,
    /// Projected screen-space BSP triangles ready for single-core or SMP band-parallel rasterization.
    pub tris: Vec<ProjectedTri>,
    /// Projected screen-space `.mdl` StudioModel triangles.
    pub mdl_tris: Vec<MdlProjectedTri>,
}

impl RenderBuffers {
    pub fn new() -> Self {
        Self {
            w: 0,
            play_h: 0,
            z_buf: Vec::new(),
            pvs_faces: Vec::with_capacity(512),
            seen_mark: Vec::new(),
            frame_gen: 0,
            tris: Vec::with_capacity(2048),
            mdl_tris: Vec::with_capacity(1024),
        }
    }

    pub fn prepare(&mut self, w: usize, play_h: usize) {
        if self.w != w || self.play_h != play_h {
            self.w = w;
            self.play_h = play_h;
            self.z_buf.resize(w * play_h, 0);
        }
    }
}

#[derive(Clone, Copy, Default)]
struct ClipVert {
    cx: f32,
    cy: f32,
    cz: f32,
    u: f32,
    v: f32,
    lu: f32,
    lv: f32,
}

/// Stage 1: PVS + backface/frustum culling + 3D near-plane clipping + screen-space projection (BSP + `.mdl`).
/// Returns `(play_h, faces_drawn)` and populates `rbuf.tris` and `rbuf.mdl_tris`.
pub fn prepare_frame_tris(
    map: &BspMap,
    models: &ModelBank,
    cam: &Camera3D,
    w: usize,
    h: usize,
    rbuf: &mut RenderBuffers,
) -> (usize, u32) {
    let play_h = ((h * 172) / 200).max(32);
    rbuf.prepare(w, play_h);
    rbuf.tris.clear();
    rbuf.mdl_tris.clear();

    let cy = cosf(cam.yaw);
    let sy = sinf(cam.yaw);
    let cp = cosf(cam.pitch);
    let sp = sinf(cam.pitch);

    let fwd = Vec3::new(cy * cp, sy * cp, sp);
    let right = Vec3::new(sy, -cy, 0.0);
    let up = right.cross(fwd);

    let half_w = (w as f32) * 0.5;
    let half_h = (play_h as f32) * 0.5;
    let focal = (w as f32) * 0.52;
    let eye = Vec3::new(cam.pos.x, cam.pos.y, cam.pos.z + cam.bob);

    // Real GoldSrc PVS visibility collection
    rbuf.frame_gen = rbuf.frame_gen.wrapping_add(1);
    if rbuf.frame_gen == 0 {
        rbuf.seen_mark.fill(0);
        rbuf.frame_gen = 1;
    }
    map.collect_pvs_faces(eye, &mut rbuf.pvs_faces, &mut rbuf.seen_mark, rbuf.frame_gen);

    let mut poly_a = [ClipVert::default(); MAX_POLY_VERTS];
    let mut poly_b = [ClipVert::default(); MAX_POLY_VERTS];
    let mut sverts = [ScreenVert::default(); MAX_POLY_VERTS];
    let mut faces_drawn = 0u32;

    // Helper to cull, clip, project & triangulate one face at world `offset`
    let mut emit_face = |face_idx: usize, offset: Vec3, rendermode: u8, renderamt: u8| {
        let face = &map.faces[face_idx];
        let local_eye = eye.sub(offset);

        // 1. World-space backface culling
        if face.normal.dot(local_eye) < face.dist - 0.5 {
            return;
        }
        // 2. View-space bounding sphere frustum culling
        let rel_c = face.center.add(offset).sub(eye);
        let cz_c = rel_c.dot(fwd);
        if cz_c + face.radius < NEAR_Z {
            return;
        }
        let cx_c = rel_c.dot(right);
        if cx_c.abs() - face.radius > cz_c * 1.15 + 16.0 {
            return;
        }
        let cy_c = rel_c.dot(up);
        if cy_c.abs() - face.radius > cz_c * 0.95 + 16.0 {
            return;
        }

        // 3. Transform polygon vertices to camera space
        let n_in = face.verts.len().min(MAX_POLY_VERTS - 2);
        if n_in < 3 {
            return;
        }
        let mut any_in_front = false;
        for i in 0..n_in {
            let fv = face.verts[i];
            let d = fv.pos.add(offset).sub(eye);
            let cz = d.dot(fwd);
            if cz >= NEAR_Z {
                any_in_front = true;
            }
            poly_a[i] = ClipVert {
                cx: d.dot(right),
                cy: d.dot(up),
                cz,
                u: fv.u,
                v: fv.v,
                lu: fv.lu,
                lv: fv.lv,
            };
        }
        if !any_in_front {
            return;
        }

        // 4. Sutherland-Hodgman near-plane clip (cz >= NEAR_Z)
        let n_clipped = clip_near(&poly_a[..n_in], &mut poly_b);
        if n_clipped < 3 {
            return;
        }

        // 5. Perspective projection
        for i in 0..n_clipped {
            let cv = poly_b[i];
            let inv_z = 1.0 / cv.cz;
            sverts[i] = ScreenVert {
                sx: half_w + cv.cx * focal * inv_z,
                sy: half_h - cv.cy * focal * inv_z,
                inv_z,
                u_z: cv.u * inv_z,
                v_z: cv.v * inv_z,
                lu_z: cv.lu * inv_z,
                lv_z: cv.lv * inv_z,
            };
        }

        // 6. Fan-triangulate and emit screen-space triangles sorted by sy
        let mut emitted = false;
        for i in 1..(n_clipped - 1) {
            let mut v0 = sverts[0];
            let mut v1 = sverts[i];
            let mut v2 = sverts[i + 1];
            if v1.sy < v0.sy { core::mem::swap(&mut v0, &mut v1); }
            if v2.sy < v0.sy { core::mem::swap(&mut v0, &mut v2); }
            if v2.sy < v1.sy { core::mem::swap(&mut v1, &mut v2); }
            if v2.sy - v0.sy < 0.5 {
                continue;
            }
            let min_y = (v0.sy as i32).max(0);
            let max_y = (v2.sy as i32).min(play_h as i32 - 1);
            if min_y <= max_y {
                rbuf.tris.push(ProjectedTri {
                    v0,
                    v1,
                    v2,
                    min_y,
                    max_y,
                    face_idx,
                    rendermode,
                    renderamt,
                });
                emitted = true;
            }
        }
        if emitted {
            faces_drawn += 1;
        }
    };

    // Emit static worldspawn PVS faces
    let zero = Vec3::default();
    for &face_idx in &rbuf.pvs_faces {
        if face_idx < map.world_face_count {
            emit_face(face_idx, zero, 0, 255);
        }
    }

    // Emit opaque brush entities first, then translucent glass/additive entities on top!
    for pass in 0..2u8 {
        for ent in &map.entities {
            if !ent.active || !ent.visible {
                continue;
            }
            let is_translucent = (ent.rendermode == 2 && ent.renderamt < 250) || ent.rendermode == 5;
            if (pass == 0) == is_translucent {
                continue;
            }
            if let Some(sm) = map.submodels.get(ent.model_idx) {
                let ec = ent.world_center().sub(eye);
                if ec.dot(ec) > 2400.0 * 2400.0 {
                    continue;
                }
                for &face_idx in &sm.faces {
                    emit_face(face_idx, ent.cur_offset, ent.rendermode, ent.renderamt);
                }
            }
        }
    }

    // Emit `.mdl` StudioModel 3D point entities (scientists, guards, headcrabs, weapons, items)
    if !models.models.is_empty() {
        for pent in &map.point_entities {
            if !pent.alive {
                continue;
            }
            let Some(model_idx) = models.get_index(&pent.model_path) else {
                continue;
            };
            let mdl = &models.models[model_idx];
            let rel_c = pent.origin.sub(eye);
            if rel_c.dot(rel_c) > 1800.0 * 1800.0 {
                continue;
            }
            let cz_c = rel_c.dot(fwd);
            if cz_c + mdl.radius < NEAR_Z {
                continue;
            }
            let cx_c = rel_c.dot(right);
            if cx_c.abs() - mdl.radius > cz_c * 1.15 + 32.0 {
                continue;
            }

            let mc = cosf(pent.yaw);
            let ms = sinf(pent.yaw);
            for tri in mdl.frame_tris(pent.anim_phase as usize) {
                let mut tri_in = [ClipVert::default(); 3];
                let src_vs = [tri.v0, tri.v1, tri.v2];
                let mut any_in = false;
                for k in 0..3 {
                    let p = src_vs[k].pos;
                    let wx = pent.origin.x + p.x * mc - p.y * ms;
                    let wy = pent.origin.y + p.x * ms + p.y * mc;
                    let wz = pent.origin.z + p.z;
                    let d = Vec3::new(wx - eye.x, wy - eye.y, wz - eye.z);
                    let cz = d.dot(fwd);
                    if cz >= NEAR_Z {
                        any_in = true;
                    }
                    tri_in[k] = ClipVert {
                        cx: d.dot(right),
                        cy: d.dot(up),
                        cz,
                        u: src_vs[k].u,
                        v: src_vs[k].v,
                        lu: 0.0,
                        lv: 0.0,
                    };
                }
                if !any_in {
                    continue;
                }
                let nc = clip_near(&tri_in, &mut poly_b);
                if nc < 3 {
                    continue;
                }
                for k in 0..nc {
                    let cv = poly_b[k];
                    let inv_z = 1.0 / cv.cz;
                    sverts[k] = ScreenVert {
                        sx: half_w + cv.cx * focal * inv_z,
                        sy: half_h - cv.cy * focal * inv_z,
                        inv_z,
                        u_z: cv.u * inv_z,
                        v_z: cv.v * inv_z,
                        lu_z: 0.0,
                        lv_z: 0.0,
                    };
                }
                for k in 1..(nc - 1) {
                    let mut v0 = sverts[0];
                    let mut v1 = sverts[k];
                    let mut v2 = sverts[k + 1];
                    if v1.sy < v0.sy { core::mem::swap(&mut v0, &mut v1); }
                    if v2.sy < v0.sy { core::mem::swap(&mut v0, &mut v2); }
                    if v2.sy < v1.sy { core::mem::swap(&mut v1, &mut v2); }
                    if v2.sy - v0.sy < 0.5 {
                        continue;
                    }
                    let min_y = (v0.sy as i32).max(0);
                    let max_y = (v2.sy as i32).min(play_h as i32 - 1);
                    if min_y <= max_y {
                        rbuf.mdl_tris.push(MdlProjectedTri {
                            v0,
                            v1,
                            v2,
                            min_y,
                            max_y,
                            model_idx,
                            tex_idx: tri.tex_idx,
                            shade: tri.shade,
                        });
                    }
                }
            }
        }
    }

    (play_h, faces_drawn)
}

/// Stage 2 (100% SMP parallel-safe!): Rasterize horizontal band `band_y0..band_y1`
/// into disjoint slices `fb_band` and `z_band` (each of length `(band_y1 - band_y0) * w`).
#[allow(clippy::too_many_arguments)]
pub fn raster_band(
    map: &BspMap,
    models: &ModelBank,
    cam: &Camera3D,
    tris: &[ProjectedTri],
    mdl_tris: &[MdlProjectedTri],
    fb_band: &mut [u32],
    z_band: &mut [u16],
    w: usize,
    play_h: usize,
    band_y0: usize,
    band_y1: usize,
) {
    if band_y0 >= band_y1 || band_y1 > play_h {
        return;
    }
    let band_h = band_y1 - band_y0;
    if fb_band.len() < band_h * w || z_band.len() < band_h * w {
        return;
    }

    z_band[..band_h * w].fill(0);

    // Clear 3D sky/atmosphere backdrop for this horizontal band
    let horizon = ((play_h as f32) * 0.5 + cam.pitch * (play_h as f32) * 0.65)
        .clamp(0.0, play_h as f32) as usize;
    for ly in 0..band_h {
        let y = band_y0 + ly;
        let row = ly * w;
        let col = if y < horizon {
            let t = ((horizon - y) * 255 / horizon.max(1)).min(255) as u32;
            let r = 46 - (t * 24) / 255;
            let g = 54 - (t * 26) / 255;
            let b = 72 - (t * 24) / 255;
            (r << 16) | (g << 8) | b
        } else {
            0x0018_1A20
        };
        fb_band[row..row + w].fill(col);
    }

    let by0_i = band_y0 as i32;
    let by1_i = (band_y1 - 1) as i32;

    for tri in tris {
        if tri.max_y < by0_i || tri.min_y > by1_i {
            continue;
        }
        let face = &map.faces[tri.face_idx];
        let tex = &map.textures[face.tex_idx.min(map.textures.len() - 1)];
        let lm_slice = face.lm_offset.and_then(|off| {
            let bytes = face.lm_w * face.lm_h * 3;
            map.lightmaps.get(off..off + bytes)
        });
        raster_tri_band(
            fb_band,
            z_band,
            w,
            play_h,
            band_y0,
            by0_i,
            by1_i,
            tri.v0,
            tri.v1,
            tri.v2,
            tex,
            face.lm_w,
            face.lm_h,
            face.tint,
            lm_slice,
            tri.rendermode,
            tri.renderamt,
            cam.flashlight,
        );
    }

    // Rasterize `.mdl` StudioModel triangles in this band with full Z-buffer occlusion
    for mt in mdl_tris {
        if mt.max_y < by0_i || mt.min_y > by1_i {
            continue;
        }
        let Some(mdl) = models.get(mt.model_idx) else {
            continue;
        };
        let tex = &mdl.textures[mt.tex_idx.min(mdl.textures.len() - 1)];
        let s = mt.shade;
        raster_tri_band(
            fb_band,
            z_band,
            w,
            play_h,
            band_y0,
            by0_i,
            by1_i,
            mt.v0,
            mt.v1,
            mt.v2,
            tex,
            1,
            1,
            (s, s, s),
            None,
            0,
            255,
            cam.flashlight,
        );
    }
}

/// Stage 3: Draw real 3D `.mdl` weapon viewmodel (or fallback), screen tint, crosshair, and `arns_ui` HEV HUD.
#[allow(clippy::too_many_arguments)]
pub fn finish_frame_overlay(
    fb: &mut [u32],
    z_buf: &mut [u16],
    w: usize,
    h: usize,
    play_h: usize,
    models: &ModelBank,
    cam: &Camera3D,
    hud: &Hud3D<'_>,
) {
    if !hud.dead {
        let vm_path = match cam.weapon {
            HlWeapon::Crowbar => "models/v_crowbar.mdl",
            HlWeapon::Glock => "models/v_9mmhandgun.mdl",
            HlWeapon::Shotgun => "models/v_shotgun.mdl",
            HlWeapon::Mp5 => "models/v_9mmar.mdl",
        };
        if let Some(mdl) = models.get_index(vm_path).and_then(|i| models.get(i)) {
            draw_weapon_mdl(fb, z_buf, w, play_h, mdl, cam);
        } else {
            draw_weapon_vm(fb, w, play_h, cam);
        }
        draw_crosshair(fb, w, play_h);
    }
    if cam.damage_flash > 0.02 || cam.pickup_flash > 0.02 {
        apply_screen_tint(fb, w, play_h, cam.damage_flash, cam.pickup_flash);
    }
    crate::hud::draw_hev_hud(fb, w, h, play_h, hud);
}

/// Convenience single-threaded full-frame render (used by Ring 3 `goldsrc.elf` and unit tests).
pub fn render_frame_3d(
    map: &BspMap,
    models: &ModelBank,
    cam: &Camera3D,
    hud: &Hud3D<'_>,
    fb: &mut [u32],
    w: usize,
    h: usize,
    rbuf: &mut RenderBuffers,
) -> u32 {
    if w < 64 || h < 64 || fb.len() < w * h {
        return 0;
    }
    let (play_h, faces_drawn) = prepare_frame_tris(map, models, cam, w, h, rbuf);
    raster_band(
        map,
        models,
        cam,
        &rbuf.tris,
        &rbuf.mdl_tris,
        &mut fb[..play_h * w],
        &mut rbuf.z_buf[..play_h * w],
        w,
        play_h,
        0,
        play_h,
    );
    let hud_final = Hud3D {
        map_name: hud.map_name,
        weapon_name: hud.weapon_name,
        ammo: hud.ammo,
        health: hud.health,
        suit: hud.suit,
        kills: hud.kills,
        noclip: hud.noclip,
        flashlight: hud.flashlight,
        dead: hud.dead,
        faces_drawn,
        total_faces: hud.total_faces,
        fps: hud.fps,
        pos: hud.pos,
        msg: hud.msg,
    };
    finish_frame_overlay(fb, &mut rbuf.z_buf, w, h, play_h, models, cam, &hud_final);
    faces_drawn
}

fn clip_near(inp: &[ClipVert], out: &mut [ClipVert; MAX_POLY_VERTS]) -> usize {
    let mut count = 0usize;
    let n = inp.len();
    for i in 0..n {
        let a = inp[i];
        let b = inp[(i + 1) % n];
        let a_in = a.cz >= NEAR_Z;
        let b_in = b.cz >= NEAR_Z;
        if a_in && count < MAX_POLY_VERTS {
            out[count] = a;
            count += 1;
        }
        if a_in != b_in && count < MAX_POLY_VERTS {
            let t = (NEAR_Z - a.cz) / (b.cz - a.cz);
            out[count] = ClipVert {
                cx: a.cx + (b.cx - a.cx) * t,
                cy: a.cy + (b.cy - a.cy) * t,
                cz: NEAR_Z,
                u: a.u + (b.u - a.u) * t,
                v: a.v + (b.v - a.v) * t,
                lu: a.lu + (b.lu - a.lu) * t,
                lv: a.lv + (b.lv - a.lv) * t,
            };
            count += 1;
        }
    }
    count
}

#[allow(clippy::too_many_arguments)]
fn raster_tri_band(
    fb_band: &mut [u32],
    z_band: &mut [u16],
    w: usize,
    play_h: usize,
    band_y0: usize,
    by0_i: i32,
    by1_i: i32,
    v0: ScreenVert,
    v1: ScreenVert,
    v2: ScreenVert,
    tex: &Texture3D,
    lm_w: usize,
    lm_h: usize,
    tint: (u8, u8, u8),
    lm: Option<&[u8]>,
    rendermode: u8,
    renderamt: u8,
    flashlight: bool,
) {
    let total_h = v2.sy - v0.sy;
    if total_h < 0.5 {
        return;
    }

    let y_start = (v0.sy as i32).max(by0_i);
    let y_end = (v2.sy as i32).min(by1_i);
    if y_start > y_end {
        return;
    }

    let tw = tex.width;
    let th = tex.height;
    let tw_mask = if tw.is_power_of_two() { Some(tw - 1) } else { None };
    let th_mask = if th.is_power_of_two() { Some(th - 1) } else { None };
    let (tr, tg, tb) = (tint.0 as u32, tint.1 as u32, tint.2 as u32);
    let half_w = (w / 2) as i32;
    let half_h = (play_h / 2) as i32;
    let flash_r2 = ((w / 5) * (w / 5)) as i32;

    for y in y_start..=y_end {
        let yf = y as f32 + 0.5;
        let t_long = ((yf - v0.sy) / total_h).clamp(0.0, 1.0);
        let mut left = lerp_sv(v0, v2, t_long);

        let mut right = if yf < v1.sy {
            let h1 = (v1.sy - v0.sy).max(1e-4);
            lerp_sv(v0, v1, ((yf - v0.sy) / h1).clamp(0.0, 1.0))
        } else {
            let h2 = (v2.sy - v1.sy).max(1e-4);
            lerp_sv(v1, v2, ((yf - v1.sy) / h2).clamp(0.0, 1.0))
        };

        if left.sx > right.sx {
            core::mem::swap(&mut left, &mut right);
        }

        let x0 = (left.sx as i32).max(0);
        let x1 = (right.sx as i32).min(w as i32 - 1);
        if x0 > x1 {
            continue;
        }

        let span_w = (right.sx - left.sx).max(1e-4);
        let inv_span = 1.0 / span_w;
        let d_inv_z = (right.inv_z - left.inv_z) * inv_span;
        let d_uz = (right.u_z - left.u_z) * inv_span;
        let d_vz = (right.v_z - left.v_z) * inv_span;
        let d_luz = (right.lu_z - left.lu_z) * inv_span;
        let d_lvz = (right.lv_z - left.lv_z) * inv_span;

        let pre = (x0 as f32 + 0.5) - left.sx;
        let mut cur_iz = left.inv_z + d_inv_z * pre;
        let mut cur_uz = left.u_z + d_uz * pre;
        let mut cur_vz = left.v_z + d_vz * pre;
        let mut cur_luz = left.lu_z + d_luz * pre;
        let mut cur_lvz = left.lv_z + d_lvz * pre;

        let row_base = (y as usize - band_y0) * w;
        let dy_f = y - half_h;
        let dy_f2 = dy_f * dy_f;

        // 16-pixel perspective-correct span subdivision
        let mut x = x0;
        while x <= x1 {
            let chunk = (x1 - x + 1).min(16);
            let z0 = 1.0 / cur_iz.max(1e-6);
            let u0 = cur_uz * z0;
            let v0_t = cur_vz * z0;
            let lu0 = cur_luz * z0;
            let lv0 = cur_lvz * z0;

            let cf = chunk as f32;
            let next_iz = cur_iz + d_inv_z * cf;
            let next_uz = cur_uz + d_uz * cf;
            let next_vz = cur_vz + d_vz * cf;
            let next_luz = cur_luz + d_luz * cf;
            let next_lvz = cur_lvz + d_lvz * cf;

            let z1 = 1.0 / next_iz.max(1e-6);
            let inv_c = 1.0 / cf;
            let du = (next_uz * z1 - u0) * inv_c;
            let dv = (next_vz * z1 - v0_t) * inv_c;
            let dlu = (next_luz * z1 - lu0) * inv_c;
            let dlv = (next_lvz * z1 - lv0) * inv_c;

            let mut u = u0;
            let mut v = v0_t;
            let mut lu = lu0;
            let mut lv = lv0;
            let mut iz = cur_iz;

            for k in 0..chunk {
                let px = x + k;
                let idx = row_base + px as usize;
                let zq = ((iz * 65535.0 * NEAR_Z) as u32).min(65535) as u16;
                if zq > z_band[idx] {
                    let tx = match tw_mask {
                        Some(m) => (u as i32 as usize) & m,
                        None => (u as i32).rem_euclid(tw as i32) as usize,
                    };
                    let ty = match th_mask {
                        Some(m) => (v as i32 as usize) & m,
                        None => (v as i32).rem_euclid(th as i32) as usize,
                    };
                    let texel = tex.pixels[ty * tw + tx];
                    // GoldSrc `{` alpha-test cutout (palette index 255 = transparent, skip fb & z_buf!)
                    if texel == TRANSPARENT_PX {
                        u += du;
                        v += dv;
                        lu += dlu;
                        lv += dlv;
                        iz += d_inv_z;
                        continue;
                    }

                    // Smooth bilinear RGB lightmap sampling
                    let (mut lr, mut lg, mut lb) = if let Some(lm_bytes) = lm {
                        sample_lightmap_bilinear(lm_bytes, lm_w, lm_h, lu, lv)
                    } else {
                        (tr, tg, tb)
                    };

                    if flashlight && zq > 800 {
                        let dx_f = px - half_w;
                        let r2 = dx_f * dx_f + dy_f2;
                        if r2 < flash_r2 {
                            let boost = (((flash_r2 - r2) as u32 * 140) / flash_r2.max(1) as u32).min(140);
                            lr = (lr + boost).min(255);
                            lg = (lg + boost).min(255);
                            lb = (lb + (boost * 3 / 4)).min(255);
                        }
                    }

                    let r = (((texel >> 16) & 0xFF) * lr) >> 8;
                    let g = (((texel >> 8) & 0xFF) * lg) >> 8;
                    let b = ((texel & 0xFF) * lb) >> 8;

                    if rendermode == 5 {
                        // Additive glow / hologram
                        let bg = fb_band[idx];
                        let a = renderamt as u32;
                        let nr = (((bg >> 16) & 0xFF) + ((r * a) >> 8)).min(255);
                        let ng = (((bg >> 8) & 0xFF) + ((g * a) >> 8)).min(255);
                        let nb = ((bg & 0xFF) + ((b * a) >> 8)).min(255);
                        fb_band[idx] = (nr << 16) | (ng << 8) | nb;
                    } else if rendermode == 2 && renderamt < 250 {
                        // Semi-transparent glass window
                        let bg = fb_band[idx];
                        let a = renderamt as u32;
                        let ia = 255 - a;
                        let nr = (r * a + ((bg >> 16) & 0xFF) * ia) >> 8;
                        let ng = (g * a + ((bg >> 8) & 0xFF) * ia) >> 8;
                        let nb = (b * a + (bg & 0xFF) * ia) >> 8;
                        fb_band[idx] = (nr << 16) | (ng << 8) | nb;
                    } else {
                        z_band[idx] = zq;
                        fb_band[idx] = (r << 16) | (g << 8) | b;
                    }
                }
                u += du;
                v += dv;
                lu += dlu;
                lv += dlv;
                iz += d_inv_z;
            }

            cur_iz = next_iz;
            cur_uz = next_uz;
            cur_vz = next_vz;
            cur_luz = next_luz;
            cur_lvz = next_lvz;
            x += chunk;
        }
    }
}

#[inline(always)]
fn sample_lightmap_bilinear(lm: &[u8], lm_w: usize, lm_h: usize, lu: f32, lv: f32) -> (u32, u32, u32) {
    let u = (lu - 0.5).max(0.0);
    let v = (lv - 0.5).max(0.0);
    let x0 = (u as usize).min(lm_w - 1);
    let y0 = (v as usize).min(lm_h - 1);
    let x1 = (x0 + 1).min(lm_w - 1);
    let y1 = (y0 + 1).min(lm_h - 1);
    let fx = (((u - x0 as f32) * 256.0) as u32).min(256);
    let fy = (((v - y0 as f32) * 256.0) as u32).min(256);
    let ifx = 256 - fx;
    let ify = 256 - fy;

    let o00 = (y0 * lm_w + x0) * 3;
    let o10 = (y0 * lm_w + x1) * 3;
    let o01 = (y1 * lm_w + x0) * 3;
    let o11 = (y1 * lm_w + x1) * 3;

    let w00 = ifx * ify;
    let w10 = fx * ify;
    let w01 = ifx * fy;
    let w11 = fx * fy;

    let r_raw = (lm[o00] as u32 * w00 + lm[o10] as u32 * w10 + lm[o01] as u32 * w01 + lm[o11] as u32 * w11) >> 16;
    let g_raw = (lm[o00 + 1] as u32 * w00 + lm[o10 + 1] as u32 * w10 + lm[o01 + 1] as u32 * w01 + lm[o11 + 1] as u32 * w11) >> 16;
    let b_raw = (lm[o00 + 2] as u32 * w00 + lm[o10 + 2] as u32 * w10 + lm[o01 + 2] as u32 * w01 + lm[o11 + 2] as u32 * w11) >> 16;

    // GoldSrc overbright ×1.4
    (
        ((r_raw * 360) >> 8).clamp(24, 255),
        ((g_raw * 360) >> 8).clamp(24, 255),
        ((b_raw * 360) >> 8).clamp(24, 255),
    )
}

#[inline(always)]
fn lerp_sv(a: ScreenVert, b: ScreenVert, t: f32) -> ScreenVert {
    ScreenVert {
        sx: a.sx + (b.sx - a.sx) * t,
        sy: a.sy + (b.sy - a.sy) * t,
        inv_z: a.inv_z + (b.inv_z - a.inv_z) * t,
        u_z: a.u_z + (b.u_z - a.u_z) * t,
        v_z: a.v_z + (b.v_z - a.v_z) * t,
        lu_z: a.lu_z + (b.lu_z - a.lu_z) * t,
        lv_z: a.lv_z + (b.lv_z - a.lv_z) * t,
    }
}

/// Render a real 3D GoldSrc `v_*.mdl` first-person weapon viewmodel in camera space!
fn draw_weapon_mdl(fb: &mut [u32], z_buf: &mut [u16], w: usize, play_h: usize, mdl: &StudioModel, cam: &Camera3D) {
    let z_len = (w * play_h).min(z_buf.len());
    z_buf[..z_len].fill(0);

    let half_w = (w as f32) * 0.5;
    let half_h = (play_h as f32) * 0.5;
    let focal = (w as f32) * 0.60;

    // GoldSrc `v_*.mdl` models are authored around camera origin pointing along +X (forward), -Y (right), +Z (up)
    let recoil = if cam.muzzle_flash > 0 { -2.2f32 } else { 0.0 };
    let swing_x = -cam.swing * 8.0;
    let swing_y = -cam.swing * 3.0;
    let bob_x = cam.bob * 0.35;
    let bob_y = -cam.bob.abs() * 0.25;

    let mut poly_b = [ClipVert::default(); MAX_POLY_VERTS];
    let mut sverts = [ScreenVert::default(); MAX_POLY_VERTS];
    let by1_i = play_h as i32 - 1;

    for tri in mdl.frame_tris(0) {
        let src_vs = [tri.v0, tri.v1, tri.v2];
        let mut tri_in = [ClipVert::default(); 3];
        let mut any_in = false;
        for k in 0..3 {
            let p = src_vs[k].pos;
            // Shift slightly forward (+8) so near clip (NEAR_Z=6) never slices the weapon grip
            let cz = p.x + 8.0 + recoil;
            let cx = -p.y + bob_x + swing_x;
            let cy = p.z - 1.2 + bob_y + swing_y;
            if cz >= NEAR_Z {
                any_in = true;
            }
            tri_in[k] = ClipVert {
                cx,
                cy,
                cz,
                u: src_vs[k].u,
                v: src_vs[k].v,
                lu: 0.0,
                lv: 0.0,
            };
        }
        if !any_in {
            continue;
        }
        let nc = clip_near(&tri_in, &mut poly_b);
        if nc < 3 {
            continue;
        }
        for k in 0..nc {
            let cv = poly_b[k];
            let inv_z = 1.0 / cv.cz;
            sverts[k] = ScreenVert {
                sx: half_w + cv.cx * focal * inv_z,
                sy: half_h - cv.cy * focal * inv_z,
                inv_z,
                u_z: cv.u * inv_z,
                v_z: cv.v * inv_z,
                lu_z: 0.0,
                lv_z: 0.0,
            };
        }
        let tex = &mdl.textures[tri.tex_idx.min(mdl.textures.len() - 1)];
        let s = tri.shade.max(150);
        for k in 1..(nc - 1) {
            let mut v0 = sverts[0];
            let mut v1 = sverts[k];
            let mut v2 = sverts[k + 1];
            if v1.sy < v0.sy { core::mem::swap(&mut v0, &mut v1); }
            if v2.sy < v0.sy { core::mem::swap(&mut v0, &mut v2); }
            if v2.sy < v1.sy { core::mem::swap(&mut v1, &mut v2); }
            if v2.sy - v0.sy < 0.5 {
                continue;
            }
            raster_tri_band(
                fb,
                z_buf,
                w,
                play_h,
                0,
                0,
                by1_i,
                v0,
                v1,
                v2,
                tex,
                1,
                1,
                (s, s, s),
                None,
                0,
                255,
                false,
            );
        }
    }

    // Muzzle flash burst in front of barrel
    if cam.muzzle_flash > 0 {
        let fx = (w as f32 * 0.58) as i32;
        let fy = (play_h as f32 * 0.62) as i32;
        let r_px = ((w as f32 / 480.0) * 18.0) as i32;
        for dy in -r_px..=r_px {
            for dx in -r_px..=r_px {
                let d2 = dx * dx + dy * dy;
                if d2 < r_px * r_px {
                    let px = fx + dx;
                    let py = fy + dy;
                    if px >= 0 && px < w as i32 && py >= 0 && py < play_h as i32 {
                        fb[(py as usize) * w + px as usize] =
                            if d2 * 3 < r_px * r_px { 0x00FF_FFCC } else { 0x00FF_A020 };
                    }
                }
            }
        }
    }
}

fn draw_weapon_vm(fb: &mut [u32], w: usize, play_h: usize, cam: &Camera3D) {
    if cam.weapon == HlWeapon::Crowbar {
        draw_crowbar(fb, w, play_h, cam.bob, cam.swing);
        return;
    }
    let sc = (w as f32 / 480.0).max(0.75);
    let recoil_y = if cam.muzzle_flash > 0 { 14.0 * sc } else { 0.0 };
    let bx = (w as f32 * 0.64 + cam.bob * 2.6 * sc) as i32;
    let by = (play_h as f32 + cam.bob.abs() * 2.0 * sc + recoil_y) as i32;

    if cam.muzzle_flash > 0 {
        let fy = (by - (92.0 * sc) as i32).max(8);
        let r_px = (20.0 * sc) as i32;
        for dy in -r_px..=r_px {
            for dx in -r_px..=r_px {
                let d2 = dx * dx + dy * dy;
                if d2 < r_px * r_px {
                    let px = bx - (14.0 * sc) as i32 + dx;
                    let py = fy + dy;
                    if px >= 0 && px < w as i32 && py >= 0 && py < play_h as i32 {
                        fb[(py as usize) * w + px as usize] =
                            if d2 * 3 < r_px * r_px { 0x00FF_FFCC } else { 0x00FF_A020 };
                    }
                }
            }
        }
    }

    let (bar_w, bar_h, top_col, side_col) = match cam.weapon {
        HlWeapon::Glock => (24.0 * sc, 78.0 * sc, 0x0046_4B56u32, 0x0026_2A32u32),
        HlWeapon::Shotgun => (34.0 * sc, 94.0 * sc, 0x0052_5862u32, 0x0030_343Cu32),
        HlWeapon::Mp5 => (38.0 * sc, 86.0 * sc, 0x0038_3E48u32, 0x0020_242Cu32),
        HlWeapon::Crowbar => (14.0 * sc, 115.0 * sc, 0x00B8_2820u32, 0x0078_1814u32),
    };
    let bh = bar_h as i32;
    let hw = (bar_w * 0.5) as i32;
    for dy in 0..bh {
        let py = by - bh + dy;
        if py < 0 || py >= play_h as i32 {
            continue;
        }
        let slant = -((bh - dy) / 5);
        let cx = bx + slant;
        let half = hw + (dy / 12);
        for dx in -half..=half {
            let px = cx + dx;
            if px < 0 || px >= w as i32 {
                continue;
            }
            let col = if dx < -half + 3 {
                0x0078_808E
            } else if dx > half - 3 {
                side_col
            } else if dy < 12 && dx.abs() < 4 {
                0x0014_161A
            } else {
                top_col
            };
            fb[(py as usize) * w + px as usize] = col;
        }
    }
}

fn apply_screen_tint(fb: &mut [u32], w: usize, play_h: usize, damage: f32, pickup: f32) {
    let dr = (damage * 140.0).min(140.0) as u32;
    let pr = (pickup * 80.0).min(80.0) as u32;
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

fn draw_crowbar(fb: &mut [u32], w: usize, play_h: usize, bob: f32, swing: f32) {
    let sc = (w as f32 / 480.0).max(0.75);
    let base_x = (w as f32 * 0.78 + bob * 3.0 * sc - swing * 75.0 * sc) as i32;
    let base_y = (play_h as f32 + bob.abs() * 2.5 * sc - swing * 22.0 * sc) as i32;
    let bar_h = (115.0 * sc) as i32;
    let half_w = (7.0 * sc).max(3.0) as i32;

    for dy in 0..bar_h {
        let py = base_y - bar_h + dy;
        if py < 0 || py >= play_h as i32 {
            continue;
        }
        let slant = -((bar_h - dy) / 3) - if dy < bar_h / 5 { (bar_h / 5 - dy) / 2 } else { 0 };
        let cx = base_x + slant;
        for dx in -half_w..=half_w {
            let px = cx + dx;
            if px < 0 || px >= w as i32 {
                continue;
            }
            let col = if dy < bar_h / 6 {
                if dx < 0 { 0x00C4_CAD4 } else { 0x0078_808C }
            } else if dx < -half_w + 2 {
                0x00E0_4236
            } else if dx > half_w - 2 {
                0x0078_1814
            } else {
                0x00B8_2820
            };
            fb[(py as usize) * w + px as usize] = col;
        }
    }
}

fn draw_crosshair(fb: &mut [u32], w: usize, play_h: usize) {
    let cx = w / 2;
    let cy = play_h / 2;
    let s = (w / 480).clamp(1, 3) as i32;
    let len = 4 * s;
    let col = 0x00FF_A520;
    for d in -len..=len {
        if d.abs() >= s * 2 {
            fb[cy * w + (cx as i32 + d) as usize] = col;
            fb[(cy as i32 + d) as usize * w + cx] = col;
        }
    }
}
