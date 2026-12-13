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
    fn len(self) -> f32 {
        sqrt_f32(self.dot(self))
    }
    #[inline(always)]
    fn norm(self) -> Self {
        let l = self.len();
        if l > 1e-7 { self.scale(1.0 / l) } else { Self::new(0.0, 0.0, 1.0) }
    }
}

#[inline(always)]
fn aces_u8(x: f32) -> u8 {
    let x = x.max(0.0);
    let y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    let g = sqrt_f32(y.clamp(0.0, 1.0));
    (g * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

// ============================= MANDELBULB 3D SDF =============================

/// Fast algebraic 3-step angle doubling for power 8 (ZERO trig/powf calls -> ~8x faster!)
#[inline(always)]
fn mandelbulb_de_p8(pos: Vec3) -> (f32, f32, f32) {
    let mut z = pos;
    let mut dr = 1.0f32;
    let mut r2 = 0.0f32;
    let mut trap_r2 = 1e6f32;
    let mut trap_y = 1e6f32;

    for _ in 0..8 {
        r2 = z.dot(z);
        if r2 < trap_r2 {
            trap_r2 = r2;
        }
        let ay = z.y.abs();
        if ay < trap_y {
            trap_y = ay;
        }
        if r2 > 4.84 {
            break;
        }
        let r = sqrt_f32(r2);
        let inv_r = if r > 1e-6 { 1.0 / r } else { 0.0 };
        let r4 = r2 * r2;
        let r7 = r4 * r2 * r;
        let r8 = r4 * r4;
        dr = 8.0 * r7 * dr + 1.0;

        // cos(theta) = z/r, sin(theta) = rho/r -> double 3x for 8*theta!
        let rho2 = z.x * z.x + z.y * z.y;
        let rho = sqrt_f32(rho2);
        let ct = z.z * inv_r;
        let st = rho * inv_r;
        let c2t = 2.0 * ct * ct - 1.0;
        let s2t = 2.0 * st * ct;
        let c4t = 2.0 * c2t * c2t - 1.0;
        let s4t = 2.0 * s2t * c2t;
        let c8t = 2.0 * c4t * c4t - 1.0;
        let s8t = 2.0 * s4t * c4t;

        // cos(phi) = x/rho, sin(phi) = y/rho -> double 3x for 8*phi!
        let (cp, sp) = if rho > 1e-6 {
            let inv_rho = 1.0 / rho;
            (z.x * inv_rho, z.y * inv_rho)
        } else {
            (1.0, 0.0)
        };
        let c2p = 2.0 * cp * cp - 1.0;
        let s2p = 2.0 * sp * cp;
        let c4p = 2.0 * c2p * c2p - 1.0;
        let s4p = 2.0 * s2p * c2p;
        let c8p = 2.0 * c4p * c4p - 1.0;
        let s8p = 2.0 * s4p * c4p;

        let zr_s8 = r8 * s8t;
        z = Vec3::new(zr_s8 * c8p, zr_s8 * s8p, r8 * c8t).add(pos);
    }

    let r = sqrt_f32(r2);
    let dist = if r > 1e-6 { 0.5 * libm::logf(r) * r / dr } else { 0.0 };
    (dist, trap_r2, trap_y)
}

/// Returns `(distance_estimate, orbit_trap_min_r2, orbit_trap_y)`
#[inline(always)]
fn mandelbulb_de(pos: Vec3, power: f32) -> (f32, f32, f32) {
    if (power - 8.0).abs() < 0.01 {
        return mandelbulb_de_p8(pos);
    }
    let mut z = pos;
    let mut dr = 1.0f32;
    let mut r = 0.0f32;
    let mut trap_r2 = 1e6f32;
    let mut trap_y = 1e6f32;

    for _ in 0..8 {
        let r2 = z.dot(z);
        if r2 < trap_r2 {
            trap_r2 = r2;
        }
        let ay = z.y.abs();
        if ay < trap_y {
            trap_y = ay;
        }
        r = sqrt_f32(r2);
        if r > 2.2 {
            break;
        }

        let inv_r = if r > 1e-6 { 1.0 / r } else { 0.0 };
        let theta = libm::acosf((z.z * inv_r).clamp(-1.0, 1.0));
        let phi = libm::atan2f(z.y, z.x);

        let r_pow_m1 = libm::powf(r, power - 1.0);
        dr = r_pow_m1 * power * dr + 1.0;

        let zr = r_pow_m1 * r;
        let nt = theta * power;
        let np = phi * power;
        let st = libm::sinf(nt);
        let ct = libm::cosf(nt);
        let sp = libm::sinf(np);
        let cp = libm::cosf(np);

        z = Vec3::new(zr * st * cp, zr * st * sp, zr * ct).add(pos);
    }

    let dist = if r > 1e-6 { 0.5 * libm::logf(r) * r / dr } else { 0.0 };
    (dist, trap_r2, trap_y)
}

#[inline(always)]
fn calc_normal(p: Vec3, eps: f32, power: f32) -> Vec3 {
    let d0 = mandelbulb_de(Vec3::new(p.x + eps, p.y - eps, p.z - eps), power).0;
    let d1 = mandelbulb_de(Vec3::new(p.x - eps, p.y - eps, p.z + eps), power).0;
    let d2 = mandelbulb_de(Vec3::new(p.x - eps, p.y + eps, p.z - eps), power).0;
    let d3 = mandelbulb_de(Vec3::new(p.x + eps, p.y + eps, p.z + eps), power).0;
    Vec3::new(d0 - d1 - d2 + d3, -d0 - d1 + d2 + d3, -d0 + d1 - d2 + d3).norm()
}

#[inline(always)]
fn soft_shadow(ro: Vec3, rd: Vec3, power: f32) -> f32 {
    let mut res = 1.0f32;
    let mut t = 0.015f32;
    for _ in 0..22 {
        let h = mandelbulb_de(ro.add(rd.scale(t)), power).0;
        if h < 0.0008 {
            return 0.05;
        }
        res = res.min(6.0 * h / t);
        t += h.clamp(0.01, 0.25);
        if t > 2.8 {
            break;
        }
    }
    res.clamp(0.05, 1.0)
}

#[inline(always)]
fn palette_color(palette: u8, t: f32, ty: f32) -> Vec3 {
    let t = t.clamp(0.0, 1.0);
    let ty = ty.clamp(0.0, 1.0);
    match palette {
        // 1: Cyber Gold & Deep Teal
        1 => Vec3::new(
            0.12 + 0.95 * t + 0.25 * ty,
            0.22 + 0.58 * t + 0.32 * (1.0 - ty),
            0.35 + 0.15 * t + 0.55 * (1.0 - t),
        ),
        // 2: Bioluminescent Neon (Cyan / Magenta / Violet)
        2 => Vec3::new(
            0.20 + 0.85 * (1.0 - t) + 0.35 * ty,
            0.18 + 0.92 * t,
            0.55 + 0.65 * (0.5 + 0.5 * libm::sinf(t * 5.0 + ty * 3.0)),
        ),
        // 3: Magma Obsidian (Volcanic Ember)
        3 => Vec3::new(
            0.15 + 1.35 * t,
            0.04 + 0.55 * t * t + 0.18 * ty,
            0.03 + 0.14 * t * t * t,
        ),
        // 4: Porcelain & Cobalt Studio
        _ => Vec3::new(
            0.72 + 0.28 * t - 0.22 * ty,
            0.76 + 0.22 * t - 0.12 * ty,
            0.84 + 0.16 * (1.0 - t),
        ),
    }
}

#[inline(always)]
fn trace_pixel(
    ro: Vec3,
    rd: Vec3,
    power: f32,
    palette: u8,
    max_steps: usize,
    eps_scale: f32,
    do_shadow: bool,
) -> (u8, u8, u8) {
    // Bounding sphere radius 1.45 fast skip!
    let b = ro.dot(rd);
    let c = ro.dot(ro) - 1.45 * 1.45;
    let disc = b * b - c;

    // Smooth studio gradient background
    let bg_t = (rd.y * 0.5 + 0.5).clamp(0.0, 1.0);
    let bg = match palette {
        3 => Vec3::new(0.025 + 0.05 * bg_t, 0.012 + 0.02 * bg_t, 0.018 + 0.025 * bg_t),
        4 => Vec3::new(0.04 + 0.08 * bg_t, 0.06 + 0.12 * bg_t, 0.10 + 0.18 * bg_t),
        _ => Vec3::new(0.014 + 0.028 * bg_t, 0.022 + 0.045 * bg_t, 0.048 + 0.095 * bg_t),
    };

    if disc < 0.0 {
        return (aces_u8(bg.x), aces_u8(bg.y), aces_u8(bg.z));
    }

    let sd = sqrt_f32(disc);
    let mut t = (-b - sd).max(0.01);
    let t_max = (-b + sd).min(8.0);
    let mut hit = false;
    let mut steps_used = 0usize;
    let mut trap_r2 = 0.5f32;
    let mut trap_y = 0.5f32;
    let mut min_dist = 1e6f32;

    for step in 0..max_steps {
        let p = ro.add(rd.scale(t));
        let (d, tr, ty) = mandelbulb_de(p, power);
        if d < min_dist {
            min_dist = d;
        }
        let eps = (t * eps_scale).max(0.00045);
        if d < eps {
            hit = true;
            steps_used = step;
            trap_r2 = tr;
            trap_y = ty;
            break;
        }
        t += d * 0.88;
        if t > t_max {
            break;
        }
    }

    if !hit {
        // Subtle atmospheric halo around fractal silhouette
        let glow = (0.018 / (min_dist + 0.018)).clamp(0.0, 1.0);
        let glow2 = glow * glow * 0.35;
        let gc = match palette {
            2 => Vec3::new(0.25, 0.75, 1.15),
            3 => Vec3::new(1.15, 0.38, 0.10),
            _ => Vec3::new(0.32, 0.65, 1.05),
        };
        let col = bg.add(gc.scale(glow2));
        return (aces_u8(col.x), aces_u8(col.y), aces_u8(col.z));
    }

    let p = ro.add(rd.scale(t));
    let n = calc_normal(p, (t * eps_scale * 1.6).max(0.0007), power);

    // Dual studio lighting (warm key + cool rim)
    let key_dir = Vec3::new(0.62, 0.68, 0.39).norm();
    let rim_dir = Vec3::new(-0.72, 0.35, -0.60).norm();
    let diff = n.dot(key_dir).max(0.0);
    let rim_diff = n.dot(rim_dir).max(0.0);

    // Specular Blinn-Phong highlight
    let half_v = key_dir.sub(rd).norm();
    let spec_dot = n.dot(half_v).max(0.0);
    let spec2 = spec_dot * spec_dot;
    let spec8 = spec2 * spec2 * spec2 * spec2;
    let spec = spec8 * spec8 * 0.75;

    // Fresnel edge glow
    let fres = (1.0 - n.dot(rd.scale(-1.0)).max(0.0)).clamp(0.0, 1.0);
    let fres3 = fres * fres * fres;

    // Ambient occlusion from raymarch step density
    let ao = (1.0 - (steps_used as f32) / (max_steps as f32 * 0.78)).clamp(0.12, 1.0);
    let sh = if do_shadow && diff > 0.02 { soft_shadow(p.add(n.scale(0.004)), key_dir, power) } else { 0.85 };

    let base_col = palette_color(palette, sqrt_f32(trap_r2.clamp(0.0, 1.0)), trap_y.clamp(0.0, 1.0));
    let key_light = Vec3::new(1.25, 1.12, 0.96).scale(diff * sh * 1.35);
    let rim_light = Vec3::new(0.35, 0.68, 1.15).scale(rim_diff * 0.45 * ao);
    let amb_light = Vec3::new(0.16, 0.22, 0.34).scale(ao);

    let mut col = Vec3::new(
        base_col.x * (key_light.x + rim_light.x + amb_light.x),
        base_col.y * (key_light.y + rim_light.y + amb_light.y),
        base_col.z * (key_light.z + rim_light.z + amb_light.z),
    );
    col = col.add(Vec3::new(1.0, 0.95, 0.88).scale(spec * sh));
    col = col.add(Vec3::new(0.38, 0.75, 1.15).scale(fres3 * 0.42 * ao));

    (aces_u8(col.x), aces_u8(col.y), aces_u8(col.z))
}

// ============================= APP STATE =============================

struct BulbState {
    yaw: f32,
    pitch: f32,
    dist: f32,
    power: f32,
    palette: u8,
    paused: bool,
    ultra_hd: bool,
    show_hud: bool,
    auto_hd_ticks: u64,
    rendered_hd: bool,
    dragging: bool,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    dirty: bool,
}

static STATE: Mutex<Option<BulbState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let (mx, my, btn) = mouse::state_hd();
    *STATE.lock() = Some(BulbState {
        yaw: 0.65,
        pitch: 0.32,
        dist: 2.65,
        power: 8.0,
        palette: 1,
        paused: false,
        ultra_hd: false,
        show_hud: true,
        auto_hd_ticks: interrupts::ticks(),
        rendered_hd: false,
        dragging: false,
        prev_mx: mx,
        prev_my: my,
        prev_left: (btn & 1) != 0,
        dirty: true,
    });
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
            st.dist = (st.dist - 0.16).clamp(1.25, 5.0);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            st.dist = (st.dist + 0.16).clamp(1.25, 5.0);
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
            st.dirty = true;
        }
        DecodedKey::Unicode('[') => {
            st.power = (st.power - 1.0).clamp(3.0, 14.0);
            st.rendered_hd = false;
            st.dirty = true;
        }
        DecodedKey::Unicode(']') => {
            st.power = (st.power + 1.0).clamp(3.0, 14.0);
            st.rendered_hd = false;
            st.dirty = true;
        }
        DecodedKey::Unicode('1') => { st.palette = 1; st.rendered_hd = false; st.dirty = true; }
        DecodedKey::Unicode('2') => { st.palette = 2; st.rendered_hd = false; st.dirty = true; }
        DecodedKey::Unicode('3') => { st.palette = 3; st.rendered_hd = false; st.dirty = true; }
        DecodedKey::Unicode('4') => { st.palette = 4; st.rendered_hd = false; st.dirty = true; }
        DecodedKey::Unicode(' ') => {
            st.paused = !st.paused;
            st.rendered_hd = false;
            st.auto_hd_ticks = now;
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
            st.dist = (st.dist + (scroll as f32) * 0.14).clamp(1.25, 5.0);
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

        if !st.paused && !st.ultra_hd && !st.dragging {
            st.yaw += 0.025;
            st.dirty = true;
        } else if st.paused && !st.rendered_hd && !st.dragging && now.wrapping_sub(st.auto_hd_ticks) >= 14 {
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
    let (yaw, pitch, dist, power, palette, paused, ultra_hd, show_hud) = {
        let guard = STATE.lock();
        let Some(st) = guard.as_ref() else {
            return;
        };
        (st.yaw, st.pitch, st.dist, st.power, st.palette, st.paused, st.ultra_hd, st.show_hud)
    };

    let cp = libm::cosf(pitch);
    let sp = libm::sinf(pitch);
    let cy = libm::cosf(yaw);
    let sy = libm::sinf(yaw);
    let cam = Vec3::new(dist * cp * sy, dist * sp, dist * cp * cy);
    let fwd = cam.scale(-1.0).norm();
    let right = fwd.cross(Vec3::new(0.0, 1.0, 0.0)).norm();
    let up = right.cross(fwd).norm();

    let step: usize = if full_res { 1 } else { 3 };
    let max_steps: usize = if full_res { 96 } else { 64 };
    let eps_scale: f32 = if full_res { 0.00055 } else { 0.0014 };

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        if fb_w == 0 || fb_h == 0 {
            return;
        }
        let gw = (fb_w + step - 1) / step;
        let gh = (fb_h + step - 1) / step;
        let aspect = (fb_w as f32) / (fb_h as f32);
        let fov = 0.52f32;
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
                        let ny = (1.0 - 2.0 * ((py as f32 + 0.5) / (fb_h as f32))) * fov;
                        for gx in 0..gw {
                            let px = gx * step;
                            let nx = (2.0 * ((px as f32 + 0.5) / (fb_w as f32)) - 1.0) * aspect * fov;
                            let rd = fwd.add(right.scale(nx)).add(up.scale(ny)).norm();
                            let (r, g, b) = trace_pixel(cam, rd, power, palette, max_steps, eps_scale, full_res);
                            let packed = if is_rgb {
                                (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
                            } else {
                                (b as u32) | ((g as u32) << 8) | ((r as u32) << 16)
                            };
                            for dy in 0..step {
                                let y = py + dy;
                                if y >= fb_h { break; }
                                let off = y * stride + px;
                                let dst = unsafe { core::slice::from_raw_parts_mut(base.add(off), step.min(fb_w - px)) };
                                for p in dst.iter_mut() { *p = packed; }
                            }
                        }
                    }
                });
            }
        } else {
            let mut row: Vec<(u8, u8, u8)> = Vec::with_capacity(gw);
            for gy in 0..gh {
                row.clear();
                let py = gy * step;
                let ny = (1.0 - 2.0 * ((py as f32 + 0.5) / (fb_h as f32))) * fov;
                for gx in 0..gw {
                    let px = gx * step;
                    let nx = (2.0 * ((px as f32 + 0.5) / (fb_w as f32)) - 1.0) * aspect * fov;
                    let rd = fwd.add(right.scale(nx)).add(up.scale(ny)).norm();
                    row.push(trace_pixel(cam, rd, power, palette, max_steps, eps_scale, full_res));
                }
                for (gx, &(r, g, b)) in row.iter().enumerate() {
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

        if show_hud {
            let cores = crate::smp::online_cpus();
            let qual = if full_res { "ULTRA 1:1" } else { "LIVE 3x3" };
            let pal_s = match palette { 1 => "CyberGold", 2 => "BioNeon", 3 => "Magma", _ => "Porcelain" };
            let top = format!(
                "ArnsMandelbulb 3D SDF  |  Power z^{:.0}  |  Palette:{}  |  {} [{}ms, {}C]",
                power, pal_s, qual, ms, cores
            );
            f.fill_rect(0, 0, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, 23, fb_w, 1, 122, 162, 247);
            let max_c = fb_w.saturating_sub(20) / 8;
            let clip = if top.len() > max_c { &top[..max_c] } else { &top };
            f.draw_str_8x8(10, 8, clip, 224, 232, 250, 1);

            let bot = format!(
                "Drag/WASD:Orbit  Scroll/+/-:Zoom  [/]:Power  1-4:Palette  Space:{}  U:UltraHD({})  H:HUD  F12:PNG  Esc:Quit",
                if paused { "PAUSED" } else { "SPIN" },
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
