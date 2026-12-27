//! **ArnsRender** — Pure-Rust `#![no_std]` 3D Math, Tone-Mapping, Camera & Denoising Engine.
//!
//! Keeps the mathematical rendering core cleanly separated from kernel interactive apps
//! (`pathtrace`, `blackhole`, `mandelbulb`, `fluid`) so any app can share hardware SSE2
//! math, ACES filmic tone-mapping, 3D cameras, and À-Trous bilateral denoising.

#![no_std]
extern crate alloc;

pub mod denoise;
pub mod galaxy;
pub mod math;

pub use denoise::atrous_pass_band;
pub use galaxy::{GalaxyParams, GalaxyPreset, render_galaxy_pixel};
pub use math::{Camera3D, Vec3, Xorshift64, aces_tonemap, sqrt_f32, srgb_u8};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn vec3_basic_ops() {
        let a = Vec3::new(3.0, 4.0, 0.0);
        let b = Vec3::new(1.0, 2.0, 3.0);
        assert!((a.len() - 5.0).abs() < 1e-4);
        assert!((a.dot(b) - 11.0).abs() < 1e-4);
        let n = a.norm();
        assert!((n.len() - 1.0).abs() < 1e-4);
        let c = Vec3::new(1.0, 0.0, 0.0).cross(Vec3::new(0.0, 1.0, 0.0));
        assert!((c.x).abs() < 1e-5 && (c.y).abs() < 1e-5 && (c.z - 1.0).abs() < 1e-5);
    }

    #[test]
    fn sqrt_and_tonemap_bounds() {
        assert!((sqrt_f32(0.0)).abs() < 1e-5);
        assert!((sqrt_f32(9.0) - 3.0).abs() < 1e-4);
        assert!((sqrt_f32(2.0) - 1.4142135).abs() < 1e-4);
        assert_eq!(srgb_u8(0.0), 0);
        assert_eq!(srgb_u8(1.0), 255);
        assert_eq!(srgb_u8(-0.5), 0);
        assert_eq!(srgb_u8(5.0), 255);
        let tm0 = aces_tonemap(0.0);
        let tm1 = aces_tonemap(1.0);
        let tm10 = aces_tonemap(10.0);
        assert!(tm0 >= 0.0 && tm0 <= 1.0);
        assert!(tm1 > tm0 && tm1 <= 1.0);
        assert!(tm10 > tm1 && tm10 <= 1.0);
    }

    #[test]
    fn xorshift_produces_varied_sequence() {
        let mut rng = Xorshift64::seeded(0x1234_5678_9ABC_DEF0);
        let a = rng.next_u64();
        let b = rng.next_u64();
        let c = rng.next_u64();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_ne!(a, 0);
    }

    #[test]
    fn atrous_preserves_constant_image() {
        let (w, h) = (8usize, 8usize);
        let n = w * h * 3;
        let src = vec![0.5f32; n];
        let mut dst = vec![0.0f32; n];
        atrous_pass_band(&src, &mut dst, w, h, 0, h, 1, 4.0);
        for i in 0..n {
            assert!((dst[i] - 0.5).abs() < 1e-4);
        }
    }
}
