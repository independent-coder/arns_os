use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{KeyCode, KeyEvent, KeyState};
use spin::Mutex;
use x86_64::instructions::interrupts as cpu_interrupts;

use crate::fb::{self, Framebuffer};
use crate::{ac97, mouse, sound};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const OCT6_FREQ: [u32; 12] = [
    1047, 1109, 1175, 1245, 1319, 1397, 1480, 1568, 1661, 1760, 1865, 1976,
];

const NOTE_NAMES: [&str; 12] = [
    "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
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

const DEMO_ODE: &[(usize, u16)] = &[
    (2, 20), (2, 20), (3, 20), (4, 20), (4, 20), (3, 20), (2, 20), (1, 20),
    (0, 20), (0, 20), (1, 20), (2, 20), (2, 30), (1, 10), (1, 36),
];
const DEMO_ELISE: &[(usize, u16)] = &[
    (9, 14), (16, 14), (9, 14), (16, 14), (9, 14), (6, 14), (8, 14), (7, 14),
    (5, 28), (0, 14), (2, 14), (5, 14), (6, 28), (2, 14), (13, 14), (6, 14), (7, 28),
];
const DEMO_ARNS: &[(usize, u16)] = &[
    (0, 16), (2, 16), (4, 16), (7, 24), (4, 14), (7, 32), (8, 16), (9, 32),
];

struct PianoState {
    octave: u8,
    held_keys: [bool; 17],
    mouse_key: Option<usize>,
    demo_key: Option<usize>,
    phase: u32,
    waveform: u8, // 0 = Piano, 1 = Sine, 2 = Saw
    use_ac97: bool,
    recording: bool,
    recorded: Vec<(usize, u16)>,
    playback: Vec<(usize, u16)>,
    play_pos: usize,
    play_rem: u16,
    spectrum: [u8; 16],
}

impl PianoState {
    fn is_key_active(&self, idx: usize) -> bool {
        self.held_keys[idx] || self.mouse_key == Some(idx) || self.demo_key == Some(idx)
    }

    fn collect_active_freqs(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(8);
        for idx in 0..KEYS.len() {
            if self.is_key_active(idx) {
                out.push(note_freq(self.octave, KEYS[idx].semitone));
                if out.len() >= 8 {
                    break;
                }
            }
        }
        out
    }
}

static STATE: Mutex<PianoState> = Mutex::new(PianoState {
    octave: 4,
    held_keys: [false; 17],
    mouse_key: None,
    demo_key: None,
    phase: 0,
    waveform: 0,
    use_ac97: true,
    recording: false,
    recorded: Vec::new(),
    playback: Vec::new(),
    play_pos: 0,
    play_rem: 0,
    spectrum: [0; 16],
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

fn sync_audio(freqs: &[u32], use_ac97: bool, wf: u8) {
    if sound::is_muted() {
        sound::stop_tone();
        ac97::set_synth_voices(&[], wf);
        return;
    }
    if use_ac97 && ac97::is_present() {
        sound::stop_tone();
        ac97::set_synth_voices(freqs, wf % 3);
    } else {
        ac97::stop();
        if let Some(&f) = freqs.last() {
            sound::start_tone(f);
        } else {
            sound::stop_tone();
        }
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    let has_ac97 = ac97::is_present();
    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        s.octave = 4;
        s.held_keys = [false; 17];
        s.mouse_key = None;
        s.demo_key = None;
        s.phase = 0;
        s.waveform = 0;
        s.use_ac97 = has_ac97;
        s.recording = false;
        s.recorded.clear();
        s.playback.clear();
        s.play_pos = 0;
        s.play_rem = 0;
        s.spectrum = [0; 16];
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
    let mut audio_dirty = false;
    let mut freqs = Vec::new();
    let mut use_ac97 = true;
    let mut wf = 0u8;

    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        match event.state {
            KeyState::Down => match event.code {
                KeyCode::Q | KeyCode::Escape => should_stop = true,
                KeyCode::Z | KeyCode::ArrowLeft => {
                    if s.octave > 2 {
                        s.octave -= 1;
                        audio_dirty = true;
                    }
                }
                KeyCode::X | KeyCode::ArrowRight => {
                    if s.octave < 6 {
                        s.octave += 1;
                        audio_dirty = true;
                    }
                }
                KeyCode::M => {
                    let muted = !sound::is_muted();
                    sound::set_muted(muted);
                    audio_dirty = true;
                }
                KeyCode::Spacebar => {
                    s.waveform = (s.waveform + 1) % 3;
                    audio_dirty = true;
                }
                KeyCode::B => {
                    if ac97::is_present() {
                        s.use_ac97 = !s.use_ac97;
                        audio_dirty = true;
                    }
                }
                KeyCode::Key1 => {
                    s.playback = DEMO_ODE.to_vec();
                    s.play_pos = 0;
                    s.play_rem = 0;
                }
                KeyCode::Key2 => {
                    s.playback = DEMO_ELISE.to_vec();
                    s.play_pos = 0;
                    s.play_rem = 0;
                }
                KeyCode::Key3 => {
                    s.playback = DEMO_ARNS.to_vec();
                    s.play_pos = 0;
                    s.play_rem = 0;
                }
                KeyCode::R => {
                    s.recording = !s.recording;
                    if s.recording {
                        s.recorded.clear();
                        s.playback.clear();
                        s.demo_key = None;
                    }
                }
                KeyCode::Key4 => {
                    if !s.recorded.is_empty() {
                        s.recording = false;
                        s.playback = s.recorded.clone();
                        s.play_pos = 0;
                        s.play_rem = 0;
                    }
                }
                code => {
                    if let Some(idx) = find_key(code) {
                        s.playback.clear();
                        s.demo_key = None;
                        if !s.held_keys[idx] {
                            s.held_keys[idx] = true;
                            if s.recording {
                                s.recorded.push((idx, 18));
                            }
                            audio_dirty = true;
                        }
                    }
                }
            },
            KeyState::Up => {
                if let Some(idx) = find_key(event.code) {
                    if s.held_keys[idx] {
                        s.held_keys[idx] = false;
                        audio_dirty = true;
                    }
                }
            }
            _ => {}
        }

        if audio_dirty {
            freqs = s.collect_active_freqs();
            use_ac97 = s.use_ac97;
            wf = s.waveform;
        }
    });

    if should_stop {
        stop();
    } else if audio_dirty {
        sync_audio(&freqs, use_ac97, wf);
    }
}

fn hit_test_piano(mx: i32, my: i32, fb_w: usize, fb_h: usize) -> Option<usize> {
    let kb_top = fb_h / 2;
    let kb_h = fb_h.saturating_sub(kb_top + 30);
    let pad = 28usize;
    let kb_w = fb_w.saturating_sub(pad * 2);
    let wk_w = kb_w / 10;
    let bk_w = (wk_w * 58) / 100;
    let bk_h = (kb_h * 60) / 100;

    if my < kb_top as i32 || my >= (kb_top + kb_h) as i32 {
        return None;
    }
    for (idx, k) in KEYS.iter().enumerate() {
        if !k.is_black {
            continue;
        }
        let x0 = (pad + (k.white_slot + 1) * wk_w - bk_w / 2) as i32;
        let x1 = x0 + bk_w as i32;
        if mx >= x0 && mx < x1 && my < (kb_top + bk_h) as i32 {
            return Some(idx);
        }
    }
    for (idx, k) in KEYS.iter().enumerate() {
        if k.is_black {
            continue;
        }
        let x0 = (pad + k.white_slot * wk_w) as i32;
        let x1 = x0 + wk_w as i32;
        if mx >= x0 && mx < x1 {
            return Some(idx);
        }
    }
    None
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    let (mx, my, btn) = mouse::state_hd();
    let left = (btn & 1) != 0;

    let mut audio_dirty = false;
    let mut freqs = Vec::new();
    let mut use_ac97 = true;
    let mut wf = 0u8;

    cpu_interrupts::without_interrupts(|| {
        let mut s = STATE.lock();
        s.phase = s.phase.wrapping_add(5);

        // Mouse click/drag on piano keys
        if left {
            let hit = hit_test_piano(mx, my, fb_w, fb_h);
            if hit != s.mouse_key {
                s.mouse_key = hit;
                if let Some(kidx) = hit {
                    s.playback.clear();
                    s.demo_key = None;
                    if s.recording {
                        s.recorded.push((kidx, 18));
                    }
                }
                audio_dirty = true;
            }
        } else if s.mouse_key.is_some() {
            s.mouse_key = None;
            audio_dirty = true;
        }

        // Demo / recorded sequence playback
        if !s.playback.is_empty() {
            if s.play_rem == 0 {
                if s.play_pos < s.playback.len() {
                    let (kidx, dur) = s.playback[s.play_pos];
                    s.play_pos += 1;
                    s.play_rem = dur;
                    s.demo_key = Some(kidx);
                    audio_dirty = true;
                } else {
                    s.playback.clear();
                    s.demo_key = None;
                    audio_dirty = true;
                }
            } else {
                s.play_rem -= 1;
            }
        }

        if audio_dirty {
            freqs = s.collect_active_freqs();
            use_ac97 = s.use_ac97;
            wf = s.waveform;
        }

        // Animate harmonic spectrum bars across ALL active notes!
        for i in 0..16 {
            let mut target: usize = 0;
            for kidx in 0..KEYS.len() {
                if !s.is_key_active(kidx) {
                    continue;
                }
                let peak = ((kidx * 15) / 16).min(15);
                let dist = (i as isize - peak as isize).unsigned_abs();
                let base = 92usize.saturating_sub(dist * 20);
                let wobble = (((s.phase as usize + i * 19 + kidx * 7) % 16) * 2).min(20);
                target = target.max((base + wobble).min(100));
            }
            let target_u8 = target as u8;
            if s.spectrum[i] < target_u8 {
                s.spectrum[i] = s.spectrum[i].saturating_add(16).min(target_u8);
            } else {
                s.spectrum[i] = s.spectrum[i].saturating_sub(6);
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h, mx, my));
    });

    if audio_dirty {
        sync_audio(&freqs, use_ac97, wf);
    }
}

fn render(s: &PianoState, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
    if fb_w < 320 || fb_h < 200 {
        return;
    }
    let hud_h = 34usize;
    f.clear(12, 16, 26);

    // Top HUD bar
    f.fill_rect(0, 0, fb_w, hud_h, 18, 26, 44);
    f.fill_rect(0, hud_h - 2, fb_w, 2, 56, 189, 248);

    let wf_name = match s.waveform {
        0 => "PIANO",
        1 => "SINE",
        _ => "SAW",
    };
    let backend = if s.use_ac97 && ac97::is_present() { "16-bit Poly8" } else { "PC Spk" };
    let mut chord = String::new();
    let mut active_freqs = Vec::new();
    for idx in 0..KEYS.len() {
        if s.is_key_active(idx) {
            let semi = KEYS[idx].semitone;
            let oct = s.octave + semi / 12;
            active_freqs.push(note_freq(s.octave, semi));
            if !chord.is_empty() {
                chord.push('+');
            }
            chord.push_str(NOTE_NAMES[(semi % 12) as usize]);
            chord.push((b'0' + oct) as char);
        }
    }
    if chord.is_empty() {
        chord.push_str("---");
    }
    let rec_tag = if s.recording { " [REC]" } else { "" };
    let hud = format!(
        "ARNSSYNTH HD 2.0  |  {}  |  Wave:{}  Oct:{}  Notes:{}{}",
        backend, wf_name, s.octave, chord, rec_tag
    );
    f.draw_str_8x8(12, 12, &hud, 232, 244, 255, 1);

    // Upper panel: Left = Polyphonic Oscilloscope, Right = 16-bar Harmonic Spectrum
    let panel_y = hud_h + 14;
    let panel_h = (fb_h / 2).saturating_sub(hud_h + 26);
    let pad = 28usize;
    let total_w = fb_w.saturating_sub(pad * 2);
    let osc_w = (total_w * 58) / 100;
    let spec_x = pad + osc_w + 16;
    let spec_w = total_w.saturating_sub(osc_w + 16);

    f.fill_rect(pad, panel_y, osc_w, panel_h, 8, 13, 22);
    f.draw_rect_outline(pad, panel_y, osc_w, panel_h, 46, 76, 118);
    let mid_y = panel_y + panel_h / 2;
    f.fill_rect(pad + 2, mid_y, osc_w.saturating_sub(4), 1, 28, 44, 68);
    f.draw_str_8x8(pad + 10, panel_y + 8, "POLYPHONIC OSCILLOSCOPE (8 VOICES)", 96, 165, 220, 1);

    if !active_freqs.is_empty() {
        let amp = (panel_h as i32 / 2 - 14).max(10);
        let n_voices = active_freqs.len() as i32;
        let mut prev_y = mid_y as i32;
        for x in 0..osc_w.saturating_sub(4) {
            let mut sum = 0i32;
            for &freq in &active_freqs {
                let cycles = ((freq / 120).max(2).min(14)) as i32;
                let p = ((x as i32 * cycles * 256) / osc_w.max(1) as i32 + (s.phase as i32 * 6)) & 255;
                let v = match s.waveform {
                    1 => {
                        if p < 64 { p * 4 } else if p < 192 { 256 - (p - 64) * 4 } else { -256 + (p - 192) * 4 }
                    }
                    2 => p * 2 - 256,
                    _ => {
                        let s1 = if p < 64 { p * 4 } else if p < 192 { 256 - (p - 64) * 4 } else { -256 + (p - 192) * 4 };
                        let p2 = (p * 2) & 255;
                        let s2 = if p2 < 64 { p2 * 4 } else if p2 < 192 { 256 - (p2 - 64) * 4 } else { -256 + (p2 - 192) * 4 };
                        (s1 * 3 + s2) / 4
                    }
                };
                sum += v;
            }
            let avg = sum / n_voices.max(1);
            let yy = (mid_y as i32 - (avg * amp) / 256).clamp(panel_y as i32 + 2, (panel_y + panel_h - 3) as i32);
            let y0 = prev_y.min(yy) as usize;
            let y1 = prev_y.max(yy) as usize;
            f.fill_rect(pad + 2 + x, y0, 2, (y1 - y0).max(2), 56, 232, 248);
            prev_y = yy;
        }
    }

    // Spectrum box
    f.fill_rect(spec_x, panel_y, spec_w, panel_h, 8, 13, 22);
    f.draw_rect_outline(spec_x, panel_y, spec_w, panel_h, 46, 76, 118);
    f.draw_str_8x8(spec_x + 10, panel_y + 8, "SPECTRUM", 168, 130, 252, 1);
    let bar_slot = (spec_w.saturating_sub(20)) / 16;
    for i in 0..16 {
        let bh = ((s.spectrum[i] as usize) * panel_h.saturating_sub(28)) / 100;
        let bx = spec_x + 10 + i * bar_slot;
        let by = panel_y + panel_h - 6 - bh;
        let (r, g, b) = (
            (56 + i * 12).min(255) as u8,
            (220usize.saturating_sub(i * 6)) as u8,
            248u8,
        );
        if bh > 0 {
            f.fill_rect(bx, by, bar_slot.saturating_sub(4).max(4), bh, r, g, b);
        }
    }

    // Interactive Piano Keyboard
    let kb_top = fb_h / 2;
    let kb_h = fb_h.saturating_sub(kb_top + 30);
    let wk_w = total_w / 10;
    let bk_w = (wk_w * 58) / 100;
    let bk_h = (kb_h * 60) / 100;

    for (idx, k) in KEYS.iter().enumerate() {
        if k.is_black {
            continue;
        }
        let kx = pad + k.white_slot * wk_w;
        let pressed = s.is_key_active(idx);
        let (r, g, b) = if pressed { (86, 224, 255) } else { (236, 240, 248) };
        f.fill_rect(kx + 2, kb_top, wk_w.saturating_sub(4), kb_h, r, g, b);
        f.draw_rect_outline(kx + 2, kb_top, wk_w.saturating_sub(4), kb_h, 30, 40, 58);
        let lbl = [k.label];
        if let Ok(st) = core::str::from_utf8(&lbl) {
            f.draw_str_8x8(kx + wk_w / 2 - 4, kb_top + kb_h - 24, st, 24, 34, 52, 1);
        }
    }

    for (idx, k) in KEYS.iter().enumerate() {
        if !k.is_black {
            continue;
        }
        let kx = pad + (k.white_slot + 1) * wk_w - bk_w / 2;
        let pressed = s.is_key_active(idx);
        let (r, g, b) = if pressed { (248, 128, 64) } else { (22, 26, 36) };
        f.fill_rect(kx, kb_top, bk_w, bk_h, r, g, b);
        f.draw_rect_outline(kx, kb_top, bk_w, bk_h, 76, 92, 124);
        let lbl = [k.label];
        if let Ok(st) = core::str::from_utf8(&lbl) {
            f.draw_str_8x8(kx + bk_w / 2 - 4, kb_top + bk_h - 20, st, 220, 232, 248, 1);
        }
    }

    let fy = fb_h.saturating_sub(24);
    f.fill_rect(0, fy, fb_w, 24, 14, 20, 32);
    f.draw_str_8x8(
        10,
        fy + 8,
        "Accords Polyphoniques (8 notes) | SPACE: Onde | Z/X: Octave | 1/2/3: Demos | R: Rec | 4: Play | ESC: Quitter",
        150,
        180,
        215,
        1,
    );

    let cx = mx.clamp(0, fb_w as i32 - 1) as usize;
    let cy = my.clamp(0, fb_h as i32 - 1) as usize;
    f.fill_rect(cx, cy, 2, 12, 255, 255, 255);
    f.fill_rect(cx, cy, 12, 2, 255, 255, 255);
}
