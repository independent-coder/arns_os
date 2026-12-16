//! ArnsDither 2.0 — Interactive Keybind-Driven Effect Stack & DitherBoy Studio
//!
//! 100% pure Rust `#![no_std]` bare-metal creative glitch & dithering studio.
//! Architecture:
//! - Immutable original image buffer (`work_rgb`) + cumulative `EffectStack` (`Vec<EffectOp>`)
//! - Instant integer/bit-shift pipeline with Undo (`Z`/`Backspace`), Redo (`Y`), Reset (`R`)
//! - Keybinds:
//!   * `S`       : Recursive Split (`SPLIT x2` -> `x4` -> `x8` -> `x16`, cumulative)
//!   * `Shift+S` : Horizontal Glitch Slice Shift (`SLICE SHIFT`)
//!   * `D`       : Apply & stack current Dither algorithm + palette (`BAYER 4x4`, etc.)
//!   * `C`       : Strip Color cycle (`GRAYSCALE`, `1-BIT MONO`, `DUOTONE`, `R/G/B ISOLATE`)
//!   * `L`       : Cycle & stack Layer effect (`RGB SHIFT`, `INVERT`, `SCANLINES`, `MIRROR X`, `XOR ORIG`, `POSTERIZE`)
//!   * `1`..`6`  : Direct Layer effects (`1:RGB Shift`, `2:Invert`, `3:Scanlines`, `4:Mirror`, `5:XOR Orig`, `6:Posterize`)
//!   * `H`       : Toggle on-canvas Effect Stack HUD
//!   * `Tab`     : Toggle Zen / Fullscreen canvas mode
//!   * `V`       : Toggle interactive Before/After split comparator
//!   * `Ctrl+S`  : Export current rendered buffer as PNG to ArnsFS

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::ui::{self, Button, Canvas, Rgb, SplitAxis, Splitter};
use crate::{mouse, ramfs};

const TOP_H: usize = 34;
const BOT_H: usize = 24;
const MAX_WORK_DIM: usize = 960;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// ============================================================================
// Algorithms, Palettes & Effect Stack Operations
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum DitherAlgo {
    Bayer2,
    Bayer4,
    Bayer8,
    FloydSteinberg,
    Atkinson,
    Stucki,
    SierraLite,
    Halftone4,
    IgnNoise,
    Threshold,
}

const ALGOS: [DitherAlgo; 10] = [
    DitherAlgo::Bayer2,
    DitherAlgo::Bayer4,
    DitherAlgo::Bayer8,
    DitherAlgo::FloydSteinberg,
    DitherAlgo::Atkinson,
    DitherAlgo::Stucki,
    DitherAlgo::SierraLite,
    DitherAlgo::Halftone4,
    DitherAlgo::IgnNoise,
    DitherAlgo::Threshold,
];

impl DitherAlgo {
    fn name(self) -> &'static str {
        match self {
            Self::Bayer2 => "Bayer 2x2",
            Self::Bayer4 => "Bayer 4x4",
            Self::Bayer8 => "Bayer 8x8",
            Self::FloydSteinberg => "Floyd-Steinb.",
            Self::Atkinson => "Atkinson",
            Self::Stucki => "Stucki",
            Self::SierraLite => "Sierra Lite",
            Self::Halftone4 => "Halftone",
            Self::IgnNoise => "IGN Noise",
            Self::Threshold => "Threshold",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteId {
    GameBoyDmg,
    GbPocket,
    Mac1Bit,
    AmberCrt,
    MatrixCrt,
    Cga4,
    Cyberpunk,
    GbCamera,
    Pico8,
    C64,
    Sweetie16,
    Rgb332,
}

const PALETTES: [PaletteId; 12] = [
    PaletteId::GameBoyDmg,
    PaletteId::GbPocket,
    PaletteId::Mac1Bit,
    PaletteId::AmberCrt,
    PaletteId::MatrixCrt,
    PaletteId::Cga4,
    PaletteId::Cyberpunk,
    PaletteId::GbCamera,
    PaletteId::Pico8,
    PaletteId::C64,
    PaletteId::Sweetie16,
    PaletteId::Rgb332,
];

const PAL_DMG: &[Rgb] = &[(15, 56, 15), (48, 98, 48), (139, 172, 15), (155, 188, 15)];
const PAL_GBPOCKET: &[Rgb] = &[(24, 24, 24), (90, 90, 90), (165, 165, 165), (232, 232, 232)];
const PAL_MAC1BIT: &[Rgb] = &[(12, 12, 14), (244, 244, 238)];
const PAL_AMBER: &[Rgb] = &[(20, 10, 0), (102, 50, 0), (196, 114, 10), (255, 200, 72)];
const PAL_MATRIX: &[Rgb] = &[(6, 18, 8), (18, 82, 34), (48, 176, 72), (154, 255, 166)];
const PAL_CGA: &[Rgb] = &[(0, 0, 0), (85, 255, 255), (255, 85, 255), (255, 255, 255)];
const PAL_CYBERPUNK: &[Rgb] = &[(16, 8, 36), (190, 30, 140), (40, 220, 255), (255, 238, 110)];
const PAL_GBCAM: &[Rgb] = &[(28, 22, 18), (92, 82, 64), (168, 162, 132), (228, 226, 204)];

const PAL_PICO8: &[Rgb] = &[
    (0, 0, 0), (29, 43, 83), (126, 37, 83), (0, 135, 81),
    (171, 82, 54), (95, 87, 79), (194, 195, 199), (255, 241, 232),
    (255, 0, 77), (255, 163, 0), (255, 236, 39), (0, 228, 54),
    (41, 173, 255), (131, 118, 156), (255, 119, 168), (255, 204, 170),
];

const PAL_C64: &[Rgb] = &[
    (0, 0, 0), (255, 255, 255), (136, 57, 50), (103, 182, 189),
    (139, 63, 150), (85, 160, 73), (64, 49, 141), (191, 206, 114),
    (139, 84, 41), (87, 66, 0), (184, 105, 98), (80, 80, 80),
    (120, 120, 120), (148, 224, 137), (120, 105, 196), (159, 159, 159),
];

const PAL_SWEETIE16: &[Rgb] = &[
    (26, 28, 44), (93, 39, 93), (177, 62, 83), (239, 125, 87),
    (255, 205, 117), (167, 240, 112), (56, 183, 100), (37, 113, 121),
    (41, 54, 111), (59, 93, 201), (65, 166, 246), (115, 239, 247),
    (244, 244, 244), (148, 176, 194), (86, 108, 134), (51, 60, 87),
];

impl PaletteId {
    fn name(self) -> &'static str {
        match self {
            Self::GameBoyDmg => "Game Boy DMG",
            Self::GbPocket => "GB Pocket",
            Self::Mac1Bit => "1-Bit Mac",
            Self::AmberCrt => "Amber CRT",
            Self::MatrixCrt => "Matrix CRT",
            Self::Cga4 => "CGA 4-Col",
            Self::Cyberpunk => "Cyberpunk",
            Self::GbCamera => "GB Camera",
            Self::Pico8 => "PICO-8 (16)",
            Self::C64 => "C64 (16)",
            Self::Sweetie16 => "Sweetie-16",
            Self::Rgb332 => "RGB 3-3-2",
        }
    }

    fn colors(self) -> &'static [Rgb] {
        match self {
            Self::GameBoyDmg => PAL_DMG,
            Self::GbPocket => PAL_GBPOCKET,
            Self::Mac1Bit => PAL_MAC1BIT,
            Self::AmberCrt => PAL_AMBER,
            Self::MatrixCrt => PAL_MATRIX,
            Self::Cga4 => PAL_CGA,
            Self::Cyberpunk => PAL_CYBERPUNK,
            Self::GbCamera => PAL_GBCAM,
            Self::Pico8 => PAL_PICO8,
            Self::C64 => PAL_C64,
            Self::Sweetie16 => PAL_SWEETIE16,
            Self::Rgb332 => PAL_SWEETIE16,
        }
    }

    fn is_luma_ramp(self) -> bool {
        matches!(
            self,
            Self::GameBoyDmg
                | Self::GbPocket
                | Self::Mac1Bit
                | Self::AmberCrt
                | Self::MatrixCrt
                | Self::GbCamera
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StripMode {
    Grayscale,
    Mono1Bit,
    Duotone,
    RedOnly,
    GreenOnly,
    BlueOnly,
}

impl StripMode {
    fn next(self) -> Self {
        match self {
            Self::Grayscale => Self::Mono1Bit,
            Self::Mono1Bit => Self::Duotone,
            Self::Duotone => Self::RedOnly,
            Self::RedOnly => Self::GreenOnly,
            Self::GreenOnly => Self::BlueOnly,
            Self::BlueOnly => Self::Grayscale,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Grayscale => "STRIP: GRAYSCALE",
            Self::Mono1Bit => "STRIP: 1-BIT MONO",
            Self::Duotone => "STRIP: DUOTONE",
            Self::RedOnly => "STRIP: RED CH",
            Self::GreenOnly => "STRIP: GREEN CH",
            Self::BlueOnly => "STRIP: BLUE CH",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayerMode {
    RgbShift,
    Invert,
    Scanlines,
    MirrorX,
    XorOriginal,
    Posterize,
}

impl LayerMode {
    fn next(self) -> Self {
        match self {
            Self::RgbShift => Self::Invert,
            Self::Invert => Self::Scanlines,
            Self::Scanlines => Self::MirrorX,
            Self::MirrorX => Self::XorOriginal,
            Self::XorOriginal => Self::Posterize,
            Self::Posterize => Self::RgbShift,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::RgbShift => "RGB SHIFT",
            Self::Invert => "INVERT",
            Self::Scanlines => "SCANLINES",
            Self::MirrorX => "MIRROR X",
            Self::XorOriginal => "XOR ORIGINAL",
            Self::Posterize => "POSTERIZE",
        }
    }
}

/// Cumulative operation in the Effect Stack.
#[derive(Clone, Copy)]
enum EffectOp {
    /// Recursive grid split: `div` = 2, 4, 8, 16...
    Split(usize),
    /// Horizontal glitch slice offset with deterministic seed
    SliceShift(u32),
    /// Dither pass with captured parameters
    Dither {
        algo: DitherAlgo,
        palette: PaletteId,
        pixel_scale: usize,
        strength: i32,
        serpentine: bool,
    },
    /// Color strip / channel isolation
    StripColor(StripMode),
    /// Layer / glitch pass
    Layer(LayerMode),
}

impl EffectOp {
    fn label(self) -> String {
        match self {
            Self::Split(n) => format!("SPLIT x{}", n),
            Self::SliceShift(s) => format!("SLICE #{}", s),
            Self::Dither { algo, pixel_scale, .. } => {
                if pixel_scale > 1 {
                    format!("{} ({}x)", algo.name(), pixel_scale)
                } else {
                    String::from(algo.name())
                }
            }
            Self::StripColor(m) => String::from(m.label()),
            Self::Layer(m) => String::from(m.label()),
        }
    }

    fn badge_color(self) -> Rgb {
        match self {
            Self::Split(_) | Self::SliceShift(_) => (125, 207, 255),
            Self::Dither { .. } => (155, 188, 15),
            Self::StripColor(_) => (224, 175, 104),
            Self::Layer(_) => (247, 118, 142),
        }
    }
}

// ============================================================================
// Matrices (Bayer 2x2, 4x4, 8x8 & Halftone 4x4)
// ============================================================================

const BAYER2: [[i32; 2]; 2] = [[0, 2], [3, 1]];

const BAYER4: [[i32; 4]; 4] = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
];

const BAYER8: [[i32; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

const HALFTONE4: [[i32; 4]; 4] = [
    [12, 5, 6, 13],
    [4, 0, 1, 7],
    [11, 3, 2, 8],
    [15, 10, 9, 14],
];

// ============================================================================
// Procedural Demo Images
// ============================================================================

fn build_demo_sphere() -> (usize, usize, Vec<u8>) {
    let w = 480usize;
    let h = 320usize;
    let mut rgb = vec![0u8; w * h * 3];

    let cx = w as f32 * 0.52;
    let cy = h as f32 * 0.44;
    let rad = h as f32 * 0.30;
    let lx = -0.52f32;
    let ly = -0.60f32;
    let lz = 0.61f32;

    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let (mut r, mut g, mut b) = if fy < 0.72 {
                let t = fy / 0.72;
                (24.0 + t * 210.0, 28.0 + t * (1.0 - t) * 260.0 + t * 65.0, 95.0 + (1.0 - t) * 140.0)
            } else {
                let dy = (fy - 0.72) / 0.28 + 0.08;
                let u = ((fx - 0.5) / dy * 4.0) as i32;
                let v = (1.5 / dy) as i32;
                let chk = ((u ^ v) & 1) == 0;
                let fog = (1.0 - (fy - 0.72) / 0.28).clamp(0.0, 1.0);
                let base = if chk { 220.0 } else { 42.0 };
                (
                    base * (1.0 - fog * 0.55) + 195.0 * fog * 0.55,
                    base * (1.0 - fog * 0.55) + 120.0 * fog * 0.55,
                    base * (1.0 - fog * 0.55) + 115.0 * fog * 0.55,
                )
            };

            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            if dx * dx + dy * dy <= rad * rad {
                let nx = dx / rad;
                let ny = dy / rad;
                let nz = libm::sqrtf((1.0 - nx * nx - ny * ny).max(0.0));
                let diff = (nx * lx + ny * ly + nz * lz).max(0.0);
                let hlen = libm::sqrtf(lx * lx + ly * ly + (lz + 1.0) * (lz + 1.0));
                let ndh = ((nx * lx + ny * ly + nz * (lz + 1.0)) / hlen).max(0.0);
                let spec = libm::powf(ndh, 28.0);
                let rim = libm::powf(1.0 - nz, 3.0) * 0.45;
                r = 25.0 + diff * 215.0 + spec * 240.0 + rim * 90.0;
                g = 35.0 + diff * 150.0 + spec * 240.0 + rim * 180.0;
                b = 60.0 + diff * 195.0 + spec * 255.0 + rim * 240.0;
            }

            let s2x = w as f32 * 0.22;
            let s2y = h as f32 * 0.60;
            let r2 = h as f32 * 0.14;
            let dx2 = x as f32 - s2x;
            let dy2 = y as f32 - s2y;
            if dx2 * dx2 + dy2 * dy2 <= r2 * r2 {
                let nx = dx2 / r2;
                let ny = dy2 / r2;
                let nz = libm::sqrtf((1.0 - nx * nx - ny * ny).max(0.0));
                let diff = (nx * lx + ny * ly + nz * lz).max(0.0);
                r = 45.0 + diff * 210.0;
                g = 20.0 + diff * 175.0;
                b = 15.0 + diff * 60.0;
            }

            let idx = (y * w + x) * 3;
            rgb[idx] = r.clamp(0.0, 255.0) as u8;
            rgb[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgb[idx + 2] = b.clamp(0.0, 255.0) as u8;
        }
    }
    (w, h, rgb)
}

fn build_demo_gradient() -> (usize, usize, Vec<u8>) {
    let w = 480usize;
    let h = 320usize;
    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let (r, g, b) = if fy < 0.20 {
                let v = (fx * 255.0) as u8;
                (v, v, v)
            } else if fy < 0.72 {
                let h6 = fx * 6.0;
                let val = 1.0 - ((fy - 0.20) / 0.52) * 0.85;
                let xv = val * (1.0 - libm::fabsf((h6 % 2.0) - 1.0));
                let (rr, gg, bb) = match (h6 as i32) % 6 {
                    0 => (val, xv, 0.0),
                    1 => (xv, val, 0.0),
                    2 => (0.0, val, xv),
                    3 => (0.0, xv, val),
                    4 => (xv, 0.0, val),
                    _ => (val, 0.0, xv),
                };
                ((rr * 255.0) as u8, (gg * 255.0) as u8, (bb * 255.0) as u8)
            } else {
                let dx = fx - 0.5;
                let dy = (fy - 0.86) * 3.5;
                let d = libm::sqrtf(dx * dx + dy * dy);
                let v = ((libm::sinf(d * 42.0) * 0.5 + 0.5) * 255.0) as u8;
                (v, ((fx * 255.0) as u8) / 2 + v / 2, 255u8.saturating_sub(v / 2))
            };
            let idx = (y * w + x) * 3;
            rgb[idx] = r;
            rgb[idx + 1] = g;
            rgb[idx + 2] = b;
        }
    }
    (w, h, rgb)
}

fn downsample_rgb(src_w: usize, src_h: usize, src: &[u8], dst_w: usize, dst_h: usize) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }
    let mut out = vec![0u8; dst_w * dst_h * 3];
    for y in 0..dst_h {
        let sy0 = y * src_h / dst_h;
        let sy1 = ((y + 1) * src_h / dst_h).max(sy0 + 1).min(src_h);
        for x in 0..dst_w {
            let sx0 = x * src_w / dst_w;
            let sx1 = ((x + 1) * src_w / dst_w).max(sx0 + 1).min(src_w);
            let mut sr = 0u32;
            let mut sg = 0u32;
            let mut sb = 0u32;
            let mut cnt = 0u32;
            for sy in sy0..sy1 {
                let row = sy * src_w * 3;
                for sx in sx0..sx1 {
                    let i = row + sx * 3;
                    sr += src[i] as u32;
                    sg += src[i + 1] as u32;
                    sb += src[i + 2] as u32;
                    cnt += 1;
                }
            }
            let di = (y * dst_w + x) * 3;
            if cnt > 0 {
                out[di] = (sr / cnt) as u8;
                out[di + 1] = (sg / cnt) as u8;
                out[di + 2] = (sb / cnt) as u8;
            }
        }
    }
    out
}

// ============================================================================
// Integer-First Effect Pipeline Engine
// ============================================================================

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn nearest_palette(r: i32, g: i32, b: i32, pal_id: PaletteId) -> Rgb {
    let rc = clamp_u8(r);
    let gc = clamp_u8(g);
    let bc = clamp_u8(b);

    if pal_id == PaletteId::Rgb332 {
        let rq = ((rc as u16 * 7 + 127) / 255 * 255 / 7) as u8;
        let gq = ((gc as u16 * 7 + 127) / 255 * 255 / 7) as u8;
        let bq = ((bc as u16 * 3 + 127) / 255 * 255 / 3) as u8;
        return (rq, gq, bq);
    }

    let colors = pal_id.colors();
    if pal_id.is_luma_ramp() {
        let luma = (77 * rc as i32 + 150 * gc as i32 + 29 * bc as i32) >> 8;
        let n = colors.len() as i32;
        let idx = ((luma * (n - 1) + 127) / 255).clamp(0, n - 1) as usize;
        return colors[idx];
    }

    let mut best = colors[0];
    let mut best_d = i32::MAX;
    for &(pr, pg, pb) in colors {
        let dr = rc as i32 - pr as i32;
        let dg = gc as i32 - pg as i32;
        let db = bc as i32 - pb as i32;
        let d = dr * dr * 3 + dg * dg * 4 + db * db * 2;
        if d < best_d {
            best_d = d;
            best = (pr, pg, pb);
        }
    }
    best
}

fn build_tone_lut(brightness: i32, contrast: i32, gamma_x100: i32) -> [u8; 256] {
    let mut lut = [0u8; 256];
    let c = contrast as f32 * 2.55;
    let factor = (259.0 * (c + 255.0)) / (255.0 * (259.0 - c).max(1.0));
    let inv_gamma = 100.0 / (gamma_x100.max(20) as f32);
    for i in 0..256 {
        let mut v = i as f32 + brightness as f32 * 2.0;
        v = factor * (v - 128.0) + 128.0;
        v = v.clamp(0.0, 255.0);
        if gamma_x100 != 100 {
            v = libm::powf(v / 255.0, inv_gamma) * 255.0;
        }
        lut[i] = v.clamp(0.0, 255.0) as u8;
    }
    lut
}

/// Apply Recursive Split (`2x2`, `4x4`, `8x8`, `16x16`) with crisp dark grid lines & tile tiling/remix.
fn apply_split(w: usize, h: usize, buf: &mut Vec<u8>, div: usize) {
    let div = div.clamp(2, 16);
    let tw = (w / div).max(1);
    let th = (h / div).max(1);
    let mut out = vec![0u8; w * h * 3];

    for y in 0..h {
        let tile_y = (y / th).min(div - 1);
        let ly = y % th;
        let border_y = ly == 0;
        for x in 0..w {
            let tile_x = (x / tw).min(div - 1);
            let lx = x % tw;
            let border_x = lx == 0;
            let di = (y * w + x) * 3;
            if border_x || border_y {
                out[di] = 16;
                out[di + 1] = 18;
                out[di + 2] = 28;
                continue;
            }
            // Tile-mapped sample (each cell shows a scaled/remixed quadrant of the current image!)
            let flip_x = ((tile_x + tile_y) & 1) == 1 && div >= 4;
            let sx_local = if flip_x { tw - 1 - lx } else { lx };
            let sx = (sx_local * w / tw).min(w - 1);
            let sy = (ly * h / th).min(h - 1);
            let si = (sy * w + sx) * 3;
            out[di] = buf[si];
            out[di + 1] = buf[si + 1];
            out[di + 2] = buf[si + 2];
        }
    }
    *buf = out;
}

/// Apply Horizontal Glitch Slice Shift (fast integer wrap-around).
fn apply_slice_shift(w: usize, h: usize, buf: &mut Vec<u8>, seed: u32) {
    let slices = 12usize;
    let slice_h = (h / slices).max(1);
    let mut out = vec![0u8; w * h * 3];
    for y in 0..h {
        let s_idx = (y / slice_h) as u32;
        let hash = s_idx.wrapping_mul(2654435761).wrapping_add(seed.wrapping_mul(1013904223));
        let shift = ((hash >> 24) as usize * w / 320) % w;
        let dir_left = (hash & 1) == 0;
        let row = y * w;
        for x in 0..w {
            let sx = if dir_left {
                (x + shift) % w
            } else {
                (x + w - shift) % w
            };
            let si = (row + sx) * 3;
            let di = (row + x) * 3;
            out[di] = buf[si];
            out[di + 1] = buf[si + 1];
            out[di + 2] = buf[si + 2];
        }
    }
    *buf = out;
}

/// Apply Dither op in-place (with optional nearest-neighbor pixel_scale downscale/upscale).
fn apply_dither_op(
    w: usize,
    h: usize,
    buf: &mut Vec<u8>,
    algo: DitherAlgo,
    pal: PaletteId,
    pixel_scale: usize,
    strength: i32,
    serpentine: bool,
) {
    let scale = pixel_scale.clamp(1, 8);
    let dw = (w / scale).max(1);
    let dh = (h / scale).max(1);
    let small = if scale > 1 {
        downsample_rgb(w, h, buf, dw, dh)
    } else {
        buf.clone()
    };

    let mut dithered = vec![0u8; dw * dh * 3];
    let is_luma = pal.is_luma_ramp();

    match algo {
        DitherAlgo::Bayer2
        | DitherAlgo::Bayer4
        | DitherAlgo::Bayer8
        | DitherAlgo::Halftone4
        | DitherAlgo::IgnNoise
        | DitherAlgo::Threshold => {
            let spread = if is_luma {
                let n = pal.colors().len().max(2) as i32;
                (256 / (n - 1)) * strength / 100
            } else {
                96 * strength / 100
            };

            for y in 0..dh {
                for x in 0..dw {
                    let i = (y * dw + x) * 3;
                    let r = small[i] as i32;
                    let g = small[i + 1] as i32;
                    let b = small[i + 2] as i32;
                    let m_offset: i32 = match algo {
                        DitherAlgo::Threshold => 0,
                        DitherAlgo::Bayer2 => (BAYER2[y & 1][x & 1] * 2 - 3) * spread / 8,
                        DitherAlgo::Bayer4 => (BAYER4[y & 3][x & 3] * 2 - 15) * spread / 32,
                        DitherAlgo::Bayer8 => (BAYER8[y & 7][x & 7] * 2 - 63) * spread / 128,
                        DitherAlgo::Halftone4 => (HALFTONE4[y & 3][x & 3] * 2 - 15) * spread / 32,
                        DitherAlgo::IgnNoise => {
                            // Fast integer hash noise approximation
                            let h1 = ((x as u32).wrapping_mul(374761393))
                                .wrapping_add((y as u32).wrapping_mul(668265263));
                            let h2 = (h1 ^ (h1 >> 13)).wrapping_mul(1274126177);
                            let n = ((h2 ^ (h2 >> 16)) & 255) as i32 - 128;
                            n * spread / 256
                        }
                        _ => 0,
                    };
                    let (qr, qg, qb) = nearest_palette(r + m_offset, g + m_offset, b + m_offset, pal);
                    dithered[i] = qr;
                    dithered[i + 1] = qg;
                    dithered[i + 2] = qb;
                }
            }
        }
        DitherAlgo::FloydSteinberg
        | DitherAlgo::Atkinson
        | DitherAlgo::Stucki
        | DitherAlgo::SierraLite => {
            let mut ebuf = vec![0i32; dw * dh * 3];
            for idx in 0..small.len() {
                ebuf[idx] = (small[idx] as i32) << 4;
            }
            let err_scale = strength.clamp(0, 200);
            for y in 0..dh {
                let rev = serpentine && (y & 1) == 1;
                let dir: isize = if rev { -1 } else { 1 };
                for step in 0..dw {
                    let x = if rev { dw - 1 - step } else { step };
                    let idx = (y * dw + x) * 3;
                    let or = (ebuf[idx] + 8) >> 4;
                    let og = (ebuf[idx + 1] + 8) >> 4;
                    let ob = (ebuf[idx + 2] + 8) >> 4;
                    let (qr, qg, qb) = nearest_palette(or, og, ob, pal);
                    dithered[idx] = qr;
                    dithered[idx + 1] = qg;
                    dithered[idx + 2] = qb;

                    let er = if is_luma {
                        let ol = (77 * or.clamp(0, 255) + 150 * og.clamp(0, 255) + 29 * ob.clamp(0, 255)) >> 8;
                        let ql = (77 * qr as i32 + 150 * qg as i32 + 29 * qb as i32) >> 8;
                        let el = ((ol - ql) * err_scale / 100) << 4;
                        (el, el, el)
                    } else {
                        (
                            ((or - qr as i32) * err_scale / 100) << 4,
                            ((og - qg as i32) * err_scale / 100) << 4,
                            ((ob - qb as i32) * err_scale / 100) << 4,
                        )
                    };

                    let mut diffuse = |dx: isize, dy: isize, num: i32, den: i32| {
                        let nx = x as isize + dx * dir;
                        let ny = y as isize + dy;
                        if nx >= 0 && (nx as usize) < dw && ny >= 0 && (ny as usize) < dh {
                            let ni = (ny as usize * dw + nx as usize) * 3;
                            ebuf[ni] += er.0 * num / den;
                            ebuf[ni + 1] += er.1 * num / den;
                            ebuf[ni + 2] += er.2 * num / den;
                        }
                    };

                    match algo {
                        DitherAlgo::FloydSteinberg => {
                            diffuse(1, 0, 7, 16);
                            diffuse(-1, 1, 3, 16);
                            diffuse(0, 1, 5, 16);
                            diffuse(1, 1, 1, 16);
                        }
                        DitherAlgo::Atkinson => {
                            diffuse(1, 0, 1, 8);
                            diffuse(2, 0, 1, 8);
                            diffuse(-1, 1, 1, 8);
                            diffuse(0, 1, 1, 8);
                            diffuse(1, 1, 1, 8);
                            diffuse(0, 2, 1, 8);
                        }
                        DitherAlgo::Stucki => {
                            diffuse(1, 0, 8, 42);
                            diffuse(2, 0, 4, 42);
                            diffuse(-2, 1, 2, 42);
                            diffuse(-1, 1, 4, 42);
                            diffuse(0, 1, 8, 42);
                            diffuse(1, 1, 4, 42);
                            diffuse(2, 1, 2, 42);
                            diffuse(-2, 2, 1, 42);
                            diffuse(-1, 2, 2, 42);
                            diffuse(0, 2, 4, 42);
                            diffuse(1, 2, 2, 42);
                            diffuse(2, 2, 1, 42);
                        }
                        DitherAlgo::SierraLite => {
                            diffuse(1, 0, 2, 4);
                            diffuse(-1, 1, 1, 4);
                            diffuse(0, 1, 1, 4);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    if scale == 1 {
        *buf = dithered;
    } else {
        // Nearest-neighbor upscale back to full work resolution so subsequent layers stay crisp
        for y in 0..h {
            let sy = (y * dh / h).min(dh - 1);
            for x in 0..w {
                let sx = (x * dw / w).min(dw - 1);
                let si = (sy * dw + sx) * 3;
                let di = (y * w + x) * 3;
                buf[di] = dithered[si];
                buf[di + 1] = dithered[si + 1];
                buf[di + 2] = dithered[si + 2];
            }
        }
    }
}

/// Apply Strip Color op (pure integer/bit-shift).
fn apply_strip_color(buf: &mut [u8], mode: StripMode) {
    for px in buf.chunks_exact_mut(3) {
        let r = px[0] as u32;
        let g = px[1] as u32;
        let b = px[2] as u32;
        let luma = ((77 * r + 150 * g + 29 * b) >> 8) as u8;
        match mode {
            StripMode::Grayscale => {
                px[0] = luma;
                px[1] = luma;
                px[2] = luma;
            }
            StripMode::Mono1Bit => {
                let v = if luma >= 128 { 248 } else { 10 };
                px[0] = v;
                px[1] = v;
                px[2] = v;
            }
            StripMode::Duotone => {
                // Dark indigo -> hot cyan/magenta duotone
                let t = luma as u16;
                px[0] = ((24 * (255 - t) + 255 * t) >> 8) as u8;
                px[1] = ((18 * (255 - t) + 92 * t) >> 8) as u8;
                px[2] = ((64 * (255 - t) + 245 * t) >> 8) as u8;
            }
            StripMode::RedOnly => {
                px[1] = 0;
                px[2] = 0;
            }
            StripMode::GreenOnly => {
                px[0] = 0;
                px[2] = 0;
            }
            StripMode::BlueOnly => {
                px[0] = 0;
                px[1] = 0;
            }
        }
    }
}

/// Apply Layer / Glitch op (pure integer/bit-shift).
fn apply_layer(w: usize, h: usize, buf: &mut Vec<u8>, orig: &[u8], mode: LayerMode) {
    match mode {
        LayerMode::RgbShift => {
            let shift = (w / 48).max(4);
            let src = buf.clone();
            for y in 0..h {
                let row = y * w;
                for x in 0..w {
                    let xr = (x + shift) % w;
                    let xb = (x + w - shift) % w;
                    let di = (row + x) * 3;
                    buf[di] = src[(row + xr) * 3];
                    buf[di + 1] = src[di + 1];
                    buf[di + 2] = src[(row + xb) * 3 + 2];
                }
            }
        }
        LayerMode::Invert => {
            for b in buf.iter_mut() {
                *b = 255 - *b;
            }
        }
        LayerMode::Scanlines => {
            for y in (1..h).step_by(2) {
                let start = y * w * 3;
                let end = start + w * 3;
                for b in &mut buf[start..end] {
                    *b = (*b >> 1) + (*b >> 3); // ~62% brightness
                }
            }
        }
        LayerMode::MirrorX => {
            for y in 0..h {
                let row = y * w;
                for x in (w / 2)..w {
                    let sx = w - 1 - x;
                    let si = (row + sx) * 3;
                    let di = (row + x) * 3;
                    buf[di] = buf[si];
                    buf[di + 1] = buf[si + 1];
                    buf[di + 2] = buf[si + 2];
                }
            }
        }
        LayerMode::XorOriginal => {
            let n = buf.len().min(orig.len());
            for i in 0..n {
                buf[i] ^= orig[i];
            }
        }
        LayerMode::Posterize => {
            for b in buf.iter_mut() {
                *b = (*b & 0xC0) | ((*b & 0xC0) >> 2);
            }
        }
    }
}

// ============================================================================
// Application State
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum DragTarget {
    None,
    SliderScale,
    SliderStrength,
    SliderBrightness,
    SliderContrast,
    SliderGamma,
    SplitBar,
}

struct DitherState {
    source_name: String,
    orig_w: usize,
    orig_h: usize,
    work_w: usize,
    work_h: usize,
    /// Immutable source image at work resolution
    work_rgb: Vec<u8>,
    /// Final rendered output after tone LUT + Effect Stack
    render_rgb: Vec<u8>,

    /// Cumulative Effect Stack + Redo history
    stack: Vec<EffectOp>,
    redo_stack: Vec<EffectOp>,
    next_strip: StripMode,
    next_layer: LayerMode,
    slice_counter: u32,

    /// Current dither/tone parameters (used by `D` and sliders)
    algo: DitherAlgo,
    palette: PaletteId,
    pixel_scale: usize,
    strength: i32,
    brightness: i32,
    contrast: i32,
    gamma_x100: i32,
    serpentine: bool,

    /// OSD banner & HUD toggles
    osd_text: String,
    osd_color: Rgb,
    osd_until_tick: u64,
    show_hud: bool,
    zen_mode: bool,

    split_compare: bool,
    split_ratio: f32,

    show_files: bool,
    files: Vec<String>,
    file_scroll: usize,
    selected_file: Option<usize>,

    left_split: Splitter,
    right_split: Splitter,
    drag: DragTarget,
    last_mouse_l: bool,

    // Cached layout hitboxes
    canvas_rect: Button,
    slider_rects: [Button; 5],
    algo_rects: [Button; 10],
    pal_rects: [Button; 12],
    btn_fx_split: Button,
    btn_fx_dither: Button,
    btn_fx_strip: Button,
    btn_fx_layer: Button,
    btn_undo: Button,
    btn_reset: Button,
    btn_hud: Button,
    btn_zen: Button,
    btn_compare: Button,
    btn_files: Button,
    btn_export: Button,
    btn_quit: Button,
    file_list_rect: Button,

    status_msg: String,
    export_counter: u32,
    dirty_pipeline: bool,
}

static STATE: Mutex<Option<DitherState>> = Mutex::new(None);

fn flash_osd(st: &mut DitherState, text: String, color: Rgb) {
    let now = crate::interrupts::ticks();
    st.osd_text = text;
    st.osd_color = color;
    st.osd_until_tick = now + (crate::interrupts::TIMER_HZ * 3) / 2; // 1.5s
}

fn push_effect(st: &mut DitherState, op: EffectOp) {
    let lbl = op.label();
    let col = op.badge_color();
    st.stack.push(op);
    st.redo_stack.clear();
    st.dirty_pipeline = true;
    st.status_msg = format!("+ {} (stack: {})", lbl, st.stack.len());
    flash_osd(st, lbl, col);
}

fn trigger_split(st: &mut DitherState) {
    // Cumulative recursive split: 2 -> 4 -> 8 -> 16 -> 2
    let last_div = st
        .stack
        .iter()
        .rev()
        .find_map(|op| match *op {
            EffectOp::Split(n) => Some(n),
            _ => None,
        })
        .unwrap_or(1);
    let next_div = if last_div >= 16 { 2 } else { (last_div * 2).max(2) };
    push_effect(st, EffectOp::Split(next_div));
}

fn trigger_dither(st: &mut DitherState) {
    let op = EffectOp::Dither {
        algo: st.algo,
        palette: st.palette,
        pixel_scale: st.pixel_scale,
        strength: st.strength,
        serpentine: st.serpentine,
    };
    push_effect(st, op);
}

fn trigger_strip(st: &mut DitherState) {
    let mode = st.next_strip;
    st.next_strip = mode.next();
    push_effect(st, EffectOp::StripColor(mode));
}

fn trigger_layer(st: &mut DitherState, mode: LayerMode) {
    push_effect(st, EffectOp::Layer(mode));
}

fn trigger_undo(st: &mut DitherState) {
    if let Some(op) = st.stack.pop() {
        let lbl = op.label();
        st.redo_stack.push(op);
        st.dirty_pipeline = true;
        st.status_msg = format!("Undo {} (stack: {})", lbl, st.stack.len());
        flash_osd(st, format!("UNDO: {}", lbl), (247, 118, 142));
    } else {
        flash_osd(st, String::from("STACK EMPTY"), (148, 160, 192));
    }
}

fn trigger_redo(st: &mut DitherState) {
    if let Some(op) = st.redo_stack.pop() {
        let lbl = op.label();
        st.stack.push(op);
        st.dirty_pipeline = true;
        st.status_msg = format!("Redo {} (stack: {})", lbl, st.stack.len());
        flash_osd(st, format!("REDO: {}", lbl), (158, 206, 106));
    }
}

fn trigger_reset(st: &mut DitherState) {
    st.stack.clear();
    st.redo_stack.clear();
    st.brightness = 0;
    st.contrast = 0;
    st.gamma_x100 = 100;
    st.pixel_scale = 2;
    st.strength = 100;
    st.next_strip = StripMode::Grayscale;
    st.next_layer = LayerMode::RgbShift;
    st.dirty_pipeline = true;
    st.status_msg = String::from("Reset to original image");
    flash_osd(st, String::from("RESET ORIGINAL"), (125, 207, 255));
}

fn rebuild_pipeline(st: &mut DitherState) {
    let w = st.work_w;
    let h = st.work_h;
    if w == 0 || h == 0 || st.work_rgb.is_empty() {
        return;
    }

    // 1. Start from immutable original + tone LUT
    let mut buf = st.work_rgb.clone();
    if st.brightness != 0 || st.contrast != 0 || st.gamma_x100 != 100 {
        let lut = build_tone_lut(st.brightness, st.contrast, st.gamma_x100);
        for b in buf.iter_mut() {
            *b = lut[*b as usize];
        }
    }

    // 2. Apply every op in the cumulative Effect Stack in exact order
    for &op in &st.stack {
        match op {
            EffectOp::Split(div) => apply_split(w, h, &mut buf, div),
            EffectOp::SliceShift(seed) => apply_slice_shift(w, h, &mut buf, seed),
            EffectOp::Dither {
                algo,
                palette,
                pixel_scale,
                strength,
                serpentine,
            } => apply_dither_op(w, h, &mut buf, algo, palette, pixel_scale, strength, serpentine),
            EffectOp::StripColor(mode) => apply_strip_color(&mut buf, mode),
            EffectOp::Layer(mode) => apply_layer(w, h, &mut buf, &st.work_rgb, mode),
        }
    }

    st.render_rgb = buf;
    st.dirty_pipeline = false;
}

fn scan_image_files() -> Vec<String> {
    let mut list = Vec::new();
    list.push(String::from("[Demo] Sphere & Sunset"));
    list.push(String::from("[Demo] Spectrum & Rings"));

    let mut arns_imgs: Vec<String> = ramfs::list()
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| {
            let low = name.to_ascii_lowercase();
            low.ends_with(".png")
                || low.ends_with(".jpg")
                || low.ends_with(".jpeg")
                || low.ends_with(".bmp")
                || low.ends_with(".gif")
                || low.ends_with(".webp")
                || low.ends_with(".iaz")
        })
        .collect();
    arns_imgs.sort();
    list.extend(arns_imgs);
    list
}

fn load_image_into(st: &mut DitherState, name: &str) {
    if name == "[Demo] Sphere & Sunset" {
        let (w, h, rgb) = build_demo_sphere();
        st.source_name = String::from("Demo: Sphere & Sunset");
        st.orig_w = w;
        st.orig_h = h;
        st.work_w = w;
        st.work_h = h;
        st.work_rgb = rgb;
        st.dirty_pipeline = true;
        flash_osd(st, String::from("LOADED: DEMO SPHERE"), (125, 207, 255));
        return;
    }
    if name == "[Demo] Spectrum & Rings" {
        let (w, h, rgb) = build_demo_gradient();
        st.source_name = String::from("Demo: Spectrum & Rings");
        st.orig_w = w;
        st.orig_h = h;
        st.work_w = w;
        st.work_h = h;
        st.work_rgb = rgb;
        st.dirty_pipeline = true;
        flash_osd(st, String::from("LOADED: DEMO SPECTRUM"), (125, 207, 255));
        return;
    }

    let resolved = crate::shell::resolve_arns_path(name);
    let data = match ramfs::read(&resolved).or_else(|| ramfs::read(name)) {
        Some(d) => d,
        None => {
            st.status_msg = format!("File not found: {}", name);
            flash_osd(st, String::from("FILE NOT FOUND"), (247, 118, 142));
            return;
        }
    };

    let decoded = crate::viewer::decode_to_rgb(&data);
    drop(data);
    match decoded {
        Ok((w, h, fmt, rgb)) => {
            st.orig_w = w;
            st.orig_h = h;
            let (ww, wh, wrgb) = if w > MAX_WORK_DIM || h > MAX_WORK_DIM {
                if w >= h {
                    let nw = MAX_WORK_DIM;
                    let nh = (h * MAX_WORK_DIM / w).max(1);
                    (nw, nh, downsample_rgb(w, h, &rgb, nw, nh))
                } else {
                    let nh = MAX_WORK_DIM;
                    let nw = (w * MAX_WORK_DIM / h).max(1);
                    (nw, nh, downsample_rgb(w, h, &rgb, nw, nh))
                }
            } else {
                (w, h, rgb)
            };
            st.source_name = format!("{} ({}x{} {})", name, w, h, fmt);
            st.work_w = ww;
            st.work_h = wh;
            st.work_rgb = wrgb;
            st.dirty_pipeline = true;
            st.status_msg = format!("Loaded {} ({}x{})", name, w, h);
            flash_osd(st, format!("LOADED: {}", ui::trunc_str(name, 20)), (158, 206, 106));
        }
        Err(e) => {
            st.status_msg = format!("Decode error: {}", e);
            flash_osd(st, String::from("DECODE ERROR"), (247, 118, 142));
        }
    }
}

fn export_png(st: &mut DitherState) {
    if st.work_w == 0 || st.work_h == 0 || st.render_rgb.is_empty() {
        return;
    }
    let png = fb::encode_png_rgb888(st.work_w, st.work_h, &st.render_rgb);
    st.export_counter = st.export_counter.wrapping_add(1);
    let fname = format!("pics/dither_{:03}.png", st.export_counter);
    ramfs::write(&fname, &png);
    st.files = scan_image_files();
    st.status_msg = format!("Exported {} ({} KiB)", fname, (png.len() + 1023) / 1024);
    flash_osd(st, format!("SAVED {}", fname), (158, 206, 106));
}

// ============================================================================
// Public Lifecycle
// ============================================================================

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(path: Option<&str>) {
    let files = scan_image_files();
    let (w, h, rgb) = build_demo_sphere();
    let z = Button::new(0, 0, 0, 0);

    let mut st = DitherState {
        source_name: String::from("Demo: Sphere & Sunset"),
        orig_w: w,
        orig_h: h,
        work_w: w,
        work_h: h,
        work_rgb: rgb,
        render_rgb: Vec::new(),
        stack: Vec::new(),
        redo_stack: Vec::new(),
        next_strip: StripMode::Grayscale,
        next_layer: LayerMode::RgbShift,
        slice_counter: 1,
        algo: DitherAlgo::Bayer4,
        palette: PaletteId::GameBoyDmg,
        pixel_scale: 2,
        strength: 100,
        brightness: 0,
        contrast: 0,
        gamma_x100: 100,
        serpentine: true,
        osd_text: String::from("READY: S:SPLIT D:DITHER C:STRIP L:LAYER"),
        osd_color: (155, 188, 15),
        osd_until_tick: crate::interrupts::ticks() + crate::interrupts::TIMER_HZ * 2,
        show_hud: true,
        zen_mode: false,
        split_compare: false,
        split_ratio: 0.5,
        show_files: true,
        files,
        file_scroll: 0,
        selected_file: Some(0),
        left_split: Splitter::new(SplitAxis::Vertical, 205, 160, 320),
        right_split: Splitter::new(SplitAxis::Vertical, 845, 680, 920),
        drag: DragTarget::None,
        last_mouse_l: false,
        canvas_rect: Button::new(0, 0, 1, 1),
        slider_rects: [z; 5],
        algo_rects: [z; 10],
        pal_rects: [z; 12],
        btn_fx_split: z,
        btn_fx_dither: z,
        btn_fx_strip: z,
        btn_fx_layer: z,
        btn_undo: z,
        btn_reset: z,
        btn_hud: z,
        btn_zen: z,
        btn_compare: z,
        btn_files: z,
        btn_export: z,
        btn_quit: z,
        file_list_rect: z,
        status_msg: String::from("Press S (Split), D (Dither), C (Strip), L/1-6 (Layer), Z (Undo), R (Reset)"),
        export_counter: 0,
        dirty_pipeline: true,
    };

    if let Some(p) = path {
        let p = p.trim();
        if !p.is_empty() {
            load_image_into(&mut st, p);
        }
    }

    rebuild_pipeline(&mut st);

    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::SeqCst);
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::SeqCst);
    *STATE.lock() = None;
}

// ============================================================================
// Keyboard Input (Instant Effect Stack Keybinds)
// ============================================================================

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    match key {
        DecodedKey::RawKey(KeyCode::Escape) => {
            drop(guard);
            close_silent();
            return;
        }
        DecodedKey::RawKey(KeyCode::Backspace) => {
            trigger_undo(st);
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) => {
            let idx = ALGOS.iter().position(|&a| a == st.algo).unwrap_or(0);
            st.algo = ALGOS[(idx + ALGOS.len() - 1) % ALGOS.len()];
            flash_osd(st, format!("ALGO: {}", st.algo.name()), (122, 162, 247));
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) => {
            let idx = ALGOS.iter().position(|&a| a == st.algo).unwrap_or(0);
            st.algo = ALGOS[(idx + 1) % ALGOS.len()];
            flash_osd(st, format!("ALGO: {}", st.algo.name()), (122, 162, 247));
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            let idx = PALETTES.iter().position(|&p| p == st.palette).unwrap_or(0);
            st.palette = PALETTES[(idx + PALETTES.len() - 1) % PALETTES.len()];
            flash_osd(st, format!("PAL: {}", st.palette.name()), (158, 206, 106));
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            let idx = PALETTES.iter().position(|&p| p == st.palette).unwrap_or(0);
            st.palette = PALETTES[(idx + 1) % PALETTES.len()];
            flash_osd(st, format!("PAL: {}", st.palette.name()), (158, 206, 106));
        }
        DecodedKey::Unicode(c) => match c {
            'q' | 'Q' => {
                drop(guard);
                close_silent();
                return;
            }
            '\x08' => trigger_undo(st), // Backspace ASCII
            '\x13' => export_png(st),   // Ctrl+S: Export PNG
            '\t' => {
                st.zen_mode = !st.zen_mode;
                flash_osd(
                    st,
                    String::from(if st.zen_mode { "ZEN CANVAS ON" } else { "STUDIO PANELS ON" }),
                    (187, 154, 247),
                );
            }
            // ---- Core Effect Stack Keybinds ----
            's' => trigger_split(st),
            'S' => {
                // Shift+S: Horizontal Glitch Slice Shift
                let seed = st.slice_counter;
                st.slice_counter = st.slice_counter.wrapping_add(1);
                push_effect(st, EffectOp::SliceShift(seed));
            }
            'd' => trigger_dither(st),
            'D' => {
                // Shift+D: Cycle algorithm and immediately stack it
                let idx = ALGOS.iter().position(|&a| a == st.algo).unwrap_or(0);
                st.algo = ALGOS[(idx + 1) % ALGOS.len()];
                trigger_dither(st);
            }
            'c' | 'C' => trigger_strip(st),
            'l' | 'L' => {
                let mode = st.next_layer;
                st.next_layer = mode.next();
                trigger_layer(st, mode);
            }
            '1' => trigger_layer(st, LayerMode::RgbShift),
            '2' => trigger_layer(st, LayerMode::Invert),
            '3' => trigger_layer(st, LayerMode::Scanlines),
            '4' => trigger_layer(st, LayerMode::MirrorX),
            '5' => trigger_layer(st, LayerMode::XorOriginal),
            '6' => trigger_layer(st, LayerMode::Posterize),
            // ---- History & View ----
            'z' | 'Z' => trigger_undo(st),
            'y' | 'Y' => trigger_redo(st),
            'r' | 'R' => trigger_reset(st),
            'h' | 'H' => {
                st.show_hud = !st.show_hud;
                flash_osd(
                    st,
                    String::from(if st.show_hud { "STACK HUD: ON" } else { "STACK HUD: OFF" }),
                    (125, 207, 255),
                );
            }
            'v' | 'V' => {
                st.split_compare = !st.split_compare;
                flash_osd(
                    st,
                    String::from(if st.split_compare { "COMPARE SPLIT: ON" } else { "COMPARE SPLIT: OFF" }),
                    (187, 154, 247),
                );
            }
            'f' | 'F' => st.show_files = !st.show_files,
            '[' | '-' => {
                st.pixel_scale = st.pixel_scale.saturating_sub(1).max(1);
                flash_osd(st, format!("PIXEL SCALE: {}x", st.pixel_scale), (155, 188, 15));
            }
            ']' | '+' | '=' => {
                st.pixel_scale = (st.pixel_scale + 1).min(8);
                flash_osd(st, format!("PIXEL SCALE: {}x", st.pixel_scale), (155, 188, 15));
            }
            _ => {}
        },
        _ => {}
    }
}

// ============================================================================
// Mouse & Update Loop
// ============================================================================

fn apply_slider(st: &mut DitherState, target: DragTarget, mx: i32) {
    let idx = match target {
        DragTarget::SliderScale => 0,
        DragTarget::SliderStrength => 1,
        DragTarget::SliderBrightness => 2,
        DragTarget::SliderContrast => 3,
        DragTarget::SliderGamma => 4,
        _ => return,
    };
    let r = st.slider_rects[idx];
    if r.w < 4 {
        return;
    }
    let t = ((mx - r.x as i32) as f32 / (r.w - 1) as f32).clamp(0.0, 1.0);
    match target {
        DragTarget::SliderScale => {
            let v = ((1.0 + t * 7.0 + 0.5) as usize).clamp(1, 8);
            if v != st.pixel_scale {
                st.pixel_scale = v;
                // Update last Dither op in-place if top of stack is Dither
                if let Some(EffectOp::Dither { pixel_scale, .. }) = st.stack.last_mut() {
                    *pixel_scale = v;
                    st.dirty_pipeline = true;
                }
            }
        }
        DragTarget::SliderStrength => {
            let v = ((t * 200.0 + 0.5) as i32).clamp(0, 200);
            if v != st.strength {
                st.strength = v;
                if let Some(EffectOp::Dither { strength, .. }) = st.stack.last_mut() {
                    *strength = v;
                    st.dirty_pipeline = true;
                }
            }
        }
        DragTarget::SliderBrightness => {
            let v = ((-100.0 + t * 200.0) as i32).clamp(-100, 100);
            if v != st.brightness {
                st.brightness = v;
                st.dirty_pipeline = true;
            }
        }
        DragTarget::SliderContrast => {
            let v = ((-100.0 + t * 200.0) as i32).clamp(-100, 100);
            if v != st.contrast {
                st.contrast = v;
                st.dirty_pipeline = true;
            }
        }
        DragTarget::SliderGamma => {
            let v = ((40.0 + t * 200.0) as i32).clamp(40, 240);
            if v != st.gamma_x100 {
                st.gamma_x100 = v;
                st.dirty_pipeline = true;
            }
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let (fw, fh) = fb::dimensions();
    let (mx, my, buttons) = mouse::state_hd();
    let l_down = (buttons & 1) != 0;
    let wheel = mouse::take_scroll();

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    let prev_l = st.last_mouse_l;
    let l_pressed = l_down && !prev_l;
    let l_released = !l_down && prev_l;
    st.last_mouse_l = l_down;

    let body_top = TOP_H;
    let body_bot = fh.saturating_sub(BOT_H);
    let now_tick = crate::interrupts::ticks();
    let dbl_ticks = crate::interrupts::TIMER_HZ / 3;

    if st.drag == DragTarget::None && !st.zen_mode {
        st.left_split.update(mx, my, l_down, prev_l, 0, fw, body_top, body_bot, now_tick, dbl_ticks);
        if st.show_files {
            st.right_split.update(mx, my, l_down, prev_l, 0, fw, body_top, body_bot, now_tick, dbl_ticks);
        }
    }

    if l_released {
        st.drag = DragTarget::None;
    }

    if l_pressed && !st.left_split.dragging && !st.right_split.dragging {
        if st.btn_quit.hit(mx, my) {
            drop(guard);
            close_silent();
            return;
        } else if st.btn_export.hit(mx, my) {
            export_png(st);
        } else if st.btn_undo.hit(mx, my) {
            trigger_undo(st);
        } else if st.btn_reset.hit(mx, my) {
            trigger_reset(st);
        } else if st.btn_hud.hit(mx, my) {
            st.show_hud = !st.show_hud;
        } else if st.btn_zen.hit(mx, my) {
            st.zen_mode = !st.zen_mode;
        } else if st.btn_compare.hit(mx, my) {
            st.split_compare = !st.split_compare;
        } else if st.btn_files.hit(mx, my) {
            st.show_files = !st.show_files;
        } else if !st.zen_mode && st.btn_fx_split.hit(mx, my) {
            trigger_split(st);
        } else if !st.zen_mode && st.btn_fx_dither.hit(mx, my) {
            trigger_dither(st);
        } else if !st.zen_mode && st.btn_fx_strip.hit(mx, my) {
            trigger_strip(st);
        } else if !st.zen_mode && st.btn_fx_layer.hit(mx, my) {
            let mode = st.next_layer;
            st.next_layer = mode.next();
            trigger_layer(st, mode);
        } else {
            let mut hit = false;
            if !st.zen_mode {
                let targets = [
                    DragTarget::SliderScale,
                    DragTarget::SliderStrength,
                    DragTarget::SliderBrightness,
                    DragTarget::SliderContrast,
                    DragTarget::SliderGamma,
                ];
                for (i, &t) in targets.iter().enumerate() {
                    if st.slider_rects[i].hit(mx, my) {
                        st.drag = t;
                        apply_slider(st, t, mx);
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    for (i, &algo) in ALGOS.iter().enumerate() {
                        if st.algo_rects[i].hit(mx, my) {
                            st.algo = algo;
                            if let Some(EffectOp::Dither { algo: a, .. }) = st.stack.last_mut() {
                                *a = algo;
                                st.dirty_pipeline = true;
                            } else {
                                trigger_dither(st);
                            }
                            hit = true;
                            break;
                        }
                    }
                }
                if !hit {
                    for (i, &pal) in PALETTES.iter().enumerate() {
                        if st.pal_rects[i].hit(mx, my) {
                            st.palette = pal;
                            if let Some(EffectOp::Dither { palette: p, .. }) = st.stack.last_mut() {
                                *p = pal;
                                st.dirty_pipeline = true;
                            } else {
                                trigger_dither(st);
                            }
                            hit = true;
                            break;
                        }
                    }
                }
                if !hit && st.show_files && st.file_list_rect.hit(mx, my) {
                    let row_h = 20usize;
                    let idx = st.file_scroll + ((my as usize).saturating_sub(st.file_list_rect.y)) / row_h;
                    if idx < st.files.len() {
                        st.selected_file = Some(idx);
                        let fname = st.files[idx].clone();
                        load_image_into(st, &fname);
                        hit = true;
                    }
                }
            }
            if !hit && st.split_compare && st.canvas_rect.hit(mx, my) {
                st.drag = DragTarget::SplitBar;
                let r = st.canvas_rect;
                st.split_ratio = ((mx - r.x as i32) as f32 / r.w.max(1) as f32).clamp(0.05, 0.95);
            }
        }
    } else if l_down && st.drag != DragTarget::None {
        if st.drag == DragTarget::SplitBar {
            let r = st.canvas_rect;
            st.split_ratio = ((mx - r.x as i32) as f32 / r.w.max(1) as f32).clamp(0.05, 0.95);
        } else {
            apply_slider(st, st.drag, mx);
        }
    }

    if wheel != 0 && !st.zen_mode && st.show_files && st.file_list_rect.hit(mx, my) {
        if wheel > 0 {
            st.file_scroll = st.file_scroll.saturating_sub(3);
        } else {
            let max_s = st.files.len().saturating_sub(1);
            st.file_scroll = (st.file_scroll + 3).min(max_s);
        }
    }

    if st.dirty_pipeline {
        rebuild_pipeline(st);
    }

    fb::with_fb(|f| {
        draw_ui(f, st, mx, my, now_tick);
        ui::draw_cursor(f, mx, my);
    });
}

// ============================================================================
// Rendering (`arns_ui` + Live OSD Banner + Stack HUD)
// ============================================================================

fn draw_pill_btn(c: &mut Framebuffer, r: Button, label: &str, active: bool, accent: Rgb, hover: bool) {
    let bg = if active {
        accent
    } else if hover {
        (52, 60, 88)
    } else {
        (34, 39, 58)
    };
    let fg = if active { (18, 20, 28) } else { (218, 224, 244) };
    let border = if active { accent } else { (64, 72, 102) };
    c.fill_rect(r.x, r.y, r.w, r.h, bg.0, bg.1, bg.2);
    c.draw_rect_outline(r.x, r.y, r.w, r.h, border.0, border.1, border.2);
    let tx = r.x + r.w.saturating_sub(label.len() * 8) / 2;
    let ty = r.y + r.h.saturating_sub(8) / 2;
    c.draw_text(tx.max(r.x + 2), ty, label, fg.0, fg.1, fg.2);
}

fn draw_slider(
    c: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    label: &str,
    val_text: &str,
    norm: f32,
    accent: Rgb,
) -> Button {
    c.draw_text(x, y, label, 176, 186, 218);
    let vx = x + w.saturating_sub(val_text.len() * 8);
    c.draw_text(vx, y, val_text, accent.0, accent.1, accent.2);

    let ty = y + 11;
    let track = Button::new(x, ty, w, 12);
    c.fill_rect(x, ty + 3, w, 6, 24, 28, 42);
    c.draw_rect_outline(x, ty + 3, w, 6, 54, 62, 90);
    let fill_w = ((w.saturating_sub(2)) as f32 * norm.clamp(0.0, 1.0)) as usize;
    if fill_w > 0 {
        c.fill_rect(x + 1, ty + 4, fill_w, 4, accent.0, accent.1, accent.2);
    }
    let kx = (x + fill_w).clamp(x + 3, x + w.saturating_sub(4));
    c.fill_rect(kx.saturating_sub(3), ty, 7, 12, 235, 240, 255);
    c.draw_rect_outline(kx.saturating_sub(3), ty, 7, 12, accent.0, accent.1, accent.2);
    track
}

fn draw_ui(f: &mut Framebuffer, st: &mut DitherState, mx: i32, my: i32, now_tick: u64) {
    let fw = f.width();
    let fh = f.height();

    f.fill_rect(0, 0, fw, fh, 16, 18, 28);

    // ---- Top Header Bar ----
    f.fill_rect(0, 0, fw, TOP_H, 24, 27, 42);
    f.fill_rect(0, TOP_H - 1, fw, 1, 52, 60, 88);

    f.fill_rect(10, 7, 10, 20, 155, 188, 15);
    f.draw_text(26, 9, "ArnsDither", 155, 188, 15);
    let stk_badge = format!("STACK:{}", st.stack.len());
    f.draw_text(114, 9, &stk_badge, 125, 207, 255);

    let mut bx = fw.saturating_sub(8);
    let bh = 22usize;
    let by = 6usize;

    bx = bx.saturating_sub(44);
    st.btn_quit = Button::new(bx, by, 44, bh);
    draw_pill_btn(f, st.btn_quit, "Quit", false, (247, 118, 142), st.btn_quit.hit(mx, my));

    bx = bx.saturating_sub(92);
    st.btn_export = Button::new(bx, by, 86, bh);
    draw_pill_btn(f, st.btn_export, "Save PNG", true, (158, 206, 106), st.btn_export.hit(mx, my));

    bx = bx.saturating_sub(56);
    st.btn_reset = Button::new(bx, by, 50, bh);
    draw_pill_btn(f, st.btn_reset, "Reset", false, (247, 118, 142), st.btn_reset.hit(mx, my));

    bx = bx.saturating_sub(56);
    st.btn_undo = Button::new(bx, by, 50, bh);
    draw_pill_btn(f, st.btn_undo, "Undo", !st.stack.is_empty(), (224, 175, 104), st.btn_undo.hit(mx, my));

    bx = bx.saturating_sub(48);
    st.btn_hud = Button::new(bx, by, 42, bh);
    draw_pill_btn(f, st.btn_hud, "HUD", st.show_hud, (125, 207, 255), st.btn_hud.hit(mx, my));

    bx = bx.saturating_sub(48);
    st.btn_zen = Button::new(bx, by, 42, bh);
    draw_pill_btn(f, st.btn_zen, "Zen", st.zen_mode, (187, 154, 247), st.btn_zen.hit(mx, my));

    bx = bx.saturating_sub(58);
    st.btn_compare = Button::new(bx, by, 52, bh);
    draw_pill_btn(f, st.btn_compare, "Comp", st.split_compare, (187, 154, 247), st.btn_compare.hit(mx, my));

    bx = bx.saturating_sub(56);
    st.btn_files = Button::new(bx, by, 50, bh);
    draw_pill_btn(f, st.btn_files, "Files", st.show_files && !st.zen_mode, (125, 207, 255), st.btn_files.hit(mx, my));

    let src_x = 192usize;
    if bx > src_x + 32 {
        let max_c = ((bx - src_x - 12) / 8).max(4);
        f.draw_text(src_x, 13, ui::trunc_str(&st.source_name, max_c), 169, 177, 214);
    }

    // ---- Layout Regions ----
    let body_y = TOP_H;
    let body_bot = fh.saturating_sub(BOT_H);
    let body_h = body_bot.saturating_sub(body_y);

    let (stage_x, stage_w, right_x, right_w) = if st.zen_mode {
        (0usize, fw, fw, 0usize)
    } else {
        let left_w = st.left_split.pos(0, fw).clamp(200, (fw / 2).max(220));
        let rx = if st.show_files {
            st.right_split.pos(0, fw).clamp(left_w + 180, fw.saturating_sub(140))
        } else {
            fw
        };
        let rw = fw.saturating_sub(rx);
        let sx = left_w + 5;
        let sw = rx.saturating_sub(sx + if st.show_files { 5 } else { 0 }).max(80);

        // ---- Left Control Panel ----
        f.fill_rect(0, body_y, left_w, body_h, 22, 25, 38);
        let px = 10usize;
        let pw = left_w.saturating_sub(20);
        let mut cy = body_y + 8;

        // Quick Stack Trigger Buttons (mirrors S / D / C / L keybinds!)
        f.draw_text(px, cy, "ADD TO STACK (KEYS)", 247, 118, 142);
        cy += 12;
        let q_w = pw.saturating_sub(4) / 2;
        st.btn_fx_split = Button::new(px, cy, q_w, 20);
        st.btn_fx_dither = Button::new(px + q_w + 4, cy, q_w, 20);
        draw_pill_btn(f, st.btn_fx_split, "[S] Split", false, (125, 207, 255), st.btn_fx_split.hit(mx, my));
        draw_pill_btn(f, st.btn_fx_dither, "[D] Dither", false, (155, 188, 15), st.btn_fx_dither.hit(mx, my));
        cy += 23;
        st.btn_fx_strip = Button::new(px, cy, q_w, 20);
        st.btn_fx_layer = Button::new(px + q_w + 4, cy, q_w, 20);
        draw_pill_btn(f, st.btn_fx_strip, "[C] Strip", false, (224, 175, 104), st.btn_fx_strip.hit(mx, my));
        draw_pill_btn(f, st.btn_fx_layer, "[L] Layer", false, (247, 118, 142), st.btn_fx_layer.hit(mx, my));
        cy += 26;

        // Algorithm grid
        f.draw_text(px, cy, "DITHER ALGO", 125, 207, 255);
        cy += 12;
        for (i, &algo) in ALGOS.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let r = Button::new(px + col * (q_w + 4), cy + row * 19, q_w, 17);
            st.algo_rects[i] = r;
            let sel = st.algo == algo;
            let hov = r.hit(mx, my);
            let bg = if sel { (122, 162, 247) } else if hov { (46, 52, 76) } else { (31, 35, 52) };
            let fg = if sel { (16, 18, 28) } else { (200, 208, 232) };
            f.fill_rect(r.x, r.y, r.w, r.h, bg.0, bg.1, bg.2);
            let max_c = (r.w.saturating_sub(6) / 8).max(1);
            f.draw_text(r.x + 4, r.y + 5, ui::trunc_str(algo.name(), max_c), fg.0, fg.1, fg.2);
        }
        cy += 5 * 19 + 6;

        // Palette grid
        f.draw_text(px, cy, "PALETTE", 158, 206, 106);
        cy += 12;
        for (i, &pal) in PALETTES.iter().enumerate() {
            let col = i % 2;
            let row = i / 2;
            let r = Button::new(px + col * (q_w + 4), cy + row * 22, q_w, 20);
            st.pal_rects[i] = r;
            let sel = st.palette == pal;
            let hov = r.hit(mx, my);
            let bg = if sel { (44, 54, 82) } else if hov { (38, 44, 66) } else { (28, 32, 48) };
            let bc = if sel { (158, 206, 106) } else { (46, 52, 74) };
            let fg = if sel { (235, 245, 255) } else { (186, 194, 220) };
            f.fill_rect(r.x, r.y, r.w, r.h, bg.0, bg.1, bg.2);
            f.draw_rect_outline(r.x, r.y, r.w, r.h, bc.0, bc.1, bc.2);
            let max_c = (r.w.saturating_sub(6) / 8).max(1);
            f.draw_text(r.x + 4, r.y + 2, ui::trunc_str(pal.name(), max_c), fg.0, fg.1, fg.2);
            let cols = pal.colors();
            let sw_n = cols.len().min(8);
            let sw_w = (r.w.saturating_sub(6) / sw_n).max(2);
            for k in 0..sw_n {
                let (cr, cg, cb) = cols[k * cols.len() / sw_n];
                f.fill_rect(r.x + 3 + k * sw_w, r.y + 13, sw_w, 4, cr, cg, cb);
            }
        }
        cy += 6 * 22 + 6;

        // Sliders
        if cy + 125 < body_bot {
            let s_scale = format!("{}x", st.pixel_scale);
            st.slider_rects[0] = draw_slider(f, px, cy, pw, "Pixel Scale", &s_scale, (st.pixel_scale - 1) as f32 / 7.0, (155, 188, 15));
            cy += 25;
            let s_str = format!("{}%", st.strength);
            st.slider_rects[1] = draw_slider(f, px, cy, pw, "Dither Amt", &s_str, st.strength as f32 / 200.0, (125, 207, 255));
            cy += 25;
            let s_br = format!("{:+}", st.brightness);
            st.slider_rects[2] = draw_slider(f, px, cy, pw, "Brightness", &s_br, (st.brightness + 100) as f32 / 200.0, (224, 175, 104));
            cy += 25;
            let s_ct = format!("{:+}", st.contrast);
            st.slider_rects[3] = draw_slider(f, px, cy, pw, "Contrast", &s_ct, (st.contrast + 100) as f32 / 200.0, (187, 154, 247));
            cy += 25;
            let s_gm = format!("{}.{:02}", st.gamma_x100 / 100, st.gamma_x100 % 100);
            st.slider_rects[4] = draw_slider(f, px, cy, pw, "Gamma", &s_gm, (st.gamma_x100 - 40) as f32 / 200.0, (247, 118, 142));
        }

        st.left_split.draw(f, 0, fw, body_y, body_bot);
        (sx, sw, rx, rw)
    };

    // ---- Center Stage (Rendered Pipeline Buffer) ----
    f.fill_rect(stage_x, body_y, stage_w, body_h, 12, 14, 22);
    let pad = if st.zen_mode { 8usize } else { 14usize };
    let avail_w = stage_w.saturating_sub(pad * 2).max(16);
    let avail_h = body_h.saturating_sub(pad * 2).max(16);

    let (disp_w, disp_h) = if st.work_w > 0 && st.work_h > 0 {
        let rw = avail_w as f32 / st.work_w as f32;
        let rh = avail_h as f32 / st.work_h as f32;
        let s = if rw < rh { rw } else { rh };
        (
            ((st.work_w as f32 * s) as usize).max(1).min(avail_w),
            ((st.work_h as f32 * s) as usize).max(1).min(avail_h),
        )
    } else {
        (1, 1)
    };

    let ix = stage_x + stage_w.saturating_sub(disp_w) / 2;
    let iy = body_y + body_h.saturating_sub(disp_h) / 2;
    st.canvas_rect = Button::new(ix, iy, disp_w, disp_h);
    f.draw_rect_outline(ix.saturating_sub(2), iy.saturating_sub(2), disp_w + 4, disp_h + 4, 58, 66, 98);

    let split_x_rel = if st.split_compare {
        ((disp_w as f32 * st.split_ratio) as usize).clamp(1, disp_w.saturating_sub(1).max(1))
    } else {
        0
    };

    let stride = f.stride();
    let ww = st.work_w;
    let wh = st.work_h;
    if ww > 0 && wh > 0 && st.render_rgb.len() >= ww * wh * 3 {
        if f.is_u32_fb() {
            let mut row_buf = vec![0u32; disp_w];
            for dy in 0..disp_h {
                let py = iy + dy;
                if py >= fh {
                    break;
                }
                let sy = (dy * wh / disp_h).min(wh - 1);
                let row_off = sy * ww;
                for dx in 0..disp_w {
                    let sx = (dx * ww / disp_w).min(ww - 1);
                    let i = (row_off + sx) * 3;
                    let src = if st.split_compare && dx < split_x_rel {
                        &st.work_rgb
                    } else {
                        &st.render_rgb
                    };
                    row_buf[dx] = f.pack_rgb(src[i], src[i + 1], src[i + 2]);
                }
                if let Some(bb) = f.backbuffer_u32_mut() {
                    let dst_off = py * stride + ix;
                    let copy_w = disp_w.min(fw.saturating_sub(ix));
                    if dst_off + copy_w <= bb.len() {
                        bb[dst_off..dst_off + copy_w].copy_from_slice(&row_buf[..copy_w]);
                    }
                }
            }
        } else {
            for dy in 0..disp_h {
                let sy = (dy * wh / disp_h).min(wh - 1);
                let row_off = sy * ww;
                for dx in 0..disp_w {
                    let sx = (dx * ww / disp_w).min(ww - 1);
                    let i = (row_off + sx) * 3;
                    let src = if st.split_compare && dx < split_x_rel {
                        &st.work_rgb
                    } else {
                        &st.render_rgb
                    };
                    f.put_pixel(ix + dx, iy + dy, src[i], src[i + 1], src[i + 2]);
                }
            }
        }
    }

    // Before/After split comparator handle
    if st.split_compare {
        let sx = ix + split_x_rel;
        f.fill_rect(sx.saturating_sub(1), iy, 2, disp_h, 125, 207, 255);
        let mid_y = iy + disp_h / 2;
        f.fill_rect(sx.saturating_sub(14), mid_y.saturating_sub(10), 28, 20, 26, 30, 48);
        f.draw_rect_outline(sx.saturating_sub(14), mid_y.saturating_sub(10), 28, 20, 125, 207, 255);
        f.draw_text(sx.saturating_sub(10), mid_y.saturating_sub(4), "<->", 125, 207, 255);
    }

    // ---- On-Canvas Effect Stack HUD (`H` to toggle) ----
    if st.show_hud {
        let max_show = 10usize;
        let total = st.stack.len();
        let shown = total.min(max_show);
        let hud_w = 178usize;
        let hud_h = 24 + shown * 15 + if total == 0 { 16 } else { 0 };
        let hx = stage_x + 12;
        let hy = body_y + 12;
        if hx + hud_w < stage_x + stage_w && hy + hud_h < body_bot {
            f.fill_rect(hx, hy, hud_w, hud_h, 16, 19, 30);
            f.draw_rect_outline(hx, hy, hud_w, hud_h, 64, 74, 108);
            let hdr = format!("EFFECT STACK ({})", total);
            f.draw_text(hx + 8, hy + 6, &hdr, 125, 207, 255);
            f.fill_rect(hx + 6, hy + 18, hud_w - 12, 1, 44, 52, 80);

            if total == 0 {
                f.draw_text(hx + 8, hy + 24, "(Original Image)", 128, 138, 168);
            } else {
                let start_i = total.saturating_sub(max_show);
                for (row, i) in (start_i..total).enumerate() {
                    let op = st.stack[i];
                    let col = op.badge_color();
                    let line = format!("#{} {}", i + 1, op.label());
                    let ry = hy + 22 + row * 15;
                    f.fill_rect(hx + 6, ry + 1, 3, 10, col.0, col.1, col.2);
                    f.draw_text(hx + 13, ry + 2, ui::trunc_str(&line, 19), 220, 226, 245);
                }
            }
        }
    }

    // ---- Live Flashing OSD Banner (triggers on every keybind) ----
    if now_tick < st.osd_until_tick && !st.osd_text.is_empty() {
        let txt = &st.osd_text;
        let ow = (txt.len() * 8 + 32).min(stage_w.saturating_sub(24));
        let oh = 30usize;
        let ox = stage_x + stage_w.saturating_sub(ow) / 2;
        let oy = body_bot.saturating_sub(oh + 18);
        let c = st.osd_color;
        f.fill_rect(ox, oy, ow, oh, 14, 16, 26);
        f.draw_rect_outline(ox, oy, ow, oh, c.0, c.1, c.2);
        f.fill_rect(ox + 2, oy + 2, 4, oh - 4, c.0, c.1, c.2);
        let max_c = ow.saturating_sub(16) / 8;
        let clipped = ui::trunc_str(txt, max_c);
        let tx = ox + ow.saturating_sub(clipped.len() * 8) / 2;
        f.draw_text(tx, oy + 11, clipped, c.0, c.1, c.2);
    }

    // ---- Right Files Sidebar ----
    if !st.zen_mode && st.show_files && right_w > 20 {
        st.right_split.draw(f, 0, fw, body_y, body_bot);

        f.fill_rect(right_x, body_y, right_w, body_h, 22, 25, 38);
        f.draw_text(right_x + 10, body_y + 8, "IMAGES (ArnsFS)", 125, 207, 255);
        f.fill_rect(right_x + 8, body_y + 22, right_w.saturating_sub(16), 1, 48, 55, 82);

        let list_y = body_y + 28;
        let list_h = body_h.saturating_sub(36).max(20);
        st.file_list_rect = Button::new(right_x + 6, list_y, right_w.saturating_sub(12), list_h);

        let row_h = 20usize;
        let visible = list_h / row_h;
        let max_c = (right_w.saturating_sub(24) / 8).max(4);

        for row in 0..visible {
            let idx = st.file_scroll + row;
            if idx >= st.files.len() {
                break;
            }
            let ry = list_y + row * row_h;
            let r = Button::new(right_x + 6, ry, right_w.saturating_sub(12), row_h - 2);
            let sel = st.selected_file == Some(idx);
            let hov = r.hit(mx, my);
            if sel {
                f.fill_rect(r.x, r.y, r.w, r.h, 46, 56, 86);
                f.draw_rect_outline(r.x, r.y, r.w, r.h, 125, 207, 255);
            } else if hov {
                f.fill_rect(r.x, r.y, r.w, r.h, 34, 40, 62);
            }
            let name = &st.files[idx];
            let fg = if name.starts_with("[Demo]") {
                (224, 175, 104)
            } else if sel {
                (240, 245, 255)
            } else {
                (186, 194, 222)
            };
            f.draw_text(r.x + 5, r.y + 5, ui::trunc_str(name, max_c), fg.0, fg.1, fg.2);
        }
    } else {
        st.file_list_rect = Button::new(0, 0, 0, 0);
    }

    // ---- Bottom Keybind Legend Bar ----
    let by = fh.saturating_sub(BOT_H);
    f.fill_rect(0, by, fw, BOT_H, 24, 27, 42);
    f.fill_rect(0, by, fw, 1, 52, 60, 88);

    let keys_help = "S:Split  D:Dither  C:Strip  L/1-6:Layer  Z:Undo  R:Reset  H:HUD  Tab:Zen  Ctrl+S:PNG";
    let max_k = fw.saturating_sub(20) / 8;
    f.draw_text(10, by + 8, ui::trunc_str(keys_help, max_k), 122, 162, 247);
}
