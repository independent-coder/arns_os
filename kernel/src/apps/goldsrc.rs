//! **ArnsGoldSrc Kernel SMP App** — Ring 0 6-Core Parallel True-3D GoldSrc (BSP v30 / WAD3) Engine.
//!
//! Powered by `crates/arns_goldsrc` with:
//! - Real GoldSrc BSP v30 PVS (`LUMP_VISIBILITY` RLE) + bilinear 24-bit RGB lightmaps
//! - Lock-free `smp::parallel_for` band-parallel 3D rasterization across all CPU cores
//! - Zero-syscall direct framebuffer presentation + `arns_ui` HEV Suit HUD
//! - Hotkeys: `WASD` Move, Mouse/Arrows 3D Look, `Space` Jump, `Ctrl/C` Crouch, `Shift` Sprint,
//!   `V` Noclip, `F` Flashlight, `U` Cycle Resolution, `R` Reset Camera, `Esc` Quit.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;

use arns_goldsrc::{
    GoldSrcEngine, HlSfx, Input3D, ModelBank, StudioModel, Wad3, finish_frame_overlay, raster_band,
};
use crate::{ac97, fb, fs, interrupts, mouse, println};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const RES_MODES: &[(usize, usize)] = &[
    (480, 270),
    (640, 360),
    (960, 540),
    (1280, 720),
    (1920, 1080),
];

struct GoldSrcState {
    engine: GoldSrcEngine,
    wad_cache: Option<Wad3>,
    model_bank: ModelBank,
    game_dir: String,
    map_dir: String,
    fb_buf: Vec<u32>,
    audio_buf: Vec<i16>,
    cur_w: usize,
    cur_h: usize,
    res_idx: usize,
    last_tick: u64,
    fps_tick: u64,
    fps_frames: u32,
    prev_mx: i32,
    prev_my: i32,
    k_fwd: bool,
    k_back: bool,
    k_left: bool,
    k_right: bool,
    k_look_l: bool,
    k_look_r: bool,
    k_look_u: bool,
    k_look_d: bool,
    k_jump: bool,
    k_crouch: bool,
    k_sprint: bool,
    use_queued: bool,
    weapon_queued: Option<u8>,
    exit_requested: bool,
}

static STATE: Mutex<Option<GoldSrcState>> = Mutex::new(None);

#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    start_with_args("");
}

pub fn start_with_args(args: &str) {
    let mut bsp_path: Option<String> = None;
    let mut wad_paths: Vec<String> = Vec::new();
    let mut game_dir: Option<String> = None;
    let mut map_short: Option<String> = None;

    for tok in args.split_whitespace() {
        let is_wad = tok.len() >= 4 && tok[tok.len() - 4..].eq_ignore_ascii_case(".wad");
        let is_bsp = tok.len() >= 4 && tok[tok.len() - 4..].eq_ignore_ascii_case(".bsp");
        if is_wad {
            wad_paths.push(String::from(tok));
        } else if is_bsp {
            bsp_path = Some(String::from(tok));
        } else if game_dir.is_none() && (tok.contains('/') || tok.eq_ignore_ascii_case("valve")) {
            let trimmed = tok.trim_end_matches('/');
            game_dir = Some(String::from(trimmed));
        } else if map_short.is_none() {
            map_short = Some(String::from(tok));
        }
    }

    // Auto-detect parent `valve/` game directory when passing `.../maps/c1a0.bsp`
    if game_dir.is_none() {
        if let Some(ref bp) = bsp_path {
            if let Some(pos) = bp.rfind("/maps/") {
                game_dir = Some(String::from(&bp[..pos]));
            }
        }
    }

    // If a `valve/` game directory is provided (e.g. `hl /fat/valve [c1a0]`), auto-resolve WAD3s & map!
    if let Some(ref gd) = game_dir {
        if wad_paths.is_empty() {
            for wname in ["halflife.wad", "liquids.wad", "xeno.wad", "decals.wad"] {
                wad_paths.push(format!("{}/{}", gd, wname));
            }
        }
        if bsp_path.is_none() {
            if let Some(ref ms) = map_short {
                bsp_path = Some(format!("{}/maps/{}.bsp", gd, ms));
            } else {
                // Default Half-Life start map: try c1a0.bsp then c0a0.bsp
                let c1 = format!("{}/maps/c1a0.bsp", gd);
                let c0 = format!("{}/maps/c0a0.bsp", gd);
                if fs::read_any(&c1).is_ok() {
                    bsp_path = Some(c1);
                } else {
                    bsp_path = Some(c0);
                }
            }
        }
    } else if bsp_path.is_none() {
        // Fallback: if user just typed `hl c1a0`, check `valve/maps/c1a0.bsp` and `/fat/valve/maps/c1a0.bsp`
        if let Some(ref ms) = map_short {
            for prefix in ["/fat/valve", "valve", "/ntfs/valve"] {
                let cand = format!("{}/maps/{}.bsp", prefix, ms);
                if fs::read_any(&cand).is_ok() {
                    bsp_path = Some(cand);
                    for wname in ["halflife.wad", "liquids.wad", "xeno.wad"] {
                        wad_paths.push(format!("{}/{}", prefix, wname));
                    }
                    break;
                }
            }
        }
    }

    let mut wad_cache: Option<Wad3> = None;
    let mut model_bank = ModelBank::new();
    let mut map_dir = String::new();
    let game_dir_str = game_dir.unwrap_or_default();

    let engine = if let Some(ref bp) = bsp_path {
        if let Some(slash) = bp.rfind('/') {
            map_dir.push_str(&bp[..=slash]);
        }
        println!("[goldsrc] SMP Kernel 3D | Loading BSP '{}'...", bp);
        let mut combined_wad = Wad3::empty();
        let mut loaded_wads = 0usize;
        for wp in &wad_paths {
            if let Ok(b) = fs::read_any(wp) {
                if let Ok(cnt) = combined_wad.merge_from(&b) {
                    println!("[goldsrc] Loaded WAD3 '{}' ({} textures)", wp, cnt);
                    loaded_wads += 1;
                }
            }
        }
        if loaded_wads > 0 {
            wad_cache = Some(combined_wad);
        }
        match fs::read_any(bp) {
            Ok(bsp_bytes) => {
                let short = bp.rsplit('/').next().unwrap_or(bp);
                match GoldSrcEngine::from_bsp_with_wad(&bsp_bytes, short, wad_cache.as_ref()) {
                    Ok(mut eng) => {
                        load_map_models(&game_dir_str, &eng.map, &mut model_bank);
                        let wav_cnt = load_game_wavs(&game_dir_str, &mut eng.audio);
                        println!(
                            "[goldsrc] Loaded '{}' ({} faces, {} brush, {} .mdl, {} .wav)",
                            eng.map.name,
                            eng.map.faces.len(),
                            eng.map.entities.len(),
                            model_bank.len(),
                            wav_cnt
                        );
                        eng
                    }
                    Err(e) => {
                        println!("[goldsrc] BSP parse error ({}), launching 3D demo chamber.", e);
                        GoldSrcEngine::new_demo()
                    }
                }
            }
            Err(e) => {
                println!("[goldsrc] Cannot read '{}' ({}), launching 3D demo chamber.", bp, e);
                GoldSrcEngine::new_demo()
            }
        }
    } else {
        GoldSrcEngine::new_demo()
    };

    let (fb_w, fb_h) = fb::dimensions();
    let res_idx = 2usize; // Default 960x540 (super crisp & 60 FPS across 6 cores!)
    let (rw, rh) = RES_MODES[res_idx];
    let cur_w = rw.min(fb_w.max(320)).max(320);
    let cur_h = rh.min(fb_h.max(200)).max(200);
    let now = interrupts::ticks();
    let (mx0, my0, _) = mouse::state();

    ac97::start_live_stream("ArnsGoldSrc 3D");

    *STATE.lock() = Some(GoldSrcState {
        engine,
        wad_cache,
        model_bank,
        game_dir: game_dir_str,
        map_dir,
        fb_buf: vec![0u32; cur_w * cur_h],
        audio_buf: vec![0i16; 2400 * 2],
        cur_w,
        cur_h,
        res_idx,
        last_tick: now,
        fps_tick: now,
        fps_frames: 0,
        prev_mx: mx0,
        prev_my: my0,
        k_fwd: false,
        k_back: false,
        k_left: false,
        k_right: false,
        k_look_l: false,
        k_look_r: false,
        k_look_u: false,
        k_look_d: false,
        k_jump: false,
        k_crouch: false,
        k_sprint: false,
        use_queued: false,
        weapon_queued: None,
        exit_requested: false,
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_event(ev: KeyEvent) {
    let down = ev.state == KeyState::Down;
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };
    match ev.code {
        KeyCode::Escape if down => st.exit_requested = true,
        KeyCode::W => st.k_fwd = down,
        KeyCode::S => st.k_back = down,
        KeyCode::A => st.k_left = down,
        KeyCode::D => st.k_right = down,
        KeyCode::Q | KeyCode::ArrowLeft => st.k_look_l = down,
        KeyCode::ArrowRight => st.k_look_r = down,
        KeyCode::E if down => st.use_queued = true,
        KeyCode::ArrowUp => st.k_look_u = down,
        KeyCode::ArrowDown => st.k_look_d = down,
        KeyCode::Spacebar => st.k_jump = down,
        KeyCode::LControl | KeyCode::RControl | KeyCode::C => st.k_crouch = down,
        KeyCode::LShift | KeyCode::RShift => st.k_sprint = down,
        KeyCode::Key1 if down => st.weapon_queued = Some(1),
        KeyCode::Key2 if down => st.weapon_queued = Some(2),
        KeyCode::Key3 if down => st.weapon_queued = Some(3),
        KeyCode::Key4 if down => st.weapon_queued = Some(4),
        KeyCode::V if down => st.engine.noclip = !st.engine.noclip,
        KeyCode::F if down => st.engine.toggle_flashlight(),
        KeyCode::R if down => st.engine.reset_camera(),
        KeyCode::U if down => {
            let (fb_w, fb_h) = fb::dimensions();
            st.res_idx = (st.res_idx + 1) % RES_MODES.len();
            let (rw, rh) = RES_MODES[st.res_idx];
            st.cur_w = rw.min(fb_w.max(320)).max(320);
            st.cur_h = rh.min(fb_h.max(200)).max(200);
            st.fb_buf.resize(st.cur_w * st.cur_h, 0);
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        ACTIVE.store(false, Ordering::Relaxed);
        return;
    };

    if st.exit_requested {
        *guard = None;
        drop(guard);
        ACTIVE.store(false, Ordering::Relaxed);
        fb::clear(0, 0, 0);
        return;
    }

    let now = interrupts::ticks();
    let dt_ticks = now.saturating_sub(st.last_tick).max(1);
    st.last_tick = now;
    let dt = (dt_ticks as f32 / interrupts::TIMER_HZ as f32).clamp(0.002, 0.1);

    let (mx, my, btns) = mouse::state();
    let mdx = mx - st.prev_mx;
    let mdy = my - st.prev_my;
    st.prev_mx = mx;
    st.prev_my = my;

    let use_action = st.use_queued;
    st.use_queued = false;
    let weapon_select = st.weapon_queued.take();

    let inp = Input3D {
        forward: st.k_fwd,
        backward: st.k_back,
        strafe_left: st.k_left,
        strafe_right: st.k_right,
        look_left: st.k_look_l,
        look_right: st.k_look_r,
        look_up: st.k_look_u,
        look_down: st.k_look_d,
        jump: st.k_jump,
        crouch: st.k_crouch,
        sprint: st.k_sprint,
        attack: (btns & 1) != 0,
        use_action,
        weapon_select,
        mouse_dx: mdx,
        mouse_dy: mdy,
    };

    st.engine.tick(&inp, dt);

    // Stream polyphonic 48 kHz WAV SFX to AC'97
    if st.engine.audio.has_active_voices() {
        let frames = ((dt * 48_000.0) as usize).clamp(480, 2400);
        let slice = &mut st.audio_buf[..frames * 2];
        st.engine.audio.mix_stereo_48k(slice);
        ac97::push_live_pcm_48k(slice);
    }
    ac97::poll();

    // Handle automatic level transition (`trigger_changelevel` + exact `info_landmark` coords!)
    if let Some(tr) = st.engine.pending_changelevel.take() {
        let next_path = format!("{}{}.bsp", st.map_dir, tr.next_map);
        if let Ok(bsp_bytes) = fs::read_any(&next_path) {
            let short = format!("{}.bsp", tr.next_map);
            if let Ok(mut next_eng) = GoldSrcEngine::from_bsp_with_wad(&bsp_bytes, &short, st.wad_cache.as_ref()) {
                next_eng.apply_landmark(&tr);
                next_eng.health = st.engine.health;
                next_eng.suit = st.engine.suit;
                next_eng.weapon = st.engine.weapon;
                next_eng.owned_weapons = st.engine.owned_weapons;
                next_eng.ammo_9mm = st.engine.ammo_9mm;
                next_eng.ammo_shells = st.engine.ammo_shells;
                next_eng.kills = st.engine.kills;
                next_eng.flashlight = st.engine.flashlight;
                next_eng.fps = st.engine.fps;
                core::mem::swap(&mut next_eng.audio, &mut st.engine.audio);
                load_map_models(&st.game_dir, &next_eng.map, &mut st.model_bank);
                next_eng.set_msg(&format!("ENTERED {}", tr.next_map));
                st.engine = next_eng;
            }
        } else {
            st.engine.set_msg(&format!("MISSING {}.BSP", tr.next_map));
        }
    }

    let cur_w = st.cur_w;
    let cur_h = st.cur_h;
    if st.fb_buf.len() < cur_w * cur_h {
        st.fb_buf.resize(cur_w * cur_h, 0);
    }

    // Stage 1: PVS + frustum culling + screen-space triangle projection (BSP + `.mdl`)
    let (cam, play_h) = st.engine.prepare_frame(&st.model_bank, cur_w, cur_h);

    // Stage 2: Lock-free 6-core SMP band-parallel 3D rasterization!
    {
        let map = &st.engine.map;
        let models = &st.model_bank;
        let tris = &st.engine.rbuf.tris;
        let mdl_tris = &st.engine.rbuf.mdl_tris;
        let fb_ptr = st.fb_buf.as_mut_ptr() as usize;
        let z_ptr = st.engine.rbuf.z_buf.as_mut_ptr() as usize;

        crate::smp::parallel_for(play_h, |y0, y1| {
            let count = (y1 - y0) * cur_w;
            let fb_band = unsafe {
                core::slice::from_raw_parts_mut((fb_ptr as *mut u32).add(y0 * cur_w), count)
            };
            let z_band = unsafe {
                core::slice::from_raw_parts_mut((z_ptr as *mut u16).add(y0 * cur_w), count)
            };
            raster_band(map, models, &cam, tris, mdl_tris, fb_band, z_band, cur_w, play_h, y0, y1);
        });
    }

    // Stage 3: Real 3D `.mdl` weapon viewmodel + Crosshair + arns_ui HEV Suit HUD
    let hud = arns_goldsrc::Hud3D {
        map_name: &st.engine.map.name,
        weapon_name: st.engine.weapon.name(),
        ammo: st.engine.current_ammo(),
        health: st.engine.health,
        suit: st.engine.suit,
        kills: st.engine.kills,
        noclip: st.engine.noclip,
        flashlight: st.engine.flashlight,
        dead: st.engine.dead,
        faces_drawn: st.engine.faces_drawn,
        total_faces: st.engine.map.faces.len() as u32,
        fps: st.engine.fps,
        pos: st.engine.feet,
        msg: if st.engine.msg_timer > 0.0 { &st.engine.msg } else { "" },
    };
    finish_frame_overlay(
        &mut st.fb_buf,
        &mut st.engine.rbuf.z_buf,
        cur_w,
        cur_h,
        play_h,
        &st.model_bank,
        &cam,
        &hud,
    );

    // Stage 4: Parallel SMP direct blit to kernel framebuffer (zero syscall overhead!)
    let src = &st.fb_buf;
    fb::with_fb_no_present(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        if f.is_u32_fb() {
            let stride = f.stride();
            let is_bgr = f.pack_rgb(0xFF, 0, 0) == 0x00FF0000;
            if let Some(dst) = f.backbuffer_u32_mut() {
                let dst_ptr = dst.as_mut_ptr() as usize;
                if cur_w == fb_w && cur_h == fb_h && is_bgr {
                    crate::smp::parallel_for(fb_h, |y0, y1| {
                        let base = dst_ptr as *mut u32;
                        for y in y0..y1 {
                            unsafe {
                                core::ptr::copy_nonoverlapping(
                                    src.as_ptr().add(y * cur_w),
                                    base.add(y * stride),
                                    cur_w,
                                );
                            }
                        }
                    });
                } else {
                    crate::smp::parallel_for(fb_h, |y0, y1| {
                        let base = dst_ptr as *mut u32;
                        for py in y0..y1 {
                            let sy = (py * cur_h) / fb_h;
                            let srow = sy * cur_w;
                            let drow = py * stride;
                            for px in 0..fb_w {
                                let sx = (px * cur_w) / fb_w;
                                let rgb = src[srow + sx];
                                let col = if is_bgr {
                                    rgb & 0x00FF_FFFF
                                } else {
                                    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
                                };
                                unsafe { *base.add(drow + px) = col; }
                            }
                        }
                    });
                }
            }
        } else {
            let stride = f.stride();
            let (dst_bytes, bpp, is_rgb) = f.backbuffer_bytes_mut();
            if bpp == 3 {
                let dst_ptr = dst_bytes.as_mut_ptr() as usize;
                let row_bytes = stride * 3;
                crate::smp::parallel_for(fb_h, |y0, y1| {
                    let base = dst_ptr as *mut u8;
                    for py in y0..y1 {
                        let sy = (py * cur_h) / fb_h;
                        let srow = sy * cur_w;
                        let mut d = unsafe { base.add(py * row_bytes) };
                        let step_x = ((cur_w as u64) << 16) / fb_w.max(1) as u64;
                        let mut fx = 0u64;
                        for _ in 0..fb_w {
                            let sx = ((fx >> 16) as usize).min(cur_w - 1);
                            fx += step_x;
                            let rgb = src[srow + sx];
                            let r = ((rgb >> 16) & 0xFF) as u8;
                            let g = ((rgb >> 8) & 0xFF) as u8;
                            let b = (rgb & 0xFF) as u8;
                            unsafe {
                                if is_rgb {
                                    *d = r;
                                    *d.add(1) = g;
                                    *d.add(2) = b;
                                } else {
                                    *d = b;
                                    *d.add(1) = g;
                                    *d.add(2) = r;
                                }
                                d = d.add(3);
                            }
                        }
                    }
                });
            } else {
                for py in 0..fb_h {
                    let sy = (py * cur_h) / fb_h;
                    let srow = sy * cur_w;
                    for px in 0..fb_w {
                        let sx = (px * cur_w) / fb_w;
                        let rgb = src[srow + sx];
                        f.put_pixel(px, py, ((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8);
                    }
                }
            }
        }
        f.present();
    });

    // FPS counter (updated every 0.5 s)
    st.fps_frames += 1;
    let elapsed_ticks = now.saturating_sub(st.fps_tick);
    if elapsed_ticks >= (interrupts::TIMER_HZ / 2) {
        st.engine.fps = ((st.fps_frames as u64 * interrupts::TIMER_HZ) / elapsed_ticks.max(1)) as u32;
        st.fps_frames = 0;
        st.fps_tick = now;
    }
}

/// Load any `.mdl` StudioModel v10 files referenced by `map.point_entities` + first-person `v_*.mdl` weapons!
fn load_map_models(game_dir: &str, map: &arns_goldsrc::BspMap, bank: &mut ModelBank) {
    // Always preload first-person 3D weapon viewmodels (`v_crowbar`, `v_9mmhandgun`, `v_shotgun`, `v_9mmar`)
    for vp in [
        "models/v_crowbar.mdl",
        "models/v_9mmhandgun.mdl",
        "models/v_shotgun.mdl",
        "models/v_9mmar.mdl",
    ] {
        load_one_mdl(game_dir, vp, bank);
    }
    for pent in &map.point_entities {
        load_one_mdl(game_dir, &pent.model_path, bank);
    }
}

fn load_one_mdl(game_dir: &str, rel_path: &str, bank: &mut ModelBank) {
    if bank.get_index(rel_path).is_some() {
        return;
    }
    let full = if game_dir.is_empty() {
        String::from(rel_path)
    } else {
        format!("{}/{}", game_dir, rel_path)
    };
    let Ok(bytes) = fs::read_any(&full) else {
        return;
    };
    let tex_bytes = if let Some(stem) = full.strip_suffix(".mdl") {
        fs::read_any(&format!("{}t.mdl", stem))
            .or_else(|_| fs::read_any(&format!("{}T.mdl", stem)))
            .ok()
    } else {
        None
    };
    if let Ok(mdl) = StudioModel::parse(&bytes, tex_bytes.as_deref()) {
        bank.insert(String::from(rel_path), mdl);
    }
}

/// Load real Half-Life `.wav` sounds from `<game_dir>/sound/...` if present (procedural fallbacks otherwise).
fn load_game_wavs(game_dir: &str, audio: &mut arns_goldsrc::GoldSrcAudio) -> usize {
    let mut loaded = 0usize;
    for &id in HlSfx::ALL {
        for &rel in id.sound_paths() {
            let full = if game_dir.is_empty() {
                String::from(rel)
            } else {
                format!("{}/{}", game_dir, rel)
            };
            if let Ok(bytes) = fs::read_any(&full) {
                if audio.load_wav(id, &bytes) {
                    loaded += 1;
                    break;
                }
            }
        }
    }
    loaded
}
