use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::{ac97, sound};

static ACTIVE: AtomicBool = AtomicBool::new(false);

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
    KeyDef { code: KeyCode::W, label: b'W', semitone: 1,  is_black: true, white_slot: 0 },
    KeyDef { code: KeyCode::E, label: b'E', semitone: 3,  is_black: true, white_slot: 1 },
    KeyDef { code: KeyCode::T, label: b'T', semitone: 6,  is_black: true, white_slot: 3 },
    KeyDef { code: KeyCode::Y, label: b'Y', semitone: 8,  is_black: true, white_slot: 4 },
    KeyDef { code: KeyCode::U, label: b'U', semitone: 10, is_black: true, white_slot: 5 },
    KeyDef { code: KeyCode::O, label: b'O', semitone: 13, is_black: true, white_slot: 7 },
    KeyDef { code: KeyCode::P, label: b'P', semitone: 15, is_black: true, white_slot: 8 },
];

struct PianoState {
    octave: u8,
    active_key: Option<usize>,
    phase: u32,
    waveform: u8, // 0 = Piano, 1 = Sine, 2 = Saw
    use_ac97: bool,
}

static STATE: Mutex<PianoState> = Mutex::new(PianoState {
    octave: 4,
    active_key: None,
    phase: 0,
    waveform: 0,
    use_ac97: true,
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
    let has_ac97 = ac97::is_present();
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.octave = 4;
        state.active_key = None;
        state.phase = 0;
        state.waveform = 0;
        state.use_ac97 = has_ac97;
    });
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn stop() {
    sound::stop_tone();
    ac97::stop();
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
                KeyCode::Q | KeyCode::Escape => should_stop = true,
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
                    if muted {
                        ac97::stop();
                    }
                }
                KeyCode::Spacebar => {
                    state.waveform = (state.waveform + 1) % 3;
                    if let Some(idx) = state.active_key {
                        next_freq = Some(note_freq(state.octave, KEYS[idx].semitone));
                    }
                }
                KeyCode::B => {
                    if ac97::is_present() {
                        state.use_ac97 = !state.use_ac97;
                        silence = true;
                    }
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

    let (use_ac97, wf) = cpu_interrupts::without_interrupts(|| {
        let s = STATE.lock();
        (s.use_ac97 && ac97::is_present(), s.waveform)
    });

    if should_stop {
        stop();
    } else if silence {
        sound::stop_tone();
        ac97::stop();
    } else if let Some(freq) = next_freq {
        if use_ac97 && !sound::is_muted() {
            sound::stop_tone();
            ac97::start_synth_note(freq, wf);
        } else {
            ac97::stop();
            sound::start_tone(freq);
        }
    }
}

pub fn update() {
    let (fb_w, fb_h) = fb::dimensions();
    cpu_interrupts::without_interrupts(|| {
        let mut state = STATE.lock();
        state.phase = state.phase.wrapping_add(4);
        fb::with_fb(|f| render(&state, f, fb_w, fb_h));
    });
}

fn render(state: &PianoState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    if fb_w == 0 || fb_h == 0 {
        return;
    }
    let hud_h = 28usize;
    f.clear(16, 20, 32);

    // 1. Top HD HUD bar
    f.fill_rect(0, 0, fb_w, hud_h, 20, 28, 46);
    f.fill_rect(0, hud_h - 1, fb_w, 1, 56, 189, 248);
    let mute_str = if sound::is_muted() { "MUTE" } else { "ON" };
    let hud = if let Some(idx) = state.active_key {
        let semi = KEYS[idx].semitone;
        let oct = state.octave + (semi / 12);
        let name = NOTE_NAMES[(semi % 12) as usize];
        let freq = note_freq(state.octave, semi);
        format!(
            "ARNS SYNTH HD  |  Octave {}  |  Note: {}{} ({} Hz)  |  SPK: {}  |  Z/X:Oct  M:Mute  Q:Exit",
            state.octave, name, oct, freq, mute_str
        )
    } else {
        format!(
            "ARNS SYNTH HD  |  Octave {}  |  Note: --- (0 Hz)  |  SPK: {}  |  Z/X:Oct  M:Mute  Q:Exit",
            state.octave, mute_str
        )
    };
    f.draw_str_8x8(12, 10, &hud, 235, 245, 255, 1);

    // 2. Wide HD Oscilloscope
    let pad_x = 32usize;
    let scope_x = pad_x;
    let scope_y = hud_h + 20;
    let scope_w = fb_w.saturating_sub(pad_x * 2);
    let scope_h = ((fb_h.saturating_sub(hud_h + 80)) / 3).max(80);
    f.fill_rect(scope_x, scope_y, scope_w, scope_h, 8, 32, 26);
    f.draw_rect_outline(scope_x, scope_y, scope_w, scope_h, 56, 189, 248);

    let mid_y = scope_y + scope_h / 2;
    f.fill_rect(scope_x + 1, mid_y, scope_w.saturating_sub(2), 1, 20, 70, 56);
    for gx in (scope_x + 60..scope_x + scope_w).step_by(60) {
        f.fill_rect(gx, scope_y + 1, 1, scope_h.saturating_sub(2), 20, 70, 56);
    }

    let active_freq = if sound::is_muted() {
        None
    } else {
        state.active_key.map(|i| note_freq(state.octave, KEYS[i].semitone))
    };

    if let Some(freq) = active_freq {
        let amp = (scope_h / 3).max(16);
        let high_y = mid_y - amp;
        let low_y = mid_y + amp;
        let mut prev_high = false;
        for dx in 2..scope_w.saturating_sub(2) {
            let p = ((dx as u32 + state.phase) * freq) / 160;
            let is_high = (p & 128) != 0;
            let y = if is_high { high_y } else { low_y };
            if dx > 2 && is_high != prev_high {
                f.fill_rect(scope_x + dx, high_y, 2, low_y - high_y + 1, 60, 255, 180);
            } else {
                f.fill_rect(scope_x + dx, y, 2, 2, 60, 255, 180);
            }
            prev_high = is_high;
        }
    } else {
        f.fill_rect(scope_x + 2, mid_y, scope_w.saturating_sub(4), 2, 40, 140, 100);
    }

    // 3. HD Piano Keyboard (10 white keys + 7 black keys)
    let kb_top = scope_y + scope_h + 24;
    let kb_h = fb_h.saturating_sub(kb_top + 28).max(120);
    let white_w = (scope_w / 10).max(40);
    let kb_w = white_w * 10;
    let kb_x = (fb_w.saturating_sub(kb_w)) / 2;

    // White keys
    for (idx, k) in KEYS.iter().enumerate() {
        if k.is_black {
            continue;
        }
        let kx = kb_x + k.white_slot * white_w;
        let pressed = state.active_key == Some(idx);
        let (r, g, b) = if pressed { (72, 216, 252) } else { (236, 240, 246) };
        f.fill_rect(kx + 2, kb_top, white_w - 4, kb_h, r, g, b);
        f.draw_rect_outline(kx + 2, kb_top, white_w - 4, kb_h, 40, 50, 68);
        f.draw_char_8x8(kx + white_w / 2 - 4, kb_top + kb_h - 24, k.label, 20, 28, 40, 2);
    }

    // Black keys
    let black_w = (white_w * 3) / 5;
    let black_h = (kb_h * 3) / 5;
    for (idx, k) in KEYS.iter().enumerate() {
        if !k.is_black {
            continue;
        }
        let kx = kb_x + (k.white_slot + 1) * white_w - black_w / 2;
        let pressed = state.active_key == Some(idx);
        let (r, g, b) = if pressed { (240, 148, 40) } else { (22, 26, 36) };
        f.fill_rect(kx, kb_top, black_w, black_h, r, g, b);
        f.draw_rect_outline(kx, kb_top, black_w, black_h, 80, 96, 120);
        f.draw_char_8x8(kx + black_w / 2 - 4, kb_top + black_h - 24, k.label, 230, 235, 245, 2);
    }

    fb::tick_and_draw_fps(f);
}
