use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{fb, interrupts, mouse};

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Lock-free, allocation-free key ring buffer so the keyboard IRQ never locks STATE or runs SMP/heap allocs!
const KEY_Q_CAP: usize = 32;
static mut KEY_Q_BUF: [u8; KEY_Q_CAP] = [0; KEY_Q_CAP];
static KEY_Q_HEAD: AtomicUsize = AtomicUsize::new(0);
static KEY_Q_TAIL: AtomicUsize = AtomicUsize::new(0);

fn push_key_cmd(cmd: u8) {
    let head = KEY_Q_HEAD.load(Ordering::Relaxed);
    let next = (head + 1) % KEY_Q_CAP;
    if next != KEY_Q_TAIL.load(Ordering::Acquire) {
        unsafe { KEY_Q_BUF[head] = cmd; }
        KEY_Q_HEAD.store(next, Ordering::Release);
    }
}

fn pop_key_cmd() -> Option<u8> {
    let tail = KEY_Q_TAIL.load(Ordering::Relaxed);
    if tail == KEY_Q_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let cmd = unsafe { KEY_Q_BUF[tail] };
    KEY_Q_TAIL.store((tail + 1) % KEY_Q_CAP, Ordering::Release);
    Some(cmd)
}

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
fn aces_u8(x: f32) -> u8 {
    let x = x.max(0.0);
    let y = (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
    let g = sqrt_f32(y.clamp(0.0, 1.0));
    (g * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[inline(always)]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let h6 = (h - libm::floorf(h)) * 6.0;
    let i = libm::floorf(h6) as i32;
    let f = h6 - (i as f32);
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match i % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    }
}

fn palette_dye(palette: u8, phase: f32) -> (f32, f32, f32) {
    let p = phase - libm::floorf(phase);
    match palette {
        1 => hsv_to_rgb(p, 0.90, 1.55),
        2 => hsv_to_rgb(0.02 + 0.11 * (0.5 + 0.5 * libm::sinf(phase * 6.283)), 0.94, 1.75),
        3 => hsv_to_rgb(0.52 + 0.24 * (0.5 + 0.5 * libm::sinf(phase * 6.283)), 0.86, 1.55),
        _ => {
            let s = 0.5 + 0.5 * libm::sinf(phase * 6.283);
            hsv_to_rgb(0.36 + 0.44 * s, 0.88, 1.55)
        }
    }
}

struct FluidState {
    gw: usize,
    gh: usize,
    res_tier: u8, // 0=320x180, 1=640x360, 2=1280x720, 3=1920x1080
    u: Vec<f32>,
    v: Vec<f32>,
    u0: Vec<f32>,
    v0: Vec<f32>,
    r: Vec<f32>,
    g: Vec<f32>,
    b: Vec<f32>,
    r0: Vec<f32>,
    g0: Vec<f32>,
    b0: Vec<f32>,
    div: Vec<f32>,
    p: Vec<f32>,
    p0: Vec<f32>,
    curl: Vec<f32>,
    time: f32,
    palette: u8,
    auto_jets: bool,
    vorticity: f32,
    paused: bool,
    show_hud: bool,
    prev_mx: i32,
    prev_my: i32,
    prev_left: bool,
    last_tick: u64,
}

impl FluidState {
    fn tier_dims(tier: u8) -> (usize, usize) {
        match tier {
            1 => (640, 360),
            2 => (1280, 720),
            3 => (1920, 1080),
            _ => (320, 180),
        }
    }

    fn tier_label(tier: u8) -> &'static str {
        match tier {
            1 => "HD 640x360",
            2 => "720p 1280x720",
            3 => "1080p 1920x1080",
            _ => "FAST 320x180",
        }
    }

    fn new(res_tier: u8) -> Self {
        let (gw, gh) = Self::tier_dims(res_tier);
        let n = gw * gh;
        Self {
            gw,
            gh,
            res_tier,
            u: vec![0.0; n],
            v: vec![0.0; n],
            u0: vec![0.0; n],
            v0: vec![0.0; n],
            r: vec![0.0; n],
            g: vec![0.0; n],
            b: vec![0.0; n],
            r0: vec![0.0; n],
            g0: vec![0.0; n],
            b0: vec![0.0; n],
            div: vec![0.0; n],
            p: vec![0.0; n],
            p0: vec![0.0; n],
            curl: vec![0.0; n],
            time: 0.0,
            palette: 1,
            auto_jets: true,
            vorticity: 4.5, // Clean laminar curls with ZERO Nyquist checkerboard noise!
            paused: false,
            show_hud: true,
            prev_mx: 0,
            prev_my: 0,
            prev_left: false,
            last_tick: 0,
        }
    }

    fn cycle_resolution(&mut self) {
        let mut next = (self.res_tier + 1) % 4;
        // Guard against OOM on low-RAM machines: each tier needs ~14 * gw * gh * 4 bytes.
        let (_, free, _) = crate::allocator::stats();
        while next > 0 {
            let (tw, th) = Self::tier_dims(next);
            let need = tw * th * 14 * 4 + 16 * 1024 * 1024;
            if free >= need {
                break;
            }
            next = (next + 1) % 4;
        }
        let pal = self.palette;
        let auto = self.auto_jets;
        let vort = self.vorticity;
        let hud = self.show_hud;
        let mx = self.prev_mx;
        let my = self.prev_my;
        let pl = self.prev_left;
        *self = Self::new(next);
        self.palette = pal;
        self.auto_jets = auto;
        self.vorticity = vort;
        self.show_hud = hud;
        self.prev_mx = mx;
        self.prev_my = my;
        self.prev_left = pl;
        let warmup = if next >= 2 { 3 } else { 8 };
        for _ in 0..warmup {
            self.step(0.08);
        }
    }

    fn clear_fields(&mut self) {
        self.u.fill(0.0);
        self.v.fill(0.0);
        self.r.fill(0.0);
        self.g.fill(0.0);
        self.b.fill(0.0);
    }

    fn splat(&mut self, cx: f32, cy: f32, fx: f32, fy: f32, cr: f32, cg: f32, cb: f32, radius: f32) {
        let gw = self.gw;
        let gh = self.gh;
        let r2 = radius * radius;
        let x0 = ((cx - radius) as isize).clamp(1, (gw - 2) as isize) as usize;
        let x1 = ((cx + radius) as isize).clamp(1, (gw - 2) as isize) as usize;
        let y0 = ((cy - radius) as isize).clamp(1, (gh - 2) as isize) as usize;
        let y1 = ((cy + radius) as isize).clamp(1, (gh - 2) as isize) as usize;
        for y in y0..=y1 {
            let dy = (y as f32) - cy;
            let row = y * gw;
            for x in x0..=x1 {
                let dx = (x as f32) - cx;
                let d2 = dx * dx + dy * dy;
                if d2 < r2 {
                    let t = 1.0 - d2 / r2;
                    // Smooth Gaussian-like cubic falloff for silky plume edges
                    let w = t * t * t;
                    let i = row + x;
                    self.u[i] += fx * w;
                    self.v[i] += fy * w;
                    self.r[i] += cr * w;
                    self.g[i] += cg * w;
                    self.b[i] += cb * w;
                }
            }
        }
    }

    fn set_bnd(gw: usize, gh: usize, b: u8, x: &mut [f32]) {
        for i in 1..(gw - 1) {
            x[i] = if b == 2 { -x[gw + i] } else { x[gw + i] };
            x[(gh - 1) * gw + i] = if b == 2 { -x[(gh - 2) * gw + i] } else { x[(gh - 2) * gw + i] };
        }
        for j in 1..(gh - 1) {
            x[j * gw] = if b == 1 { -x[j * gw + 1] } else { x[j * gw + 1] };
            x[j * gw + gw - 1] = if b == 1 { -x[j * gw + gw - 2] } else { x[j * gw + gw - 2] };
        }
        x[0] = 0.5 * (x[1] + x[gw]);
        x[(gh - 1) * gw] = 0.5 * (x[(gh - 1) * gw + 1] + x[(gh - 2) * gw]);
        x[gw - 1] = 0.5 * (x[gw - 2] + x[gw + gw - 1]);
        x[(gh - 1) * gw + gw - 1] = 0.5 * (x[(gh - 1) * gw + gw - 2] + x[(gh - 2) * gw + gw - 1]);
    }

    /// SMP-parallel semi-Lagrangian advection
    fn advect_smp(gw: usize, gh: usize, b: u8, d: &mut [f32], d0: &[f32], u: &[f32], v: &[f32], dt: f32, decay: f32) {
        let max_x = (gw - 2) as f32 + 0.5;
        let max_y = (gh - 2) as f32 + 0.5;
        let d_ptr = d.as_mut_ptr() as usize;
        crate::smp::parallel_for(gh - 2, |y0, y1| {
            let base = d_ptr as *mut f32;
            for ry in y0..y1 {
                let j = ry + 1;
                let row = j * gw;
                for i in 1..(gw - 1) {
                    let k = row + i;
                    let x = ((i as f32) - dt * u[k]).clamp(0.5, max_x);
                    let y = ((j as f32) - dt * v[k]).clamp(0.5, max_y);
                    let i0 = x as usize;
                    let j0 = y as usize;
                    let s1 = x - (i0 as f32);
                    let s0 = 1.0 - s1;
                    let t1 = y - (j0 as f32);
                    let t0 = 1.0 - t1;
                    let r0 = j0 * gw + i0;
                    let r1 = (j0 + 1) * gw + i0;
                    let val = decay
                        * (s0 * (t0 * d0[r0] + t1 * d0[r1])
                            + s1 * (t0 * d0[r0 + 1] + t1 * d0[r1 + 1]));
                    unsafe { *base.add(k) = val; }
                }
            }
        });
        Self::set_bnd(gw, gh, b, d);
    }

    fn apply_vorticity(&mut self, dt: f32) {
        let gw = self.gw;
        let gh = self.gh;
        let u_s = &self.u;
        let v_s = &self.v;
        let curl_ptr = self.curl.as_mut_ptr() as usize;
        crate::smp::parallel_for(gh - 2, |y0, y1| {
            let base = curl_ptr as *mut f32;
            for ry in y0..y1 {
                let j = ry + 1;
                let row = j * gw;
                for i in 1..(gw - 1) {
                    let k = row + i;
                    let du_dy = 0.5 * (u_s[k + gw] - u_s[k - gw]);
                    let dv_dx = 0.5 * (v_s[k + 1] - v_s[k - 1]);
                    unsafe { *base.add(k) = dv_dx - du_dy; }
                }
            }
        });

        let eps = self.vorticity * dt;
        let curl_s = &self.curl;
        let u_ptr = self.u.as_mut_ptr() as usize;
        let v_ptr = self.v.as_mut_ptr() as usize;
        crate::smp::parallel_for(gh - 4, |y0, y1| {
            let ub = u_ptr as *mut f32;
            let vb = v_ptr as *mut f32;
            for ry in y0..y1 {
                let j = ry + 2;
                let row = j * gw;
                for i in 2..(gw - 2) {
                    let k = row + i;
                    let c = curl_s[k];
                    let gx = 0.5 * (curl_s[k + 1].abs() - curl_s[k - 1].abs());
                    let gy = 0.5 * (curl_s[k + gw].abs() - curl_s[k - gw].abs());
                    let len = sqrt_f32(gx * gx + gy * gy) + 1e-4;
                    let nx = gx / len;
                    let ny = gy / len;
                    unsafe {
                        *ub.add(k) += (eps * ny * c).clamp(-18.0, 18.0);
                        *vb.add(k) -= (eps * nx * c).clamp(-18.0, 18.0);
                    }
                }
            }
        });
    }

    /// SMP-parallel Jacobi pressure projection (100% race-free double-buffered!)
    fn project(&mut self) {
        let gw = self.gw;
        let gh = self.gh;
        let u_s = &self.u;
        let v_s = &self.v;
        let div_ptr = self.div.as_mut_ptr() as usize;
        let p_ptr = self.p.as_mut_ptr() as usize;
        crate::smp::parallel_for(gh - 2, |y0, y1| {
            let db = div_ptr as *mut f32;
            let pb = p_ptr as *mut f32;
            for ry in y0..y1 {
                let j = ry + 1;
                let row = j * gw;
                for i in 1..(gw - 1) {
                    let k = row + i;
                    let d = -0.5 * (u_s[k + 1] - u_s[k - 1] + v_s[k + gw] - v_s[k - gw]);
                    unsafe {
                        *db.add(k) = d;
                        *pb.add(k) = 0.0;
                    }
                }
            }
        });
        Self::set_bnd(gw, gh, 0, &mut self.div);
        Self::set_bnd(gw, gh, 0, &mut self.p);

        for _ in 0..12 {
            let div_s = &self.div;
            let p_in = &self.p;
            let p_out_ptr = self.p0.as_mut_ptr() as usize;
            crate::smp::parallel_for(gh - 2, |y0, y1| {
                let po = p_out_ptr as *mut f32;
                for ry in y0..y1 {
                    let j = ry + 1;
                    let row = j * gw;
                    for i in 1..(gw - 1) {
                        let k = row + i;
                        let val = 0.25 * (div_s[k] + p_in[k - 1] + p_in[k + 1] + p_in[k - gw] + p_in[k + gw]);
                        unsafe { *po.add(k) = val; }
                    }
                }
            });
            core::mem::swap(&mut self.p, &mut self.p0);
            Self::set_bnd(gw, gh, 0, &mut self.p);
        }

        let p_s = &self.p;
        let u_ptr = self.u.as_mut_ptr() as usize;
        let v_ptr = self.v.as_mut_ptr() as usize;
        crate::smp::parallel_for(gh - 2, |y0, y1| {
            let ub = u_ptr as *mut f32;
            let vb = v_ptr as *mut f32;
            for ry in y0..y1 {
                let j = ry + 1;
                let row = j * gw;
                for i in 1..(gw - 1) {
                    let k = row + i;
                    unsafe {
                        *ub.add(k) -= 0.5 * (p_s[k + 1] - p_s[k - 1]);
                        *vb.add(k) -= 0.5 * (p_s[k + gw] - p_s[k - gw]);
                    }
                }
            }
        });
        Self::set_bnd(gw, gh, 1, &mut self.u);
        Self::set_bnd(gw, gh, 2, &mut self.v);
    }

    fn step(&mut self, dt: f32) {
        self.time += dt;
        let gw = self.gw;
        let gh = self.gh;
        let scale = (gw as f32) / 320.0;

        if self.auto_jets {
            let t = self.time;
            let a1 = t * 0.72;
            let a2 = t * 0.72 + 3.14159;
            let (r1, g1, b1) = palette_dye(self.palette, t * 0.06);
            let (r2, g2, b2) = palette_dye(self.palette, t * 0.06 + 0.5);

            let rad = 11.0 * scale;
            let spd = 72.0 * scale;
            let x1 = (gw as f32) * 0.5 + libm::cosf(a1) * (88.0 * scale);
            let y1 = (gh as f32) * 0.5 + libm::sinf(a1) * (50.0 * scale);
            let vx1 = -libm::cosf(a1 + 0.35) * spd;
            let vy1 = -libm::sinf(a1 + 0.35) * spd;
            self.splat(x1, y1, vx1, vy1, r1 * 0.45, g1 * 0.45, b1 * 0.45, rad);

            let x2 = (gw as f32) * 0.5 + libm::cosf(a2) * (88.0 * scale);
            let y2 = (gh as f32) * 0.5 + libm::sinf(a2) * (50.0 * scale);
            let vx2 = -libm::cosf(a2 + 0.35) * spd;
            let vy2 = -libm::sinf(a2 + 0.35) * spd;
            self.splat(x2, y2, vx2, vy2, r2 * 0.45, g2 * 0.45, b2 * 0.45, rad);
        }

        self.apply_vorticity(dt);

        self.project();
        self.u0.copy_from_slice(&self.u);
        self.v0.copy_from_slice(&self.v);
        Self::advect_smp(gw, gh, 1, &mut self.u, &self.u0, &self.u0, &self.v0, dt, 0.996);
        Self::advect_smp(gw, gh, 2, &mut self.v, &self.v0, &self.u0, &self.v0, dt, 0.996);
        self.project();

        self.r0.copy_from_slice(&self.r);
        self.g0.copy_from_slice(&self.g);
        self.b0.copy_from_slice(&self.b);
        Self::advect_smp(gw, gh, 0, &mut self.r, &self.r0, &self.u, &self.v, dt, 0.993);
        Self::advect_smp(gw, gh, 0, &mut self.g, &self.g0, &self.u, &self.v, dt, 0.993);
        Self::advect_smp(gw, gh, 0, &mut self.b, &self.b0, &self.u, &self.v, dt, 0.993);
    }
}

static STATE: Mutex<Option<FluidState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    KEY_Q_HEAD.store(0, Ordering::Relaxed);
    KEY_Q_TAIL.store(0, Ordering::Relaxed);
    let mut st = FluidState::new(0);
    let (mx, my, btn) = mouse::state_hd();
    st.prev_mx = mx;
    st.prev_my = my;
    st.prev_left = (btn & 1) != 0;
    st.last_tick = interrupts::ticks();
    for _ in 0..10 {
        st.step(0.08);
    }
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    render();
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let cmd = match key {
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q') | DecodedKey::Unicode('Q') => b'q',
        DecodedKey::Unicode(' ') => b' ',
        DecodedKey::Unicode('u') | DecodedKey::Unicode('U') => b'u',
        DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => b'a',
        DecodedKey::Unicode('c') | DecodedKey::Unicode('C') | DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => b'c',
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => b'h',
        DecodedKey::Unicode('1') => b'1',
        DecodedKey::Unicode('2') => b'2',
        DecodedKey::Unicode('3') => b'3',
        DecodedKey::Unicode('4') => b'4',
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => b'+',
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => b'-',
        _ => return,
    };
    push_key_cmd(cmd);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let mut force_render = false;
    while let Some(cmd) = pop_key_cmd() {
        if cmd == b'q' {
            *STATE.lock() = None;
            ACTIVE.store(false, Ordering::Relaxed);
            return;
        }
        let mut guard = STATE.lock();
        if let Some(st) = guard.as_mut() {
            match cmd {
                b' ' => st.paused = !st.paused,
                b'u' => {
                    st.cycle_resolution();
                    force_render = true;
                }
                b'a' => st.auto_jets = !st.auto_jets,
                b'c' => {
                    st.clear_fields();
                    force_render = true;
                }
                b'h' => {
                    st.show_hud = !st.show_hud;
                    force_render = true;
                }
                b'1' => st.palette = 1,
                b'2' => st.palette = 2,
                b'3' => st.palette = 3,
                b'4' => st.palette = 4,
                b'+' => st.vorticity = (st.vorticity + 1.5).min(16.0),
                b'-' => st.vorticity = (st.vorticity - 1.5).max(0.0),
                _ => {}
            }
        }
    }

    let now = interrupts::ticks();
    let (mx, my, btn) = mouse::state_hd();
    let left = (btn & 1) != 0;
    let right = (btn & 2) != 0;
    let (fb_w, fb_h) = fb::dimensions();

    let should_render = {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if (left || right) && fb_w > 0 && fb_h > 0 {
            let gw = st.gw;
            let gh = st.gh;
            let scale = (gw as f32) / 320.0;
            let gx = ((mx.max(0) as f32) / (fb_w as f32)) * ((gw - 2) as f32) + 1.0;
            let gy = ((my.max(0) as f32) / (fb_h as f32)) * ((gh - 2) as f32) + 1.0;
            let dx = (mx - st.prev_mx) as f32;
            let dy = (my - st.prev_my) as f32;
            let fx = (dx * 2.5 * scale).clamp(-140.0 * scale, 140.0 * scale);
            let fy = (dy * 2.5 * scale).clamp(-140.0 * scale, 140.0 * scale);
            if left {
                let (cr, cg, cb) = palette_dye(st.palette, st.time * 0.22);
                st.splat(gx, gy, fx, fy, cr * 1.15, cg * 1.15, cb * 1.15, 13.0 * scale);
            } else {
                st.splat(gx, gy, fx * 1.8, fy * 1.8, 0.0, 0.0, 0.0, 18.0 * scale);
            }
        }
        st.prev_mx = mx;
        st.prev_my = my;
        st.prev_left = left;

        if force_render || now.wrapping_sub(st.last_tick) >= 1 {
            st.last_tick = now;
            if !st.paused {
                st.step(0.08);
            }
            true
        } else {
            false
        }
    };

    if should_render {
        render();
    }
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };

    let gw = st.gw;
    let gh = st.gh;

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        if fb_w == 0 || fb_h == 0 {
            return;
        }
        let is_u32 = f.is_u32_fb();
        let stride = f.stride();
        let is_rgb = f.pack_rgb(1, 0, 0) == 1;

        let mut x_i0 = Vec::with_capacity(fb_w);
        let mut x_fx = Vec::with_capacity(fb_w);
        let sx_scale = ((gw - 3) as f32) / (fb_w.max(1) as f32);
        for px in 0..fb_w {
            let gx = 1.0 + (px as f32) * sx_scale;
            let i0 = (gx as usize).min(gw - 2);
            let fr = gx - (i0 as f32);
            x_i0.push(i0);
            x_fx.push(fr * fr * (3.0 - 2.0 * fr));
        }

        let r_buf = &st.r;
        let g_buf = &st.g;
        let b_buf = &st.b;
        let sy_scale = ((gh - 3) as f32) / (fb_h.max(1) as f32);

        if is_u32 {
            if let Some(buf) = f.backbuffer_u32_mut() {
                let buf_ptr = buf.as_mut_ptr() as usize;
                crate::smp::parallel_for(fb_h, |y0, y1| {
                    let base = buf_ptr as *mut u32;
                    for py in y0..y1 {
                        let gy = 1.0 + (py as f32) * sy_scale;
                        let j0 = (gy as usize).min(gh - 2);
                        let fy_raw = gy - (j0 as f32);
                        let fy = fy_raw * fy_raw * (3.0 - 2.0 * fy_raw);
                        let fy0 = 1.0 - fy;
                        let row0 = j0 * gw;
                        let row1 = (j0 + 1) * gw;
                        let dst = unsafe { core::slice::from_raw_parts_mut(base.add(py * stride), fb_w) };

                        for px in 0..fb_w {
                            let i0 = x_i0[px];
                            let fx = x_fx[px];
                            let fx0 = 1.0 - fx;
                            let w00 = fx0 * fy0;
                            let w10 = fx * fy0;
                            let w01 = fx0 * fy;
                            let w11 = fx * fy;
                            let k00 = row0 + i0;
                            let k10 = k00 + 1;
                            let k01 = row1 + i0;
                            let k11 = k01 + 1;

                            let cr = r_buf[k00] * w00 + r_buf[k10] * w10 + r_buf[k01] * w01 + r_buf[k11] * w11;
                            let cg = g_buf[k00] * w00 + g_buf[k10] * w10 + g_buf[k01] * w01 + g_buf[k11] * w11;
                            let cb = b_buf[k00] * w00 + b_buf[k10] * w10 + b_buf[k01] * w01 + b_buf[k11] * w11;

                            let rr = aces_u8(cr + 0.005) as u32;
                            let gg = aces_u8(cg + 0.007) as u32;
                            let bb = aces_u8(cb + 0.015) as u32;
                            dst[px] = if is_rgb {
                                rr | (gg << 8) | (bb << 16)
                            } else {
                                bb | (gg << 8) | (rr << 16)
                            };
                        }
                    }
                });
            }
        } else {
            for py in 0..fb_h {
                let gy = 1.0 + (py as f32) * sy_scale;
                let j0 = (gy as usize).min(gh - 2);
                let fy_raw = gy - (j0 as f32);
                let fy = fy_raw * fy_raw * (3.0 - 2.0 * fy_raw);
                let fy0 = 1.0 - fy;
                let row0 = j0 * gw;
                let row1 = (j0 + 1) * gw;
                for px in 0..fb_w {
                    let i0 = x_i0[px];
                    let fx = x_fx[px];
                    let fx0 = 1.0 - fx;
                    let w00 = fx0 * fy0;
                    let w10 = fx * fy0;
                    let w01 = fx0 * fy;
                    let w11 = fx * fy;
                    let k00 = row0 + i0;
                    let k10 = k00 + 1;
                    let k01 = row1 + i0;
                    let k11 = k01 + 1;
                    let cr = r_buf[k00] * w00 + r_buf[k10] * w10 + r_buf[k01] * w01 + r_buf[k11] * w11;
                    let cg = g_buf[k00] * w00 + g_buf[k10] * w10 + g_buf[k01] * w01 + g_buf[k11] * w11;
                    let cb = b_buf[k00] * w00 + b_buf[k10] * w10 + b_buf[k01] * w01 + b_buf[k11] * w11;
                    f.put_pixel(px, py, aces_u8(cr + 0.005), aces_u8(cg + 0.007), aces_u8(cb + 0.015));
                }
            }
        }

        if st.show_hud {
            let pal_s = match st.palette { 1 => "NeonRainbow", 2 => "CyberFire", 3 => "OceanBiolum", _ => "Aurora" };
            let qual = FluidState::tier_label(st.res_tier);
            let top = format!(
                "ArnsFluid (SMP Navier-Stokes {})  |  Palette:{}  |  AutoJets:{}  |  Vort:{:.1}",
                qual, pal_s, if st.auto_jets { "ON" } else { "OFF" }, st.vorticity
            );
            f.fill_rect(0, 0, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, 23, fb_w, 1, 122, 162, 247);
            let max_c = fb_w.saturating_sub(20) / 8;
            let clip = if top.len() > max_c { &top[..max_c] } else { &top };
            f.draw_str_8x8(10, 8, clip, 224, 232, 250, 1);

            let bot = "Left-Drag:Paint  Right-Drag:Push  U:Grid(320/640/720p/1080p)  1-4:Palette  A:AutoJets  +/-:Vort  C:Clear  Space:Pause  H:HUD  F12:SS  Esc:Quit";
            f.fill_rect(0, fb_h - 24, fb_w, 24, 10, 14, 24);
            f.fill_rect(0, fb_h - 24, fb_w, 1, 70, 95, 140);
            let bclip = if bot.len() > max_c { &bot[..max_c] } else { bot };
            f.draw_str_8x8(10, fb_h - 16, bclip, 158, 178, 214, 1);
        }

        let cx = st.prev_mx.clamp(4, (fb_w as i32) - 5) as usize;
        let cy = st.prev_my.clamp(4, (fb_h as i32) - 5) as usize;
        f.fill_rect(cx - 4, cy, 9, 1, 255, 255, 255);
        f.fill_rect(cx, cy - 4, 1, 9, 255, 255, 255);
    });
}
