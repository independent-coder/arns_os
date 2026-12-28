//! **ArnsDoom Ring 3** (`doom.elf`) — 100% Pure-Rust `#![no_std]` ELF64 Userspace Binary.
//!
//! Usage in ArnsOS shell:
//!   `exec doom.elf`                     -> runs built-in multi-sector E1M1-DEMO arena
//!   `exec doom.elf /fat/doom1.wad`      -> loads real IWAD/PWAD (first map, e.g. E1M1)
//!   `exec doom.elf /fat/doom1.wad E1M2` -> loads specific map from WAD
//!
//! Controls:
//!   WASD / Arrows : Move / Strafe / Turn
//!   Mouse / Q-E   : Turn (Left click / Space / Ctrl = Fire)
//!   Shift         : Sprint
//!   F             : Use / Open Door
//!   Tab / M       : Toggle Automap
//!   Esc           : Quit cleanly to shell

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec;
use arns_doom::{DoomEngine, InputState, VIEW_H, VIEW_W};

arns_sdk::entry!(main);

fn main() -> i32 {
    let cli = arns_sdk::args();
    let mut parts = cli.split_whitespace();
    let wad_path = parts.next();
    let map_arg = parts.next();

    let mut engine = if let Some(path) = wad_path {
        arns_sdk::println!("[doom.elf] Ring 3 PID={} | Loading WAD '{}'...", arns_sdk::getpid(), path);
        match arns_sdk::File::open(path).and_then(|f| f.read_all()) {
            Ok(bytes) => match DoomEngine::from_wad_bytes(bytes, map_arg) {
                Ok(eng) => {
                    arns_sdk::println!(
                        "[doom.elf] Loaded map '{}' ({} sectors, {} linedefs, {} textures, {} sprites, {} SFX, music={})",
                        eng.map.name,
                        eng.map.sectors.len(),
                        eng.map.linedefs.len(),
                        eng.wad.textures.len(),
                        eng.wad.sprites.len(),
                        eng.audio.sfx_count(),
                        if eng.audio.has_music() { "ON" } else { "OFF" }
                    );
                    eng
                }
                Err(e) => {
                    arns_sdk::println!("[doom.elf] WAD parse error ({}), launching built-in demo.", e);
                    DoomEngine::new_demo()
                }
            },
            Err(e) => {
                arns_sdk::println!("[doom.elf] Cannot open '{}' (err {}), launching built-in demo.", path, e);
                DoomEngine::new_demo()
            }
        }
    } else {
        arns_sdk::println!(
            "[doom.elf] Ring 3 PID={} | Built-in E1M1-DEMO (pass a .WAD path to load a real WAD)",
            arns_sdk::getpid()
        );
        DoomEngine::new_demo()
    };

    arns_sdk::println!("[doom.elf] Controls: WASD/Arrows Move | Mouse/Q-E Turn | Space/Click Fire | 1-4 Weapons | F Use | R Retry | U Res | N Music | Tab/M Map | Esc Quit");
    arns_sdk::audio_start("ArnsDoom Ring3");

    // Reusable stereo 48 kHz PCM buffer for real-time WAD MUS music + DS* SFX mixing
    let mut audio_buf = vec![0i16; 4800 * 2];

    const RES_MODES: &[(usize, usize)] = &[
        (320, 200),
        (640, 400),
        (960, 600),
        (1280, 720),
        (1920, 1080),
    ];
    let (fb_w, fb_h) = arns_sdk::fb_info();
    let mut res_idx = 0usize;
    let mut cur_w = VIEW_W;
    let mut cur_h = VIEW_H;
    let mut fb = vec![0u32; cur_w * cur_h];
    let mut keys = [false; 128];
    let mut ext_prefix = false;
    let mut prev_mx = arns_sdk::mouse_state().0;

    let mut last_ms = arns_sdk::uptime_ms();
    let mut fps_timer = last_ms;
    let mut fps_frames = 0u32;

    loop {
        let mut use_pressed = false;
        let mut restart_pressed = false;
        let mut weapon_select: Option<u8> = None;

        // Drain PS/2 Set-1 scancodes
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
                            arns_sdk::println!("[doom.elf] Clean exit.");
                            return 0;
                        }
                        0x02 => weapon_select = Some(1),                 // 1: Fist
                        0x03 => weapon_select = Some(2),                 // 2: Pistol
                        0x04 => weapon_select = Some(3),                 // 3: Shotgun
                        0x05 => weapon_select = Some(4),                 // 4: Chaingun
                        0x0F | 0x32 => engine.automap = !engine.automap, // Tab or M
                        0x31 => engine.audio.music.enabled = !engine.audio.music.enabled, // N: Toggle MUS music
                        0x13 => restart_pressed = true,                  // R: Retry after death/win
                        0x21 => use_pressed = true,                      // F: Use / Open Door
                        0x16 => {
                            // U: cycle internal resolution up to current display dimensions (max 1080p)
                            res_idx = (res_idx + 1) % RES_MODES.len();
                            let (rw, rh) = RES_MODES[res_idx];
                            cur_w = rw.min(fb_w as usize).max(320);
                            cur_h = rh.min(fb_h as usize).max(200);
                            fb.resize(cur_w * cur_h, 0);
                        }
                        _ => {}
                    }
                }
            } else {
                // Extended arrow keys (0x48 Up, 0x50 Down, 0x4B Left, 0x4D Right)
                keys[code] = !released;
                ext_prefix = false;
            }
        }

        let (mx, _my, btns) = arns_sdk::mouse_state();
        let mouse_dx = (mx - prev_mx) as i32;
        prev_mx = mx;

        let input = InputState {
            forward: keys[0x11] || keys[0x48],      // W or Up
            backward: keys[0x1F] || keys[0x50],     // S or Down
            strafe_left: keys[0x1E],                // A
            strafe_right: keys[0x20],               // D
            turn_left: keys[0x10] || keys[0x4B],    // Q or Left
            turn_right: keys[0x12] || keys[0x4D],   // E or Right
            sprint: keys[0x2A] || keys[0x36],       // LShift / RShift
            fire: keys[0x39] || keys[0x1D] || (btns & 1) != 0, // Space / Ctrl / LMB
            use_action: use_pressed,
            restart: restart_pressed,
            weapon_select,
            mouse_dx,
        };

        let now = arns_sdk::uptime_ms();
        let dt_ms = now.saturating_sub(last_ms).clamp(1, 100);
        last_ms = now;

        let _ = engine.tick(&input, (dt_ms as f32) * 0.001);

        // Stream real WAD MUS music + polyphonic DS* SFX at 48 kHz stereo
        let mix_frames = ((dt_ms as usize) * 48).clamp(480, 4800);
        let mix_slice = &mut audio_buf[..mix_frames * 2];
        engine.mix_audio(mix_slice);
        arns_sdk::audio_push_pcm(mix_slice);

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
