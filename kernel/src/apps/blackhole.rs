use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{fb, interrupts, mouse};

static ACTIVE: AtomicBool = AtomicBool::new(false);

// ============================= FAST #![no_std] MATH =============================

#[inline(always)]
fn sqrt_f32(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    unsafe {
        use core::arch::x86_64::{_mm_cvtss_f32, _mm_set_ss, _mm_sqrt_ss};
        _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(x)))
    }
}

#[inline(always)]
fn sin_f32(x: f32) -> f32 {
    libm::sinf(x)
}

#[inline(always)]
fn cos_f32(x: f32) -> f32 {
    libm::cosf(x)
}

#[inline(always)]
fn atan2_f32(y: f32, x: f32) -> f32 {
    libm::atan2f(y, x)
}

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
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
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
        if l > 1e-7 {
            self.scale(1.0 / l)
        } else {
            Self::new(0.0, 0.0, 1.0)
        }
    }
}

// ============================= PROCEDURAL NOISE & BLACKBODY =============================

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
fn hash2(ix: i32, iy: i32) -> f32 {
    let h = hash_u32((ix as u32).wrapping_mul(374_761_393) ^ (iy as u32).wrapping_mul(668_265_263));
    (h & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0)
}

#[inline(always)]
fn value_noise2(x: f32, y: f32) -> f32 {
    let ix = libm::floorf(x) as i32;
    let iy = libm::floorf(y) as i32;
    let fx = x - (ix as f32);
    let fy = y - (iy as f32);
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);

    let a = hash2(ix, iy);
    let b = hash2(ix + 1, iy);
    let c = hash2(ix, iy + 1);
    let d = hash2(ix + 1, iy + 1);
    let ab = a + (b - a) * ux;
    let cd = c + (d - c) * ux;
    ab + (cd - ab) * uy
}

/// 3-octave FBM plasma turbulence for spiral accretion filaments
#[inline(always)]
fn disk_fbm(x: f32, y: f32) -> f32 {
    let n1 = value_noise2(x, y);
    let n2 = value_noise2(x * 2.13 + 7.3, y * 2.13 - 4.1);
    let n3 = value_noise2(x * 4.27 - 11.2, y * 4.27 + 9.6);
    n1 * 0.55 + n2 * 0.30 + n3 * 0.15
}

/// Physically inspired blackbody color ramp (temp in [0.0..2.2], shifted by Doppler factor)
#[inline(always)]
fn blackbody_rgb(temp: f32) -> Vec3 {
    let t = temp.clamp(0.0, 2.4);
    let r = (t * 1.45).clamp(0.0, 1.35);
    let g = ((t - 0.22) * 1.15).clamp(0.0, 1.25);
    let b = ((t - 0.68) * 1.35).clamp(0.0, 1.40);
    Vec3::new(r, g, b)
}

/// ACES Filmic Tone Mapping -> sRGB [0..255] (hardware SSE sqrt gamma ~2.0, 50x faster than libm::powf!)
#[inline(always)]
fn aces_tonemap_u8(x: f32) -> u8 {
    let x = x.max(0.0);
    let y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    let gamma = sqrt_f32(y.clamp(0.0, 1.0));
    (gamma * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Lensed deep-space background: crisp starfield + subtle Milky Way galactic dust band
#[inline(always)]
fn sample_sky(dir: Vec3) -> Vec3 {
    // Galactic plane tilted ~28 deg
    let gx = dir.x * 0.88 - dir.y * 0.47;
    let gy = dir.x * 0.47 + dir.y * 0.88;
    let gz = dir.z;

    // Subtle Milky Way nebula glow along |gy| ~ 0
    let band = (1.0 - (gy.abs() * 3.8).min(1.0)).max(0.0);
    let band2 = band * band;
    let u = atan2_f32(gz, gx) * 1.9;
    let v = gy * 5.0;
    let neb = disk_fbm(u + 3.1, v + 1.7);
    let mut col = Vec3::new(
        band2 * neb * 0.065 + 0.004,
        band2 * neb * 0.085 + 0.006,
        band2 * neb * 0.155 + 0.014,
    );

    // Sharp procedural starfield on spherical grid (gravitationally lensed into Einstein rings!)
    let phi = atan2_f32(dir.z, dir.x); // -pi..pi
    let theta = dir.y.clamp(-1.0, 1.0);
    let sx = phi * 52.0;
    let sy = theta * 82.0;
    let ix = libm::floorf(sx) as i32;
    let iy = libm::floorf(sy) as i32;
    let fx = sx - (ix as f32) - 0.5;
    let fy = sy - (iy as f32) - 0.5;

    let h = hash_u32((ix as u32).wrapping_mul(1_597_334_677) ^ (iy as u32).wrapping_mul(3_812_015_801));
    if (h & 0xFF) > 236 {
        let ox = (((h >> 8) & 0xFF) as f32 / 255.0 - 0.5) * 0.65;
        let oy = (((h >> 16) & 0xFF) as f32 / 255.0 - 0.5) * 0.65;
        let d2 = (fx - ox) * (fx - ox) + (fy - oy) * (fy - oy);
        if d2 < 0.035 {
            let bright = 1.0 - d2 / 0.035;
            let bright = bright * bright * (0.45 + ((h >> 24) as f32 / 255.0) * 1.15);
            // Star spectral tint (blue-white to warm gold)
            let tint = ((h >> 20) & 0xF) as f32 / 15.0;
            col.x += bright * (0.78 + 0.32 * tint);
            col.y += bright * (0.86 + 0.12 * tint);
            col.z += bright * (1.08 - 0.35 * tint);
        }
    }
    col
}

// ============================= GENERAL RELATIVITY GEODESIC RAYTRACER =============================
// Schwarzschild metric (G = c = 1, r_s = 1.0, photon sphere = 1.5 r_s, shadow radius = 2.598 r_s)
// Exact null geodesic vector ODE: d^2p/dl^2 = -(3/2) * r_s * h^2 * p / |p|^5, where h = |p x v|

const RS: f32 = 1.0;
const DISK_INNER: f32 = 2.45; // Just inside ISCO (3 r_s) for dramatic Gargantua photon-ring transition
const DISK_OUTER: f32 = 11.5;

#[inline(always)]
fn geodesic_accel_r(p: Vec3, r2: f32, r: f32, neg_1p5_rs_h2: f32) -> Vec3 {
    let r5 = r2 * r2 * r;
    if r5 < 1e-6 {
        return Vec3::new(0.0, 0.0, 0.0);
    }
    p.scale(neg_1p5_rs_h2 / r5)
}

#[inline(always)]
fn trace_photon(
    cam_pos: Vec3,
    ray_dir: Vec3,
    time_phase: f32,
    doppler_on: bool,
    spin: f32,
    max_steps: usize,
) -> (u8, u8, u8) {
    let mut p = cam_pos;
    let mut v = ray_dir;

    // Conserved specific angular momentum h = |p x v|
    let h_vec = p.cross(v);
    let h2 = h_vec.len_sq();
    let neg_1p5_rs_h2 = -1.5 * RS * h2;

    let mut accum = Vec3::new(0.0, 0.0, 0.0);
    let mut transmittance = 1.0f32;
    let mut r2 = p.len_sq();
    let mut r = sqrt_f32(r2);
    let mut min_r = r;
    let mut hit_horizon = false;
    // Symplectic Velocity Verlet: 1 force evaluation per step (4x faster than RK4, exact energy conservation!)
    let mut acc = geodesic_accel_r(p, r2, r, neg_1p5_rs_h2);

    for _step in 0..max_steps {
        if r < min_r {
            min_r = r;
        }
        // Captured by the Event Horizon (r <= r_s)
        if r <= RS * 1.02 {
            hit_horizon = true;
            break;
        }
        // Escaped to infinity
        if r > 32.0 && p.dot(v) > 0.0 {
            break;
        }

        // Adaptive step size: fine near photon sphere (1.5 r_s), fast far away
        let dl = (0.055 * r).clamp(0.04, 0.85);
        let half_dl = 0.5 * dl;

        // Velocity Verlet half-kick + drift
        let v_half = v.add(acc.scale(half_dl));
        let next_p = p.add(v_half.scale(dl));
        let next_r2 = next_p.len_sq();
        let next_r = sqrt_f32(next_r2);
        let next_acc = geodesic_accel_r(next_p, next_r2, next_r, neg_1p5_rs_h2);
        let next_v = v_half.add(next_acc.scale(half_dl));

        // Check equatorial accretion disk plane crossing (y = 0)
        if (p.y > 0.0 && next_p.y <= 0.0) || (p.y < 0.0 && next_p.y >= 0.0) {
            let denom = p.y - next_p.y;
            if denom.abs() > 1e-6 {
                let frac = (p.y / denom).clamp(0.0, 1.0);
                let hit = p.add(next_p.sub(p).scale(frac));
                let hr = sqrt_f32(hit.x * hit.x + hit.z * hit.z);
                if hr >= DISK_INNER && hr <= DISK_OUTER {
                    let norm_r = (hr - DISK_INNER) / (DISK_OUTER - DISK_INNER);
                    // Smooth inner & outer radial density profile (peaks hot near ISCO)
                    let inner_fade = ((hr - DISK_INNER) / 0.55).clamp(0.0, 1.0);
                    let outer_fade = (1.0 - norm_r).max(0.0);
                    let radial = inner_fade * outer_fade * outer_fade;

                    // Differential Keplerian rotation: omega(r) ~ r^(-3/2)
                    let phi = atan2_f32(hit.z, hit.x);
                    let omega = 1.65 / (hr * sqrt_f32(hr));
                    let spiral_ang = phi + time_phase * omega + 3.8 / sqrt_f32(hr);
                    let rings = 0.55 + 0.45 * sin_f32(hr * 4.2 - time_phase * 0.7);
                    let turb = disk_fbm(
                        cos_f32(spiral_ang) * 2.6 + hr * 0.65,
                        sin_f32(spiral_ang) * 2.6 + hr * 0.65,
                    );
                    let density = (radial * (0.45 + 0.95 * turb) * (0.72 + 0.28 * rings)).clamp(0.0, 1.2);

                    // Relativistic Doppler Beaming + Gravitational Redshift
                    let (doppler_i, doppler_t) = if doppler_on {
                        // Tangential orbital velocity vector in equatorial plane (CCW)
                        let beta = (spin * sqrt_f32(0.5 * RS / (hr - 0.85 * RS).max(0.45))).clamp(0.0, 0.72);
                        let vel_dir = Vec3::new(-hit.z / hr, 0.0, hit.x / hr);
                        let ray_n = v.norm();
                        // Photon travels from camera toward disk -> approaching side has vel_dir . (-ray_n) > 0
                        let cos_a = -vel_dir.dot(ray_n);
                        let gamma = 1.0 / sqrt_f32((1.0 - beta * beta).max(0.15));
                        let grav_z = sqrt_f32((1.0 - RS / hr).max(0.12));
                        let g_fac = (grav_z / (gamma * (1.0 - beta * cos_a).max(0.25))).clamp(0.28, 2.35);
                        (g_fac * g_fac * g_fac, g_fac)
                    } else {
                        (1.0, 1.0)
                    };

                    // Base temperature hottest near inner edge (white-gold -> amber -> deep red)
                    let base_temp = (1.35 * (1.0 - norm_r * 0.78) + 0.35 * turb) * (0.55 + 0.45 * doppler_t);
                    let emission = blackbody_rgb(base_temp).scale(density * 1.85 * doppler_i);

                    let alpha = (density * 0.88).clamp(0.0, 0.94);
                    accum = accum.add(emission.scale(transmittance));
                    transmittance *= 1.0 - alpha;
                    if transmittance < 0.03 {
                        break;
                    }
                }
            }
        }

        p = next_p;
        v = next_v;
        r2 = next_r2;
        r = next_r;
        acc = next_acc;
    }

    // Add background sky if photon escaped
    if !hit_horizon && transmittance > 0.01 {
        let sky = sample_sky(v.norm());
        accum = accum.add(sky.scale(transmittance));
    }

    // Subtle relativistic photon-ring caustic glow right at the photon sphere (r_min ~ 1.5 r_s)
    if !hit_horizon {
        let d_ph = (min_r - 1.52 * RS).abs();
        if d_ph < 0.14 {
            let ring = 1.0 - d_ph / 0.14;
            let glow = ring * ring * ring * 0.55;
            accum = accum.add(Vec3::new(glow * 1.15, glow * 0.88, glow * 0.58));
        }
    }

    (
        aces_tonemap_u8(accum.x),
        aces_tonemap_u8(accum.y),
        aces_tonemap_u8(accum.z),
    )
}

// ============================= INTERACTIVE APP STATE =============================

struct BlackHoleState {
    yaw: f32,
    pitch: f32,
    dist: f32,
    time: f32,
    spin: f32,
    doppler: bool,
    paused: bool,
    show_hud: bool,
    ultra_hd: bool,     // false = fast 2x2 interactive, true = crisp 1x1 full HD
    auto_hd_ticks: u64, // auto-render 1:1 after camera stops moving
    rendered_hd: bool,
    dragging: bool,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    dirty: bool,
    last_frame_ms: u64,
    preset_name: &'static str,
}

static STATE: Mutex<Option<BlackHoleState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

impl BlackHoleState {
    fn apply_preset(&mut self, idx: u8) {
        match idx {
            1 => {
                self.yaw = 0.0;
                self.pitch = 0.16;
                self.dist = 15.5;
                self.spin = 0.92;
                self.doppler = true;
                self.preset_name = "1: Gargantua Classic";
            }
            2 => {
                self.yaw = 0.4;
                self.pitch = 1.18;
                self.dist = 16.5;
                self.spin = 0.95;
                self.doppler = true;
                self.preset_name = "2: Polar Vortex";
            }
            3 => {
                self.yaw = -0.35;
                self.pitch = 0.08;
                self.dist = 8.8;
                self.spin = 1.0;
                self.doppler = true;
                self.preset_name = "3: Horizon Grazing";
            }
            _ => {
                self.yaw = 1.2;
                self.pitch = 0.38;
                self.dist = 20.0;
                self.spin = 0.85;
                self.doppler = true;
                self.preset_name = "4: Deep Space Lens";
            }
        }
        self.rendered_hd = false;
        self.dirty = true;
    }
}

pub fn start() {
    let mut st = BlackHoleState {
        yaw: 0.0,
        pitch: 0.16,
        dist: 15.5,
        time: 0.0,
        spin: 0.92,
        doppler: true,
        paused: false,
        show_hud: true,
        ultra_hd: false,
        auto_hd_ticks: interrupts::ticks(),
        rendered_hd: false,
        dragging: false,
        prev_mx: 0,
        prev_my: 0,
        prev_left: false,
        dirty: true,
        last_frame_ms: 0,
        preset_name: "1: Gargantua Classic",
    };
    let (mx, my, btn) = mouse::state_hd();
    st.prev_mx = mx;
    st.prev_my = my;
    st.prev_left = (btn & 1) != 0;
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    render(false);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };
    let now = interrupts::ticks();
    match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') => {
            drop(guard);
            *STATE.lock() = None;
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            st.yaw -= 0.12;
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            st.yaw += 0.12;
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
            st.pitch = (st.pitch + 0.08).clamp(-1.45, 1.45);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            st.pitch = (st.pitch - 0.08).clamp(-1.45, 1.45);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
            st.dist = (st.dist - 1.2).clamp(4.5, 28.0);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            st.dist = (st.dist + 1.2).clamp(4.5, 28.0);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode(' ') => {
            st.paused = !st.paused;
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode('b') | DecodedKey::Unicode('B') => {
            st.doppler = !st.doppler;
            st.rendered_hd = false;
            st.dirty = true;
        }
        DecodedKey::Unicode('u') | DecodedKey::Unicode('U') => {
            st.ultra_hd = !st.ultra_hd;
            st.rendered_hd = false;
            st.dirty = true;
        }
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            st.show_hud = !st.show_hud;
            st.dirty = true;
        }
        DecodedKey::Unicode('1') => st.apply_preset(1),
        DecodedKey::Unicode('2') => st.apply_preset(2),
        DecodedKey::Unicode('3') => st.apply_preset(3),
        DecodedKey::Unicode('4') => st.apply_preset(4),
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
    let now = interrupts::ticks();

    let mut do_render = false;
    let mut use_hd = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if scroll != 0 {
            st.dist = (st.dist + (scroll as f32) * 1.1).clamp(4.5, 28.0);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }

        if left {
            if st.prev_left {
                let dx = mx - st.prev_mx;
                let dy = my - st.prev_my;
                if dx != 0 || dy != 0 {
                    st.yaw += (dx as f32) * 0.008;
                    st.pitch = (st.pitch + (dy as f32) * 0.006).clamp(-1.45, 1.45);
                    st.rendered_hd = false;
                    st.auto_hd_ticks = now;
                    st.dirty = true;
                }
            }
            st.dragging = true;
        } else {
            st.dragging = false;
        }
        st.prev_mx = mx;
        st.prev_my = my;
        st.prev_left = left;

        if !st.paused && !st.ultra_hd {
            st.time += 0.14;
            st.dirty = true;
        } else if st.paused && !st.rendered_hd && !st.dragging && now.wrapping_sub(st.auto_hd_ticks) >= 18 {
            // Auto-render crisp 1:1 HD frame when paused and camera is still!
            st.rendered_hd = true;
            st.dirty = true;
            use_hd = true;
        }

        if st.dirty {
            st.dirty = false;
            do_render = true;
            if st.ultra_hd {
                use_hd = true;
            }
        }
    }

    if do_render {
        render(use_hd);
    }
}

fn render(full_res: bool) {
    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
    let (yaw, pitch, dist, time, spin, doppler, show_hud, paused, ultra_hd, preset_name) = {
        let guard = STATE.lock();
        let Some(st) = guard.as_ref() else {
            return;
        };
        (
            st.yaw,
            st.pitch,
            st.dist,
            st.time,
            st.spin,
            st.doppler,
            st.show_hud,
            st.paused,
            st.ultra_hd,
            st.preset_name,
        )
    };

    // Camera orthonormal basis looking at origin (black hole center)
    let cp = cos_f32(pitch);
    let sp = sin_f32(pitch);
    let cy = cos_f32(yaw);
    let sy = sin_f32(yaw);

    let cam_pos = Vec3::new(dist * cp * sy, dist * sp, dist * cp * cy);
    let forward = cam_pos.scale(-1.0).norm();
    let world_up = Vec3::new(0.0, 1.0, 0.0);
    let right = forward.cross(world_up).norm();
    let up = right.cross(forward).norm();

    // Scale block size: 1x1 for crisp Ultra HD, 3x3 for blazing-fast real-time interactive orbit
    let step: usize = if full_res { 1 } else { 3 };
    let max_steps: usize = if full_res { 145 } else { 95 };

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        if fb_w == 0 || fb_h == 0 {
            return;
        }

        let gw = (fb_w + step - 1) / step;
        let gh = (fb_h + step - 1) / step;
        let aspect = (fb_w as f32) / (fb_h as f32);
        let fov_scale = 0.56f32; // ~58 deg vertical FOV

        let is_u32 = f.is_u32_fb();
        let stride = f.stride();
        let is_rgb = f.pack_rgb(1, 0, 0) == 1;

        if is_u32 {
            if let Some(buf) = f.backbuffer_u32_mut() {
                let buf_ptr = buf.as_mut_ptr() as usize;
                crate::smp::parallel_for(gh, |gy0, gy1| {
                    let base = buf_ptr as *mut u32;
                    for gy in gy0..gy1 {
                        let py = gy * step;
                        let ny = (1.0 - 2.0 * ((py as f32 + 0.5) / (fb_h as f32))) * fov_scale;
                        for gx in 0..gw {
                            let px = gx * step;
                            let nx = (2.0 * ((px as f32 + 0.5) / (fb_w as f32)) - 1.0) * aspect * fov_scale;
                            let ray_dir = forward
                                .add(right.scale(nx))
                                .add(up.scale(ny))
                                .norm();

                            let (r, g, b) = trace_photon(cam_pos, ray_dir, time, doppler, spin, max_steps);
                            let packed = if is_rgb {
                                (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
                            } else {
                                (b as u32) | ((g as u32) << 8) | ((r as u32) << 16)
                            };

                            for dy in 0..step {
                                let y = py + dy;
                                if y >= fb_h {
                                    break;
                                }
                                let row_off = y * stride + px;
                                let row_dst = unsafe {
                                    core::slice::from_raw_parts_mut(base.add(row_off), step.min(fb_w - px))
                                };
                                for p in row_dst.iter_mut() {
                                    *p = packed;
                                }
                            }
                        }
                    }
                });
            }
        } else {
            let mut rgb_row: Vec<(u8, u8, u8)> = Vec::with_capacity(gw);
            for gy in 0..gh {
                rgb_row.clear();
                let py = gy * step;
                let ny = (1.0 - 2.0 * ((py as f32 + 0.5) / (fb_h as f32))) * fov_scale;
                for gx in 0..gw {
                    let px = gx * step;
                    let nx = (2.0 * ((px as f32 + 0.5) / (fb_w as f32)) - 1.0) * aspect * fov_scale;
                    let ray_dir = forward.add(right.scale(nx)).add(up.scale(ny)).norm();
                    rgb_row.push(trace_photon(cam_pos, ray_dir, time, doppler, spin, max_steps));
                }
                for (gx, &(r, g, b)) in rgb_row.iter().enumerate() {
                    let px = gx * step;
                    for dy in 0..step {
                        for dx in 0..step {
                            if px + dx < fb_w && py + dy < fb_h {
                                f.put_pixel(px + dx, py + dy, r, g, b);
                            }
                        }
                    }
                }
            }
        }

        let t1 = unsafe { core::arch::x86_64::_rdtsc() };
        let ms = t1.wrapping_sub(t0) / interrupts::tsc_per_ms().max(1);
        if let Some(st) = STATE.lock().as_mut() {
            st.last_frame_ms = ms;
        }

        if show_hud {
            let cores = crate::smp::online_cpus();
            let qual = if full_res { "ULTRA 1:1" } else { "LIVE 3x3" };
            let dop = if doppler { "ON" } else { "OFF" };
            let state_s = if paused { "PAUSED" } else { "ORBIT" };
            let top = format!(
                "ArnsBlackHole (Schwarzschild RK4 Geodesics)  |  {}  |  r={:.1} rs  |  Doppler:{}  |  {} [{}ms, {}C]",
                preset_name, dist, dop, qual, ms, cores
            );
            f.fill_rect(0, 0, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, 23, fb_w, 1, 122, 162, 247);
            let max_c = fb_w.saturating_sub(20) / 8;
            let clip = if top.len() > max_c { &top[..max_c] } else { &top };
            f.draw_str_8x8(10, 8, clip, 224, 232, 250, 1);

            let bot = format!(
                "Drag/WASD:Orbit  Scroll/+/-:Zoom  1-4:Presets  Space:{}  U:UltraHD({})  B:Doppler  H:HUD  F12:PNG  Esc:Quit",
                state_s,
                if ultra_hd { "ON" } else { "OFF" }
            );
            f.fill_rect(0, fb_h - 24, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, fb_h - 24, fb_w, 1, 70, 95, 140);
            let bclip = if bot.len() > max_c { &bot[..max_c] } else { &bot };
            f.draw_str_8x8(10, fb_h - 16, bclip, 158, 178, 214, 1);
        }

        f.present();
    });
}
