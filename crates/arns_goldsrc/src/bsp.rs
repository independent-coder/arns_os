//! **GoldSrc BSP v30 Parser** — 100% Pure-Rust `#![no_std]` loader for Half-Life `.bsp` maps
//! (Planes, Miptex Textures, Vertices, TexInfo, Faces, 24-bit RGB Lightmaps, Edges, Surfedges, Entities)
//! plus a built-in true-3D multi-story Test Chamber fallback map.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use libm::{cosf, floorf, sinf, sqrtf};

use crate::wad3::{
    Texture3D, Wad3, cstr_upper, decode_miptex, procedural_texture, read_f32_le, read_i16_le,
    read_i32_le, read_u16_le, read_u32_le,
};

pub const BSP_VERSION_GOLDSRC: u32 = 30;

const LUMP_ENTITIES: usize = 0;
const LUMP_PLANES: usize = 1;
const LUMP_TEXTURES: usize = 2;
const LUMP_VERTEXES: usize = 3;
const LUMP_VISIBILITY: usize = 4;
const LUMP_NODES: usize = 5;
const LUMP_TEXINFO: usize = 6;
const LUMP_FACES: usize = 7;
const LUMP_LIGHTING: usize = 8;
const LUMP_LEAVES: usize = 10;
const LUMP_MARKSURFACES: usize = 11;
const LUMP_EDGES: usize = 12;
const LUMP_SURFEDGES: usize = 13;
const LUMP_MODELS: usize = 14;

#[derive(Clone, Copy, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    #[inline(always)]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline(always)]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline(always)]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline(always)]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline(always)]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline(always)]
    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    #[inline(always)]
    pub fn len(self) -> f32 {
        sqrtf(self.dot(self))
    }

    #[inline(always)]
    pub fn normalize(self) -> Self {
        let l = self.len();
        if l > 1e-6 { self.scale(1.0 / l) } else { Self::new(0.0, 0.0, 1.0) }
    }
}

#[derive(Clone, Copy)]
pub struct FaceVert {
    pub pos: Vec3,
    pub u: f32,
    pub v: f32,
    pub lu: f32,
    pub lv: f32,
}

#[derive(Clone)]
pub struct WorldFace {
    pub verts: Vec<FaceVert>,
    pub normal: Vec3,
    pub dist: f32,
    pub center: Vec3,
    pub radius: f32,
    pub tex_idx: usize,
    pub lm_offset: Option<usize>,
    pub lm_w: usize,
    pub lm_h: usize,
    pub tint: (u8, u8, u8),
}

#[derive(Clone, Copy)]
pub struct BspNode {
    pub plane_idx: usize,
    pub children: [i16; 2],
}

#[derive(Clone, Copy)]
pub struct BspLeaf {
    pub vis_offset: i32,
    pub first_mark: usize,
    pub num_marks: usize,
}

#[derive(Clone)]
pub struct BspSubmodel {
    pub mins: Vec3,
    pub maxs: Vec3,
    pub origin: Vec3,
    /// Indices into `BspMap::faces`.
    pub faces: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BrushKind {
    Wall,
    Door,
    Button,
    Breakable,
    Plat,
    Ladder,
    ChangeLevel,
}

#[derive(Clone)]
pub struct BrushEntity {
    pub kind: BrushKind,
    pub model_idx: usize,
    pub targetname: String,
    pub target: String,
    pub next_map: String,
    pub landmark: String,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub base_origin: Vec3,
    pub cur_offset: Vec3,
    pub move_dir: Vec3,
    pub move_dist: f32,
    pub speed: f32,
    pub wait: f32,
    pub state: u8, // 0=closed/idle, 1=opening, 2=open/waiting, 3=closing
    pub wait_timer: f32,
    pub health: i32,
    pub active: bool,
    pub solid: bool,
    pub visible: bool,
    pub rendermode: u8, // 0=normal, 2=texture alpha, 4=solid cutout, 5=additive
    pub renderamt: u8,  // 0..255 opacity
}

impl BrushEntity {
    #[inline]
    pub fn world_mins(&self) -> Vec3 {
        self.mins.add(self.cur_offset)
    }

    #[inline]
    pub fn world_maxs(&self) -> Vec3 {
        self.maxs.add(self.cur_offset)
    }

    #[inline]
    pub fn world_center(&self) -> Vec3 {
        self.world_mins().add(self.world_maxs()).scale(0.5)
    }
}

#[derive(Clone)]
pub struct PointEntity {
    pub classname: String,
    pub model_path: String,
    pub origin: Vec3,
    pub yaw: f32,
    pub alive: bool,
    pub hostile: bool,
    pub following: bool,
    pub hp: i32,
    pub awake: bool,
    pub attack_cd: f32,
    pub anim_phase: f32,
}

pub struct BspMap {
    pub name: String,
    pub textures: Vec<Texture3D>,
    pub lightmaps: Vec<u8>,
    pub faces: Vec<WorldFace>,
    /// True for faces belonging to worldspawn (`*0`), false for brush submodels (`*1..`).
    pub world_face_count: usize,
    pub planes: Vec<Plane>,
    pub nodes: Vec<BspNode>,
    pub leaves: Vec<BspLeaf>,
    /// Mapped directly to indices in `self.faces`.
    pub marksurfaces: Vec<usize>,
    pub visibility: Vec<u8>,
    pub submodels: Vec<BspSubmodel>,
    pub entities: Vec<BrushEntity>,
    pub point_entities: Vec<PointEntity>,
    pub landmarks: BTreeMap<String, Vec3>,
    pub player_start: (Vec3, f32), // (origin, yaw_rad)
}

#[derive(Clone, Copy)]
pub struct Plane {
    pub normal: Vec3,
    pub dist: f32,
}

struct TexInfo {
    s_vec: Vec3,
    s_off: f32,
    t_vec: Vec3,
    t_off: f32,
    miptex: usize,
    flags: i32,
}

impl BspMap {
    /// Parse a GoldSrc BSP v30 file, optionally resolving external textures from a `Wad3`.
    pub fn parse(data: &[u8], name: &str, wad3: Option<&Wad3>) -> Result<Self, &'static str> {
        if data.len() < 4 + 15 * 8 {
            return Err("BSP file too small");
        }
        let version = read_u32_le(data, 0);
        if version != BSP_VERSION_GOLDSRC {
            return Err("Unsupported BSP version (expected GoldSrc v30)");
        }

        let lump_slice = |idx: usize| -> Result<&[u8], &'static str> {
            let base = 4 + idx * 8;
            let off = read_u32_le(data, base) as usize;
            let len = read_u32_le(data, base + 4) as usize;
            if len == 0 {
                return Ok(&[]);
            }
            data.get(off..off + len).ok_or("BSP lump out of bounds")
        };

        let ent_bytes = lump_slice(LUMP_ENTITIES)?;
        let plane_bytes = lump_slice(LUMP_PLANES)?;
        let tex_bytes = lump_slice(LUMP_TEXTURES)?;
        let vert_bytes = lump_slice(LUMP_VERTEXES)?;
        let vis_bytes = lump_slice(LUMP_VISIBILITY)?;
        let node_bytes = lump_slice(LUMP_NODES)?;
        let ti_bytes = lump_slice(LUMP_TEXINFO)?;
        let face_bytes = lump_slice(LUMP_FACES)?;
        let light_bytes = lump_slice(LUMP_LIGHTING)?;
        let leaf_bytes = lump_slice(LUMP_LEAVES)?;
        let mark_bytes = lump_slice(LUMP_MARKSURFACES)?;
        let edge_bytes = lump_slice(LUMP_EDGES)?;
        let se_bytes = lump_slice(LUMP_SURFEDGES)?;
        let model_bytes = lump_slice(LUMP_MODELS)?;

        // 1. Entities -> parsed after LUMP_MODELS so brush entities can attach to submodels

        // 2. Planes (20 bytes each)
        let mut planes = Vec::with_capacity(plane_bytes.len() / 20);
        for ch in plane_bytes.chunks_exact(20) {
            planes.push(Plane {
                normal: Vec3::new(read_f32_le(ch, 0), read_f32_le(ch, 4), read_f32_le(ch, 8)),
                dist: read_f32_le(ch, 12),
            });
        }

        // 3. Textures (LUMP_TEXTURES: u32 count, count * i32 offsets -> miptex headers)
        let mut textures = Vec::new();
        let mut tex_names = Vec::new();
        if tex_bytes.len() >= 4 {
            let count = (read_u32_le(tex_bytes, 0) as usize).min(4096);
            for i in 0..count {
                let off_pos = 4 + i * 4;
                if off_pos + 4 > tex_bytes.len() {
                    break;
                }
                let off = read_i32_le(tex_bytes, off_pos);
                if off < 0 || (off as usize) + 40 > tex_bytes.len() {
                    tex_names.push(String::from("MISSING"));
                    textures.push(procedural_texture("MISSING"));
                    continue;
                }
                let slice = &tex_bytes[off as usize..];
                let tname = cstr_upper(&slice[0..16]);
                let tex = decode_miptex(slice)
                    .map(|(_, t)| t)
                    .or_else(|| wad3.and_then(|w| w.textures.get(&tname).cloned()))
                    .unwrap_or_else(|| procedural_texture(&tname));
                tex_names.push(tname);
                textures.push(tex);
            }
        }
        if textures.is_empty() {
            tex_names.push(String::from("DEFAULT"));
            textures.push(procedural_texture("DEFAULT"));
        }

        // 4. Vertices (12 bytes each)
        let mut verts = Vec::with_capacity(vert_bytes.len() / 12);
        for ch in vert_bytes.chunks_exact(12) {
            verts.push(Vec3::new(read_f32_le(ch, 0), read_f32_le(ch, 4), read_f32_le(ch, 8)));
        }

        // 5. TexInfo (40 bytes each)
        let mut texinfos = Vec::with_capacity(ti_bytes.len() / 40);
        for ch in ti_bytes.chunks_exact(40) {
            let miptex = (read_i32_le(ch, 32).max(0) as usize).min(textures.len() - 1);
            texinfos.push(TexInfo {
                s_vec: Vec3::new(read_f32_le(ch, 0), read_f32_le(ch, 4), read_f32_le(ch, 8)),
                s_off: read_f32_le(ch, 12),
                t_vec: Vec3::new(read_f32_le(ch, 16), read_f32_le(ch, 20), read_f32_le(ch, 24)),
                t_off: read_f32_le(ch, 28),
                miptex,
                flags: read_i32_le(ch, 36),
            });
        }

        // 6. Edges (4 bytes: 2 × u16) & Surfedges (4 bytes: i32)
        let mut edges = Vec::with_capacity(edge_bytes.len() / 4);
        for ch in edge_bytes.chunks_exact(4) {
            edges.push((read_u16_le(ch, 0) as usize, read_u16_le(ch, 2) as usize));
        }
        let mut surfedges = Vec::with_capacity(se_bytes.len() / 4);
        for ch in se_bytes.chunks_exact(4) {
            surfedges.push(read_i32_le(ch, 0));
        }

        // 7. Faces (20 bytes each) + original BSP face index -> WorldFace index map
        let lightmaps = light_bytes.to_vec();
        let num_raw_faces = face_bytes.len() / 20;
        let mut faces = Vec::with_capacity(num_raw_faces);
        let mut raw_to_world: Vec<Option<usize>> = vec![None; num_raw_faces];
        for (raw_fi, ch) in face_bytes.chunks_exact(20).enumerate() {
            let plane_idx = read_u16_le(ch, 0) as usize;
            let side = read_i16_le(ch, 2);
            let first_edge = read_i32_le(ch, 4) as usize;
            let num_edges = read_i16_le(ch, 8).max(0) as usize;
            let ti_idx = read_i16_le(ch, 10).max(0) as usize;
            let lm_off_raw = read_i32_le(ch, 16);

            if num_edges < 3 || first_edge + num_edges > surfedges.len() || ti_idx >= texinfos.len() {
                continue;
            }
            let ti = &texinfos[ti_idx];
            if (ti.flags & 1) != 0 {
                continue; // Special / sky / tool flag
            }
            let tname = &tex_names[ti.miptex];
            if tname == "SKY"
                || tname == "CLIP"
                || tname == "ORIGIN"
                || tname == "HINT"
                || tname == "SKIP"
                || tname == "NULL"
                || tname.contains("TRIGGER")
            {
                continue;
            }

            let mut fverts = Vec::with_capacity(num_edges);
            let mut min_u = f32::MAX;
            let mut max_u = f32::MIN;
            let mut min_v = f32::MAX;
            let mut max_v = f32::MIN;
            let mut center = Vec3::default();

            for e in 0..num_edges {
                let se = surfedges[first_edge + e];
                let vi = if se >= 0 {
                    edges.get(se as usize).map(|p| p.0)
                } else {
                    edges.get((-se) as usize).map(|p| p.1)
                };
                let Some(vi) = vi else { continue };
                let Some(&pos) = verts.get(vi) else { continue };
                let u = pos.dot(ti.s_vec) + ti.s_off;
                let v = pos.dot(ti.t_vec) + ti.t_off;
                if u < min_u { min_u = u; }
                if u > max_u { max_u = u; }
                if v < min_v { min_v = v; }
                if v > max_v { max_v = v; }
                center = center.add(pos);
                fverts.push(FaceVert { pos, u, v, lu: 0.0, lv: 0.0 });
            }
            if fverts.len() < 3 {
                continue;
            }
            center = center.scale(1.0 / (fverts.len() as f32));
            let mut radius = 0.0f32;
            for fv in &fverts {
                let d = fv.pos.sub(center).len();
                if d > radius {
                    radius = d;
                }
            }

            let (normal, dist) = if let Some(pl) = planes.get(plane_idx) {
                if side != 0 {
                    (pl.normal.scale(-1.0), -pl.dist)
                } else {
                    (pl.normal, pl.dist)
                }
            } else {
                let n = fverts[1].pos.sub(fverts[0].pos).cross(fverts[2].pos.sub(fverts[0].pos)).normalize();
                (n, n.dot(fverts[0].pos))
            };

            // Compute GoldSrc lightmap dimensions: floor(max/16) - floor(min/16) + 1
            let bmin_u = floorf(min_u / 16.0);
            let bmax_u = floorf(max_u / 16.0);
            let bmin_v = floorf(min_v / 16.0);
            let bmax_v = floorf(max_v / 16.0);
            let lm_w = ((bmax_u - bmin_u) as i32 + 1).clamp(1, 64) as usize;
            let lm_h = ((bmax_v - bmin_v) as i32 + 1).clamp(1, 64) as usize;

            let lm_offset = if lm_off_raw >= 0
                && (lm_off_raw as usize) + lm_w * lm_h * 3 <= lightmaps.len()
            {
                for fv in &mut fverts {
                    fv.lu = ((fv.u / 16.0) - bmin_u + 0.5).clamp(0.0, lm_w as f32 - 0.01);
                    fv.lv = ((fv.v / 16.0) - bmin_v + 0.5).clamp(0.0, lm_h as f32 - 0.01);
                }
                Some(lm_off_raw as usize)
            } else {
                None
            };

            // Subtle directional ambient tint when no lightmap exists
            let sun = (normal.z * 0.35 + normal.x * 0.20 + 0.65).clamp(0.35, 1.0);
            let v_t = (sun * 220.0) as u8;

            raw_to_world[raw_fi] = Some(faces.len());
            faces.push(WorldFace {
                verts: fverts,
                normal,
                dist,
                center,
                radius,
                tex_idx: ti.miptex,
                lm_offset,
                lm_w,
                lm_h,
                tint: (v_t, v_t, v_t),
            });
        }

        // 8. BSP Nodes (24 bytes), Leaves (28 bytes), Marksurfaces (2 bytes), PVS Visibility
        let mut nodes = Vec::with_capacity(node_bytes.len() / 24);
        for ch in node_bytes.chunks_exact(24) {
            nodes.push(BspNode {
                plane_idx: read_u32_le(ch, 0) as usize,
                children: [read_i16_le(ch, 4), read_i16_le(ch, 6)],
            });
        }

        let mut raw_marks = Vec::with_capacity(mark_bytes.len() / 2);
        for ch in mark_bytes.chunks_exact(2) {
            raw_marks.push(read_u16_le(ch, 0) as usize);
        }

        let mut leaves = Vec::with_capacity(leaf_bytes.len() / 28);
        let mut marksurfaces = Vec::with_capacity(raw_marks.len());
        for ch in leaf_bytes.chunks_exact(28) {
            let vis_offset = read_i32_le(ch, 4);
            let first_raw = read_u16_le(ch, 20) as usize;
            let num_raw = read_u16_le(ch, 22) as usize;
            let first_mark = marksurfaces.len();
            let end_raw = (first_raw + num_raw).min(raw_marks.len());
            for &rf in &raw_marks[first_raw..end_raw] {
                if let Some(Some(wf)) = raw_to_world.get(rf) {
                    marksurfaces.push(*wf);
                }
            }
            let num_marks = marksurfaces.len() - first_mark;
            leaves.push(BspLeaf {
                vis_offset,
                first_mark,
                num_marks,
            });
        }

        // 9. BSP Models (64 bytes each: model 0 = worldspawn, 1.. = brush submodels)
        let mut submodels = Vec::with_capacity(model_bytes.len() / 64);
        let mut world_face_count = faces.len();
        for (mi, ch) in model_bytes.chunks_exact(64).enumerate() {
            let mins = Vec3::new(read_f32_le(ch, 0), read_f32_le(ch, 4), read_f32_le(ch, 8));
            let maxs = Vec3::new(read_f32_le(ch, 12), read_f32_le(ch, 16), read_f32_le(ch, 20));
            let origin = Vec3::new(read_f32_le(ch, 24), read_f32_le(ch, 28), read_f32_le(ch, 32));
            let first_raw = read_i32_le(ch, 56).max(0) as usize;
            let num_raw = read_i32_le(ch, 60).max(0) as usize;
            let mut mfaces = Vec::new();
            let end_raw = (first_raw + num_raw).min(raw_to_world.len());
            for &opt_wf in &raw_to_world[first_raw..end_raw] {
                if let Some(wf) = opt_wf {
                    mfaces.push(wf);
                }
            }
            if mi == 0 {
                world_face_count = mfaces.last().map(|&i| i + 1).unwrap_or(faces.len());
            }
            submodels.push(BspSubmodel {
                mins,
                maxs,
                origin,
                faces: mfaces,
            });
        }

        // 10. Parse LUMP_ENTITIES for player_start, landmarks, brush entities & point (.mdl) entities
        let (player_start, entities, point_entities, landmarks) = parse_entities(ent_bytes, &submodels);

        Ok(Self {
            name: name.to_string(),
            textures,
            lightmaps,
            faces,
            world_face_count,
            planes,
            nodes,
            leaves,
            marksurfaces,
            visibility: vis_bytes.to_vec(),
            submodels,
            entities,
            point_entities,
            landmarks,
            player_start,
        })
    }

    /// Walk the GoldSrc BSP tree to locate the leaf containing `pos`.
    pub fn find_leaf(&self, pos: Vec3) -> Option<usize> {
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return None;
        }
        let mut idx: i32 = 0;
        for _ in 0..128 {
            if idx < 0 {
                let leaf_idx = (!idx) as usize;
                return if leaf_idx < self.leaves.len() { Some(leaf_idx) } else { None };
            }
            let Some(nd) = self.nodes.get(idx as usize) else { return None };
            let Some(pl) = self.planes.get(nd.plane_idx) else { return None };
            let d = pl.normal.dot(pos) - pl.dist;
            idx = if d >= 0.0 { nd.children[0] as i32 } else { nd.children[1] as i32 };
        }
        None
    }

    /// Collect all potentially visible `WorldFace` indices from `eye` using GoldSrc RLE PVS.
    /// Falls back to all faces when outside the BSP (e.g. noclip in void) or when no PVS is present.
    pub fn collect_pvs_faces(
        &self,
        eye: Vec3,
        out_faces: &mut Vec<usize>,
        seen_mark: &mut Vec<u32>,
        gen_id: u32,
    ) {
        out_faces.clear();
        if seen_mark.len() < self.faces.len() {
            seen_mark.resize(self.faces.len(), 0);
        }

        let leaf_idx = self.find_leaf(eye);
        let vis_off = leaf_idx
            .and_then(|li| if li == 0 { None } else { self.leaves.get(li) })
            .map(|l| l.vis_offset)
            .unwrap_or(-1);

        if vis_off < 0 || self.visibility.is_empty() || self.leaves.len() <= 1 {
            out_faces.extend(0..self.faces.len());
            return;
        }

        let mut vp = vis_off as usize;
        let mut cur_leaf = 1usize; // Leaf 0 is solid void; PVS bit 0 = leaf 1
        let num_leaves = self.leaves.len();

        while cur_leaf < num_leaves && vp < self.visibility.len() {
            let b = self.visibility[vp];
            vp += 1;
            if b == 0 {
                if vp >= self.visibility.len() {
                    break;
                }
                cur_leaf += (self.visibility[vp] as usize) * 8;
                vp += 1;
            } else {
                for bit in 0..8usize {
                    if (b & (1 << bit)) != 0 {
                        let li = cur_leaf + bit;
                        if li < num_leaves {
                            let leaf = self.leaves[li];
                            let end = (leaf.first_mark + leaf.num_marks).min(self.marksurfaces.len());
                            for &wf in &self.marksurfaces[leaf.first_mark..end] {
                                if seen_mark[wf] != gen_id {
                                    seen_mark[wf] = gen_id;
                                    out_faces.push(wf);
                                }
                            }
                        }
                    }
                }
                cur_leaf += 8;
            }
        }

        // Also include the camera's own leaf just in case
        if let Some(li) = leaf_idx {
            if let Some(leaf) = self.leaves.get(li) {
                let end = (leaf.first_mark + leaf.num_marks).min(self.marksurfaces.len());
                for &wf in &self.marksurfaces[leaf.first_mark..end] {
                    if seen_mark[wf] != gen_id {
                        seen_mark[wf] = gen_id;
                        out_faces.push(wf);
                    }
                }
            }
        }

        // Safety fallback if PVS yielded 0 faces (e.g. noclipping through wall boundary)
        if out_faces.is_empty() {
            out_faces.extend(0..self.faces.len());
        }
    }

    /// Built-in true-3D Multi-Story Test Chamber (with overhead catwalk, ramp, pillars & glowing core).
    pub fn builtin_demo() -> Self {
        let textures = vec![
            procedural_texture("FLOOR_CONCRETE"), // 0
            procedural_texture("LAB_WALL"),       // 1
            procedural_texture("HAZARD_STRIPE"),  // 2
            procedural_texture("CEIL_PANEL"),     // 3
            procedural_texture("LIGHT_CORE"),     // 4
        ];
        let mut faces = Vec::new();

        // Helper to push an axis-aligned or arbitrary quad with outward normal & tint
        fn push_quad(
            faces: &mut Vec<WorldFace>,
            p0: Vec3,
            p1: Vec3,
            p2: Vec3,
            p3: Vec3,
            tex_idx: usize,
            tint: (u8, u8, u8),
            uv_scale: f32,
        ) {
            let e1 = p1.sub(p0);
            let e2 = p3.sub(p0);
            let normal = e1.cross(e2).normalize();
            let dist = normal.dot(p0);
            let u_axis = e1.normalize();
            let v_axis = normal.cross(u_axis).normalize();
            let pts = [p0, p1, p2, p3];
            let mut center = Vec3::default();
            let mut fverts = Vec::with_capacity(4);
            for p in pts {
                center = center.add(p);
                let rel = p.sub(p0);
                fverts.push(FaceVert {
                    pos: p,
                    u: rel.dot(u_axis) * uv_scale,
                    v: rel.dot(v_axis) * uv_scale,
                    lu: 0.0,
                    lv: 0.0,
                });
            }
            center = center.scale(0.25);
            let mut radius = 0.0f32;
            for fv in &fverts {
                radius = radius.max(fv.pos.sub(center).len());
            }
            faces.push(WorldFace {
                verts: fverts,
                normal,
                dist,
                center,
                radius,
                tex_idx,
                lm_offset: None,
                lm_w: 1,
                lm_h: 1,
                tint,
            });
        }

        // Helper to push a solid 3D box (6 outward-facing quads)
        #[allow(clippy::too_many_arguments)]
        fn push_box(
            faces: &mut Vec<WorldFace>,
            x0: f32,
            y0: f32,
            z0: f32,
            x1: f32,
            y1: f32,
            z1: f32,
            side_tex: usize,
            top_tex: usize,
            tint: (u8, u8, u8),
        ) {
            // Top (+Z)
            push_quad(faces, Vec3::new(x0, y0, z1), Vec3::new(x1, y0, z1), Vec3::new(x1, y1, z1), Vec3::new(x0, y1, z1), top_tex, tint, 1.0);
            // Bottom (-Z)
            let bot_t = ((tint.0 as u16 * 2 / 3) as u8, (tint.1 as u16 * 2 / 3) as u8, (tint.2 as u16 * 2 / 3) as u8);
            push_quad(faces, Vec3::new(x0, y1, z0), Vec3::new(x1, y1, z0), Vec3::new(x1, y0, z0), Vec3::new(x0, y0, z0), top_tex, bot_t, 1.0);
            // Front (-Y)
            push_quad(faces, Vec3::new(x0, y0, z0), Vec3::new(x1, y0, z0), Vec3::new(x1, y0, z1), Vec3::new(x0, y0, z1), side_tex, tint, 1.0);
            // Back (+Y)
            push_quad(faces, Vec3::new(x1, y1, z0), Vec3::new(x0, y1, z0), Vec3::new(x0, y1, z1), Vec3::new(x1, y1, z1), side_tex, tint, 1.0);
            // Left (-X)
            let side_t = ((tint.0 as u16 * 4 / 5) as u8, (tint.1 as u16 * 4 / 5) as u8, (tint.2 as u16 * 4 / 5) as u8);
            push_quad(faces, Vec3::new(x0, y1, z0), Vec3::new(x0, y0, z0), Vec3::new(x0, y0, z1), Vec3::new(x0, y1, z1), side_tex, side_t, 1.0);
            // Right (+X)
            push_quad(faces, Vec3::new(x1, y0, z0), Vec3::new(x1, y1, z0), Vec3::new(x1, y1, z1), Vec3::new(x1, y0, z1), side_tex, side_t, 1.0);
        }

        // Main Test Chamber interior (-320..320, -320..320, 0..320)
        // Floor (+Z normal)
        push_quad(&mut faces, Vec3::new(-320.0, -320.0, 0.0), Vec3::new(320.0, -320.0, 0.0), Vec3::new(320.0, 320.0, 0.0), Vec3::new(-320.0, 320.0, 0.0), 0, (200, 208, 220), 1.0);
        // Ceiling (-Z normal)
        push_quad(&mut faces, Vec3::new(-320.0, 320.0, 320.0), Vec3::new(320.0, 320.0, 320.0), Vec3::new(320.0, -320.0, 320.0), Vec3::new(-320.0, -320.0, 320.0), 3, (150, 165, 190), 1.0);
        // North wall (y = 320, normal -Y)
        push_quad(&mut faces, Vec3::new(-320.0, 320.0, 0.0), Vec3::new(320.0, 320.0, 0.0), Vec3::new(320.0, 320.0, 320.0), Vec3::new(-320.0, 320.0, 320.0), 1, (220, 210, 195), 1.0);
        // South wall (y = -320, normal +Y)
        push_quad(&mut faces, Vec3::new(320.0, -320.0, 0.0), Vec3::new(-320.0, -320.0, 0.0), Vec3::new(-320.0, -320.0, 320.0), Vec3::new(320.0, -320.0, 320.0), 1, (195, 205, 220), 1.0);
        // West wall (x = -320, normal +X)
        push_quad(&mut faces, Vec3::new(-320.0, -320.0, 0.0), Vec3::new(-320.0, 320.0, 0.0), Vec3::new(-320.0, 320.0, 320.0), Vec3::new(-320.0, -320.0, 320.0), 1, (185, 195, 210), 1.0);
        // East wall (x = 320, normal -X)
        push_quad(&mut faces, Vec3::new(320.0, 320.0, 0.0), Vec3::new(320.0, -320.0, 0.0), Vec3::new(320.0, -320.0, 320.0), Vec3::new(320.0, 320.0, 320.0), 1, (215, 195, 175), 1.0);

        // True-3D Elevated Catwalk Bridge (walkable OVER and UNDER! z = 112..128)
        push_box(&mut faces, -320.0, 80.0, 112.0, 320.0, 192.0, 128.0, 2, 0, (240, 215, 175));
        // Bridge safety low curbs
        push_box(&mut faces, -320.0, 80.0, 128.0, 180.0, 88.0, 144.0, 2, 2, (255, 210, 120));
        // Support columns under the catwalk
        push_box(&mut faces, -220.0, 108.0, 0.0, -180.0, 164.0, 112.0, 1, 1, (180, 190, 205));
        push_box(&mut faces, 180.0, 108.0, 0.0, 220.0, 164.0, 112.0, 1, 1, (180, 190, 205));

        // 3D Staircase / Ramp leading up to the catwalk on the East side (x = 200..300)
        for step in 0..8usize {
            let sz = (step + 1) as f32 * 16.0;
            let sy0 = -120.0 + (step as f32) * 25.0;
            let sy1 = sy0 + 26.0;
            push_box(&mut faces, 210.0, sy0, 0.0, 310.0, sy1, sz, 2, 0, (220, 210, 190));
        }

        // Central Anti-Mass Glowing Core (suspended in mid-air at z = 160..224!)
        push_box(&mut faces, -36.0, -36.0, 164.0, 36.0, 36.0, 236.0, 4, 4, (255, 225, 140));
        // Pedestal beneath the core
        push_box(&mut faces, -52.0, -52.0, 0.0, 52.0, 52.0, 28.0, 2, 0, (230, 200, 150));

        // Hazard control console on West side
        push_box(&mut faces, -290.0, -140.0, 0.0, -220.0, -40.0, 44.0, 2, 4, (245, 205, 140));

        let world_face_count = faces.len();
        Self {
            name: "TEST_CHAMBER_3D".to_string(),
            textures,
            lightmaps: Vec::new(),
            faces,
            world_face_count,
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            marksurfaces: Vec::new(),
            visibility: Vec::new(),
            submodels: Vec::new(),
            entities: Vec::new(),
            point_entities: Vec::new(),
            landmarks: BTreeMap::new(),
            player_start: (Vec3::new(0.0, -220.0, 64.0), core::f32::consts::FRAC_PI_2),
        }
    }
}

/// Parse `LUMP_ENTITIES` text for `info_player_start`, `info_landmark`, brush entities (`*N`) & `.mdl` point entities.
fn parse_entities(
    ent_bytes: &[u8],
    submodels: &[BspSubmodel],
) -> ((Vec3, f32), Vec<BrushEntity>, Vec<PointEntity>, BTreeMap<String, Vec3>) {
    let text = core::str::from_utf8(ent_bytes).unwrap_or("");
    let mut start_pos: Option<(Vec3, f32)> = None;
    let mut dm_pos: Option<(Vec3, f32)> = None;
    let mut entities = Vec::new();
    let mut point_entities = Vec::new();
    let mut landmarks = BTreeMap::new();

    for block in text.split('}') {
        let Some(start) = block.find('{') else { continue };
        let body = &block[start + 1..];
        let mut classname = "";
        let mut model_str = "";
        let mut targetname = "";
        let mut target = "";
        let mut next_map = "";
        let mut landmark = "";
        let mut origin = Vec3::default();
        let mut has_origin = false;
        let mut angle_deg = 0.0f32;
        let mut has_angles = false;
        let mut angles_vec = Vec3::default();
        let mut speed = 100.0f32;
        let mut wait = 4.0f32;
        let mut lip = 8.0f32;
        let mut health = 25i32;
        let mut rendermode = 0u8;
        let mut renderamt = 255u8;

        for line in body.lines() {
            let mut qs = line.split('"');
            let _ = qs.next();
            let k = qs.next().unwrap_or("");
            let _ = qs.next();
            let v = qs.next().unwrap_or("");
            match k {
                "classname" => classname = v,
                "model" => model_str = v,
                "targetname" => targetname = v,
                "target" => target = v,
                "map" => next_map = v,
                "landmark" => landmark = v,
                "origin" => {
                    let mut nums = v.split_whitespace();
                    if let (Some(sx), Some(sy), Some(sz)) = (nums.next(), nums.next(), nums.next()) {
                        origin = Vec3::new(parse_f32_simple(sx), parse_f32_simple(sy), parse_f32_simple(sz));
                        has_origin = true;
                    }
                }
                "angle" => angle_deg = parse_f32_simple(v),
                "angles" => {
                    let mut nums = v.split_whitespace();
                    if let (Some(p), Some(y), Some(r)) = (nums.next(), nums.next(), nums.next()) {
                        angles_vec = Vec3::new(parse_f32_simple(p), parse_f32_simple(y), parse_f32_simple(r));
                        has_angles = true;
                    }
                }
                "speed" => {
                    let s = parse_f32_simple(v);
                    if s > 1.0 { speed = s; }
                }
                "wait" => wait = parse_f32_simple(v),
                "lip" => lip = parse_f32_simple(v),
                "health" => {
                    let h = parse_f32_simple(v) as i32;
                    if h > 0 { health = h; }
                }
                "rendermode" => rendermode = (parse_f32_simple(v) as i32).clamp(0, 5) as u8,
                "renderamt" => renderamt = (parse_f32_simple(v) as i32).clamp(0, 255) as u8,
                _ => {}
            }
        }

        if has_origin {
            let yaw = if has_angles {
                angles_vec.y * core::f32::consts::PI / 180.0
            } else {
                angle_deg * core::f32::consts::PI / 180.0
            };
            if classname == "info_player_start" && start_pos.is_none() {
                start_pos = Some((origin, yaw));
            } else if classname == "info_player_deathmatch" && dm_pos.is_none() {
                dm_pos = Some((origin, yaw));
            } else if classname == "info_landmark" && !targetname.is_empty() {
                landmarks.insert(targetname.to_ascii_lowercase(), origin);
            } else if !model_str.starts_with('*') {
                // Check for NPC / weapon / item / prop `.mdl` point entities!
                let mdl_path: Option<&str> = if model_str.len() >= 4
                    && model_str[model_str.len() - 4..].eq_ignore_ascii_case(".mdl")
                {
                    Some(model_str)
                } else {
                    match classname {
                        "monster_scientist" | "monster_sitting_scientist" => Some("models/scientist.mdl"),
                        "monster_barney" => Some("models/barney.mdl"),
                        "monster_headcrab" => Some("models/headcrab.mdl"),
                        "monster_zombie" => Some("models/zombie.mdl"),
                        "monster_houndeye" => Some("models/houndeye.mdl"),
                        "monster_bullchicken" => Some("models/bullsquid.mdl"),
                        "monster_alien_slave" => Some("models/islave.mdl"),
                        "monster_human_grunt" => Some("models/hgrunt.mdl"),
                        "monster_gman" => Some("models/gman.mdl"),
                        "weapon_crowbar" => Some("models/w_crowbar.mdl"),
                        "weapon_9mmhandgun" | "weapon_glock" => Some("models/w_9mmhandgun.mdl"),
                        "weapon_shotgun" => Some("models/w_shotgun.mdl"),
                        "weapon_9mmAR" | "weapon_mp5" => Some("models/w_9mmar.mdl"),
                        "item_healthkit" => Some("models/w_medkit.mdl"),
                        "item_battery" => Some("models/w_battery.mdl"),
                        "item_suit" => Some("models/w_suit.mdl"),
                        _ => None,
                    }
                };
                if let Some(mp) = mdl_path {
                    let (hostile, hp) = match classname {
                        "monster_headcrab" => (true, 20),
                        "monster_zombie" => (true, 55),
                        "monster_houndeye" => (true, 40),
                        "monster_bullchicken" => (true, 65),
                        "monster_alien_slave" => (true, 45),
                        "monster_human_grunt" => (true, 75),
                        _ => (false, 0),
                    };
                    point_entities.push(PointEntity {
                        classname: classname.to_string(),
                        model_path: mp.to_ascii_lowercase(),
                        origin,
                        yaw,
                        alive: true,
                        hostile,
                        following: false,
                        hp,
                        awake: false,
                        attack_cd: 0.7,
                        anim_phase: (point_entities.len() as f32) * 0.37,
                    });
                }
            }
        }

        // Attach brush entities referencing submodel `*N` (N >= 1)
        if let Some(num_s) = model_str.strip_prefix('*') {
            let mi = parse_f32_simple(num_s) as usize;
            if mi == 0 || mi >= submodels.len() {
                continue;
            }
            let sm = &submodels[mi];
            let (kind, solid, visible) = match classname {
                "func_door" | "func_door_rotating" | "momentary_door" => (BrushKind::Door, true, true),
                "func_button" | "momentary_rot_button" => (BrushKind::Button, true, true),
                "func_breakable" | "func_pushable" => (BrushKind::Breakable, true, true),
                "func_plat" | "func_platrot" | "func_train" | "func_tracktrain" => (BrushKind::Plat, true, true),
                "func_ladder" => (BrushKind::Ladder, false, false),
                "trigger_changelevel" => (BrushKind::ChangeLevel, false, false),
                "func_wall" | "func_wall_toggle" | "func_conveyor" | "func_healthcharger" | "func_recharge" => {
                    (BrushKind::Wall, true, true)
                }
                "func_illusionary" | "func_detail" => (BrushKind::Wall, false, true),
                _ => continue,
            };

            let mins = sm.mins.add(origin);
            let maxs = sm.maxs.add(origin);
            let size = maxs.sub(mins);

            // Compute GoldSrc movement direction from `angle` / `angles`
            let move_dir = if kind == BrushKind::Plat {
                Vec3::new(0.0, 0.0, 1.0)
            } else if !has_angles && (angle_deg - (-1.0)).abs() < 0.1 {
                Vec3::new(0.0, 0.0, 1.0)
            } else if !has_angles && (angle_deg - (-2.0)).abs() < 0.1 {
                Vec3::new(0.0, 0.0, -1.0)
            } else if has_angles && angles_vec.x.abs() > 45.0 {
                if angles_vec.x < 0.0 { Vec3::new(0.0, 0.0, 1.0) } else { Vec3::new(0.0, 0.0, -1.0) }
            } else {
                let yaw_deg = if has_angles { angles_vec.y } else { angle_deg };
                let rad = yaw_deg * core::f32::consts::PI / 180.0;
                Vec3::new(cosf(rad), sinf(rad), 0.0)
            };

            let extent = move_dir.x.abs() * size.x + move_dir.y.abs() * size.y + move_dir.z.abs() * size.z;
            let move_dist = (extent - lip).max(8.0);

            let visible = visible && !(rendermode == 2 && renderamt == 0);
            entities.push(BrushEntity {
                kind,
                model_idx: mi,
                targetname: targetname.to_string(),
                target: target.to_string(),
                next_map: next_map.to_string(),
                landmark: landmark.to_ascii_lowercase(),
                mins,
                maxs,
                base_origin: origin,
                cur_offset: origin,
                move_dir,
                move_dist,
                speed,
                wait,
                state: 0,
                wait_timer: 0.0,
                health,
                active: true,
                solid,
                visible,
                rendermode,
                renderamt,
            });
        }
    }

    let ps = start_pos.or(dm_pos).unwrap_or((Vec3::new(0.0, 0.0, 64.0), 0.0));
    (ps, entities, point_entities, landmarks)
}

fn parse_f32_simple(s: &str) -> f32 {
    let bytes = s.trim().as_bytes();
    if bytes.is_empty() {
        return 0.0;
    }
    let mut i = 0usize;
    let neg = if bytes[0] == b'-' {
        i = 1;
        true
    } else if bytes[0] == b'+' {
        i = 1;
        false
    } else {
        false
    };
    let mut val = 0.0f32;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        val = val * 10.0 + (bytes[i] - b'0') as f32;
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let mut frac = 0.1f32;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            val += (bytes[i] - b'0') as f32 * frac;
            frac *= 0.1;
            i += 1;
        }
    }
    if neg { -val } else { val }
}
