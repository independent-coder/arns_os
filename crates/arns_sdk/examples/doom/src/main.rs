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
                        "[doom.elf] Loaded map '{}' ({} sectors, {} linedefs, {} textures)",
                        eng.map.name,
                        eng.map.sectors.len(),
                        eng.map.linedefs.len(),
                        eng.wad.textures.len()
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

    arns_sdk::println!("[doom.elf] Controls: WASD/Arrows Move | Mouse/Q-E Turn | Space/Click Fire | F Use | Tab/M Map | Esc Quit");
    arns_sdk::audio_start("ArnsDoom Ring3");

    // Pre-synthesize a crisp 48 kHz stereo gunshot burst (~90 ms)
    let mut shot_pcm = vec![0i16; 4320 * 2];
    let mut rng: u32 = 0xDEAD_BEEF;
    for i in 0..4320usize {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = ((rng >> 16) as i16) as i32;
        let env = ((4320 - i) as i32 * 256) / 4320;
        let s = ((noise * env * env) >> 17).clamp(-22000, 22000) as i16;
        shot_pcm[i * 2] = s;
        shot_pcm[i * 2 + 1] = s;
    }

    let mut fb = vec![0u32; VIEW_W * VIEW_H];
    let mut keys = [false; 128];
    let mut ext_prefix = false;
    let mut prev_mx = arns_sdk::mouse_state().0;

    let mut last_ms = arns_sdk::uptime_ms();
    let mut fps_timer = last_ms;
    let mut fps_frames = 0u32;

    loop {
        let mut use_pressed = false;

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
                        0x0F | 0x32 => engine.automap = !engine.automap, // Tab or M
                        0x21 => use_pressed = true,                      // F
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
            mouse_dx,
        };

        let now = arns_sdk::uptime_ms();
        let dt_ms = now.saturating_sub(last_ms).clamp(1, 100);
        last_ms = now;

        if engine.tick(&input, (dt_ms as f32) * 0.001) {
            arns_sdk::audio_push_pcm(&shot_pcm);
        }

        engine.render(&mut fb);
        arns_sdk::fb_blit_centered(&fb, VIEW_W, VIEW_H);

        fps_frames += 1;
        if now.saturating_sub(fps_timer) >= 500 {
            let elapsed = now.saturating_sub(fps_timer).max(1);
            engine.fps = ((fps_frames as u64 * 1000) / elapsed) as u32;
            fps_frames = 0;
            fps_timer = now;
        }

        arns_sdk::sleep_ms(10);
    }
}
