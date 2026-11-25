use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::sound;
use crate::vga_buffer::{self, Color};

const WIDTH: usize = 80;
const KEY_START_X: usize = 5; // 10 white keys * 7 cols = 70 cols centered in 80
const KEY_W: usize = 7;
const KEY_TOP_Y: usize = 6;
const WHITE_BOT_Y: usize = 19;
const BLACK_BOT_Y: usize = 13;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// Base frequencies for Octave 6 (C6..B6); lower octaves shift right for accuracy
const OCT6_FREQ: [u32; 12] = [
    1047, 1109, 1175, 1245, 1319, 1397, 1480, 1568, 1661, 1760, 1865, 1976,
];

const NOTE_NAMES: [&str; 12] = [
    "C ", "C#", "D ", "D#", "E ", "F ", "F#", "G ", "G#", "A ", "A#", "B ",
];

struct KeyDef {
    code: KeyCode,
    label: u8,
    semitone: u8,   // 0..16 (C to E next octave)
    is_black: bool,
    white_slot: usize, // For white: 0..10; for black: left adjacent white slot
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

struct HudBuf {
    buf: [u8; WIDTH],
    len: usize,
}

impl HudBuf {
    fn new() -> Self {
        Self {
            buf: [b' '; WIDTH],
            len: 0,
        }
    }
}

impl Write for HudBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if self.len < WIDTH {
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
}

static STATE: Mutex<PianoState> = Mutex::new(PianoState {
    octave: 4,
    active_key: None,
});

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
    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.octave = 4;
        state.active_key = None;
        draw_ui(&state);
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
                        draw_status(&state);
                    }
                }
                KeyCode::X | KeyCode::ArrowRight => {
                    if state.octave < 6 {
                        state.octave += 1;
                        if let Some(idx) = state.active_key {
                            next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                        }
                        draw_status(&state);
                    }
                }
                KeyCode::M => {
                    let muted = !sound::is_muted();
                    sound::set_muted(muted);
                    draw_status(&state);
                }
                code => {
                    if let Some(idx) = find_key(code) {
                        // Ignore auto-repeat if this exact key is already held
                        if state.active_key != Some(idx) {
                            state.active_key = Some(idx);
                            next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                            draw_keys(&state);
                            draw_status(&state);
                        }
                    }
                }
            },
            KeyState::Up => {
                if let Some(idx) = find_key(event.code) {
                    // Only silence if the released key is the currently sounding one
                    if state.active_key == Some(idx) {
                        state.active_key = None;
                        silence = true;
                        draw_keys(&state);
                        draw_status(&state);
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

fn draw_ui(state: &PianoState) {
    // Top title bar
    let mut bar = HudBuf::new();
    let _ = write!(
        bar,
        " ArnsOS SYNTH  [A-L,;] White  [W,E,T,Y,U,O,P] Black  [Z/X] Oct  [Q/Esc] Exit"
    );
    for (x, &b) in bar.buf.iter().enumerate() {
        vga_buffer::write_char_at(0, x, b, Color::White, Color::Blue);
    }

    draw_status(state);
    draw_keys(state);

    // Bottom hint line
    let hint = "Hold a key to sustain a note, release to stop. Press [M] to mute.";
    let start_x = (WIDTH - hint.len()) / 2;
    for (i, &b) in hint.as_bytes().iter().enumerate() {
        vga_buffer::write_char_at(22, start_x + i, b, Color::DarkGray, Color::Black);
    }
}

fn draw_status(state: &PianoState) {
    let mut line = HudBuf::new();
    let mute_str = if sound::is_muted() { "MUTED" } else { "ON   " };

    if let Some(idx) = state.active_key {
        let semi = KEYS[idx].semitone;
        let oct = state.octave + (semi / 12);
        let name = NOTE_NAMES[(semi % 12) as usize];
        let freq = note_freq(state.octave, semi);
        let _ = write!(
            line,
            "      Octave: {}   |   Note: {}{} ({:4} Hz)   |   Speaker: {}",
            state.octave, name, oct, freq, mute_str
        );
    } else {
        let _ = write!(
            line,
            "      Octave: {}   |   Note: ---  (   0 Hz)   |   Speaker: {}",
            state.octave, mute_str
        );
    }

    for (x, &b) in line.buf.iter().enumerate() {
        vga_buffer::write_char_at(3, x, b, Color::LightCyan, Color::Black);
    }
}

fn draw_keys(state: &PianoState) {
    // 1. Draw white keys first
    for (i, key) in KEYS.iter().enumerate().filter(|(_, k)| !k.is_black) {
        let pressed = state.active_key == Some(i);
        let bg = if pressed { Color::Cyan } else { Color::LightGray };
        let fg = if pressed { Color::White } else { Color::Black };
        let x0 = KEY_START_X + key.white_slot * KEY_W;

        for y in KEY_TOP_Y..=WHITE_BOT_Y {
            for dx in 0..(KEY_W - 1) {
                vga_buffer::write_char_at(y, x0 + dx, b' ', fg, bg);
            }
            // Thin dark divider between white keys
            vga_buffer::write_char_at(y, x0 + KEY_W - 1, b' ', Color::Black, Color::Black);
        }

        // Key label & note name near the bottom of each white key
        let note = NOTE_NAMES[(key.semitone % 12) as usize].as_bytes()[0];
        vga_buffer::write_char_at(WHITE_BOT_Y - 2, x0 + 2, note, fg, bg);
        vga_buffer::write_char_at(WHITE_BOT_Y - 1, x0 + 2, key.label, fg, bg);
    }

    // 2. Draw black keys on top, straddling the dividers
    for (i, key) in KEYS.iter().enumerate().filter(|(_, k)| k.is_black) {
        let pressed = state.active_key == Some(i);
        let bg = if pressed { Color::Brown } else { Color::Black };
        let fg = if pressed { Color::Yellow } else { Color::White };
        let x0 = KEY_START_X + (key.white_slot + 1) * KEY_W - 2;

        for y in KEY_TOP_Y..=BLACK_BOT_Y {
            for dx in 0..4 {
                vga_buffer::write_char_at(y, x0 + dx, b' ', fg, bg);
            }
        }

        vga_buffer::write_char_at(BLACK_BOT_Y - 1, x0 + 1, key.label, fg, bg);
    }
}