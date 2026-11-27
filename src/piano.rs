use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::sound;
use crate::vga_gfx::{self, FB_SIZE, WIDTH};

const KEY_START_X: isize = 10; // 10 white keys * 30 px = 300 px centered in 320
const WHITE_W: isize = 30;
const WHITE_TOP: isize = 86;
const WHITE_BOT: isize = 182;
const BLACK_W: isize = 18;
const BLACK_BOT: isize = 142;

const SCOPE_X: isize = 10;
const SCOPE_Y: isize = 22;
const SCOPE_W: isize = 300;
const SCOPE_H: isize = 56;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Custom Mode 13h palette indices
const COL_BG: u8 = 0;
const COL_HUD_BG: u8 = 1;
const COL_TEXT: u8 = 2;
const COL_ACCENT: u8 = 3;
const COL_DIM: u8 = 4;
const COL_SCOPE_BG: u8 = 5;
const COL_SCOPE_GRID: u8 = 6;
const COL_SCOPE_WAVE: u8 = 7;
const COL_WHITE_KEY: u8 = 8;
const COL_WHITE_SHADE: u8 = 9;
const COL_WHITE_PRESS: u8 = 10;
const COL_BLACK_KEY: u8 = 11;
const COL_BLACK_HI: u8 = 12;
const COL_BLACK_PRESS: u8 = 13;
const COL_BORDER: u8 = 14;

const OCT6_FREQ: [u32; 12] = [
    1047, 1109, 1175, 1245, 1319, 1397, 1480, 1568, 1661, 1760, 1865, 1976,
];

const NOTE_NAMES: [&str; 12] = [
    "C ", "C#", "D ", "D#", "E ", "F ", "F#", "G ", "G#", "A ", "A#", "B ",
];

struct KeyDef {
    code: KeyCode,
    label: u8,
    semitone: u8,
    is_black: bool,
    white_slot: usize,
}

const KEYS: [KeyDef; 17] = [
    // White keys
    KeyDef { code: KeyCode::A,    label: b'A', semitone: 0,  is_black: false, white_slot: 0 },
    KeyDef { code: KeyCode::S,    label: b'S', semitone: 2,  is_black: false, white_slot: 1 },
    KeyDef { code: KeyCode::D,    label: b'D', semitone: 4,  is_black: false, white_slot: 2 },
    KeyDef { code: KeyCode::F,    label: b'F', semitone: 5,  is_black: false, white_slot: 3 },
    KeyDef { code: KeyCode::G,    label: b'G', semitone: 7,  is_black: false, white_slot: 4 },
    KeyDef { code: KeyCode::H,    label: b'H', semitone: 9,  is_black: false, white_slot: 5 },
    KeyDef { code: KeyCode::J,    label: b'J', semitone: 11, is_black: false, white_slot: 6 },
    KeyDef { code: KeyCode::K,    label: b'K', semitone: 12, is_black: false, white_slot: 7 },
    KeyDef { code: KeyCode::L,    label: b'L', semitone: 14, is_black: false, white_slot: 8 },
    KeyDef { code: KeyCode::Oem1, label: b';', semitone: 16, is_black: false, white_slot: 9 },
    // Black keys
    KeyDef { code: KeyCode::W, label: b'W', semitone: 1,  is_black: true, white_slot: 0 },
    KeyDef { code: KeyCode::E, label: b'E', semitone: 3,  is_black: true, white_slot: 1 },
    KeyDef { code: KeyCode::T, label: b'T', semitone: 6,  is_black: true, white_slot: 3 },
    KeyDef { code: KeyCode::Y, label: b'Y', semitone: 8,  is_black: true, white_slot: 4 },
    KeyDef { code: KeyCode::U, label: b'U', semitone: 10, is_black: true, white_slot: 5 },
    KeyDef { code: KeyCode::O, label: b'O', semitone: 13, is_black: true, white_slot: 7 },
    KeyDef { code: KeyCode::P, label: b'P', semitone: 15, is_black: true, white_slot: 8 },
];

struct StrBuf {
    buf: [u8; 48],
    len: usize,
}

impl StrBuf {
    fn new() -> Self {
        Self { buf: [0; 48], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for StrBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < self.buf.len() {
                self.buf[self.len] = b;
                self.len += 1;
            }
        }
        Ok(())
    }
}

struct PianoState {
    octave: u8,
    active_key: Option<usize>,
    phase: u32,
}

static STATE: Mutex<PianoState> = Mutex::new(PianoState {
    octave: 4,
    active_key: None,
    phase: 0,
});

fn load_palette() {
    vga_gfx::set_palette_color(COL_BG, 5, 6, 10);
    vga_gfx::set_palette_color(COL_HUD_BG, 8, 12, 24);
    vga_gfx::set_palette_color(COL_TEXT, 63, 63, 63);
    vga_gfx::set_palette_color(COL_ACCENT, 63, 52, 16);
    vga_gfx::set_palette_color(COL_DIM, 28, 32, 40);
    vga_gfx::set_palette_color(COL_SCOPE_BG, 2, 10, 8);
    vga_gfx::set_palette_color(COL_SCOPE_GRID, 6, 22, 18);
    vga_gfx::set_palette_color(COL_SCOPE_WAVE, 14, 63, 46);
    vga_gfx::set_palette_color(COL_WHITE_KEY, 58, 59, 61);
    vga_gfx::set_palette_color(COL_WHITE_SHADE, 38, 40, 44);
    vga_gfx::set_palette_color(COL_WHITE_PRESS, 18, 54, 63);
    vga_gfx::set_palette_color(COL_BLACK_KEY, 6, 7, 10);
    vga_gfx::set_palette_color(COL_BLACK_HI, 18, 20, 26);
    vga_gfx::set_palette_color(COL_BLACK_PRESS, 58, 36, 10);
    vga_gfx::set_palette_color(COL_BORDER, 14, 42, 54);
}

fn note_freq(octave: u8, semitone: u8) -> u32 {
    let oct = octave + (semitone / 12);
    let idx = (semitone % 12) as usize;
    let base = OCT6_FREQ[idx];
    if oct <= 6 {
        base >> (6 - oct)
    } else {
        base << (oct - 6)
    }
}

fn find_key(code: KeyCode) -> Option<usize> {
    KEYS.iter().position(|k| k.code == code)
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    vga_gfx::enter_mode_13h();
    load_palette();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.octave = 4;
        state.active_key = None;
        state.phase = 0;
    });

    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    sound::stop_tone();
    ACTIVE.store(false, Ordering::Relaxed);
}

pub fn handle_event(event: KeyEvent) {
    let mut should_stop = false;
    let mut next_freq: Option<u32> = None;
    let mut silence = false;

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();

        match event.state {
            KeyState::Down => match event.code {
                KeyCode::Q | KeyCode::Escape => {
                    should_stop = true;
                }
                KeyCode::Z | KeyCode::ArrowLeft => {
                    if state.octave > 2 {
                        state.octave -= 1;
                        if let Some(idx) = state.active_key {
                            next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                        }
                    }
                }
                KeyCode::X | KeyCode::ArrowRight => {
                    if state.octave < 6 {
                        state.octave += 1;
                        if let Some(idx) = state.active_key {
                            next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                        }
                    }
                }
                KeyCode::M => {
                    let muted = !sound::is_muted();
                    sound::set_muted(muted);
                }
                code => {
                    if let Some(idx) = find_key(code) {
                        if state.active_key != Some(idx) {
                            state.active_key = Some(idx);
                            next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                        }
                    }
                }
            },
            KeyState::Up => {
                if let Some(idx) = find_key(event.code) {
                    if state.active_key == Some(idx) {
                        state.active_key = None;
                        silence = true;
                    }
                }
            }
            _ => {}
        }
    });

    if should_stop {
        stop();
    } else if silence {
        sound::stop_tone();
    } else if let Some(freq) = next_freq {
        sound::start_tone(freq);
    }
}

pub fn update() {
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.phase = state.phase.wrapping_add(4);
        vga_gfx::with_backbuffer(|buf| render(&state, buf));
    });

    vga_gfx::present();
}

fn render(state: &PianoState, buf: &mut [u8; FB_SIZE]) {
    buf.fill(COL_BG);

    // 1. Top HUD bar
    vga_gfx::fill_rect(buf, 0, 0, WIDTH as isize, 16, COL_HUD_BG);
    let mute_str = if sound::is_muted() { "MUTE" } else { "ON  " };
    let mut hud = StrBuf::new();
    if let Some(idx) = state.active_key {
        let semi = KEYS[idx].semitone;
        let oct = state.octave + (semi / 12);
        let name = NOTE_NAMES[(semi % 12) as usize];
        let freq = note_freq(state.octave, semi);
        let _ = write!(
            hud,
            "SYNTH O{} {}{} {:4}Hz SPK:{}",
            state.octave, name, oct, freq, mute_str
        );
    } else {
        let _ = write!(
            hud,
            "SYNTH O{} ---    0Hz SPK:{}",
            state.octave, mute_str
        );
    }
    vga_gfx::draw_str_8x8(buf, 8, 4, hud.as_str(), COL_TEXT);

    // 2. Real-time square-wave oscilloscope
    vga_gfx::fill_rect(buf, SCOPE_X - 1, SCOPE_Y - 1, SCOPE_W + 2, SCOPE_H + 2, COL_BORDER);
    vga_gfx::fill_rect(buf, SCOPE_X, SCOPE_Y, SCOPE_W, SCOPE_H, COL_SCOPE_BG);

    // Scope grid
    let mid_y = SCOPE_Y + SCOPE_H / 2;
    vga_gfx::draw_line(buf, SCOPE_X, mid_y, SCOPE_X + SCOPE_W - 1, mid_y, COL_SCOPE_GRID);
    for gx in (SCOPE_X + 30..SCOPE_X + SCOPE_W).step_by(30) {
        vga_gfx::draw_line(buf, gx, SCOPE_Y, gx, SCOPE_Y + SCOPE_H - 1, COL_SCOPE_GRID);
    }

    let active_freq = if sound::is_muted() {
        None
    } else {
        state.active_key.map(|i| note_freq(state.octave, KEYS[i].semitone))
    };

    if let Some(freq) = active_freq {
        let amp = 18isize;
        let high_y = mid_y - amp;
        let low_y = mid_y + amp;
        let mut prev_high = false;

        for dx in 0..SCOPE_W {
            // Fixed-point phase scaled by frequency so higher notes show denser waves
            let p = ((dx as u32 + state.phase) * freq) / 60;
            let is_high = (p & 128) != 0;
            let y = if is_high { high_y } else { low_y };

            if dx > 0 && is_high != prev_high {
                vga_gfx::draw_line(buf, SCOPE_X + dx, high_y, SCOPE_X + dx, low_y, COL_SCOPE_WAVE);
            } else {
                vga_gfx::put_pixel(buf, SCOPE_X + dx, y, COL_SCOPE_WAVE);
                vga_gfx::put_pixel(buf, SCOPE_X + dx, y + 1, COL_SCOPE_WAVE);
            }
            prev_high = is_high;
        }
    } else {
        vga_gfx::draw_line(buf, SCOPE_X, mid_y, SCOPE_X + SCOPE_W - 1, mid_y, COL_SCOPE_WAVE);
    }

    // 3. White keys
    for (i, key) in KEYS.iter().enumerate().filter(|(_, k)| !k.is_black) {
        let pressed = state.active_key == Some(i);
        let x0 = KEY_START_X + (key.white_slot as isize) * WHITE_W;
        let fill = if pressed { COL_WHITE_PRESS } else { COL_WHITE_KEY };
        let y_off = if pressed { 2 } else { 0 };

        // Key body with 2 px gap between keys
        vga_gfx::fill_rect(buf, x0, WHITE_TOP + y_off, WHITE_W - 2, WHITE_BOT - WHITE_TOP - y_off, fill);
        // Bottom 3D lip
        if !pressed {
            vga_gfx::fill_rect(buf, x0, WHITE_BOT - 4, WHITE_W - 2, 4, COL_WHITE_SHADE);
        }

        let note = NOTE_NAMES[(key.semitone % 12) as usize].as_bytes()[0];
        let fg = if pressed { COL_TEXT } else { COL_BLACK_KEY };
        vga_gfx::draw_char_8x8(buf, x0 + 10, WHITE_BOT - 24 + y_off, note, fg);
        vga_gfx::draw_char_8x8(buf, x0 + 10, WHITE_BOT - 13 + y_off, key.label, fg);
    }

    // 4. Black keys on top
    for (i, key) in KEYS.iter().enumerate().filter(|(_, k)| k.is_black) {
        let pressed = state.active_key == Some(i);
        let x0 = KEY_START_X + ((key.white_slot + 1) as isize) * WHITE_W - (BLACK_W / 2) - 1;
        let fill = if pressed { COL_BLACK_PRESS } else { COL_BLACK_KEY };
        let y_off = if pressed { 2 } else { 0 };

        vga_gfx::fill_rect(buf, x0, WHITE_TOP, BLACK_W, BLACK_BOT - WHITE_TOP + y_off, fill);
        if !pressed {
            // Subtle bevel highlight
            vga_gfx::fill_rect(buf, x0 + 2, WHITE_TOP + 2, BLACK_W - 4, BLACK_BOT - WHITE_TOP - 8, COL_BLACK_HI);
        }

        let fg = if pressed { COL_ACCENT } else { COL_TEXT };
        vga_gfx::draw_char_8x8(buf, x0 + 5, BLACK_BOT - 14 + y_off, key.label, fg);
    }

    // 5. Bottom hint
    vga_gfx::draw_str_8x8(buf, 44, 189, "[Z/X]OCT [M]MUTE [Q]EXIT", COL_DIM);
}