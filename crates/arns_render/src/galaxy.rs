//! **ArnsGalaxy** — Pure-Math `#![no_std]` 3D Volumetric Galaxy & Nebula Raymarching Engine.
//!
//! Renders high-detail barred spiral galaxies (Milky Way, Andromeda M31, Hubble Carina Nebula,
//! Quasar AGN) using domain-warped ridged 3D FBM filaments, Beer-Lambert dark dust lanes,
//! embedded spiral star clusters, H-II star-forming knots, and ACES filmic tone-mapping.

use crate::math::{Vec3, aces_tonemap, sqrt_f32, srgb_u8};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GalaxyPreset {
    MilkyWay = 0,
    Andromeda = 1,
    HubbleNebula = 2,
    QuasarJets = 3,
}

impl GalaxyPreset {
    pub fn from_index(i: u8) -> Self {
        match i % 4 {
            0 => Self::MilkyWay,
            1 => Self::Andromeda,
            2 => Self::HubbleNebula,
            _ => Self::QuasarJets,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::MilkyWay => "Milky Way (Barred Spiral)",
            Self::Andromeda => "Andromeda M31 (Grand)",
            Self::HubbleNebula => "Carina Pillars (Nebula)",
            Self::QuasarJets => "Quasar AGN (Polar Jets)",
        }
    }
}

#[derive(Clone, Copy)]
pub struct GalaxyParams {
    pub preset: GalaxyPreset,
    pub cam_pos: Vec3,
    pub cam_fwd: Vec3,
    pub cam_right: Vec3,
    pub cam_up: Vec3,
    pub fov_tan: f32,
    pub time: f32,
    pub exposure: f32,
}

#[inline(always)]
fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

#[inline(always)]
fn hash3(ix: i32, iy: i32, iz: i32) -> f32 {
    let h = hash_u32(
        (ix as u32).wrapping_mul(374_761_393)
            ^ (iy as u32).wrapping_mul(668_265_263)
            ^ (iz as u32).wrapping_mul(2_147_483_647),
    );
    (h & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0)
}

#[inline(always)]
fn value_noise3(x: f32, y: f32, z: f32) -> f32 {
    let ix = libm::floorf(x) as i32;
    let iy = libm::floorf(y) as i32;
    let iz = libm::floorf(z) as i32;
    let fx = x - ix as f32;
    let fy = y - iy as f32;
    let fz = z - iz as f32;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let uz = fz * fz * (3.0 - 2.0 * fz);

    let n000 = hash3(ix, iy, iz);
    let n100 = hash3(ix + 1, iy, iz);
    let n010 = hash3(ix, iy + 1, iz);
    let n110 = hash3(ix + 1, iy + 1, iz);
    let n001 = hash3(ix, iy, iz + 1);
    let n101 = hash3(ix + 1, iy, iz + 1);
    let n011 = hash3(ix, iy + 1, iz + 1);
    let n111 = hash3(ix + 1, iy + 1, iz + 1);

    let nx00 = n000 + (n100 - n000) * ux;
    let nx10 = n010 + (n110 - n010) * ux;
    let nx01 = n001 + (n101 - n001) * ux;
    let nx11 = n011 + (n111 - n011) * ux;

    let nxy0 = nx00 + (nx10 - nx00) * uy;
    let nxy1 = nx01 + (nx11 - nx01) * uy;
    nxy0 + (nxy1 - nxy0) * uz
}

/// 4-octave high-frequency 3D FBM for wispy galactic gas & star clouds.
#[inline(always)]
fn fbm4(x: f32, y: f32, z: f32) -> f32 {
    let n1 = value_noise3(x, y, z);
    let n2 = value_noise3(x * 2.07 + 13.1, y * 2.03 - 7.4, z * 2.05 + 5.7);
    let n3 = value_noise3(x * 4.19 - 3.9, y * 4.13 + 11.2, z * 4.11 - 9.3);
    let n4 = value_noise3(x * 8.31 + 19.7, y * 8.27 - 15.1, z * 8.39 + 2.3);
    n1 * 0.48 + n2 * 0.27 + n3 * 0.16 + n4 * 0.09
}

/// Ridged 3D filament noise (`1 - |2n - 1|`) for razor-sharp cosmic dust veins & nebular wisps.
#[inline(always)]
fn ridged3(x: f32, y: f32, z: f32) -> f32 {
    let mut a1 = 2.0 * value_noise3(x, y, z) - 1.0;
    if a1 < 0.0 { a1 = -a1; }
    let r1 = (1.0 - a1) * (1.0 - a1);

    let mut a2 = 2.0 * value_noise3(x * 2.18 + 7.3, y * 2.13 - 4.1, z * 2.21 + 9.2) - 1.0;
    if a2 < 0.0 { a2 = -a2; }
    let r2 = (1.0 - a2) * (1.0 - a2);

    let mut a3 = 2.0 * value_noise3(x * 4.41 - 11.2, y * 4.37 + 5.8, z * 4.43 - 6.7) - 1.0;
    if a3 < 0.0 { a3 = -a3; }
    let r3 = (1.0 - a3) * (1.0 - a3);

    r1 * 0.52 + r2 * 0.31 + r3 * 0.17
}

#[inline(always)]
fn star_tint(t: f32) -> (f32, f32, f32) {
    if t < 0.30 {
        (0.62, 0.80, 1.35) // O/B blue giant
    } else if t < 0.64 {
        (1.00, 0.98, 0.96) // A/F white
    } else if t < 0.86 {
        (1.18, 0.90, 0.56) // G/K golden sun
    } else {
        (1.28, 0.56, 0.34) // M red-orange giant
    }
}

/// Crisp multi-layer deep-space starfield (pinpoint stars, no blobby circles).
#[inline(always)]
fn sample_deep_stars(dir: Vec3) -> (f32, f32, f32) {
    let mut r = 0.0025f32;
    let mut g = 0.0035f32;
    let mut b = 0.0085f32;

    // Layer 1: pinpoint distant stars
    let s1 = 220.0f32;
    let gx1 = libm::floorf(dir.x * s1) as i32;
    let gy1 = libm::floorf(dir.y * s1) as i32;
    let gz1 = libm::floorf(dir.z * s1) as i32;
    let h1 = hash3(gx1, gy1, gz1);
    if h1 > 0.964 {
        let fx = dir.x * s1 - gx1 as f32 - 0.5;
        let fy = dir.y * s1 - gy1 as f32 - 0.5;
        let fz = dir.z * s1 - gz1 as f32 - 0.5;
        let d2 = fx * fx + fy * fy + fz * fz;
        let lum = ((h1 - 0.964) * 42.0) * libm::expf(-d2 * 110.0);
        let temp = hash3(gx1 + 19, gy1 - 31, gz1 + 47);
        let (cr, cg, cb) = star_tint(temp);
        r += cr * lum;
        g += cg * lum;
        b += cb * lum;
    }

    // Layer 2: sharp hero stars with subtle glow
    let s2 = 74.0f32;
    let gx2 = libm::floorf(dir.x * s2) as i32;
    let gy2 = libm::floorf(dir.y * s2) as i32;
    let gz2 = libm::floorf(dir.z * s2) as i32;
    let h2 = hash3(gx2 + 101, gy2 - 73, gz2 + 29);
    if h2 > 0.980 {
        let fx = dir.x * s2 - gx2 as f32 - 0.5;
        let fy = dir.y * s2 - gy2 as f32 - 0.5;
        let fz = dir.z * s2 - gz2 as f32 - 0.5;
        let d2 = fx * fx + fy * fy + fz * fz;
        let core = libm::expf(-d2 * 190.0);
        let halo = libm::expf(-d2 * 28.0) * 0.16;
        let lum = ((h2 - 0.980) * 110.0) * (core + halo);
        let temp = hash3(gx2 - 11, gy2 + 23, gz2 - 59);
        let (cr, cg, cb) = star_tint(temp);
        r += cr * lum;
        g += cg * lum;
        b += cb * lum;
    }

    (r, g, b)
}

#[inline(always)]
fn intersect_sphere(ro: Vec3, rd: Vec3, rad: f32) -> Option<(f32, f32)> {
    let b = ro.dot(rd);
    let c = ro.dot(ro) - rad * rad;
    let disc = b * b - c;
    if disc <= 0.0 {
        return None;
    }
    let sd = sqrt_f32(disc);
    let t0 = (-b - sd).max(0.05);
    let t1 = -b + sd;
    if t1 <= t0 {
        return None;
    }
    Some((t0, t1))
}

/// Evaluate volumetric `(emit_r, emit_g, emit_b, dust_sigma)` at 3D point `p`.
#[inline(always)]
fn sample_volume(p: Vec3, preset: GalaxyPreset, time: f32) -> (f32, f32, f32, f32) {
    let r2 = p.x * p.x + p.z * p.z;
    let r = sqrt_f32(r2 + 1e-6);
    let r3 = sqrt_f32(r2 + p.y * p.y + 1e-6);

    match preset {
        GalaxyPreset::HubbleNebula => {
            // Hubble Carina Cosmic Pillars: dark opaque dust silhouettes + glowing ionized golden rims
            // Smooth radial fade guarantees ZERO spherical boundary even when zoomed out!
            let rf = (1.0 - (r3 / 10.2) * (r3 / 10.2)).max(0.0);
            let fade = rf * rf;
            if fade < 0.005 {
                return (0.0, 0.0, 0.0, 0.0);
            }

            let n_low = fbm4(p.x * 0.48 + 1.3, p.y * 0.40 - 0.7, p.z * 0.48 + 2.9);
            let n_hi = ridged3(p.x * 1.35 + n_low, p.y * 1.25 - n_low, p.z * 1.35 + 3.4);

            // Organic S-curve tall central pillar + 2 flanking pillars (all fade out smoothly before r=10)
            let spine_x = libm::sinf(p.y * 0.62 + 0.4) * 0.55 + (n_low - 0.5) * 0.95;
            let spine_z = libm::cosf(p.y * 0.48 - 0.3) * 0.40 + (n_hi - 0.5) * 0.55;
            let dx = p.x - spine_x;
            let dz = p.z - spine_z;
            let r_axis = sqrt_f32(dx * dx + dz * dz + 1e-6);

            let base_w = libm::expf(-(p.y + 3.2).max(0.0) * 0.55) * 1.45;
            let mid_w = libm::expf(-(p.y + 0.3) * (p.y + 0.3) * 0.85) * 0.45;
            let rad = (0.55 + base_w + mid_w) * (0.65 + 0.65 * n_low) + (n_hi - 0.5) * 0.35;

            let sd_side = r_axis - rad;
            let sd_top = p.y - (3.4 + (n_low - 0.5) * 0.75);
            let sd_bot = -(p.y + 4.4);
            let sd = sd_side.max(sd_top).max(sd_bot);

            let mut er = 0.0f32;
            let mut eg = 0.0f32;
            let mut eb = 0.0f32;
            let mut dust = 0.0f32;

            if sd < 0.0 {
                // Truly DARK opaque molecular dust silhouette inside the pillar!
                dust = (4.5 + (-sd).min(1.5) * 7.5) * fade;
            } else if sd < 0.55 {
                // Crisp photo-ionized golden-amber rim hugging ONLY the outside surface of the pillar!
                let rim = libm::expf(-sd * sd * 24.0) * (0.45 + 0.95 * n_hi) * fade;
                let tip = libm::expf(-(p.y - 3.1) * (p.y - 3.1) * 1.8);
                er += rim * (2.2 + tip * 1.6);
                eg += rim * (1.55 - tip * 0.55);
                eb += rim * (0.55 + tip * 0.55);
            }

            // Subtle wispy ionized blue/gold clouds around the pillar (fades cleanly to zero!)
            if sd > 0.05 {
                let wisp = (n_hi - 0.36).max(0.0) * (n_low - 0.28).max(0.0) * fade * 2.2;
                let blue_zone = (p.x * 0.14 + p.y * 0.18 + 0.5).clamp(0.0, 1.0);
                er += wisp * (0.85 * (1.0 - blue_zone) + 0.12 * blue_zone);
                eg += wisp * (0.62 * (1.0 - blue_zone) + 0.36 * blue_zone);
                eb += wisp * (0.18 * (1.0 - blue_zone) + 1.05 * blue_zone);
            }

            (er, eg, eb, dust)
        }
        _ => {
            // Realistic Barred Spiral Galaxy (Milky Way / Andromeda / Quasar AGN)
            let (arms, twist, disk_h) = match preset {
                GalaxyPreset::Andromeda => (2.0f32, 3.35f32, 0.28f32),
                GalaxyPreset::QuasarJets => (2.0f32, 2.85f32, 0.30f32),
                _ => (2.0f32, 2.95f32, 0.32f32),
            };

            // Rotate coordinates gently with galactic spin
            let spin = time * 0.06;
            let cs = libm::cosf(spin);
            let sn = libm::sinf(spin);
            let rx = p.x * cs - p.z * sn;
            let rz = p.x * sn + p.z * cs;

            let mut er = 0.0f32;
            let mut eg = 0.0f32;
            let mut eb = 0.0f32;
            let mut dust = 0.0f32;

            // 1. Realistic Elliptical Galactic Bar + Compact Warm Core (not a giant white blob!)
            let bar_x = rx * 0.68;
            let bar_z = rz * 1.55;
            let bar_y = p.y * 2.4;
            let bar_r2 = bar_x * bar_x + bar_z * bar_z + bar_y * bar_y;
            let core_pin = libm::expf(-r3 * 2.6) * 2.8;
            let bar_glow = libm::expf(-bar_r2 * 0.55) * 1.15;
            let bulge = core_pin + bar_glow;
            er += bulge * 1.55;
            eg += bulge * 1.12;
            eb += bulge * 0.68;

            // 2. Relativistic Polar Jets (Quasar AGN preset)
            if preset == GalaxyPreset::QuasarJets {
                let ay = if p.y < 0.0 { -p.y } else { p.y };
                let jet_w = 0.11 + ay * 0.085;
                let jet_r = libm::expf(-r2 / (jet_w * jet_w));
                let jet_len = libm::expf(-ay * 0.22) * (1.0 - libm::expf(-ay * 3.5));
                let jn = 0.55 + 0.45 * ridged3(rx * 2.8, ay * 1.6 - time * 2.0, rz * 2.8);
                let jet = jet_r * jet_len * jn * 5.2;
                er += jet * 0.50;
                eg += jet * 0.78;
                eb += jet * 2.10;
            }

            // 3. Thin Razor-Detailed Spiral Disk (smooth exponential fade -> ZERO hard circle edge!)
            let thick = disk_h * (0.35 + 0.65 * libm::expf(-r * 0.35));
            let vert = libm::expf(-(p.y * p.y) / (thick * thick));
            if vert > 0.015 {
                // Smooth radial decay that naturally reaches ~0 well inside bound_r = 12.0
                let radial = libm::expf(-r * 0.36) * (1.0 - libm::expf(-r * r * 1.4));
                if radial > 0.008 {
                    let theta = libm::atan2f(rz, rx);
                    let log_r = libm::logf(r + 0.28);

                    // Domain warp the spiral phase with 3D turbulence so arms twist organically!
                    let warp = fbm4(rx * 0.95, p.y * 2.2, rz * 0.95) - 0.5;
                    let phase = arms * (theta - twist * log_r) + warp * 1.35;

                    // Sharp primary arms + secondary Perseus/Scutum spurs
                    let w1 = 0.5 + 0.5 * libm::cosf(phase);
                    let arm1 = w1 * w1 * w1; // crisp, narrow spiral arms!
                    let w2 = 0.5 + 0.5 * libm::cosf(phase * 2.0 + 1.15);
                    let arm2 = w2 * w2 * w2 * w2;
                    let spiral = 0.07 + 1.05 * arm1 + 0.48 * arm2;

                    // High-frequency filamentary gas + ridged dust veins
                    let filaments = ridged3(rx * 1.85 + warp, p.y * 3.8, rz * 1.85 - warp);
                    let fine_cloud = fbm4(rx * 2.6, p.y * 4.5, rz * 2.6);

                    let gas = vert * radial * spiral * (0.20 + 1.55 * filaments * fine_cloud);

                    // Physically inspired color gradient: warm golden inner -> icy blue-white mid -> deep sapphire outer
                    let outer = (r * 0.16).min(1.0);
                    let (ar, ag, ab) = match preset {
                        GalaxyPreset::Andromeda => (
                            1.25 * (1.0 - outer) + 0.45 * outer,
                            0.98 * (1.0 - outer) + 0.76 * outer,
                            0.65 * (1.0 - outer) + 1.32 * outer,
                        ),
                        _ => (
                            1.32 * (1.0 - outer) + 0.38 * outer,
                            0.96 * (1.0 - outer) + 0.74 * outer,
                            0.60 * (1.0 - outer) + 1.45 * outer,
                        ),
                    };
                    er += gas * ar * 1.65;
                    eg += gas * ag * 1.65;
                    eb += gas * ab * 1.65;

                    // Crisp tiny embedded star clusters sparkling right inside the spiral arms!
                    let sx = libm::floorf(rx * 7.5) as i32;
                    let sy = libm::floorf(p.y * 12.0) as i32;
                    let sz = libm::floorf(rz * 7.5) as i32;
                    let sh = hash3(sx, sy, sz);
                    if sh > 0.915 {
                        let cluster = (sh - 0.915) * 28.0 * vert * radial * (0.25 + 1.4 * arm1);
                        let st_t = hash3(sx + 17, sy - 9, sz + 31);
                        let (sr, sg, sb) = star_tint(st_t);
                        er += cluster * sr;
                        eg += cluster * sg;
                        eb += cluster * sb;
                    }

                    // Sharp, compact rose-magenta H-II star-forming nebulae beaded along spiral ridges
                    if arm1 > 0.55 && filaments > 0.62 && fine_cloud > 0.56 {
                        let knot = (arm1 - 0.55) * (filaments - 0.62) * vert * radial * 42.0;
                        er += knot * 1.85;
                        eg += knot * 0.25;
                        eb += knot * 0.85;
                    }

                    // High-contrast dark absorbing dust lanes (Beer-Lambert extinction) hugging inner spiral edges
                    let dust_w = 0.5 + 0.5 * libm::cosf(phase + 0.45);
                    let dust_lane = dust_w * dust_w * dust_w;
                    let thin_dust = libm::expf(-(p.y * p.y) / (0.09 * 0.09));
                    let dust_vein = ridged3(rx * 2.9, p.y * 5.0, rz * 2.9);
                    dust = thin_dust * radial * (0.25 + 1.6 * dust_lane) * dust_vein * 4.2;
                }
            }

            (er, eg, eb, dust)
        }
    }
}

/// Trace a single pixel ray through the 3D volumetric galaxy + deep starfield -> sRGB `(r, g, b)`.
#[inline(always)]
pub fn render_galaxy_pixel(u: f32, v: f32, px: usize, py: usize, params: &GalaxyParams) -> (u8, u8, u8) {
    let rd = (params.cam_fwd
        + params.cam_right * (u * params.fov_tan)
        + params.cam_up * (v * params.fov_tan))
        .norm();

    let (mut lr, mut lg, mut lb) = (0.0f32, 0.0f32, 0.0f32);
    let mut transmittance = 1.0f32;

    let bound_r = 11.8f32;

    if let Some((t0, t1)) = intersect_sphere(params.cam_pos, rd, bound_r) {
        let steps = 48usize;
        let ds = (t1 - t0) / (steps as f32);
        let jitter = (hash_u32((px as u32).wrapping_mul(1973) ^ (py as u32).wrapping_mul(9277)) & 0xFFFF) as f32
            * (1.0 / 65535.0);
        let mut t = t0 + jitter * ds;

        for _ in 0..steps {
            if transmittance < 0.025 {
                break;
            }
            let p = params.cam_pos + rd * t;
            let (er, eg, eb, sigma) = sample_volume(p, params.preset, params.time);
            if sigma > 0.001 {
                transmittance *= libm::expf(-sigma * ds * 0.95);
            }
            let w = transmittance * ds;
            lr += er * w;
            lg += eg * w;
            lb += eb * w;
            t += ds;
        }
    }

    // Deep-space starfield (+ full-sky Hubble cosmic cloud backdrop for Nebula preset!)
    let (mut sr, mut sg, mut sb) = sample_deep_stars(rd);
    if params.preset == GalaxyPreset::HubbleNebula {
        let sky_n1 = fbm4(rd.x * 2.8 + 1.7, rd.y * 2.8 - 0.9, rd.z * 2.8 + 4.1);
        let sky_n2 = ridged3(rd.x * 4.8 + sky_n1, rd.y * 4.8 - sky_n1, rd.z * 4.8 + 2.3);
        let sky_g = (sky_n1 * sky_n1) * (0.35 + 0.85 * sky_n2);
        // Deep dramatic Hubble sky (dark cobalt top-right, warm amber-olive lower-left)
        let diag = (rd.x * 0.65 + rd.y * 0.85 + 0.55).clamp(0.0, 1.0);
        sr += sky_g * (0.24 * (1.0 - diag) + 0.04 * diag);
        sg += sky_g * (0.19 * (1.0 - diag) + 0.11 * diag);
        sb += sky_g * (0.06 * (1.0 - diag) + 0.34 * diag);
    }
    lr += sr * transmittance;
    lg += sg * transmittance;
    lb += sb * transmittance;

    let exp = params.exposure;
    let r = srgb_u8(aces_tonemap(lr * exp));
    let g = srgb_u8(aces_tonemap(lg * exp));
    let b = srgb_u8(aces_tonemap(lb * exp));
    (r, g, b)
}
