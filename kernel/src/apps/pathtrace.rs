use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use arns_render::{aces_tonemap, sqrt_f32, srgb_u8};
use crate::{fb, interrupts, mouse};

static ACTIVE: AtomicBool = AtomicBool::new(false);

// ============================= FAST #![no_std] MATH & RNG =============================

// Using hardware SSE2 `arns_render::sqrt_f32`

#[derive(Clone, Copy)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    #[inline(always)]
    const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    #[inline(always)]
    const fn zero() -> Self {
        Self::new(0.0, 0.0, 0.0)
    }
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
    #[inline(always)]
    fn mul(self, o: Self) -> Self {
        Self::new(self.x * o.x, self.y * o.y, self.z * o.z)
    }
    #[inline(always)]
    fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
    #[inline(always)]
    fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    #[inline(always)]
    fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    #[inline(always)]
    fn len_sq(self) -> f32 {
        self.dot(self)
    }
    #[inline(always)]
    fn len(self) -> f32 {
        sqrt_f32(self.len_sq())
    }
    #[inline(always)]
    fn norm(self) -> Self {
        let l = self.len();
        if l > 1e-7 { self.scale(1.0 / l) } else { Self::new(0.0, 1.0, 0.0) }
    }
    #[inline(always)]
    fn reflect(self, n: Self) -> Self {
        self.sub(n.scale(2.0 * self.dot(n)))
    }
}

#[inline(always)]
fn aces_u8(x: f32) -> u8 {
    srgb_u8(aces_tonemap(x))
}

struct Rng(u32);

impl Rng {
    #[inline(always)]
    fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }
    #[inline(always)]
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    #[inline(always)]
    fn f32(&mut self) -> f32 {
        (self.next_u32() & 0x00FF_FFFF) as f32 * (1.0 / 16_777_216.0)
    }
    #[inline(always)]
    fn unit_vec(&mut self) -> Vec3 {
        let z = self.f32() * 2.0 - 1.0;
        let a = self.f32() * 6.283_185_3;
        let r = sqrt_f32((1.0 - z * z).max(0.0));
        Vec3::new(r * libm::cosf(a), r * libm::sinf(a), z)
    }
}

// ============================= SCENE GEOMETRY & MATERIALS =============================

#[derive(Clone, Copy)]
enum Material {
    Diffuse { albedo: Vec3 },
    Metal { albedo: Vec3, fuzz: f32 },
    Glass { tint: Vec3, ior: f32 },
    Emissive { emission: Vec3 },
}

#[derive(Clone, Copy)]
struct Sphere {
    center: Vec3,
    radius: f32,
    mat: Material,
}

#[derive(Clone, Copy)]
struct Aabb {
    min: Vec3,
    max: Vec3,
    mat: Material,
}

#[derive(Clone, Copy)]
struct Hit {
    t: f32,
    p: Vec3,
    n: Vec3,
    front: bool,
    mat: Material,
}

struct Scene {
    spheres: Vec<Sphere>,
    boxes: Vec<Aabb>,
    sun_dir: Vec3,
    sun_col: Vec3,
    fog_density: f32,
    sky_top: Vec3,
    sky_bot: Vec3,
    name: &'static str,
}

impl Scene {
    fn preset(id: u8) -> Self {
        match id {
            // 1: Sunlit Cathedral Chamber with Volumetric Godrays through tall window slits!
            1 => {
                let stone = Material::Diffuse { albedo: Vec3::new(0.42, 0.44, 0.48) };
                let dark_marble = Material::Metal { albedo: Vec3::new(0.24, 0.27, 0.34), fuzz: 0.14 };
                let pillar_mat = Material::Diffuse { albedo: Vec3::new(0.55, 0.52, 0.48) };
                let boxes = vec![
                    // Floor (glossy dark marble)
                    Aabb { min: Vec3::new(-9.0, -0.2, -9.0), max: Vec3::new(9.0, 0.0, 9.0), mat: dark_marble },
                    // Ceiling with 3 light skylights / slits for dramatic godrays!
                    Aabb { min: Vec3::new(-6.0, 4.6, -6.0), max: Vec3::new(-3.1, 5.0, 6.0), mat: stone },
                    Aabb { min: Vec3::new(-2.2, 4.6, -6.0), max: Vec3::new(-0.6, 5.0, 6.0), mat: stone },
                    Aabb { min: Vec3::new(0.3, 4.6, -6.0), max: Vec3::new(1.9, 5.0, 6.0), mat: stone },
                    Aabb { min: Vec3::new(2.8, 4.6, -6.0), max: Vec3::new(6.0, 5.0, 6.0), mat: stone },
                    // Back wall with tall gothic window slits letting angled sunbeams pour in!
                    Aabb { min: Vec3::new(-6.0, 0.0, -4.6), max: Vec3::new(-3.2, 4.6, -4.2), mat: stone },
                    Aabb { min: Vec3::new(-2.1, 0.0, -4.6), max: Vec3::new(-0.8, 4.6, -4.2), mat: stone },
                    Aabb { min: Vec3::new(0.4, 0.0, -4.6), max: Vec3::new(1.7, 4.6, -4.2), mat: stone },
                    Aabb { min: Vec3::new(2.9, 0.0, -4.6), max: Vec3::new(6.0, 4.6, -4.2), mat: stone },
                    // Left & Right colonnade pillars
                    Aabb { min: Vec3::new(-3.4, 0.0, -1.8), max: Vec3::new(-2.8, 4.6, -1.2), mat: pillar_mat },
                    Aabb { min: Vec3::new(2.8, 0.0, -1.8), max: Vec3::new(3.4, 4.6, -1.2), mat: pillar_mat },
                    // Pedestal under central crystal orb
                    Aabb { min: Vec3::new(-0.7, 0.0, -0.7), max: Vec3::new(0.7, 0.45, 0.7), mat: pillar_mat },
                ];
                let spheres = vec![
                    // Centerpiece: pure crystal glass orb (Snell refraction + Fresnel)
                    Sphere { center: Vec3::new(0.0, 1.35, 0.0), radius: 0.90, mat: Material::Glass { tint: Vec3::new(0.95, 0.99, 1.0), ior: 1.52 } },
                    // Left: warm polished gold mirror sphere
                    Sphere { center: Vec3::new(-1.85, 0.78, 0.45), radius: 0.78, mat: Material::Metal { albedo: Vec3::new(0.96, 0.76, 0.36), fuzz: 0.04 } },
                    // Right: liquid chrome mirror sphere
                    Sphere { center: Vec3::new(1.85, 0.78, 0.35), radius: 0.78, mat: Material::Metal { albedo: Vec3::new(0.90, 0.94, 0.98), fuzz: 0.02 } },
                    // Foreground accents: glowing amber & cyan glass marbles
                    Sphere { center: Vec3::new(-0.75, 0.36, 1.65), radius: 0.36, mat: Material::Emissive { emission: Vec3::new(4.5, 2.2, 0.6) } },
                    Sphere { center: Vec3::new(0.95, 0.36, 1.55), radius: 0.36, mat: Material::Glass { tint: Vec3::new(0.65, 0.95, 1.0), ior: 1.48 } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(-0.32, 0.72, -0.62).norm(),
                    sun_col: Vec3::new(7.5, 5.4, 3.2),
                    fog_density: 0.085,
                    sky_top: Vec3::new(0.18, 0.32, 0.62),
                    sky_bot: Vec3::new(0.65, 0.45, 0.28),
                    name: "1: Cathedral Godrays",
                }
            }
            // 2: Cornell Crystal Studio (Global Illumination + Color Bleeding)
            2 => {
                let white = Material::Diffuse { albedo: Vec3::new(0.76, 0.76, 0.74) };
                let red = Material::Diffuse { albedo: Vec3::new(0.75, 0.14, 0.14) };
                let teal = Material::Diffuse { albedo: Vec3::new(0.12, 0.62, 0.56) };
                let light = Material::Emissive { emission: Vec3::new(11.0, 9.8, 8.2) };
                let boxes = vec![
                    Aabb { min: Vec3::new(-3.2, -0.2, -3.5), max: Vec3::new(3.2, 0.0, 3.5), mat: white },
                    Aabb { min: Vec3::new(-3.2, 4.4, -3.5), max: Vec3::new(3.2, 4.6, 3.5), mat: white },
                    Aabb { min: Vec3::new(-3.2, 0.0, -3.5), max: Vec3::new(3.2, 4.4, -3.3), mat: white },
                    Aabb { min: Vec3::new(-3.4, 0.0, -3.5), max: Vec3::new(-3.2, 4.4, 3.5), mat: red },
                    Aabb { min: Vec3::new(3.2, 0.0, -3.5), max: Vec3::new(3.4, 4.4, 3.5), mat: teal },
                    // Overhead area light
                    Aabb { min: Vec3::new(-1.1, 4.34, -1.1), max: Vec3::new(1.1, 4.40, 1.1), mat: light },
                ];
                let spheres = vec![
                    Sphere { center: Vec3::new(0.0, 1.05, -0.3), radius: 1.05, mat: Material::Glass { tint: Vec3::new(0.98, 0.99, 1.0), ior: 1.5 } },
                    Sphere { center: Vec3::new(-1.65, 0.72, -1.2), radius: 0.72, mat: Material::Metal { albedo: Vec3::new(0.95, 0.80, 0.42), fuzz: 0.06 } },
                    Sphere { center: Vec3::new(1.65, 0.72, -1.0), radius: 0.72, mat: Material::Metal { albedo: Vec3::new(0.88, 0.92, 0.96), fuzz: 0.01 } },
                    Sphere { center: Vec3::new(0.85, 0.42, 1.15), radius: 0.42, mat: Material::Diffuse { albedo: Vec3::new(0.85, 0.82, 0.75) } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(0.0, 1.0, 0.0),
                    sun_col: Vec3::new(4.2, 3.8, 3.2),
                    fog_density: 0.035,
                    sky_top: Vec3::new(0.04, 0.05, 0.08),
                    sky_bot: Vec3::new(0.02, 0.02, 0.04),
                    name: "2: Cornell Crystal",
                }
            }
            // 3: Cyberpunk Neon Prism Hall
            3 => {
                let obsidian = Material::Metal { albedo: Vec3::new(0.14, 0.16, 0.22), fuzz: 0.10 };
                let cyan_l = Material::Emissive { emission: Vec3::new(1.2, 8.5, 11.5) };
                let pink_l = Material::Emissive { emission: Vec3::new(11.0, 1.5, 7.5) };
                let boxes = vec![
                    Aabb { min: Vec3::new(-8.0, -0.2, -8.0), max: Vec3::new(8.0, 0.0, 8.0), mat: obsidian },
                    Aabb { min: Vec3::new(-3.2, 0.0, -3.2), max: Vec3::new(-2.8, 4.2, -2.8), mat: cyan_l },
                    Aabb { min: Vec3::new(2.8, 0.0, -3.2), max: Vec3::new(3.2, 4.2, -2.8), mat: pink_l },
                    Aabb { min: Vec3::new(-1.5, 3.8, -1.5), max: Vec3::new(1.5, 4.0, -1.2), mat: cyan_l },
                ];
                let spheres = vec![
                    Sphere { center: Vec3::new(0.0, 1.1, 0.0), radius: 1.1, mat: Material::Glass { tint: Vec3::new(0.92, 0.96, 1.0), ior: 1.55 } },
                    Sphere { center: Vec3::new(-1.95, 0.68, 0.8), radius: 0.68, mat: Material::Metal { albedo: Vec3::new(0.92, 0.94, 0.98), fuzz: 0.02 } },
                    Sphere { center: Vec3::new(1.95, 0.68, 0.8), radius: 0.68, mat: Material::Metal { albedo: Vec3::new(0.96, 0.68, 0.86), fuzz: 0.05 } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(0.45, 0.65, -0.60).norm(),
                    sun_col: Vec3::new(3.5, 5.8, 8.5),
                    fog_density: 0.075,
                    sky_top: Vec3::new(0.03, 0.04, 0.12),
                    sky_bot: Vec3::new(0.08, 0.03, 0.10),
                    name: "3: Neon Prism Hall",
                }
            }
            // 4: Sunset Infinity Pool (Golden-hour godrays over mirror water + glowing turquoise strips)
            4 => {
                let water = Material::Metal { albedo: Vec3::new(0.28, 0.44, 0.56), fuzz: 0.015 };
                let limestone = Material::Diffuse { albedo: Vec3::new(0.84, 0.78, 0.70) };
                let pool_glow = Material::Emissive { emission: Vec3::new(0.4, 5.5, 6.2) };
                let sunset_orb = Material::Emissive { emission: Vec3::new(9.5, 3.8, 1.1) };
                let boxes = vec![
                    // Mirror-like infinity pool floor
                    Aabb { min: Vec3::new(-9.0, -0.2, -9.0), max: Vec3::new(9.0, 0.0, 9.0), mat: water },
                    // Limestone deck steps & colonnade pergola overhead (creates golden-hour shafts!)
                    Aabb { min: Vec3::new(-4.5, 0.0, -4.2), max: Vec3::new(4.5, 0.22, -2.6), mat: limestone },
                    Aabb { min: Vec3::new(-3.8, 0.22, -3.9), max: Vec3::new(-3.2, 4.4, -3.3), mat: limestone },
                    Aabb { min: Vec3::new(-1.3, 0.22, -3.9), max: Vec3::new(-0.7, 4.4, -3.3), mat: limestone },
                    Aabb { min: Vec3::new(0.7, 0.22, -3.9), max: Vec3::new(1.3, 4.4, -3.3), mat: limestone },
                    Aabb { min: Vec3::new(3.2, 0.22, -3.9), max: Vec3::new(3.8, 4.4, -3.3), mat: limestone },
                    Aabb { min: Vec3::new(-4.5, 4.2, -4.2), max: Vec3::new(4.5, 4.55, -2.4), mat: limestone },
                    // Underwater turquoise LED accent strips
                    Aabb { min: Vec3::new(-2.8, 0.0, -2.58), max: Vec3::new(2.8, 0.10, -2.48), mat: pool_glow },
                    Aabb { min: Vec3::new(-0.8, 0.0, 0.0), max: Vec3::new(0.8, 0.26, 1.2), mat: limestone },
                ];
                let spheres = vec![
                    // Floating rose-gold mirror sphere
                    Sphere { center: Vec3::new(-1.75, 0.85, 0.25), radius: 0.85, mat: Material::Metal { albedo: Vec3::new(0.98, 0.72, 0.56), fuzz: 0.03 } },
                    // Central clear crystal lens orb on limestone plinth
                    Sphere { center: Vec3::new(0.0, 1.16, 0.60), radius: 0.90, mat: Material::Glass { tint: Vec3::new(0.96, 0.99, 1.0), ior: 1.50 } },
                    // Right: brushed champagne gold
                    Sphere { center: Vec3::new(1.85, 0.75, 0.15), radius: 0.75, mat: Material::Metal { albedo: Vec3::new(0.96, 0.82, 0.48), fuzz: 0.08 } },
                    // Warm sunset lantern orb
                    Sphere { center: Vec3::new(-0.75, 0.34, 1.85), radius: 0.34, mat: sunset_orb },
                    // Aqua sea-glass marble
                    Sphere { center: Vec3::new(1.05, 0.38, 1.65), radius: 0.38, mat: Material::Glass { tint: Vec3::new(0.55, 0.96, 0.92), ior: 1.46 } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(0.28, 0.36, -0.89).norm(),
                    sun_col: Vec3::new(9.5, 4.6, 1.8),
                    fog_density: 0.065,
                    sky_top: Vec3::new(0.14, 0.20, 0.46),
                    sky_bot: Vec3::new(0.95, 0.42, 0.18),
                    name: "4: Sunset Infinity Pool",
                }
            }
            // 5: Emerald Sanctuary (Dark basalt temple + roof oculus godray + levitating diamond orb)
            5 => {
                let basalt = Material::Diffuse { albedo: Vec3::new(0.14, 0.16, 0.17) };
                let jade_floor = Material::Metal { albedo: Vec3::new(0.12, 0.26, 0.22), fuzz: 0.07 };
                let emerald_l = Material::Emissive { emission: Vec3::new(0.5, 9.5, 4.2) };
                let amber_l = Material::Emissive { emission: Vec3::new(8.5, 4.2, 0.7) };
                let boxes = vec![
                    // Polished dark jade temple floor
                    Aabb { min: Vec3::new(-7.0, -0.2, -7.0), max: Vec3::new(7.0, 0.0, 7.0), mat: jade_floor },
                    // Roof with central oculus cutout (lets dramatic diagonal sun shaft pierce the temple!)
                    Aabb { min: Vec3::new(-7.0, 4.5, -7.0), max: Vec3::new(-1.1, 4.9, 7.0), mat: basalt },
                    Aabb { min: Vec3::new(1.1, 4.5, -7.0), max: Vec3::new(7.0, 4.9, 7.0), mat: basalt },
                    Aabb { min: Vec3::new(-1.1, 4.5, -7.0), max: Vec3::new(1.1, 4.9, -1.1), mat: basalt },
                    Aabb { min: Vec3::new(-1.1, 4.5, 1.1), max: Vec3::new(1.1, 4.9, 7.0), mat: basalt },
                    // Back basalt altar wall
                    Aabb { min: Vec3::new(-6.0, 0.0, -4.4), max: Vec3::new(6.0, 4.5, -4.0), mat: basalt },
                    // Tall glowing emerald monoliths flanking the altar
                    Aabb { min: Vec3::new(-2.8, 0.0, -3.2), max: Vec3::new(-2.35, 3.8, -2.75), mat: emerald_l },
                    Aabb { min: Vec3::new(2.35, 0.0, -3.2), max: Vec3::new(2.8, 3.8, -2.75), mat: emerald_l },
                    // Stepped central altar
                    Aabb { min: Vec3::new(-1.1, 0.0, -1.1), max: Vec3::new(1.1, 0.25, 1.1), mat: basalt },
                    Aabb { min: Vec3::new(-0.65, 0.25, -0.65), max: Vec3::new(0.65, 0.55, 0.65), mat: basalt },
                ];
                let spheres = vec![
                    // Levitating diamond-IOR crystal sphere (high dispersion/refraction!)
                    Sphere { center: Vec3::new(0.0, 1.75, 0.0), radius: 0.92, mat: Material::Glass { tint: Vec3::new(0.88, 1.0, 0.95), ior: 2.10 } },
                    // Floating golden relic orb beneath it
                    Sphere { center: Vec3::new(0.0, 0.78, 0.0), radius: 0.22, mat: amber_l },
                    // Twin bronze & obsidian guardian spheres
                    Sphere { center: Vec3::new(-1.9, 0.68, 0.7), radius: 0.68, mat: Material::Metal { albedo: Vec3::new(0.88, 0.68, 0.34), fuzz: 0.05 } },
                    Sphere { center: Vec3::new(1.9, 0.68, 0.7), radius: 0.68, mat: Material::Metal { albedo: Vec3::new(0.42, 0.86, 0.68), fuzz: 0.04 } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(-0.22, 0.92, -0.32).norm(),
                    sun_col: Vec3::new(8.5, 9.8, 7.2),
                    fog_density: 0.095,
                    sky_top: Vec3::new(0.05, 0.14, 0.12),
                    sky_bot: Vec3::new(0.02, 0.06, 0.05),
                    name: "5: Emerald Sanctuary",
                }
            }
            // 6: Infinite Mirror Gallery (Chrome walls + neon light arches + crystal cluster)
            _ => {
                let mirror_wall = Material::Metal { albedo: Vec3::new(0.86, 0.88, 0.94), fuzz: 0.01 };
                let dark_floor = Material::Metal { albedo: Vec3::new(0.12, 0.13, 0.18), fuzz: 0.04 };
                let ceiling = Material::Diffuse { albedo: Vec3::new(0.10, 0.11, 0.16) };
                let violet_l = Material::Emissive { emission: Vec3::new(7.5, 1.8, 12.0) };
                let gold_l = Material::Emissive { emission: Vec3::new(11.0, 7.2, 1.8) };
                let cyan_l = Material::Emissive { emission: Vec3::new(1.0, 9.0, 11.5) };
                let boxes = vec![
                    Aabb { min: Vec3::new(-3.6, -0.2, -7.0), max: Vec3::new(3.6, 0.0, 7.0), mat: dark_floor },
                    Aabb { min: Vec3::new(-3.6, 4.2, -7.0), max: Vec3::new(3.6, 4.5, 7.0), mat: ceiling },
                    // Left & right full-height mirror walls (infinite reflections!)
                    Aabb { min: Vec3::new(-3.8, 0.0, -7.0), max: Vec3::new(-3.55, 4.2, 7.0), mat: mirror_wall },
                    Aabb { min: Vec3::new(3.55, 0.0, -7.0), max: Vec3::new(3.8, 4.2, 7.0), mat: mirror_wall },
                    // Back mirror wall
                    Aabb { min: Vec3::new(-3.6, 0.0, -5.2), max: Vec3::new(3.6, 4.2, -4.95), mat: mirror_wall },
                    // Overhead neon light ribs
                    Aabb { min: Vec3::new(-3.2, 4.02, -3.8), max: Vec3::new(3.2, 4.18, -3.55), mat: violet_l },
                    Aabb { min: Vec3::new(-3.2, 4.02, -1.2), max: Vec3::new(3.2, 4.18, -0.95), mat: cyan_l },
                    Aabb { min: Vec3::new(-3.2, 4.02, 1.4), max: Vec3::new(3.2, 4.18, 1.65), mat: gold_l },
                ];
                let spheres = vec![
                    Sphere { center: Vec3::new(0.0, 1.05, -0.8), radius: 1.05, mat: Material::Glass { tint: Vec3::new(0.95, 0.94, 1.0), ior: 1.56 } },
                    Sphere { center: Vec3::new(-1.55, 0.65, 0.75), radius: 0.65, mat: Material::Metal { albedo: Vec3::new(0.98, 0.80, 0.38), fuzz: 0.02 } },
                    Sphere { center: Vec3::new(1.55, 0.65, 0.75), radius: 0.65, mat: Material::Glass { tint: Vec3::new(0.68, 0.94, 1.0), ior: 1.48 } },
                    Sphere { center: Vec3::new(0.0, 0.36, 1.35), radius: 0.36, mat: Material::Emissive { emission: Vec3::new(10.0, 2.4, 8.0) } },
                ];
                Self {
                    spheres,
                    boxes,
                    sun_dir: Vec3::new(0.0, 0.95, -0.30).norm(),
                    sun_col: Vec3::new(3.0, 4.5, 7.0),
                    fog_density: 0.045,
                    sky_top: Vec3::new(0.04, 0.03, 0.10),
                    sky_bot: Vec3::new(0.02, 0.02, 0.05),
                    name: "6: Infinite Mirror Gallery",
                }
            }
        }
    }

    #[inline(always)]
    fn intersect(&self, ro: Vec3, rd: Vec3, t_min: f32, mut t_max: f32) -> Option<Hit> {
        let mut best: Option<Hit> = None;

        for s in &self.spheres {
            let oc = ro.sub(s.center);
            let b = oc.dot(rd);
            let c = oc.dot(oc) - s.radius * s.radius;
            let disc = b * b - c;
            if disc >= 0.0 {
                let sd = sqrt_f32(disc);
                let mut root = -b - sd;
                if root < t_min || root > t_max {
                    root = -b + sd;
                }
                if root >= t_min && root <= t_max {
                    t_max = root;
                    let p = ro.add(rd.scale(root));
                    let out_n = p.sub(s.center).scale(1.0 / s.radius);
                    let front = rd.dot(out_n) < 0.0;
                    best = Some(Hit {
                        t: root,
                        p,
                        n: if front { out_n } else { out_n.scale(-1.0) },
                        front,
                        mat: s.mat,
                    });
                }
            }
        }

        let inv_x = if rd.x.abs() > 1e-7 { 1.0 / rd.x } else { 1e9 };
        let inv_y = if rd.y.abs() > 1e-7 { 1.0 / rd.y } else { 1e9 };
        let inv_z = if rd.z.abs() > 1e-7 { 1.0 / rd.z } else { 1e9 };

        for b in &self.boxes {
            let tx1 = (b.min.x - ro.x) * inv_x;
            let tx2 = (b.max.x - ro.x) * inv_x;
            let (tmin_x, tmax_x) = if tx1 < tx2 { (tx1, tx2) } else { (tx2, tx1) };

            let ty1 = (b.min.y - ro.y) * inv_y;
            let ty2 = (b.max.y - ro.y) * inv_y;
            let (tmin_y, tmax_y) = if ty1 < ty2 { (ty1, ty2) } else { (ty2, ty1) };

            let tz1 = (b.min.z - ro.z) * inv_z;
            let tz2 = (b.max.z - ro.z) * inv_z;
            let (tmin_z, tmax_z) = if tz1 < tz2 { (tz1, tz2) } else { (tz2, tz1) };

            let t_enter = tmin_x.max(tmin_y).max(tmin_z);
            let t_exit = tmax_x.min(tmax_y).min(tmax_z);

            if t_exit >= t_enter && t_enter >= t_min && t_enter <= t_max {
                t_max = t_enter;
                let p = ro.add(rd.scale(t_enter));
                let out_n = if (t_enter - tmin_x).abs() < 1e-4 {
                    Vec3::new(if rd.x > 0.0 { -1.0 } else { 1.0 }, 0.0, 0.0)
                } else if (t_enter - tmin_y).abs() < 1e-4 {
                    Vec3::new(0.0, if rd.y > 0.0 { -1.0 } else { 1.0 }, 0.0)
                } else {
                    Vec3::new(0.0, 0.0, if rd.z > 0.0 { -1.0 } else { 1.0 })
                };
                best = Some(Hit {
                    t: t_enter,
                    p,
                    n: out_n,
                    front: true,
                    mat: b.mat,
                });
            }
        }

        best
    }

    #[inline(always)]
    fn is_occluded(&self, ro: Vec3, rd: Vec3, max_t: f32) -> bool {
        self.intersect(ro, rd, 0.002, max_t).is_some()
    }

    #[inline(always)]
    fn sky(&self, rd: Vec3) -> Vec3 {
        let t = (rd.y * 0.5 + 0.5).clamp(0.0, 1.0);
        let mut col = Vec3::new(
            self.sky_bot.x + (self.sky_top.x - self.sky_bot.x) * t,
            self.sky_bot.y + (self.sky_top.y - self.sky_bot.y) * t,
            self.sky_bot.z + (self.sky_top.z - self.sky_bot.z) * t,
        );
        // Bright solar disc in the sky
        let sun_dot = rd.dot(self.sun_dir).max(0.0);
        if sun_dot > 0.992 {
            col = col.add(self.sun_col.scale(2.5));
        } else if sun_dot > 0.92 {
            let glow = (sun_dot - 0.92) / 0.072;
            col = col.add(self.sun_col.scale(glow * glow * 0.35));
        }
        col
    }
}

/// Henyey-Greenstein forward scattering phase function for crisp volumetric godrays!
#[inline(always)]
fn hg_phase(cos_theta: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = (1.0 + g2 - 2.0 * g * cos_theta).max(0.05);
    (1.0 - g2) / (4.0 * 3.14159 * denom * sqrt_f32(denom))
}

#[inline(always)]
fn schlick(cosine: f32, ior: f32) -> f32 {
    let r0 = (1.0 - ior) / (1.0 + ior);
    let r0 = r0 * r0;
    let m = 1.0 - cosine;
    r0 + (1.0 - r0) * m * m * m * m * m
}

#[inline(always)]
fn trace_path(scene: &Scene, mut ro: Vec3, mut rd: Vec3, rng: &mut Rng, godrays: bool) -> Vec3 {
    let mut radiance = Vec3::zero();
    let mut throughput = Vec3::new(1.0, 1.0, 1.0);

    for bounce in 0..5 {
        let hit_opt = scene.intersect(ro, rd, 0.0015, 40.0);
        let march_dist = hit_opt.map(|h| h.t).unwrap_or(14.0).min(14.0);

        // Volumetric Godrays on primary ray (crepuscular light shafts through slits & around orbs!)
        if bounce == 0 && godrays && scene.fog_density > 0.001 {
            let steps = 10usize;
            let ds = march_dist / (steps as f32);
            let phase = hg_phase(rd.dot(scene.sun_dir), 0.70);
            let mut in_scatter = Vec3::zero();
            let mut trans = 1.0f32;
            for s in 0..steps {
                let t = ((s as f32) + rng.f32()) * ds;
                let sp = ro.add(rd.scale(t));
                if !scene.is_occluded(sp, scene.sun_dir, 24.0) {
                    in_scatter = in_scatter.add(scene.sun_col.scale(trans * scene.fog_density * ds * phase * 4.5));
                }
                trans *= (1.0 - scene.fog_density * ds * 0.45).clamp(0.2, 1.0);
            }
            radiance = radiance.add(in_scatter);
            throughput = throughput.scale(trans);
        }

        let Some(hit) = hit_opt else {
            radiance = radiance.add(throughput.mul(scene.sky(rd)));
            break;
        };

        match hit.mat {
            Material::Emissive { emission } => {
                radiance = radiance.add(throughput.mul(emission));
                break;
            }
            Material::Diffuse { albedo } => {
                // Direct sun lighting (Next-Event Estimation -> fast convergence!)
                let n_dot_l = hit.n.dot(scene.sun_dir);
                if n_dot_l > 0.0 && !scene.is_occluded(hit.p.add(hit.n.scale(0.002)), scene.sun_dir, 25.0) {
                    radiance = radiance.add(throughput.mul(albedo).mul(scene.sun_col).scale(n_dot_l * 0.32));
                }
                // Direct NEE sampling of emissive area-light boxes (huge noise reduction in Cornell Box!)
                for b in &scene.boxes {
                    if let Material::Emissive { emission } = b.mat {
                        let lx = b.min.x + (b.max.x - b.min.x) * rng.f32();
                        let ly = b.min.y - 0.01;
                        let lz = b.min.z + (b.max.z - b.min.z) * rng.f32();
                        let to_l = Vec3::new(lx, ly, lz).sub(hit.p);
                        let dist2 = to_l.len_sq();
                        let dist = sqrt_f32(dist2);
                        if dist > 0.05 {
                            let ldir = to_l.scale(1.0 / dist);
                            let nl = hit.n.dot(ldir);
                            if nl > 0.0 && !scene.is_occluded(hit.p.add(hit.n.scale(0.002)), ldir, dist - 0.02) {
                                let area = ((b.max.x - b.min.x) * (b.max.z - b.min.z)).max(0.2);
                                let atten = (nl * area / (dist2 * 3.14159 + 0.5)).min(0.8);
                                radiance = radiance.add(throughput.mul(albedo).mul(emission).scale(atten * 0.45));
                            }
                        }
                    }
                }
                throughput = throughput.mul(albedo);
                ro = hit.p.add(hit.n.scale(0.002));
                rd = hit.n.add(rng.unit_vec()).norm();
            }
            Material::Metal { albedo, fuzz } => {
                let refl = rd.reflect(hit.n);
                let scattered = if fuzz > 0.0 {
                    refl.add(rng.unit_vec().scale(fuzz)).norm()
                } else {
                    refl
                };
                if scattered.dot(hit.n) <= 0.0 {
                    break;
                }
                throughput = throughput.mul(albedo);
                ro = hit.p.add(hit.n.scale(0.002));
                rd = scattered;
            }
            Material::Glass { tint, ior } => {
                throughput = throughput.mul(tint);
                let ratio = if hit.front { 1.0 / ior } else { ior };
                let cos_t = (-rd.dot(hit.n)).min(1.0);
                let sin_t = sqrt_f32((1.0 - cos_t * cos_t).max(0.0));
                let cannot_refract = ratio * sin_t > 1.0;
                if cannot_refract || schlick(cos_t, ratio) > rng.f32() {
                    rd = rd.reflect(hit.n).norm();
                    ro = hit.p.add(hit.n.scale(0.002));
                } else {
                    let r_perp = rd.add(hit.n.scale(cos_t)).scale(ratio);
                    let r_par = hit.n.scale(-sqrt_f32((1.0 - r_perp.len_sq()).abs()));
                    rd = r_perp.add(r_par).norm();
                    ro = hit.p.sub(hit.n.scale(0.002));
                }
            }
        }
    }

    radiance
}

// ============================= PROGRESSIVE APP STATE =============================

struct PathTraceState {
    scene: Scene,
    preset: u8,
    yaw: f32,
    pitch: f32,
    dist: f32,
    godrays: bool,
    denoise: bool,
    paused: bool,
    show_hud: bool,
    res_scale: usize,
    accum_w: usize,
    accum_h: usize,
    accum_r: Vec<f32>,
    accum_g: Vec<f32>,
    accum_b: Vec<f32>,
    spp: u32,
    dragging: bool,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    last_ms: u64,
}

impl PathTraceState {
    fn reset_accum(&mut self) {
        self.spp = 0;
        self.accum_r.fill(0.0);
        self.accum_g.fill(0.0);
        self.accum_b.fill(0.0);
    }

    fn ensure_buffers(&mut self, w: usize, h: usize) {
        if self.accum_w != w || self.accum_h != h {
            self.accum_w = w;
            self.accum_h = h;
            let n = w * h;
            self.accum_r = vec![0.0; n];
            self.accum_g = vec![0.0; n];
            self.accum_b = vec![0.0; n];
            self.spp = 0;
        }
    }

    fn set_preset(&mut self, id: u8) {
        self.preset = id;
        self.scene = Scene::preset(id);
        match id {
            1 => { self.yaw = 0.22; self.pitch = 0.16; self.dist = 5.4; }
            2 => { self.yaw = 0.0; self.pitch = 0.12; self.dist = 5.6; }
            3 => { self.yaw = 0.18; self.pitch = 0.18; self.dist = 5.2; }
            4 => { self.yaw = -0.18; self.pitch = 0.14; self.dist = 5.8; }
            5 => { self.yaw = 0.14; self.pitch = 0.16; self.dist = 5.4; }
            _ => { self.yaw = 0.06; self.pitch = 0.12; self.dist = 5.2; }
        }
        self.reset_accum();
    }
}

static STATE: Mutex<Option<PathTraceState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let (mx, my, btn) = mouse::state_hd();
    *STATE.lock() = Some(PathTraceState {
        scene: Scene::preset(1),
        preset: 1,
        yaw: 0.22,
        pitch: 0.16,
        dist: 5.4,
        godrays: true,
        denoise: true,
        paused: false,
        show_hud: true,
        res_scale: 1,
        accum_w: 0,
        accum_h: 0,
        accum_r: Vec::new(),
        accum_g: Vec::new(),
        accum_b: Vec::new(),
        spp: 0,
        dragging: false,
        prev_mx: mx,
        prev_my: my,
        prev_left: (btn & 1) != 0,
        last_ms: 0,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    step_and_present();
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };
    match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') => {
            drop(guard);
            *STATE.lock() = None;
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            st.yaw -= 0.14;
            st.reset_accum();
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            st.yaw += 0.14;
            st.reset_accum();
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
            st.pitch = (st.pitch + 0.08).clamp(-0.35, 1.15);
            st.reset_accum();
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            st.pitch = (st.pitch - 0.08).clamp(-0.35, 1.15);
            st.reset_accum();
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
            st.dist = (st.dist - 0.4).clamp(2.2, 9.5);
            st.reset_accum();
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            st.dist = (st.dist + 0.4).clamp(2.2, 9.5);
            st.reset_accum();
        }
        DecodedKey::Unicode('1') => st.set_preset(1),
        DecodedKey::Unicode('2') => st.set_preset(2),
        DecodedKey::Unicode('3') => st.set_preset(3),
        DecodedKey::Unicode('4') => st.set_preset(4),
        DecodedKey::Unicode('5') => st.set_preset(5),
        DecodedKey::Unicode('6') => st.set_preset(6),
        DecodedKey::Unicode('g') | DecodedKey::Unicode('G') => {
            st.godrays = !st.godrays;
            st.reset_accum();
        }
        DecodedKey::Unicode('v') | DecodedKey::Unicode('V') => {
            st.denoise = !st.denoise;
            drop(guard);
            present_only();
        }
        DecodedKey::Unicode('u') | DecodedKey::Unicode('U') => {
            st.res_scale = match st.res_scale {
                1 => 2,
                2 => 4,
                _ => 1,
            };
            st.reset_accum();
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            let p = st.preset;
            st.set_preset(p);
        }
        DecodedKey::Unicode(' ') => st.paused = !st.paused,
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            st.show_hud = !st.show_hud;
            // Re-present immediately when toggling HUD even if paused
            drop(guard);
            present_only();
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (mx, my, btn) = mouse::state_hd();
    let scroll = mouse::take_scroll();
    let left = (btn & 1) != 0;

    let should_step = {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };
        if scroll != 0 {
            st.dist = (st.dist + (scroll as f32) * 0.35).clamp(2.2, 9.5);
            st.reset_accum();
        }
        if left {
            if st.prev_left {
                let dx = mx - st.prev_mx;
                let dy = my - st.prev_my;
                if dx != 0 || dy != 0 {
                    st.yaw += (dx as f32) * 0.008;
                    st.pitch = (st.pitch + (dy as f32) * 0.006).clamp(-0.35, 1.15);
                    st.reset_accum();
                }
            }
            st.dragging = true;
        } else {
            st.dragging = false;
        }
        st.prev_mx = mx;
        st.prev_my = my;
        st.prev_left = left;

        !st.paused || st.spp == 0
    };

    if should_step {
        step_and_present();
    }
}

fn step_and_present() {
    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };
        let rw = (fb_w / st.res_scale.max(1)).max(64);
        let rh = (fb_h / st.res_scale.max(1)).max(64);
        st.ensure_buffers(rw, rh);
        st.spp = st.spp.saturating_add(1);
        let spp = st.spp;
        let godrays = st.godrays;

        let cp = libm::cosf(st.pitch);
        let sp = libm::sinf(st.pitch);
        let cy = libm::cosf(st.yaw);
        let sy = libm::sinf(st.yaw);
        let target = Vec3::new(0.0, 1.25, 0.0);
        let cam = target.add(Vec3::new(st.dist * cp * sy, st.dist * sp, st.dist * cp * cy));
        let fwd = target.sub(cam).norm();
        let right = fwd.cross(Vec3::new(0.0, 1.0, 0.0)).norm();
        let up = right.cross(fwd).norm();

        let aspect = (fb_w as f32) / (fb_h as f32);
        let fov = 0.56f32;
        let scene = &st.scene;
        let ar_ptr = st.accum_r.as_mut_ptr() as usize;
        let ag_ptr = st.accum_g.as_mut_ptr() as usize;
        let ab_ptr = st.accum_b.as_mut_ptr() as usize;

        crate::smp::parallel_for(fb_h, |y0, y1| {
            let ar = ar_ptr as *mut f32;
            let ag = ag_ptr as *mut f32;
            let ab = ab_ptr as *mut f32;
            for py in y0..y1 {
                let row = py * fb_w;
                for px in 0..fb_w {
                    let seed = (px as u32)
                        .wrapping_mul(1_973)
                        .wrapping_add((py as u32).wrapping_mul(9_277))
                        .wrapping_add(spp.wrapping_mul(26_699))
                        | 1;
                    let mut rng = Rng::new(seed);
                    let jx = rng.f32();
                    let jy = rng.f32();
                    let nx = (2.0 * (((px as f32) + jx) / (fb_w as f32)) - 1.0) * aspect * fov;
                    let ny = (1.0 - 2.0 * (((py as f32) + jy) / (fb_h as f32))) * fov;
                    let rd = fwd.add(right.scale(nx)).add(up.scale(ny)).norm();

                    let c = trace_path(scene, cam, rd, &mut rng, godrays);
                    // Clamp fireflies for clean progressive convergence
                    let cr = c.x.min(18.0);
                    let cg = c.y.min(18.0);
                    let cb = c.z.min(18.0);
                    let idx = row + px;
                    unsafe {
                        *ar.add(idx) += cr;
                        *ag.add(idx) += cg;
                        *ab.add(idx) += cb;
                    }
                }
            }
        });

        let t1 = unsafe { core::arch::x86_64::_rdtsc() };
        st.last_ms = t1.wrapping_sub(t0) / interrupts::tsc_per_ms().max(1);
    }

    present_only();
}

/// Edge-preserving 3x3 Bilateral À-Trous filter (SMP-parallel): erases Monte Carlo grain
/// while preserving crisp glass, mirror, pillar & caustic edges!
fn bilateral_atrous_pass(
    in_r: &[f32],
    in_g: &[f32],
    in_b: &[f32],
    out_r: &mut [f32],
    out_g: &mut [f32],
    out_b: &mut [f32],
    w: usize,
    h: usize,
    step: isize,
    inv_sigma2: f32,
) {
    let or_ptr = out_r.as_mut_ptr() as usize;
    let og_ptr = out_g.as_mut_ptr() as usize;
    let ob_ptr = out_b.as_mut_ptr() as usize;
    let wi = w as isize;
    let hi = h as isize;

    crate::smp::parallel_for(h, |y0, y1| {
        let or = or_ptr as *mut f32;
        let og = og_ptr as *mut f32;
        let ob = ob_ptr as *mut f32;
        for py in y0..y1 {
            let yi = py as isize;
            let row = py * w;
            for px in 0..w {
                let xi = px as isize;
                let ci = row + px;
                let cr0 = in_r[ci];
                let cg0 = in_g[ci];
                let cb0 = in_b[ci];

                let mut sr = cr0 * 4.0;
                let mut sg = cg0 * 4.0;
                let mut sb = cb0 * 4.0;
                let mut sw = 4.0f32;

                // 8 neighbors with 3x3 Gaussian weights (corners=1, edges=2, center=4)
                for dy in -1isize..=1 {
                    let ny = (yi + dy * step).clamp(0, hi - 1) as usize;
                    let nrow = ny * w;
                    for dx in -1isize..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = (xi + dx * step).clamp(0, wi - 1) as usize;
                        let ni = nrow + nx;
                        let dr = in_r[ni] - cr0;
                        let dg = in_g[ni] - cg0;
                        let db = in_b[ni] - cb0;
                        let d2 = dr * dr + dg * dg + db * db;
                        // Fast rational edge-stopping weight: 1 / (1 + d2 * inv_sigma2)^2
                        let t = 1.0 + d2 * inv_sigma2;
                        let gw = if dx == 0 || dy == 0 { 2.0f32 } else { 1.0f32 };
                        let wt = gw / (t * t);
                        sr += in_r[ni] * wt;
                        sg += in_g[ni] * wt;
                        sb += in_b[ni] * wt;
                        sw += wt;
                    }
                }
                let inv_w = 1.0 / sw;
                unsafe {
                    *or.add(ci) = sr * inv_w;
                    *og.add(ci) = sg * inv_w;
                    *ob.add(ci) = sb * inv_w;
                }
            }
        }
    });
}

fn present_only() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };
    if st.spp == 0 || st.accum_w == 0 || st.accum_h == 0 {
        return;
    }
    let inv_spp = 1.0 / (st.spp as f32);
    let w = st.accum_w;
    let h = st.accum_h;
    let n = w * h;

    // Normalize into linear RGB; apply 2-pass À-Trous edge-preserving denoiser when enabled!
    let mut lin_r = vec![0.0f32; n];
    let mut lin_g = vec![0.0f32; n];
    let mut lin_b = vec![0.0f32; n];
    {
        let ar = &st.accum_r;
        let ag = &st.accum_g;
        let ab = &st.accum_b;
        let lr_ptr = lin_r.as_mut_ptr() as usize;
        let lg_ptr = lin_g.as_mut_ptr() as usize;
        let lb_ptr = lin_b.as_mut_ptr() as usize;
        crate::smp::parallel_for(h, |y0, y1| {
            let lr = lr_ptr as *mut f32;
            let lg = lg_ptr as *mut f32;
            let lb = lb_ptr as *mut f32;
            for py in y0..y1 {
                let row = py * w;
                for px in 0..w {
                    let i = row + px;
                    unsafe {
                        *lr.add(i) = ar[i] * inv_spp;
                        *lg.add(i) = ag[i] * inv_spp;
                        *lb.add(i) = ab[i] * inv_spp;
                    }
                }
            }
        });
    }

    if st.denoise && st.spp >= 2 {
        let mut tmp_r = vec![0.0f32; n];
        let mut tmp_g = vec![0.0f32; n];
        let mut tmp_b = vec![0.0f32; n];
        // Adaptive sigma: stronger at low SPP, gentler & sharper as SPP climbs!
        let sigma = (0.38 / sqrt_f32((st.spp as f32) * 0.25)).clamp(0.08, 0.42);
        let inv_s2 = 1.0 / (sigma * sigma);
        bilateral_atrous_pass(&lin_r, &lin_g, &lin_b, &mut tmp_r, &mut tmp_g, &mut tmp_b, w, h, 1, inv_s2);
        bilateral_atrous_pass(&tmp_r, &tmp_g, &tmp_b, &mut lin_r, &mut lin_g, &mut lin_b, w, h, 2, inv_s2 * 1.35);
    }

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let is_u32 = f.is_u32_fb();
        let stride = f.stride();
        let is_rgb = f.pack_rgb(1, 0, 0) == 1;

        if is_u32 {
            if let Some(buf) = f.backbuffer_u32_mut() {
                let buf_ptr = buf.as_mut_ptr() as usize;
                let lr = &lin_r;
                let lg = &lin_g;
                let lb = &lin_b;
                crate::smp::parallel_for(fb_h, |y0, y1| {
                    let base = buf_ptr as *mut u32;
                    for py in y0..y1 {
                        let sy = (py * h) / fb_h;
                        let srow = sy * w;
                        let dst = unsafe { core::slice::from_raw_parts_mut(base.add(py * stride), fb_w) };
                        if w == fb_w {
                            for px in 0..fb_w {
                                let i = srow + px;
                                let r = aces_u8(lr[i]) as u32;
                                let g = aces_u8(lg[i]) as u32;
                                let b = aces_u8(lb[i]) as u32;
                                dst[px] = if is_rgb {
                                    r | (g << 8) | (b << 16)
                                } else {
                                    b | (g << 8) | (r << 16)
                                };
                            }
                        } else {
                            let step_x = ((w as u64) << 16) / fb_w.max(1) as u64;
                            let mut fx = 0u64;
                            for px in 0..fb_w {
                                let sx = ((fx >> 16) as usize).min(w - 1);
                                fx += step_x;
                                let i = srow + sx;
                                let r = aces_u8(lr[i]) as u32;
                                let g = aces_u8(lg[i]) as u32;
                                let b = aces_u8(lb[i]) as u32;
                                dst[px] = if is_rgb {
                                    r | (g << 8) | (b << 16)
                                } else {
                                    b | (g << 8) | (r << 16)
                                };
                            }
                        }
                    }
                });
            }
        } else {
            for py in 0..fb_h {
                let srow = py * w;
                for px in 0..fb_w {
                    let i = srow + px;
                    f.put_pixel(px, py, aces_u8(lin_r[i]), aces_u8(lin_g[i]), aces_u8(lin_b[i]));
                }
            }
        }

        if st.show_hud {
            let cores = crate::smp::online_cpus();
            let top = format!(
                "ArnsPathTrace (Monte Carlo + Godrays + A-Trous Denoise)  |  {}  |  {} SPP  |  Denoise:{}  [{}ms, {}C]",
                st.scene.name, st.spp, if st.denoise { "ON" } else { "OFF" }, st.last_ms, cores
            );
            f.fill_rect(0, 0, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, 23, fb_w, 1, 122, 162, 247);
            let max_c = fb_w.saturating_sub(20) / 8;
            let clip = if top.len() > max_c { &top[..max_c] } else { &top };
            f.draw_str_8x8(10, 8, clip, 224, 232, 250, 1);

            let bot = format!(
                "Drag/WASD:Orbit  Scroll/+/-:Zoom  1-6:Scenes  G:Godrays  V:Denoise  U:Res(1/{})  R:Reset  Space:{}  H:HUD  F12:PNG  Esc:Quit",
                st.res_scale,
                if st.paused { "PAUSED" } else { "ACCUMULATING" }
            );
            f.fill_rect(0, fb_h - 24, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, fb_h - 24, fb_w, 1, 70, 95, 140);
            let bclip = if bot.len() > max_c { &bot[..max_c] } else { &bot };
            f.draw_str_8x8(10, fb_h - 16, bclip, 158, 178, 214, 1);
        }
    });
}
