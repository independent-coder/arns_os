//! Reusable 2-pass **À-Trous Edge-Preserving Bilateral Denoiser** (`#![no_std]`).
//!
//! Designed to be invoked in parallel across SMP scanline bands (`y0..y1`) on linear HDR
//! RGB buffers (3×`f32` per pixel) with optional albedo/depth/color edge-stopping.

/// Run one 5×5 À-Trous bilateral filter pass with dilation `step` (e.g. `1` then `2`)
/// over scanlines `y0..y1` of a `w × h` linear HDR RGB buffer (`src` -> `dst`).
///
/// - `sigma_c`: color edge-stopping threshold (smaller = sharper edges, larger = smoother).
#[allow(clippy::too_many_arguments)]
pub fn atrous_pass_band(
    src: &[f32],
    dst: &mut [f32],
    w: usize,
    h: usize,
    y0: usize,
    y1: usize,
    step: isize,
    sigma_c: f32,
) {
    // Classic 5-tap B3-spline À-Trous kernel weights: [1/16, 1/4, 3/8, 1/4, 1/16]
    const K: [f32; 5] = [0.0625, 0.25, 0.375, 0.25, 0.0625];
    let inv_sig2 = 1.0 / (sigma_c * sigma_c).max(1e-6);
    let wi = w as isize;
    let hi = h as isize;

    for y in y0..y1.min(h) {
        let yi = y as isize;
        for x in 0..w {
            let xi = x as isize;
            let ci = (y * w + x) * 3;
            let cr = src[ci];
            let cg = src[ci + 1];
            let cb = src[ci + 2];

            let mut sr = 0.0f32;
            let mut sg = 0.0f32;
            let mut sb = 0.0f32;
            let mut wsum = 0.0f32;

            for ky in 0..5usize {
                let ny = (yi + (ky as isize - 2) * step).clamp(0, hi - 1) as usize;
                let wy = K[ky];
                let row = ny * w;
                for kx in 0..5usize {
                    let nx = (xi + (kx as isize - 2) * step).clamp(0, wi - 1) as usize;
                    let ni = (row + nx) * 3;
                    let nr = src[ni];
                    let ng = src[ni + 1];
                    let nb = src[ni + 2];
                    let dr = nr - cr;
                    let dg = ng - cg;
                    let db = nb - cb;
                    let d2 = dr * dr + dg * dg + db * db;
                    // Fast rational bilateral weight (avoids expensive `expf` in inner loop!)
                    let cw = 1.0 / (1.0 + d2 * inv_sig2);
                    let wt = wy * K[kx] * cw;
                    sr += nr * wt;
                    sg += ng * wt;
                    sb += nb * wt;
                    wsum += wt;
                }
            }
            let inv = if wsum > 1e-6 { 1.0 / wsum } else { 1.0 };
            dst[ci] = sr * inv;
            dst[ci + 1] = sg * inv;
            dst[ci + 2] = sb * inv;
        }
    }
}
