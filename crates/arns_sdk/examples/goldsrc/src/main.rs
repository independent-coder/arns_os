//! **ArnsGoldSrc Ring 3** (`goldsrc.elf`) — 100% Pure-Rust `#![no_std]` True-3D BSP v30 / WAD3 Engine.
//!
//! Usage in ArnsOS shell:
//!   `exec goldsrc.elf`                              -> built-in 3D multi-story Test Chamber
//!   `exec goldsrc.elf /fat/c1a0.bsp`                -> loads real Half-Life BSP v30 map
//!   `exec goldsrc.elf /fat/c1a0.bsp /fat/halflife.wad` -> loads BSP + external WAD3 textures
//!
//! Controls:
//!   WASD          : Move / Strafe
//!   Mouse / Arrows: Full 3D Look (Yaw + Pitch)
//!   Space         : Jump (or Fly Up in Noclip)
//!   Ctrl / C      : Crouch (or Fly Down in Noclip)
//!   Shift         : Sprint
//!   Click / E     : Swing Crowbar
//!   F             : Toggle HEV Flashlight
//!   V             : Toggle Noclip (3D Free-Fly)
//!   U             : Cycle Internal Resolution (480x270 -> 640x360 -> 960x540 -> 1280x720 -> 1920x1080)
//!   Esc           : Quit cleanly to shell

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use arns_goldsrc::{GoldSrcEngine, Input3D, VIEW_H, VIEW_W};

arns_sdk::entry!(main);

fn main() -> i32 {
    let cli = arns_sdk::args();
    let mut bsp_path: Option<&str> = None;
    let mut wad_path: Option<&str> = None;
    for tok in cli.split_whitespace() {
        let lower_wad = tok.len() >= 4 && tok[tok.len() - 4..].eq_ignore_ascii_case(".wad");
        let lower_bsp = tok.len() >= 4 && tok[tok.len() - 4..].eq_ignore_ascii_case(".bsp");
        if lower_wad {
            wad_path = Some(tok);
        } else if lower_bsp || bsp_path.is_none() {
            bsp_path = Some(tok);
        } else if wad_path.is_none() {
            wad_path = Some(tok);
        }
    }

    let mut engine = if let Some(path) = bsp_path {
        arns_sdk::println!("[goldsrc.elf] Ring 3 PID={} | Loading BSP '{}'...", arns_sdk::getpid(), path);
        let wad_bytes = wad_path.and_then(|wp| {
            arns_sdk::println!("[goldsrc.elf] Loading WAD3 '{}'...", wp);
            arns_sdk::File::open(wp).and_then(|f| f.read_all()).ok()
        });
        match arns_sdk::File::open(path).and_then(|f| f.read_all()) {
            Ok(bytes) => {
                let short_name = path.rsplit('/').next().unwrap_or(path);
                match GoldSrcEngine::from_bsp_bytes(&bytes, short_name, wad_bytes.as_deref()) {
                    Ok(eng) => {
                        arns_sdk::println!(
                            "[goldsrc.elf] Loaded '{}' ({} faces, {} textures, {} KiB lightmaps)",
                            eng.map.name,
                            eng.map.faces.len(),
                            eng.map.textures.len(),
                            eng.map.lightmaps.len() / 1024
                        );
                        eng
                    }
                    Err(e) => {
                        arns_sdk::println!("[goldsrc.elf] BSP parse error ({}), launching 3D demo chamber.", e);
                        GoldSrcEngine::new_demo()
                    }
                }
            }
            Err(e) => {
                arns_sdk::println!("[goldsrc.elf] Cannot open '{}' (err {}), launching 3D demo chamber.", path, e);
                GoldSrcEngine::new_demo()
            }
        }
    } else {
        arns_sdk::println!(
            "[goldsrc.elf] Ring 3 PID={} | Built-in 3D Test Chamber (pass a .bsp [+ .wad] path to load a real Half-Life map)",
            arns_sdk::getpid()
        );
        GoldSrcEngine::new_demo()
    };

    arns_sdk::println!("[goldsrc.elf] Controls: WASD Move | Mouse/Arrows 3D Look | Space Jump | V Noclip | F Flashlight | U Res | Esc Quit");
    arns_sdk::audio_start("ArnsGoldSrc Ring3");

    // Pre-synthesize a crisp crowbar whoosh SFX (~70 ms at 48 kHz stereo)
    let mut swing_pcm = vec![0i16; 3360 * 2];
    let mut rng: u32 = 0xC40B_A801;
    for i in 0..3360usize {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = ((rng >> 16) as i16) as i32;
        let t = i as i32;
        let env = if t < 800 { t * 256 / 800 } else { (3360 - t) * 256 / 2560 };
        let s = ((noise * env) >> 12).clamp(-16000, 16000) as i16;
        swing_pcm[i * 2] = s;
        swing_pcm[i * 2 + 1] = s;
    }

    const RES_MODES: &[(usize, usize)] = &[
        (480, 270),
        (640, 360),
        (960, 540),
        (1280, 720),
        (1920, 1080),
    ];
    let (fb_w, fb_h) = arns_sdk::fb_info();
    let mut res_idx = 0usize;
    let mut cur_w = VIEW_W.min(fb_w).max(320);
    let mut cur_h = VIEW_H.min(fb_h).max(200);
    let mut fb = vec![0u32; cur_w * cur_h];

    let mut keys = [false; 128];
    let mut ext_prefix = false;
    let (mut prev_mx, mut prev_my, _) = arns_sdk::mouse_state();

    let mut last_ms = arns_sdk::uptime_ms();
    let mut fps_timer = last_ms;
    let mut fps_frames = 0u32;

    loop {
        loop {
            let sc = arns_sdk::read_scancode();
            if sc == 0 {
                break;
            }
            if sc == 0xE0 {
                ext_prefix = true;
                continue;
            }
            let released = (sc & 0x80) != 0;
            let code = (sc & 0x7F) as usize;
            if !ext_prefix {
                keys[code] = !released;
                if !released {
                    match code {
                        0x01 => {
                            arns_sdk::println!("[goldsrc.elf] Clean exit.");
                            return 0;
                        }
                        0x2F => engine.noclip = !engine.noclip,          // V: Noclip
                        0x21 => engine.flashlight = !engine.flashlight,  // F: Flashlight
                        0x16 => {
                            // U: Cycle internal resolution
                            res_idx = (res_idx + 1) % RES_MODES.len();
                            let (rw, rh) = RES_MODES[res_idx];
                            cur_w = rw.min(fb_w).max(320);
                            cur_h = rh.min(fb_h).max(200);
                            fb.resize(cur_w * cur_h, 0);
                        }
                        _ => {}
                    }
                }
            } else {
                keys[code] = !released;
                ext_prefix = false;
            }
        }

        let (mx, my, btns) = arns_sdk::mouse_state();
        let mouse_dx = mx - prev_mx;
        let mouse_dy = my - prev_my;
        prev_mx = mx;
        prev_my = my;

        let input = Input3D {
            forward: keys[0x11],                // W
            backward: keys[0x1F],               // S
            strafe_left: keys[0x1E],            // A
            strafe_right: keys[0x20],           // D
            look_left: keys[0x10] || keys[0x4B],// Q / Left
            look_right: keys[0x12] || keys[0x4D],// E / Right
            look_up: keys[0x48],                // Up
            look_down: keys[0x50],              // Down
            jump: keys[0x39],                   // Space
            crouch: keys[0x1D] || keys[0x2E],   // Ctrl / C
            sprint: keys[0x2A] || keys[0x36],   // LShift / RShift
            attack: (btns & 1) != 0,            // Left Click
            use_action: keys[0x12],             // E: Use
            weapon_select: None,
            mouse_dx,
            mouse_dy,
        };

        let now = arns_sdk::uptime_ms();
        let dt_ms = now.saturating_sub(last_ms).clamp(1, 100);
        last_ms = now;

        if engine.tick(&input, (dt_ms as f32) * 0.001) {
            arns_sdk::audio_push_pcm(&swing_pcm);
        }

        engine.render_at(&mut fb, cur_w, cur_h);
        arns_sdk::fb_blit_centered(&fb, cur_w, cur_h);

        fps_frames += 1;
        if now.saturating_sub(fps_timer) >= 500 {
            let elapsed = now.saturating_sub(fps_timer).max(1);
            engine.fps = ((fps_frames as u64 * 1000) / elapsed) as u32;
            fps_frames = 0;
            fps_timer = now;
        }

        let frame_ms = arns_sdk::uptime_ms().saturating_sub(now);
        if frame_ms < 15 {
            arns_sdk::sleep_ms(15 - frame_ms);
        }
    }
}
