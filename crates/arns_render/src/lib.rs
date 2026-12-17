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
