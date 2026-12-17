//! **ArnsGalaxy** — Interactive 4-Core SMP Pure-Math 3D Volumetric Galaxy & Nebula Renderer.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use arns_render::{GalaxyParams, GalaxyPreset, Vec3, render_galaxy_pixel};
use crate::{fb, interrupts, mouse, ramfs};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const RES_LEVELS: [(usize, usize, &str); 5] = [
    (320, 180, "320x180 Fast"),
    (480, 270, "480x270 Balanced"),
    (640, 360, "640x360 High"),
    (960, 540, "960x540 Crisp"),
    (1280, 720, "1280x720 HD"),
];

struct GalaxyState {
    preset: u8,
    yaw: f32,
    pitch: f32,
    dist: f32,
    time: f32,
    exposure: f32,
    auto_orbit: bool,
    res_idx: usize,
    show_hud: bool,
    dirty: bool,
    rgb_buf: Vec<u8>,
    buf_w: usize,
    buf_h: usize,
    last_render_ms: u64,
    last_tick: u64,
    prev_left: bool,
    prev_mx: i32,
    prev_my: i32,
    toast: String,
    toast_until: u64,
    shot_count: u32,
}

impl GalaxyState {
    fn new() -> Self {
        Self {
            preset: 0,
            yaw: 0.45,
            pitch: 0.48,
            dist: 12.5,
            time: 0.0,
            exposure: 1.15,
            auto_orbit: true,
            res_idx: 1, // 480x270 smooth SMP realtime default
            show_hud: true,
            dirty: true,
            rgb_buf: Vec::new(),
            buf_w: 0,
            buf_h: 0,
            last_render_ms: 0,
            last_tick: 0,
            prev_left: false,
            prev_mx: 0,
            prev_my: 0,
            toast: String::new(),
            toast_until: 0,
            shot_count: 1,
        }
    }

    fn apply_preset(&mut self, idx: u8) {
        self.preset = idx % 4;
        match self.preset {
            0 => {
                self.yaw = 0.45;
                self.pitch = 0.48;
                self.dist = 12.5;
                self.exposure = 1.15;
            }
            1 => {
                self.yaw = 1.10;
                self.pitch = 0.30;
                self.dist = 13.8;
                self.exposure = 1.10;
            }
            2 => {
                self.yaw = 0.20;
                self.pitch = 0.15;
                self.dist = 9.5;
                self.exposure = 1.05;
            }
            _ => {
                self.yaw = 0.85;
                self.pitch = 0.22;
                self.dist = 13.0;
                self.exposure = 1.12;
            }
        }
        self.dirty = true;
    }

    fn build_params(&self) -> GalaxyParams {
        let cp = libm::cosf(self.pitch);
        let sp = libm::sinf(self.pitch);
        let cy = libm::cosf(self.yaw);
        let sy = libm::sinf(self.yaw);

        let cam_pos = Vec3::new(self.dist * cp * cy, self.dist * sp, self.dist * cp * sy);
        let cam_fwd = Vec3::new(-cam_pos.x, -cam_pos.y, -cam_pos.z).norm();
        let world_up = Vec3::new(0.0, 1.0, 0.0);
        let cam_right = cam_fwd.cross(world_up).norm();
        let cam_up = cam_right.cross(cam_fwd).norm();

        GalaxyParams {
            preset: GalaxyPreset::from_index(self.preset),
            cam_pos,
            cam_fwd,
            cam_right,
            cam_up,
            fov_tan: 0.62,
            time: self.time,
            exposure: self.exposure,
        }
    }
}

static STATE: Mutex<Option<GalaxyState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(arg: &str) {
    let mut st = GalaxyState::new();
    let a = arg.trim().to_ascii_lowercase();
    if a == "2" || a.contains("andromeda") {
        st.apply_preset(1);
    } else if a == "3" || a.contains("nebula") || a.contains("carina") {
        st.apply_preset(2);
    } else if a == "4" || a.contains("quasar") || a.contains("jet") {
        st.apply_preset(3);
    }
    st.last_tick = interrupts::ticks();
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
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
        DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b' | 'q' | 'Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            *guard = None;
            return;
        }
        DecodedKey::Unicode(' ') => {
            st.auto_orbit = !st.auto_orbit;
            st.dirty = true;
        }
        DecodedKey::Unicode('1') => st.apply_preset(0),
        DecodedKey::Unicode('2') => st.apply_preset(1),
        DecodedKey::Unicode('3') => st.apply_preset(2),
        DecodedKey::Unicode('4') => st.apply_preset(3),
        DecodedKey::Unicode('u' | 'U') => {
            st.res_idx = (st.res_idx + 1) % RES_LEVELS.len();
            st.dirty = true;
        }
        DecodedKey::Unicode('r' | 'R') => {
            let p = st.preset;
            st.apply_preset(p);
        }
        DecodedKey::Unicode('h' | 'H') => {
            st.show_hud = !st.show_hud;
            st.dirty = true;
        }
        DecodedKey::Unicode('a' | 'A') | DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            st.yaw -= 0.12;
            st.dirty = true;
        }
        DecodedKey::Unicode('d' | 'D') | DecodedKey::RawKey(KeyCode::ArrowRight) => {
            st.yaw += 0.12;
            st.dirty = true;
        }
        DecodedKey::Unicode('w' | 'W') | DecodedKey::RawKey(KeyCode::ArrowUp) => {
            st.pitch = (st.pitch + 0.10).clamp(-1.42, 1.42);
            st.dirty = true;
        }
        DecodedKey::Unicode('s' | 'S') | DecodedKey::RawKey(KeyCode::ArrowDown) => {
            st.pitch = (st.pitch - 0.10).clamp(-1.42, 1.42);
            st.dirty = true;
        }
        DecodedKey::Unicode('z' | 'Z' | '+' | '=') => {
            st.dist = (st.dist - 0.8).clamp(3.2, 26.0);
            st.dirty = true;
        }
        DecodedKey::Unicode('x' | 'X' | '-' | '_') => {
            st.dist = (st.dist + 0.8).clamp(3.2, 26.0);
            st.dirty = true;
        }
        DecodedKey::Unicode('e' | 'E') => {
            st.exposure = if st.exposure < 1.8 { st.exposure + 0.15 } else { 0.75 };
            st.dirty = true;
        }
        DecodedKey::Unicode('p' | 'P') => {
            if st.buf_w > 0 && st.buf_h > 0 && st.rgb_buf.len() >= st.buf_w * st.buf_h * 3 {
                let png = fb::encode_png_rgb888(st.buf_w, st.buf_h, &st.rgb_buf);
                let fname = format!("galaxy_{}.png", st.shot_count);
                st.shot_count += 1;
                ramfs::write(&fname, &png);
                st.toast = format!("Saved {} ({} KiB)", fname, png.len() / 1024);
                st.toast_until = interrupts::ticks() + interrupts::TIMER_HZ * 3;
                st.dirty = true;
            }
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let (mx, my, buttons) = mouse::state_hd();
    let left = (buttons & 1) != 0;

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    if left {
        if st.prev_left {
            let dx = mx - st.prev_mx;
            let dy = my - st.prev_my;
            if dx != 0 || dy != 0 {
                st.yaw += (dx as f32) * 0.008;
                st.pitch = (st.pitch + (dy as f32) * 0.008).clamp(-1.42, 1.42);
                st.dirty = true;
            }
        }
        st.prev_mx = mx;
        st.prev_my = my;
    }
    st.prev_left = left;

    let now = interrupts::ticks();
    if st.auto_orbit && now.wrapping_sub(st.last_tick) >= 2 {
        let dt = (now.wrapping_sub(st.last_tick) as f32) / (interrupts::TIMER_HZ as f32);
        st.last_tick = now;
        st.yaw += dt * 0.22;
        st.time += dt;
        st.dirty = true;
    }

    if !st.dirty {
        return;
    }
    st.dirty = false;

    let (rw, rh, res_lbl) = RES_LEVELS[st.res_idx];
    if st.rgb_buf.len() != rw * rh * 3 {
        st.rgb_buf.resize(rw * rh * 3, 0);
    }
    st.buf_w = rw;
    st.buf_h = rh;

    let params = st.build_params();
    let aspect = (rw as f32) / (rh as f32);
    let inv_w = 2.0 / (rw as f32);
    let inv_h = 2.0 / (rh as f32);

    let t0 = interrupts::ticks();
    let buf_ptr = st.rgb_buf.as_mut_ptr() as usize;
    crate::smp::parallel_for(rh, |y0, y1| {
        let base = buf_ptr as *mut u8;
        for py in y0..y1 {
            let v = 1.0 - (py as f32 + 0.5) * inv_h;
            let row_off = py * rw * 3;
            for px in 0..rw {
                let u = ((px as f32 + 0.5) * inv_w - 1.0) * aspect;
                let (r, g, b) = render_galaxy_pixel(u, v, px, py, &params);
                unsafe {
                    let p = base.add(row_off + px * 3);
                    *p = r;
                    *p.add(1) = g;
                    *p.add(2) = b;
                }
            }
        }
    });
    let elapsed_ticks = interrupts::ticks().wrapping_sub(t0);
    st.last_render_ms = (elapsed_ticks * 1000) / interrupts::TIMER_HZ.max(1);

    let preset_name = GalaxyPreset::from_index(st.preset).name();
    let n_cores = crate::smp::online_cpus();
    let hud_left = format!(
        "ArnsGalaxy 3D | {} | {} ({}C SMP, {}ms)",
        preset_name, res_lbl, n_cores, st.last_render_ms
    );
    let hud_right = format!(
        "Dist:{:.1} | Exp:{:.2} | {}",
        st.dist,
        st.exposure,
        if st.auto_orbit { "ORBIT" } else { "PAUSED" }
    );
    let show_hud = st.show_hud;
    let toast = if now < st.toast_until {
        Some(st.toast.as_str())
    } else {
        None
    };

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        crate::ui::ImageView::draw_rgb24(f, 0, 0, fb_w, fb_h, rw, rh, &st.rgb_buf, crate::ui::ImageFit::Cover, false);

        if show_hud {
            let theme = &crate::ui::TOKYO_NIGHT;
            crate::ui::draw_top_bar(f, 26, &hud_left, Some(&hud_right), theme);
            let bot_y = fb_h.saturating_sub(24);
            crate::ui::gdi::fill_rect_alpha(f, 0, bot_y, fb_w, 24, theme.bar, 210);
            f.draw_str_8x8(
                10,
                bot_y + 8,
                "1-4:Presets  Drag/WASD:Orbit  Z/X:Zoom  Space:Pause  U:Res  R:Reset  E:Exp  P:PNG  H:HUD  Esc:Quit",
                195,
                215,
                245,
                1,
            );
        }

        if let Some(msg) = toast {
            let tw = (msg.len() * 8 + 24).min(fb_w);
            let tx = (fb_w.saturating_sub(tw)) / 2;
            crate::ui::gdi::fill_rect_alpha(f, tx, 36, tw, 24, (20, 42, 30), 230);
            f.draw_rect_outline(tx, 36, tw, 24, 90, 220, 150);
            f.draw_str_8x8(tx + 12, 44, msg, 140, 255, 190, 1);
        }
    });
}
