//! High-speed `#![no_std]` 3D vector math, hardware SSE2 `sqrtss`, ACES filmic tone-mapping,
//! deterministic Xorshift64 RNG, and 3D perspective camera ray generation.

use core::ops::{Add, Div, Mul, Neg, Sub};

/// Hardware single-precision square root using x86_64 SSE2 `sqrtss` (~10× faster than `libm::sqrtf`).
#[inline(always)]
pub fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use core::arch::x86_64::{_mm_cvtss_f32, _mm_set_ss, _mm_sqrt_ss};
        _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(x)))
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        libm::sqrtf(x)
    }
}

/// 3D single-precision vector (`Copy`, operator-overloaded, SSE2-accelerated `len`/`norm`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0, z: 0.0 };
    pub const ONE: Self = Self { x: 1.0, y: 1.0, z: 1.0 };

    #[inline(always)]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline(always)]
    pub fn splat(v: f32) -> Self {
        Self { x: v, y: v, z: v }
    }

    #[inline(always)]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline(always)]
    pub fn cross(self, o: Self) -> Self {
        Self {
            x: self.y * o.z - self.z * o.y,
            y: self.z * o.x - self.x * o.z,
            z: self.x * o.y - self.y * o.x,
        }
    }

    #[inline(always)]
    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline(always)]
    pub fn len(self) -> f32 {
        sqrt_f32(self.len_sq())
    }

    #[inline(always)]
    pub fn norm(self) -> Self {
        let l = self.len();
        if l > 1e-8 { self * (1.0 / l) } else { Self::ZERO }
    }

    #[inline(always)]
    pub fn mul_elem(self, o: Self) -> Self {
        Self {
            x: self.x * o.x,
            y: self.y * o.y,
            z: self.z * o.z,
        }
    }

    #[inline(always)]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        self * (1.0 - t) + o * t
    }

    #[inline(always)]
    pub fn reflect(self, n: Self) -> Self {
        self - n * (2.0 * self.dot(n))
    }

    #[inline(always)]
    pub fn clamp01(self) -> Self {
        Self {
            x: self.x.clamp(0.0, 1.0),
            y: self.y.clamp(0.0, 1.0),
            z: self.z.clamp(0.0, 1.0),
        }
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3 {
    type Output = Self;
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline(always)]
    fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}
impl Div<f32> for Vec3 {
    type Output = Self;
    #[inline(always)]
    fn div(self, s: f32) -> Self {
        self * (1.0 / s)
    }
}
impl Neg for Vec3 {
    type Output = Self;
    #[inline(always)]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// Narkowicz ACES Filmic Tone Mapping curve (HDR linear -> `[0, 1]`).
#[inline(always)]
pub fn aces_tonemap(x: f32) -> f32 {
    let x = x.max(0.0);
    let a = 2.51;
    let b = 0.03;
    let c = 2.43;
    let d = 0.59;
    let e = 0.14;
    ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
}

/// Fast approximate linear -> sRGB `u8` (uses SSE2 `sqrt_f32` ~gamma 2.0).
#[inline(always)]
pub fn srgb_u8(linear_01: f32) -> u8 {
    (sqrt_f32(linear_01.clamp(0.0, 1.0)) * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Fast per-pixel deterministic Xorshift64 RNG for Monte Carlo path tracing.
#[derive(Clone, Copy)]
pub struct Xorshift64(pub u64);

impl Xorshift64 {
    #[inline(always)]
    pub fn seeded(seed: u64) -> Self {
        Self(if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed })
    }

    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Uniform `f32` in `[0.0, 1.0)`.
    #[inline(always)]
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / 16_777_216.0)
    }
}

/// Orbit / Look-At 3D perspective camera for raytracing & SDF raymarching.
#[derive(Clone, Copy)]
pub struct Camera3D {
    pub origin: Vec3,
    pub forward: Vec3,
    pub right: Vec3,
    pub up: Vec3,
    pub fov_scale: f32,
}

impl Camera3D {
    pub fn look_at(origin: Vec3, target: Vec3, world_up: Vec3, fov_rad: f32) -> Self {
        let forward = (target - origin).norm();
        let right = forward.cross(world_up).norm();
        let up = right.cross(forward).norm();
        let fov_scale = libm::tanf(fov_rad * 0.5);
        Self {
            origin,
            forward,
            right,
            up,
            fov_scale,
        }
    }

    /// Generate a normalized primary ray for normalized screen coordinates `u, v` in `[-1, 1]`.
    #[inline(always)]
    pub fn ray_dir(&self, u: f32, v: f32, aspect: f32) -> Vec3 {
        (self.forward + self.right * (u * aspect * self.fov_scale) + self.up * (v * self.fov_scale)).norm()
    }
}
