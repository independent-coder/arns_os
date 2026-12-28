//! **GoldSrc StudioModel v10 (`IDST`) `.mdl` Parser with Skeletal Animation** — 100% Pure-Rust `#![no_std]`.
//!
//! Decodes Half-Life 3D skeletal models (scientists, guards, headcrabs, zombies, weapons, items):
//! - Bone hierarchy (`mstudiobone_t`) + RLE skeletal animations (`mstudioseqdesc_t` / `mstudioanimvalue_t`)
//! - Pre-bakes up to 4 keyframes from the idle/default sequence (eliminates T-pose with zero per-frame skinning cost!)
//! - Embedded or external (`*T.mdl`) 256-color paletted textures (`mstudiotexture_t`)
//! - Triangle strips & fans (`mstudiomesh_t`) unpacked into flat `MdlTri` triangles.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use libm::{cosf, sinf};

use crate::bsp::Vec3;
use crate::wad3::{Texture3D, cstr_upper, read_f32_le, read_i16_le, read_i32_le, read_u16_le};

#[derive(Clone, Copy)]
pub struct MdlVert {
    pub pos: Vec3,
    pub u: f32,
    pub v: f32,
}

#[derive(Clone, Copy)]
pub struct MdlTri {
    pub v0: MdlVert,
    pub v1: MdlVert,
    pub v2: MdlVert,
    pub normal: Vec3,
    pub tex_idx: usize,
    pub shade: u8,
}

pub struct StudioModel {
    pub textures: Vec<Texture3D>,
    /// Pre-baked skeletal animation keyframes (1..=4 frames from the idle/default sequence).
    pub frames: Vec<Vec<MdlTri>>,
    pub radius: f32,
}

impl StudioModel {
    #[inline]
    pub fn frame_tris(&self, anim_idx: usize) -> &[MdlTri] {
        if self.frames.is_empty() {
            &[]
        } else {
            &self.frames[anim_idx % self.frames.len()]
        }
    }
}

pub struct ModelBank {
    pub models: Vec<StudioModel>,
    pub by_name: BTreeMap<String, usize>,
}

impl ModelBank {
    pub fn new() -> Self {
        Self {
            models: Vec::new(),
            by_name: BTreeMap::new(),
        }
    }

    pub fn insert(&mut self, key: String, mdl: StudioModel) -> usize {
        let low = key.to_ascii_lowercase();
        if let Some(&idx) = self.by_name.get(&low) {
            self.models[idx] = mdl;
            return idx;
        }
        let idx = self.models.len();
        self.models.push(mdl);
        self.by_name.insert(low, idx);
        idx
    }

    #[inline]
    pub fn get_index(&self, key: &str) -> Option<usize> {
        self.by_name.get(key).copied()
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<&StudioModel> {
        self.models.get(idx)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.models.len()
    }
}

#[derive(Clone, Copy)]
struct BoneDef {
    parent: i32,
    value: [f32; 6],
    scale: [f32; 6],
}

#[derive(Clone, Copy)]
struct Mat3x4 {
    m: [[f32; 4]; 3],
}

impl Mat3x4 {
    fn identity() -> Self {
        Self {
            m: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
        }
    }

    fn from_euler_trans(rx: f32, ry: f32, rz: f32, tx: f32, ty: f32, tz: f32) -> Self {
        let (sr, cr) = (sinf(rx), cosf(rx));
        let (sp, cp) = (sinf(ry), cosf(ry));
        let (sy, cy) = (sinf(rz), cosf(rz));
        Self {
            m: [
                [cp * cy, sr * sp * cy - cr * sy, cr * sp * cy + sr * sy, tx],
                [cp * sy, sr * sp * sy + cr * cy, cr * sp * sy - sr * cy, ty],
                [-sp, sr * cp, cr * cp, tz],
            ],
        }
    }

    fn mul(self, b: Self) -> Self {
        let mut out = [[0.0f32; 4]; 3];
        for r in 0..3 {
            for c in 0..3 {
                out[r][c] = self.m[r][0] * b.m[0][c]
                    + self.m[r][1] * b.m[1][c]
                    + self.m[r][2] * b.m[2][c];
            }
            out[r][3] = self.m[r][0] * b.m[0][3]
                + self.m[r][1] * b.m[1][3]
                + self.m[r][2] * b.m[2][3]
                + self.m[r][3];
        }
        Self { m: out }
    }

    #[inline(always)]
    fn transform_point(self, p: Vec3) -> Vec3 {
        Vec3::new(
            self.m[0][0] * p.x + self.m[0][1] * p.y + self.m[0][2] * p.z + self.m[0][3],
            self.m[1][0] * p.x + self.m[1][1] * p.y + self.m[1][2] * p.z + self.m[1][3],
            self.m[2][0] * p.x + self.m[2][1] * p.y + self.m[2][2] * p.z + self.m[2][3],
        )
    }
}

/// Decode one GoldSrc RLE `mstudioanimvalue_t` channel at `frame`.
fn decode_rle_value(data: &[u8], mut off: usize, mut frame: usize) -> f32 {
    for _ in 0..256 {
        if off + 2 > data.len() {
            return 0.0;
        }
        let valid = data[off] as usize;
        let total = data[off + 1] as usize;
        if total == 0 || valid == 0 {
            return 0.0;
        }
        if frame < total {
            let pick = frame.min(valid - 1);
            let val_off = off + (1 + pick) * 2;
            if val_off + 2 <= data.len() {
                return read_i16_le(data, val_off) as f32;
            }
            return 0.0;
        }
        frame -= total;
        off += (1 + valid) * 2;
    }
    0.0
}

fn compute_pose_mats(data: &[u8], bones: &[BoneDef], anim_base: Option<usize>, frame: usize) -> Vec<Mat3x4> {
    let n = bones.len().max(1);
    let mut mats = vec![Mat3x4::identity(); n];
    for (i, b) in bones.iter().enumerate() {
        let mut ch = b.value;
        if let Some(abase) = anim_base {
            let aoff = abase + i * 12;
            if aoff + 12 <= data.len() {
                for j in 0..6 {
                    let rel = read_u16_le(data, aoff + j * 2) as usize;
                    if rel != 0 {
                        ch[j] += decode_rle_value(data, aoff + rel, frame) * b.scale[j];
                    }
                }
            }
        }
        let local = Mat3x4::from_euler_trans(ch[3], ch[4], ch[5], ch[0], ch[1], ch[2]);
        mats[i] = if b.parent >= 0 && (b.parent as usize) < i {
            mats[b.parent as usize].mul(local)
        } else {
            local
        };
    }
    mats
}

impl StudioModel {
    /// Parse a GoldSrc StudioModel v10 (`IDST`) `.mdl` file, with optional companion `*T.mdl` texture file.
    pub fn parse(data: &[u8], tex_data: Option<&[u8]>) -> Result<Self, &'static str> {
        if data.len() < 244 {
            return Err("MDL too small");
        }
        if &data[0..4] != b"IDST" {
            return Err("Invalid MDL magic (expected IDST)");
        }
        let version = read_i32_le(data, 4);
        if version != 10 {
            return Err("Unsupported MDL version (expected 10)");
        }

        // 1. Bones (112 bytes each: parent@32, value[6]@64..88, scale[6]@88..112)
        let num_bones = (read_i32_le(data, 140).max(0) as usize).min(128);
        let bone_idx = read_i32_le(data, 144).max(0) as usize;
        let mut bones = Vec::with_capacity(num_bones);
        for i in 0..num_bones {
            let off = bone_idx + i * 112;
            if off + 112 > data.len() {
                break;
            }
            let parent = read_i32_le(data, off + 32);
            let mut value = [0.0f32; 6];
            let mut scale = [0.0f32; 6];
            for j in 0..6 {
                value[j] = read_f32_le(data, off + 64 + j * 4);
                scale[j] = read_f32_le(data, off + 88 + j * 4);
            }
            bones.push(BoneDef { parent, value, scale });
        }

        // 2. Find best embedded idle/default sequence (`mstudioseqdesc_t`, 176 bytes each)
        let num_seq = (read_i32_le(data, 164).max(0) as usize).min(128);
        let seq_idx = read_i32_le(data, 168).max(0) as usize;
        let mut best_seq: Option<(usize, usize)> = None; // (animindex, numframes)
        for s in 0..num_seq {
            let soff = seq_idx + s * 176;
            if soff + 160 > data.len() {
                break;
            }
            let seqgroup = read_i32_le(data, soff + 156);
            if seqgroup != 0 {
                continue;
            }
            let nframes = read_i32_le(data, soff + 56).max(1) as usize;
            let anim_idx = read_i32_le(data, soff + 124).max(0) as usize;
            if anim_idx == 0 || anim_idx >= data.len() {
                continue;
            }
            let lbl = cstr_upper(&data[soff..soff + 32]);
            if lbl.contains("IDLE") || lbl.contains("STAND") {
                best_seq = Some((anim_idx, nframes));
                break;
            }
            if best_seq.is_none() {
                best_seq = Some((anim_idx, nframes));
            }
        }

        // Choose up to 4 keyframes to pre-bake
        let (anim_base, key_frames): (Option<usize>, Vec<usize>) = match best_seq {
            Some((aidx, nf)) if nf >= 4 => (Some(aidx), vec![0, nf / 4, nf / 2, (nf * 3) / 4]),
            Some((aidx, nf)) if nf >= 2 => (Some(aidx), vec![0, nf / 2]),
            Some((aidx, _)) => (Some(aidx), vec![0]),
            None => (None, vec![0]),
        };

        // 3. Textures (from main `.mdl` or companion `*T.mdl`)
        let tsrc = if read_i32_le(data, 180) > 0 {
            data
        } else {
            tex_data.unwrap_or(data)
        };
        let (textures, skin_table) = parse_mdl_textures(tsrc);

        // 4. Bodyparts (76 bytes each) -> bake triangles for each keyframe
        let num_bodyparts = (read_i32_le(data, 204).max(0) as usize).min(32);
        let bp_idx = read_i32_le(data, 208).max(0) as usize;

        let mut frames = Vec::with_capacity(key_frames.len());
        let mut max_r = 16.0f32;

        for &kf in &key_frames {
            let bone_mats = compute_pose_mats(data, &bones, anim_base, kf);
            let mut tris = Vec::new();

            for bp in 0..num_bodyparts {
                let boff = bp_idx + bp * 76;
                if boff + 76 > data.len() {
                    break;
                }
                let num_models = read_i32_le(data, boff + 64).max(0) as usize;
                let model_off = read_i32_le(data, boff + 72).max(0) as usize;
                if num_models == 0 || model_off + 112 > data.len() {
                    continue;
                }

                let num_mesh = (read_i32_le(data, model_off + 72).max(0) as usize).min(64);
                let mesh_off = read_i32_le(data, model_off + 76).max(0) as usize;
                let num_verts = (read_i32_le(data, model_off + 80).max(0) as usize).min(4096);
                let vertinfo_off = read_i32_le(data, model_off + 84).max(0) as usize;
                let vert_off = read_i32_le(data, model_off + 88).max(0) as usize;

                if vertinfo_off + num_verts > data.len() || vert_off + num_verts * 12 > data.len() {
                    continue;
                }

                let mut xverts = Vec::with_capacity(num_verts);
                for vi in 0..num_verts {
                    let b = (data[vertinfo_off + vi] as usize).min(bone_mats.len() - 1);
                    let vo = vert_off + vi * 12;
                    let p = Vec3::new(
                        read_f32_le(data, vo),
                        read_f32_le(data, vo + 4),
                        read_f32_le(data, vo + 8),
                    );
                    let wp = bone_mats[b].transform_point(p);
                    let r = wp.len();
                    if r > max_r {
                        max_r = r;
                    }
                    xverts.push(wp);
                }

                for mi in 0..num_mesh {
                    let moff = mesh_off + mi * 20;
                    if moff + 20 > data.len() {
                        break;
                    }
                    let tri_off = read_i32_le(data, moff + 4).max(0) as usize;
                    let skinref = read_i32_le(data, moff + 8).max(0) as usize;
                    let tex_idx = skin_table
                        .get(skinref)
                        .copied()
                        .unwrap_or(skinref)
                        .min(textures.len().saturating_sub(1));

                    let mut ptr = tri_off;
                    while ptr + 2 <= data.len() {
                        let cmd = read_i16_le(data, ptr);
                        ptr += 2;
                        if cmd == 0 {
                            break;
                        }
                        let is_fan = cmd < 0;
                        let count = cmd.unsigned_abs() as usize;
                        if count < 3 || ptr + count * 8 > data.len() {
                            break;
                        }

                        let mut vlist = Vec::with_capacity(count);
                        for k in 0..count {
                            let vo = ptr + k * 8;
                            let vi = read_u16_le(data, vo) as usize;
                            let s = read_i16_le(data, vo + 4) as f32;
                            let t = read_i16_le(data, vo + 6) as f32;
                            let pos = xverts.get(vi).copied().unwrap_or_default();
                            vlist.push(MdlVert { pos, u: s, v: t });
                        }
                        ptr += count * 8;

                        let mut emit = |a: MdlVert, b: MdlVert, c: MdlVert| {
                            let n = b.pos.sub(a.pos).cross(c.pos.sub(a.pos)).normalize();
                            let shade = ((n.z * 0.35 + n.x * 0.25 + 0.65).clamp(0.35, 1.0) * 240.0) as u8;
                            tris.push(MdlTri {
                                v0: a,
                                v1: b,
                                v2: c,
                                normal: n,
                                tex_idx,
                                shade,
                            });
                        };

                        if is_fan {
                            for k in 1..(count - 1) {
                                emit(vlist[0], vlist[k], vlist[k + 1]);
                            }
                        } else {
                            for k in 0..(count - 2) {
                                if (k & 1) == 0 {
                                    emit(vlist[k], vlist[k + 1], vlist[k + 2]);
                                } else {
                                    emit(vlist[k + 1], vlist[k], vlist[k + 2]);
                                }
                            }
                        }
                    }
                }
            }

            if !tris.is_empty() {
                frames.push(tris);
            }
        }

        if frames.is_empty() {
            return Err("MDL contains no triangles");
        }

        Ok(Self {
            textures,
            frames,
            radius: max_r,
        })
    }
}

fn parse_mdl_textures(data: &[u8]) -> (Vec<Texture3D>, Vec<usize>) {
    let mut textures = Vec::new();
    let mut skin_table = Vec::new();

    if data.len() >= 204 && &data[0..4] == b"IDST" {
        let num_tex = (read_i32_le(data, 180).max(0) as usize).min(128);
        let tex_idx = read_i32_le(data, 184).max(0) as usize;
        let num_skinref = (read_i32_le(data, 192).max(0) as usize).min(256);
        let skin_idx = read_i32_le(data, 200).max(0) as usize;

        for i in 0..num_tex {
            let off = tex_idx + i * 80;
            if off + 80 > data.len() {
                break;
            }
            // mstudiotexture_t: 0..64 name, 64..68 flags, 68..72 width, 72..76 height, 76..80 index
            let w = read_i32_le(data, off + 68).max(0) as usize;
            let h = read_i32_le(data, off + 72).max(0) as usize;
            let pix_off = read_i32_le(data, off + 76).max(0) as usize;
            if w == 0 || h == 0 || w > 1024 || h > 1024 {
                textures.push(Texture3D { width: 1, height: 1, alpha_test: false, pixels: vec![0x00B0_B4BC] });
                continue;
            }
            let npix = w * h;
            if pix_off + npix + 768 <= data.len() {
                let pal_off = pix_off + npix;
                let mut pal = [0u32; 256];
                for c in 0..256 {
                    let r = data[pal_off + c * 3] as u32;
                    let g = data[pal_off + c * 3 + 1] as u32;
                    let b = data[pal_off + c * 3 + 2] as u32;
                    pal[c] = (r << 16) | (g << 8) | b;
                }
                let mut pixels = vec![0u32; npix];
                let src = &data[pix_off..pix_off + npix];
                for p in 0..npix {
                    pixels[p] = pal[src[p] as usize];
                }
                textures.push(Texture3D { width: w, height: h, alpha_test: false, pixels });
            } else {
                textures.push(Texture3D { width: 1, height: 1, alpha_test: false, pixels: vec![0x00B0_B4BC] });
            }
        }

        for i in 0..num_skinref {
            let off = skin_idx + i * 2;
            if off + 2 <= data.len() {
                skin_table.push(read_u16_le(data, off) as usize);
            }
        }
    }

    if textures.is_empty() {
        textures.push(Texture3D { width: 1, height: 1, alpha_test: false, pixels: vec![0x00C8_B898] });
    }
    (textures, skin_table)
}
