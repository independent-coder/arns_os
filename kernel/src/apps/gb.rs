//! **ArnsGB Studio** — Native HD Game Boy / Game Boy Color (DMG/GBC) Emulator frontend for ArnsOS.
//!
//! Powered by `crates/arns_gb` (Sharp SM83 + DMG/CGB PPU + 4-ch APU + MBC1/3/5 + SaveStates)
//! and `crates/arns_ui` (`draw_top_bar`, `draw_status_bar`, `draw_panel`, `Button`, `gdi`, `draw_cursor`).

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;

use arns_gb::{Button, GameBoy, PALETTES, SCREEN_H, SCREEN_W, SaveState};

use crate::{ac97, fb, interrupts, mouse, println, ramfs, vga_buffer};

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Lock-free pending command flags from keyboard IRQ
static REQ_QUIT: AtomicBool = AtomicBool::new(false);
static REQ_PALETTE: AtomicBool = AtomicBool::new(false);
static REQ_GRID: AtomicBool = AtomicBool::new(false);
static REQ_PAUSE: AtomicBool = AtomicBool::new(false);
static REQ_SAVE: AtomicBool = AtomicBool::new(false);
static REQ_STATE_SAVE: AtomicBool = AtomicBool::new(false);
static REQ_STATE_LOAD: AtomicBool = AtomicBool::new(false);
static REQ_FULLSCREEN: AtomicBool = AtomicBool::new(false);
static REQ_RESET: AtomicBool = AtomicBool::new(false);
static REQ_MUTE: AtomicBool = AtomicBool::new(false);
static FAST_FWD: AtomicBool = AtomicBool::new(false);

// Lock-free joypad state bitmask (bit 0..7 = Right, Left, Up, Down, A, B, Select, Start)
static BTN_MASK: AtomicU8 = AtomicU8::new(0);

const TOP_H: usize = 26;
const BOT_H: usize = 24;
const LEFT_W: usize = 236;
const RIGHT_W: usize = 246;

struct GbAppState {
    gb: GameBoy,
    rom_path: String,
    rom_name: String,
    sav_path: String,
    rom_list: Vec<String>,
    save_state: Option<SaveState>,
    palette_idx: usize,
    lcd_grid: bool,
    fullscreen: bool,
    paused: bool,
    speed_toggle: bool,
    muted: bool,
    saved_vol: u8,
    last_tick: u64,
    frames: u64,
    fps: u32,
    fps_tick: u64,
    fps_frames: u32,
    mx: i32,
    my: i32,
    prev_left: bool,
    status_toast: String,
    toast_until: u64,
}

static STATE: Mutex<Option<GbAppState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn scan_arnsfs_roms() -> Vec<String> {
    let mut roms: Vec<String> = ramfs::list()
        .into_iter()
        .map(|(n, _)| n)
        .filter(|n| {
            let l = n.to_ascii_lowercase();
            l.ends_with(".gb") || l.ends_with(".gbc")
        })
        .collect();
    roms.sort();
    roms
}

fn load_rom_bytes(path: &str) -> Result<Vec<u8>, String> {
    if let Some(sub) = path.strip_prefix("/ntfs/") {
        return crate::ntfs::read_file(sub).map_err(|e| format!("NTFS read error: {}", e));
    }
    if path.starts_with("/ntfs") && path[5..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        if let Some((num_s, rest)) = path[5..].split_once('/') {
            if let Ok(vidx) = num_s.parse::<usize>() {
                if !crate::ntfs::select_volume(vidx) {
                    return Err(format!("NTFS volume {} not found", vidx));
                }
                return crate::ntfs::read_file(rest).map_err(|e| format!("NTFS{} read error: {}", vidx, e));
            }
        }
    }
    if let Some(sub) = path.strip_prefix("/fat/") {
        return crate::fat32::read_file(sub).map_err(|e| format!("FAT32 read error: {}", e));
    }
    let (in_ntfs, ncwd) = crate::shell::cwd_is_ntfs();
    if in_ntfs {
        let full = crate::shell::resolve_fat_path(&ncwd, path);
        return crate::ntfs::read_file(&full).map_err(|e| format!("NTFS read error ({}): {}", full, e));
    }
    let (in_fat, fcwd) = crate::shell::cwd_is_fat32();
    if in_fat {
        let full = crate::shell::resolve_fat_path(&fcwd, path);
        return crate::fat32::read_file(&full).map_err(|e| format!("FAT32 read error ({}): {}", full, e));
    }
    let resolved = crate::shell::resolve_arns_path(path);
    ramfs::read(&resolved)
        .or_else(|| ramfs::read(path))
        .ok_or_else(|| format!("ROM not found: '{}'", path))
}

fn make_sav_path(rom_path: &str) -> String {
    let target = if rom_path.starts_with("/ntfs")
        || rom_path.starts_with("/fat")
        || crate::shell::cwd_is_ntfs().0
        || crate::shell::cwd_is_fat32().0
    {
        String::from(rom_path.rsplit('/').next().unwrap_or(rom_path))
    } else if ramfs::read(rom_path).is_some() {
        String::from(rom_path)
    } else {
        crate::shell::resolve_arns_path(rom_path)
    };
    let stem = target
        .strip_suffix(".gb")
        .or_else(|| target.strip_suffix(".GB"))
        .or_else(|| target.strip_suffix(".gbc"))
        .or_else(|| target.strip_suffix(".GBC"))
        .unwrap_or(&target);
    format!("{}.sav", stem)
}

fn load_rom_into_state(st: &mut GbAppState, path: &str, now: u64) {
    // Auto-save current cartridge SRAM before switching
    if st.gb.has_battery() && st.gb.take_ram_dirty() && !st.gb.save_ram().is_empty() {
        ramfs::write(&st.sav_path, st.gb.save_ram());
    }
    let Ok(rom_bytes) = load_rom_bytes(path) else {
        st.status_toast = format!("Failed to load '{}'", path);
        st.toast_until = now + interrupts::TIMER_HZ * 2;
        return;
    };
    let sav_path = make_sav_path(path);
    let saved = ramfs::read(&sav_path);
    match GameBoy::new(rom_bytes, saved.as_deref()) {
        Ok(gb) => {
            ac97::start_live_stream(&format!("ArnsGB: {}", gb.title()));
            st.gb = gb;
            st.rom_path = String::from(path);
            st.rom_name = String::from(path.rsplit('/').next().unwrap_or(path));
            st.sav_path = sav_path;
            st.save_state = None;
            st.paused = false;
            st.status_toast = format!("Loaded: {}", st.rom_name);
            st.toast_until = now + interrupts::TIMER_HZ * 2;
        }
        Err(e) => {
            st.status_toast = format!("ROM error: {}", e);
            st.toast_until = now + interrupts::TIMER_HZ * 2;
        }
    }
}

pub fn start(arg: &str) {
    let rom_list = scan_arnsfs_roms();
    let trimmed = arg.trim().trim_matches('"');
    let path_owned: String = if trimmed.is_empty() {
        if let Some(first) = rom_list.first() {
            first.clone()
        } else {
            vga_buffer::set_color(vga_buffer::Color::LightCyan, vga_buffer::Color::Black);
            println!("=== ArnsGB Studio — Pure-Rust Game Boy / GBC (DMG/CGB) Emulator ===");
            vga_buffer::clear_color();
            println!("Usage: gb <rom.gb|rom.gbc>   (loads from ArnsFS, /ntfs/..., or /fat/...)");
            println!("Controls: Arrows/WASD=D-Pad | Z/J=A | X/K=B | Enter=Start | RShift/Bksp=Select");
            println!("Hotkeys : P=Palette | G=Grid | F=Fullscreen | F5=Save | F6/F7=State | R=Reset | Esc=Quit");
            return;
        }
    } else {
        String::from(trimmed)
    };
    let path = path_owned.as_str();

    let rom_bytes = match load_rom_bytes(path) {
        Ok(b) => b,
        Err(e) => {
            println!("gb: {}", e);
            return;
        }
    };

    let sav_path = make_sav_path(path);
    let saved = ramfs::read(&sav_path);
    let gb = match GameBoy::new(rom_bytes, saved.as_deref()) {
        Ok(g) => g,
        Err(e) => {
            println!("gb: {}", e);
            return;
        }
    };

    let rom_name = String::from(path.rsplit('/').next().unwrap_or(path));
    let now = interrupts::ticks();
    let (mx, my, _) = mouse::state_hd();

    REQ_QUIT.store(false, Ordering::Relaxed);
    REQ_PALETTE.store(false, Ordering::Relaxed);
    REQ_GRID.store(false, Ordering::Relaxed);
    REQ_PAUSE.store(false, Ordering::Relaxed);
    REQ_SAVE.store(false, Ordering::Relaxed);
    REQ_STATE_SAVE.store(false, Ordering::Relaxed);
    REQ_STATE_LOAD.store(false, Ordering::Relaxed);
    REQ_FULLSCREEN.store(false, Ordering::Relaxed);
    REQ_RESET.store(false, Ordering::Relaxed);
    REQ_MUTE.store(false, Ordering::Relaxed);
    FAST_FWD.store(false, Ordering::Relaxed);
    BTN_MASK.store(0, Ordering::Relaxed);

    ac97::start_live_stream(&format!("ArnsGB: {}", gb.title()));

    *STATE.lock() = Some(GbAppState {
        gb,
        rom_path: String::from(path),
        rom_name,
        sav_path,
        rom_list,
        save_state: None,
        palette_idx: 0,
        lcd_grid: true,
        fullscreen: false,
        paused: false,
        speed_toggle: false,
        muted: false,
        saved_vol: ac97::volume(),
        last_tick: now,
        frames: 0,
        fps: 60,
        fps_tick: now,
        fps_frames: 0,
        mx,
        my,
        prev_left: false,
        status_toast: String::new(),
        toast_until: 0,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    render();
}

/// IRQ-safe raw press/release handler (zero locks, zero allocations!).
pub fn handle_event(ev: KeyEvent) {
    let pressed = ev.state == KeyState::Down;
    let bit_opt: Option<u8> = match ev.code {
        KeyCode::ArrowRight | KeyCode::D => Some(0),
        KeyCode::ArrowLeft | KeyCode::A => Some(1),
        KeyCode::ArrowUp | KeyCode::W => Some(2),
        KeyCode::ArrowDown | KeyCode::S => Some(3),
        KeyCode::Z | KeyCode::J => Some(4), // A
        KeyCode::X | KeyCode::K => Some(5), // B
        KeyCode::RShift | KeyCode::Backspace => Some(6), // Select
        KeyCode::Return | KeyCode::NumpadEnter => Some(7), // Start
        _ => None,
    };
    if let Some(bit) = bit_opt {
        if pressed {
            BTN_MASK.fetch_or(1 << bit, Ordering::Relaxed);
        } else {
            BTN_MASK.fetch_and(!(1 << bit), Ordering::Relaxed);
        }
        return;
    }

    if ev.code == KeyCode::Tab {
        FAST_FWD.store(pressed, Ordering::Relaxed);
        return;
    }

    if !pressed {
        return;
    }
    match ev.code {
        KeyCode::Escape => REQ_QUIT.store(true, Ordering::Relaxed),
        KeyCode::P => REQ_PALETTE.store(true, Ordering::Relaxed),
        KeyCode::G => REQ_GRID.store(true, Ordering::Relaxed),
        KeyCode::F => REQ_FULLSCREEN.store(true, Ordering::Relaxed),
        KeyCode::R => REQ_RESET.store(true, Ordering::Relaxed),
        KeyCode::M => REQ_MUTE.store(true, Ordering::Relaxed),
        KeyCode::Spacebar => REQ_PAUSE.store(true, Ordering::Relaxed),
        KeyCode::F5 => REQ_SAVE.store(true, Ordering::Relaxed),
        KeyCode::F6 => REQ_STATE_SAVE.store(true, Ordering::Relaxed),
        KeyCode::F7 => REQ_STATE_LOAD.store(true, Ordering::Relaxed),
        _ => {}
    }
}

fn save_sram(st: &mut GbAppState, now: u64) {
    if st.gb.has_battery() && !st.gb.save_ram().is_empty() {
        ramfs::write(&st.sav_path, st.gb.save_ram());
        st.status_toast = format!("Saved SRAM -> {}", st.sav_path);
    } else {
        st.status_toast = String::from("Cartridge has no Battery SRAM");
    }
    st.toast_until = now + interrupts::TIMER_HZ * 2;
}

fn toggle_mute(st: &mut GbAppState, now: u64) {
    if st.muted {
        st.muted = false;
        ac97::set_volume(st.saved_vol.max(20));
        st.status_toast = format!("Audio: ON ({}%)", ac97::volume());
    } else {
        st.saved_vol = ac97::volume();
        st.muted = true;
        ac97::set_volume(0);
        st.status_toast = String::from("Audio: MUTED");
    }
    st.toast_until = now + interrupts::TIMER_HZ * 2;
}

fn handle_studio_click(st: &mut GbAppState, mx: i32, my: i32, fb_w: usize, fb_h: usize, now: u64) -> bool {
    let show_panels = !st.fullscreen && fb_w >= 960;
    if !show_panels {
        return false;
    }
    let ux = mx.max(0) as usize;
    let uy = my.max(0) as usize;

    // Left Panel: ROM Library clicks (x: 10..LEFT_W-2, y: TOP_H+34..)
    let lx = 10usize;
    let lw = LEFT_W - 16;
    if ux >= lx && ux < lx + lw && uy >= TOP_H + 34 && uy < fb_h.saturating_sub(BOT_H + 150) {
        let row = (uy - (TOP_H + 34)) / 22;
        if row < st.rom_list.len() {
            let target = st.rom_list[row].clone();
            load_rom_into_state(st, &target, now);
            return true;
        }
    }

    // Right Panel clicks
    let rx = fb_w.saturating_sub(RIGHT_W);
    let inner_x = rx + 10;
    let inner_w = RIGHT_W - 20;
    let half_w = (inner_w - 6) / 2;

    // 1. Palette swatches (y: TOP_H + 34 .. + 5*24)
    for pi in 0..PALETTES.len() {
        let py = TOP_H + 34 + pi * 24;
        if ux >= inner_x && ux < inner_x + inner_w && uy >= py && uy < py + 20 {
            if st.gb.is_cgb() {
                st.status_toast = String::from("GBC uses native 15-bit Color");
            } else {
                st.palette_idx = pi;
                st.status_toast = format!("Palette: {}", PALETTES[pi].0);
            }
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            return true;
        }
    }

    // 2. Studio Action Buttons grid (4 rows of 2 buttons starting at by0)
    let by0 = TOP_H + 34 + PALETTES.len() * 24 + 14;
    let hit = |col: usize, row: usize| -> bool {
        let bx = inner_x + col * (half_w + 6);
        let by = by0 + row * 28;
        ux >= bx && ux < bx + half_w && uy >= by && uy < by + 23
    };

    if hit(0, 0) {
        st.paused = !st.paused;
        return true;
    }
    if hit(1, 0) {
        st.speed_toggle = !st.speed_toggle;
        st.status_toast = format!("Speed: {}", if st.speed_toggle { "3x Turbo" } else { "1x Normal" });
        st.toast_until = now + interrupts::TIMER_HZ * 2;
        return true;
    }
    if hit(0, 1) {
        st.lcd_grid = !st.lcd_grid;
        return true;
    }
    if hit(1, 1) {
        st.fullscreen = !st.fullscreen;
        return true;
    }
    if hit(0, 2) {
        save_sram(st, now);
        return true;
    }
    if hit(1, 2) {
        let p = st.rom_path.clone();
        load_rom_into_state(st, &p, now);
        st.status_toast = String::from("Console Reset!");
        st.toast_until = now + interrupts::TIMER_HZ * 2;
        return true;
    }
    if hit(0, 3) {
        st.save_state = Some(st.gb.save_state());
        st.status_toast = String::from("Instant State Saved (F6)");
        st.toast_until = now + interrupts::TIMER_HZ * 2;
        return true;
    }
    if hit(1, 3) {
        if let Some(ref snap) = st.save_state {
            st.gb.load_state(snap);
            st.status_toast = String::from("Instant State Loaded (F7)");
        } else {
            st.status_toast = String::from("No Save State in slot (press F6 first)");
        }
        st.toast_until = now + interrupts::TIMER_HZ * 2;
        return true;
    }

    // 3. Volume row: [Vol -] [Mute] [Vol +]
    let vy = by0 + 4 * 28 + 4;
    let third = (inner_w - 8) / 3;
    if uy >= vy && uy < vy + 22 {
        if ux >= inner_x && ux < inner_x + third {
            let v = ac97::volume().saturating_sub(10);
            ac97::set_volume(v);
            st.muted = v == 0;
            return true;
        } else if ux >= inner_x + third + 4 && ux < inner_x + third * 2 + 4 {
            toggle_mute(st, now);
            return true;
        } else if ux >= inner_x + third * 2 + 8 && ux < inner_x + inner_w {
            let v = (ac97::volume() + 10).min(100);
            ac97::set_volume(v);
            st.muted = false;
            return true;
        }
    }

    false
}

pub fn update() {
    if !is_active() {
        return;
    }

    let now = interrupts::ticks();
    if REQ_QUIT.swap(false, Ordering::Relaxed) {
        {
            let mut guard = STATE.lock();
            if let Some(st) = guard.as_mut() {
                if st.gb.has_battery() && st.gb.take_ram_dirty() && !st.gb.save_ram().is_empty() {
                    ramfs::write(&st.sav_path, st.gb.save_ram());
                }
                if st.muted {
                    ac97::set_volume(st.saved_vol.max(20));
                }
            }
            *guard = None;
        }
        ac97::stop();
        ACTIVE.store(false, Ordering::Relaxed);
        vga_buffer::clear_screen();
        return;
    }

    let (mx, my, buttons) = mouse::state_hd();
    let left = (buttons & 1) != 0;
    let (fb_w, fb_h) = fb::dimensions();

    let mut did_render = false;
    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if mx != st.mx || my != st.my {
            st.mx = mx;
            st.my = my;
            did_render = true;
        }
        if left && !st.prev_left {
            if handle_studio_click(st, mx, my, fb_w, fb_h, now) {
                did_render = true;
            }
        }
        st.prev_left = left;

        if REQ_PALETTE.swap(false, Ordering::Relaxed) {
            if st.gb.is_cgb() {
                st.status_toast = String::from("GBC uses native 15-bit Color");
            } else {
                st.palette_idx = (st.palette_idx + 1) % PALETTES.len();
                st.status_toast = format!("Palette: {}", PALETTES[st.palette_idx].0);
            }
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            did_render = true;
        }
        if REQ_GRID.swap(false, Ordering::Relaxed) {
            st.lcd_grid = !st.lcd_grid;
            st.status_toast = format!("LCD Grid: {}", if st.lcd_grid { "ON" } else { "OFF" });
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            did_render = true;
        }
        if REQ_FULLSCREEN.swap(false, Ordering::Relaxed) {
            st.fullscreen = !st.fullscreen;
            did_render = true;
        }
        if REQ_PAUSE.swap(false, Ordering::Relaxed) {
            st.paused = !st.paused;
            did_render = true;
        }
        if REQ_MUTE.swap(false, Ordering::Relaxed) {
            toggle_mute(st, now);
            did_render = true;
        }
        if REQ_SAVE.swap(false, Ordering::Relaxed) {
            save_sram(st, now);
            did_render = true;
        }
        if REQ_RESET.swap(false, Ordering::Relaxed) {
            let p = st.rom_path.clone();
            load_rom_into_state(st, &p, now);
            st.status_toast = String::from("Console Reset!");
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            did_render = true;
        }
        if REQ_STATE_SAVE.swap(false, Ordering::Relaxed) {
            st.save_state = Some(st.gb.save_state());
            st.status_toast = String::from("Instant State Saved (F6)");
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            did_render = true;
        }
        if REQ_STATE_LOAD.swap(false, Ordering::Relaxed) {
            if let Some(ref snap) = st.save_state {
                st.gb.load_state(snap);
                st.status_toast = String::from("Instant State Loaded (F7)");
            } else {
                st.status_toast = String::from("No Save State in slot (press F6 first)");
            }
            st.toast_until = now + interrupts::TIMER_HZ * 2;
            did_render = true;
        }

        // Sync lock-free button bitmask into Game Boy joypad
        let mask = BTN_MASK.load(Ordering::Relaxed);
        st.gb.set_button(Button::Right, (mask & (1 << 0)) != 0);
        st.gb.set_button(Button::Left, (mask & (1 << 1)) != 0);
        st.gb.set_button(Button::Up, (mask & (1 << 2)) != 0);
        st.gb.set_button(Button::Down, (mask & (1 << 3)) != 0);
        st.gb.set_button(Button::A, (mask & (1 << 4)) != 0);
        st.gb.set_button(Button::B, (mask & (1 << 5)) != 0);
        st.gb.set_button(Button::Select, (mask & (1 << 6)) != 0);
        st.gb.set_button(Button::Start, (mask & (1 << 7)) != 0);

        if !st.paused && now != st.last_tick {
            let dt = now.wrapping_sub(st.last_tick).min(3);
            st.last_tick = now;
            let turbo = FAST_FWD.load(Ordering::Relaxed) || st.speed_toggle;
            let mult = if turbo { 3 } else { 1 };
            let steps = (dt as usize) * mult;
            for _ in 0..steps {
                st.gb.step_frame();
                let pcm = st.gb.take_audio_samples();
                if !turbo && !st.muted {
                    ac97::push_live_pcm_48k(&pcm);
                }
            }
            st.frames += steps as u64;
            st.fps_frames += steps as u32;
            if now.wrapping_sub(st.fps_tick) >= interrupts::TIMER_HZ {
                st.fps = st.fps_frames;
                st.fps_frames = 0;
                st.fps_tick = now;
            }
            did_render = true;
        }
    }

    ac97::poll();

    if did_render {
        render();
    }
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };
    let pal_name = PALETTES[st.palette_idx].0;
    let pal = PALETTES[st.palette_idx].1;
    let is_cgb = st.gb.is_cgb();
    let gb_fb = st.gb.framebuffer();
    let gb_fb_rgb = st.gb.framebuffer_rgb();
    let grid = st.lcd_grid;
    let now = interrupts::ticks();
    let mask = BTN_MASK.load(Ordering::Relaxed);
    let mut wave = [0i16; 128];
    ac97::copy_visualizer_samples(&mut wave);

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let theme = &crate::ui::TOKYO_NIGHT;
        let show_panels = !st.fullscreen && fb_w >= 960;

        // Background
        f.fill_rect(0, 0, fb_w, fb_h, theme.bg.0, theme.bg.1, theme.bg.2);

        // Top Bar (via arns_ui)
        let title_str = if st.gb.title().is_empty() {
            st.rom_name.as_str()
        } else {
            st.gb.title()
        };
        let mode_tag = if is_cgb { "CGB" } else { "DMG" };
        let color_hdr = if is_cgb { "15-bit Color" } else { pal_name };
        let left_hdr = format!(
            "ArnsGB Studio | {} [{}/{}] | {}",
            title_str,
            mode_tag,
            st.gb.mbc_name(),
            color_hdr
        );
        let turbo = FAST_FWD.load(Ordering::Relaxed) || st.speed_toggle;
        let right_hdr = if st.paused {
            String::from("PAUSED")
        } else if turbo {
            format!("{} FPS [3x]", st.fps)
        } else {
            format!("{} FPS | Vol:{}%", st.fps, ac97::volume())
        };
        crate::ui::draw_top_bar(f, TOP_H, &left_hdr, Some(&right_hdr), theme);

        let body_h = fb_h.saturating_sub(TOP_H + BOT_H);

        // === LEFT PANEL: ROM LIBRARY & CARTRIDGE INFO ===
        if show_panels {
            let px = 4usize;
            let py = TOP_H + 4;
            let pw = LEFT_W - 8;
            let ph = body_h.saturating_sub(8);
            crate::ui::draw_panel(f, px, py, pw, ph, 22, false, theme);
            f.draw_str_8x8(px + 10, py + 7, "ROM LIBRARY (.gb/.gbc)", theme.accent.0, theme.accent.1, theme.accent.2, 1);

            let list_h = ph.saturating_sub(156);
            let max_rows = list_h / 22;
            let max_c = pw.saturating_sub(20) / 8;
            for (i, rom) in st.rom_list.iter().take(max_rows).enumerate() {
                let ry = TOP_H + 34 + i * 22;
                let base = rom.rsplit('/').next().unwrap_or(rom);
                let is_cur = rom == &st.rom_path || base == st.rom_name;
                let hovered = st.mx >= (px + 6) as i32
                    && st.mx < (px + pw - 6) as i32
                    && st.my >= ry as i32
                    && st.my < (ry + 20) as i32;
                if is_cur {
                    f.fill_rect(px + 6, ry, pw - 12, 20, theme.selection.0, theme.selection.1, theme.selection.2);
                    f.draw_rect_outline(px + 6, ry, pw - 12, 20, theme.border_focus.0, theme.border_focus.1, theme.border_focus.2);
                } else if hovered {
                    f.fill_rect(px + 6, ry, pw - 12, 20, theme.header.0, theme.header.1, theme.header.2);
                }
                let tc = if is_cur { (255, 255, 255) } else { theme.text };
                f.draw_str_8x8(px + 12, ry + 6, crate::ui::trunc_str(base, max_c), tc.0, tc.1, tc.2, 1);
            }

            // Cartridge Info Card at bottom of Left Panel
            let iy = py + ph.saturating_sub(124);
            f.fill_rect(px + 6, iy, pw - 12, 118, theme.bg.0, theme.bg.1, theme.bg.2);
            f.draw_rect_outline(px + 6, iy, pw - 12, 118, theme.border.0, theme.border.1, theme.border.2);
            f.draw_str_8x8(px + 12, iy + 8, "CARTRIDGE INFO", theme.warn.0, theme.warn.1, theme.warn.2, 1);

            let sys_str = if is_cgb {
                if st.gb.is_double_speed() { "GBC 8.4MHz" } else { "GBC 4.2MHz" }
            } else {
                "DMG 4.2MHz"
            };
            let info_lines = [
                format!("Title : {}", crate::ui::trunc_str(title_str, 16)),
                format!("System: {}", sys_str),
                format!("Mapper: {}", st.gb.mbc_name()),
                format!("ROM/RV: {}K/{}K", st.gb.rom_bytes_len() / 1024, st.gb.save_ram().len() / 1024),
                format!("State : {}", if st.save_state.is_some() { "Slot Ready" } else { "Empty (F6)" }),
            ];
            for (idx, line) in info_lines.iter().enumerate() {
                f.draw_str_8x8(
                    px + 12,
                    iy + 26 + idx * 17,
                    crate::ui::trunc_str(line, max_c),
                    theme.text_dim.0,
                    theme.text_dim.1,
                    theme.text_dim.2,
                    1,
                );
            }
        }

        // === RIGHT PANEL: PALETTES, CONTROLS, AUDIO SCOPE & LIVE JOYPAD ===
        if show_panels {
            let rx = fb_w.saturating_sub(RIGHT_W);
            let py = TOP_H + 4;
            let pw = RIGHT_W - 4;
            let ph = body_h.saturating_sub(8);
            crate::ui::draw_panel(f, rx, py, pw, ph, 22, false, theme);
            f.draw_str_8x8(rx + 10, py + 7, "STUDIO CONTROLS", theme.accent.0, theme.accent.1, theme.accent.2, 1);

            let inner_x = rx + 10;
            let inner_w = RIGHT_W - 20;
            let half_w = (inner_w - 6) / 2;

            // 1. 5 Clickable Palette Swatches
            for (pi, (pname, pcols)) in PALETTES.iter().enumerate() {
                let sy = TOP_H + 34 + pi * 24;
                let active = pi == st.palette_idx;
                let hovered = st.mx >= inner_x as i32
                    && st.mx < (inner_x + inner_w) as i32
                    && st.my >= sy as i32
                    && st.my < (sy + 20) as i32;
                let bg = if active {
                    theme.selection
                } else if hovered {
                    theme.header
                } else {
                    theme.bg
                };
                f.fill_rect(inner_x, sy, inner_w, 20, bg.0, bg.1, bg.2);
                let bc = if active { theme.border_focus } else { theme.border };
                f.draw_rect_outline(inner_x, sy, inner_w, 20, bc.0, bc.1, bc.2);
                // 4 color preview chips
                for ci in 0..4 {
                    let c = pcols[ci];
                    f.fill_rect(inner_x + 5 + ci * 12, sy + 4, 10, 12, c.0, c.1, c.2);
                }
                let tc = if active { (255, 255, 255) } else { theme.text };
                f.draw_str_8x8(inner_x + 58, sy + 6, pname, tc.0, tc.1, tc.2, 1);
            }

            // 2. Action Buttons Grid (4 rows x 2 cols)
            let by0 = TOP_H + 34 + PALETTES.len() * 24 + 14;
            let btn_defs: [(usize, usize, &str, bool); 8] = [
                (0, 0, if st.paused { "Resume" } else { "Pause" }, st.paused),
                (1, 0, if st.speed_toggle { "3x ON" } else { "1x Spd" }, st.speed_toggle),
                (0, 1, if st.lcd_grid { "Grid ON" } else { "Grid" }, st.lcd_grid),
                (1, 1, "Full (F)", st.fullscreen),
                (0, 2, "Save .sav", false),
                (1, 2, "Reset (R)", false),
                (0, 3, "F6 SaveSt", st.save_state.is_some()),
                (1, 3, "F7 LoadSt", false),
            ];
            for (col, row, lbl, hi) in btn_defs {
                let bx = inner_x + col * (half_w + 6);
                let by = by0 + row * 28;
                let hov = st.mx >= bx as i32
                    && st.mx < (bx + half_w) as i32
                    && st.my >= by as i32
                    && st.my < (by + 23) as i32;
                let bg = if hi { (38, 78, 138) } else { theme.header };
                crate::ui::Button::new(bx, by, half_w, 23).draw(f, lbl, hov, bg, theme);
            }

            // 3. Volume Row: [Vol -] [Mute] [Vol +]
            let vy = by0 + 4 * 28 + 4;
            let third = (inner_w - 8) / 3;
            let vol_btns = [
                (inner_x, "Vol -", false),
                (inner_x + third + 4, if st.muted { "Unmute" } else { "Mute" }, st.muted),
                (inner_x + third * 2 + 8, "Vol +", false),
            ];
            for (bx, lbl, hi) in vol_btns {
                let hov = st.mx >= bx as i32
                    && st.mx < (bx + third) as i32
                    && st.my >= vy as i32
                    && st.my < (vy + 22) as i32;
                let bg = if hi { (96, 36, 48) } else { theme.header };
                crate::ui::Button::new(bx, vy, third, 22).draw(f, lbl, hov, bg, theme);
            }

            // 4. Live 4-Channel Audio Oscilloscope
            let scope_y = vy + 32;
            let scope_h = 54usize;
            if scope_y + scope_h + 90 < py + ph {
                f.fill_rect(inner_x, scope_y, inner_w, scope_h, theme.bg.0, theme.bg.1, theme.bg.2);
                f.draw_rect_outline(inner_x, scope_y, inner_w, scope_h, theme.border.0, theme.border.1, theme.border.2);
                let mid = (scope_y + scope_h / 2) as i32;
                f.fill_rect(inner_x + 1, mid as usize, inner_w - 2, 1, 32, 38, 58);
                let mut prev_x = inner_x as i32 + 2;
                let mut prev_y = mid;
                for i in 0..128 {
                    let sx = inner_x as i32 + 2 + ((i * (inner_w - 4)) / 127) as i32;
                    let amp = ((wave[i] as i32) * ((scope_h as i32) / 2 - 4)) / 32768;
                    let sy = (mid - amp).clamp(scope_y as i32 + 2, (scope_y + scope_h - 3) as i32);
                    if i > 0 {
                        crate::ui::gdi::draw_line(f, prev_x, prev_y, sx, sy, (125, 207, 255));
                    }
                    prev_x = sx;
                    prev_y = sy;
                }
                f.draw_str_8x8(inner_x + 6, scope_y + 4, "APU 48kHz", theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);

                // 5. Live Glowing Game Boy Controller Diagram
                let pad_y = scope_y + scope_h + 12;
                let pad_h = 84usize;
                f.fill_rect(inner_x, pad_y, inner_w, pad_h, theme.bg.0, theme.bg.1, theme.bg.2);
                f.draw_rect_outline(inner_x, pad_y, inner_w, pad_h, theme.border.0, theme.border.1, theme.border.2);

                let dcx = inner_x + 42;
                let dcy = pad_y + 38;
                let c_off = (46, 52, 74);
                let c_on = (125, 207, 255);
                let dc = |b: u8| if (mask & (1 << b)) != 0 { c_on } else { c_off };
                // D-Pad center + 4 directions
                f.fill_rect(dcx - 6, dcy - 6, 12, 12, 38, 44, 64);
                let cu = dc(2); f.fill_rect(dcx - 6, dcy - 20, 12, 14, cu.0, cu.1, cu.2); // Up
                let cd = dc(3); f.fill_rect(dcx - 6, dcy + 6, 12, 14, cd.0, cd.1, cd.2);  // Down
                let cl = dc(1); f.fill_rect(dcx - 20, dcy - 6, 14, 12, cl.0, cl.1, cl.2); // Left
                let cr = dc(0); f.fill_rect(dcx + 6, dcy - 6, 14, 12, cr.0, cr.1, cr.2);  // Right

                // B & A red buttons
                let b_on = (mask & (1 << 5)) != 0;
                let a_on = (mask & (1 << 4)) != 0;
                crate::ui::gdi::fill_circle(
                    f,
                    (inner_x + inner_w - 58) as i32,
                    (pad_y + 44) as i32,
                    11,
                    if b_on { (255, 110, 140) } else { (138, 42, 66) },
                );
                f.draw_str_8x8(inner_x + inner_w - 62, pad_y + 40, "B", 255, 240, 245, 1);
                crate::ui::gdi::fill_circle(
                    f,
                    (inner_x + inner_w - 28) as i32,
                    (pad_y + 32) as i32,
                    11,
                    if a_on { (255, 110, 140) } else { (138, 42, 66) },
                );
                f.draw_str_8x8(inner_x + inner_w - 32, pad_y + 28, "A", 255, 240, 245, 1);

                // Select & Start pills
                let sel_c = if (mask & (1 << 6)) != 0 { c_on } else { c_off };
                let sta_c = if (mask & (1 << 7)) != 0 { c_on } else { c_off };
                f.fill_rect(inner_x + 76, pad_y + 64, 30, 8, sel_c.0, sel_c.1, sel_c.2);
                f.fill_rect(inner_x + 114, pad_y + 64, 30, 8, sta_c.0, sta_c.1, sta_c.2);
                f.draw_str_8x8(inner_x + 78, pad_y + 74, "SEL", theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
                f.draw_str_8x8(inner_x + 116, pad_y + 74, "STA", theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
            }
        }

        // === CENTER STAGE: AUTHENTIC GAME BOY CONSOLE BEZEL ===
        let stage_x = if show_panels { LEFT_W } else { 0 };
        let stage_w = if show_panels {
            fb_w.saturating_sub(LEFT_W + RIGHT_W)
        } else {
            fb_w
        };
        let bezel_pad_x = if st.fullscreen { 12 } else { 32 };
        let bezel_pad_top = if st.fullscreen { 12 } else { 28 };
        let bezel_pad_bot = if st.fullscreen { 12 } else { 26 };

        let avail_w = stage_w.saturating_sub(bezel_pad_x * 2 + 12);
        let avail_h = body_h.saturating_sub(bezel_pad_top + bezel_pad_bot + 12);
        let scale = (avail_w / SCREEN_W).min(avail_h / SCREEN_H).max(1);
        let draw_w = SCREEN_W * scale;
        let draw_h = SCREEN_H * scale;
        let ox = stage_x + (stage_w.saturating_sub(draw_w)) / 2;
        let oy = TOP_H + (body_h.saturating_sub(draw_h)) / 2;

        // Bezel housing
        let bx = ox.saturating_sub(bezel_pad_x);
        let by = oy.saturating_sub(bezel_pad_top);
        let bw = draw_w + bezel_pad_x * 2;
        let bh = draw_h + bezel_pad_top + bezel_pad_bot;
        f.fill_rect(bx + 5, by + 6, bw, bh, 6, 8, 14);
        f.fill_rect(bx, by, bw, bh, 34, 38, 54);
        f.draw_rect_outline(bx, by, bw, bh, 78, 92, 132);
        if !st.fullscreen {
            // Top accent stripes + "DOT MATRIX WITH STEREO SOUND"
            f.fill_rect(bx + 14, by + 9, bw.saturating_sub(28), 2, 130, 56, 98);
            f.fill_rect(bx + 14, by + 14, bw.saturating_sub(28), 2, 66, 92, 168);
            let lbl = "DOT MATRIX WITH STEREO SOUND";
            let lx = bx + (bw.saturating_sub(lbl.len() * 8)) / 2;
            f.fill_rect(lx.saturating_sub(6), by + 7, lbl.len() * 8 + 12, 12, 34, 38, 54);
            f.draw_str_8x8(lx, by + 9, lbl, 168, 178, 210, 1);

            // Glowing red BATTERY LED on left bezel
            let led_x = (bx + 16) as i32;
            let led_y = (oy + draw_h / 3) as i32;
            crate::ui::gdi::fill_circle(f, led_x, led_y, 5, (255, 58, 72));
            crate::ui::gdi::fill_circle(f, led_x - 1, led_y - 1, 2, (255, 190, 195));

            // Bottom "ARNS GAME BOY" / "ARNS GAME BOY COLOR" label
            if is_cgb {
                let prefix = "ARNS GAME BOY ";
                let total_len = prefix.len() + 5;
                let blx = bx + (bw.saturating_sub(total_len * 8)) / 2;
                let by_lbl = oy + draw_h + 10;
                f.draw_str_8x8(blx, by_lbl, prefix, 178, 188, 220, 1);
                let color_chars: [(&str, (u8, u8, u8)); 5] = [
                    ("C", (238, 74, 118)),
                    ("O", (142, 118, 248)),
                    ("L", (112, 224, 122)),
                    ("O", (248, 214, 72)),
                    ("R", (72, 188, 248)),
                ];
                let cx0 = blx + prefix.len() * 8;
                for (ci, (ch, col)) in color_chars.iter().enumerate() {
                    f.draw_str_8x8(cx0 + ci * 8, by_lbl, ch, col.0, col.1, col.2, 1);
                }
            } else {
                let bot_lbl = "ARNS GAME BOY";
                let blx = bx + (bw.saturating_sub(bot_lbl.len() * 8)) / 2;
                f.draw_str_8x8(blx, oy + draw_h + 10, bot_lbl, 122, 162, 247, 1);
            }
        }

        // Fast u32 integer pixel-art blit (with optional subtle LCD pixel grid when scale >= 3)
        let draw_grid = grid && scale >= 3;
        if is_cgb {
            if f.is_u32_fb() {
                let stride = f.stride();
                let is_bgr = f.pack_rgb(0xFF, 0, 0) == 0x00FF0000;
                if let Some(buf) = f.backbuffer_u32_mut() {
                    for gy in 0..SCREEN_H {
                        let src_row = gy * SCREEN_W;
                        for sy in 0..scale {
                            let py = oy + gy * scale + sy;
                            if py >= fb_h {
                                break;
                            }
                            let dst_row = py * stride + ox;
                            let is_grid_y = draw_grid && sy == scale - 1;
                            for gx in 0..SCREEN_W {
                                let rgb = gb_fb_rgb[src_row + gx];
                                let r = ((rgb >> 16) & 0xFF) as u8;
                                let g = ((rgb >> 8) & 0xFF) as u8;
                                let b = (rgb & 0xFF) as u8;
                                let full = if is_bgr { rgb } else { ((b as u32) << 16) | ((g as u32) << 8) | (r as u32) };
                                let dr = ((r as u16 * 7) >> 3) as u8;
                                let dg = ((g as u16 * 7) >> 3) as u8;
                                let db = ((b as u16 * 7) >> 3) as u8;
                                let dim = if is_bgr {
                                    ((dr as u32) << 16) | ((dg as u32) << 8) | (db as u32)
                                } else {
                                    ((db as u32) << 16) | ((dg as u32) << 8) | (dr as u32)
                                };
                                let col = if is_grid_y { dim } else { full };
                                let bx = dst_row + gx * scale;
                                for sx in 0..scale {
                                    buf[bx + sx] = if draw_grid && sx == scale - 1 { dim } else { col };
                                }
                            }
                        }
                    }
                }
            } else {
                for gy in 0..SCREEN_H {
                    for gx in 0..SCREEN_W {
                        let rgb = gb_fb_rgb[gy * SCREEN_W + gx];
                        let r = ((rgb >> 16) & 0xFF) as u8;
                        let g = ((rgb >> 8) & 0xFF) as u8;
                        let b = (rgb & 0xFF) as u8;
                        f.fill_rect(ox + gx * scale, oy + gy * scale, scale, scale, r, g, b);
                    }
                }
            }
        } else if f.is_u32_fb() {
            let stride = f.stride();
            let packed: [u32; 4] = [
                f.pack_rgb(pal[0].0, pal[0].1, pal[0].2),
                f.pack_rgb(pal[1].0, pal[1].1, pal[1].2),
                f.pack_rgb(pal[2].0, pal[2].1, pal[2].2),
                f.pack_rgb(pal[3].0, pal[3].1, pal[3].2),
            ];
            let packed_dim: [u32; 4] = [
                f.pack_rgb((pal[0].0 as u16 * 7 / 8) as u8, (pal[0].1 as u16 * 7 / 8) as u8, (pal[0].2 as u16 * 7 / 8) as u8),
                f.pack_rgb((pal[1].0 as u16 * 7 / 8) as u8, (pal[1].1 as u16 * 7 / 8) as u8, (pal[1].2 as u16 * 7 / 8) as u8),
                f.pack_rgb((pal[2].0 as u16 * 7 / 8) as u8, (pal[2].1 as u16 * 7 / 8) as u8, (pal[2].2 as u16 * 7 / 8) as u8),
                f.pack_rgb((pal[3].0 as u16 * 7 / 8) as u8, (pal[3].1 as u16 * 7 / 8) as u8, (pal[3].2 as u16 * 7 / 8) as u8),
            ];
            if let Some(buf) = f.backbuffer_u32_mut() {
                for gy in 0..SCREEN_H {
                    let src_row = gy * SCREEN_W;
                    for sy in 0..scale {
                        let py = oy + gy * scale + sy;
                        if py >= fb_h {
                            break;
                        }
                        let dst_row = py * stride + ox;
                        let is_grid_y = draw_grid && sy == scale - 1;
                        for gx in 0..SCREEN_W {
                            let c = (gb_fb[src_row + gx] & 3) as usize;
                            let col = if is_grid_y { packed_dim[c] } else { packed[c] };
                            let dim = packed_dim[c];
                            let bx = dst_row + gx * scale;
                            for sx in 0..scale {
                                buf[bx + sx] = if draw_grid && sx == scale - 1 { dim } else { col };
                            }
                        }
                    }
                }
            }
        } else {
            for gy in 0..SCREEN_H {
                for gx in 0..SCREEN_W {
                    let c = pal[(gb_fb[gy * SCREEN_W + gx] & 3) as usize];
                    f.fill_rect(ox + gx * scale, oy + gy * scale, scale, scale, c.0, c.1, c.2);
                }
            }
        }

        // Bottom Status Bar (via arns_ui)
        let hints = if now < st.toast_until && !st.status_toast.is_empty() {
            st.status_toast.as_str()
        } else {
            "Arrows/WASD:D-Pad  Z/J:A  X/K:B  Enter:Start  RShift:Sel  P:Pal  G:Grid  F:Full  F5:Save  F6/F7:State  R:Reset  Esc:Quit"
        };
        crate::ui::draw_status_bar(f, BOT_H, hints, theme);

        // Unified ArnsUI Mouse Cursor (shown in Studio mode)
        if show_panels {
            crate::ui::draw_cursor(f, st.mx, st.my);
        }
    });
}
