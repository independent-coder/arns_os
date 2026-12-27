//! **ArnsSpeak Studio** — Pure-Rust `#![no_std]` Klatt-80 / LF-Glottal Speech & Singing Synthesizer.
//!
//! Features:
//! - Bilingual French & English G2P with auto-detection, number expansion & prosody
//! - Inline Singing Mode (`[C4]do [D4]re [E4]mi [G4:2]sol`)
//! - 8 Studio Voice Presets (Studio Male, Studio Female, Aria AI, GLaDOS, Whisper, Radio HQ, Deep Bass, Choir 3x)
//! - HD Interactive Studio UI (`speak` / `tts`):
//!   - Reactive JARVIS / HAL Vocal Core Ring driven by live RMS, F0, Formants & Frication
//!   - Real-time scrolling Formant Spectrogram (F1/F2/F3 + Frication)
//!   - 48 kHz Live Waveform Oscilloscope
//!   - Editable text prompt with clipboard (`Ctrl+C`/`Ctrl+V`), Speed/Pitch/Reverb/Lang controls & WAV export
//! - Shell CLI (`say`), UNIX pipe support (`cat file.txt | say`), and `ArnsAI --speak` streaming voice

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::f32::consts::PI;
use core::sync::atomic::{AtomicBool, Ordering};
use libm::{cosf, sinf};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use arns_tts::{
    FrameTelemetry, Lang, SynthConfig, TELEMETRY_STEP, VoicePreset, encode_wav_stereo_48k,
    synthesize,
};

use crate::{ac97, fb, interrupts, mouse, print, println, ramfs, vga_buffer};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const TOP_H: usize = 26;
const BOT_H: usize = 24;
const SPEC_W: usize = 160;
const SPEC_H: usize = 64;

const DEMOS: [(&str, VoicePreset, Lang, &str); 6] = [
    (
        "F1. Bare-Metal Rust",
        VoicePreset::Aria,
        Lang::En,
        "Welcome to ArnsOS! A sixty four bit operating system written one hundred percent in pure Rust.",
    ),
    (
        "F2. Bonjour ArnsOS (FR)",
        VoicePreset::Aria,
        Lang::Fr,
        "Bonjour! Je suis ArnsSpeak, le synthétiseur vocal natif en Rust pur sur ArnsOS.",
    ),
    (
        "F3. GLaDOS Science",
        VoicePreset::Glados,
        Lang::En,
        "Hello and welcome to the computer aided enrichment center. The cake is a lie, but this kernel is still alive!",
    ),
    (
        "F4. Sing: Ode to Joy",
        VoicePreset::Choir,
        Lang::Fr,
        "[E4]mi [E4]mi [F4]fa [G4]sol [G4]sol [F4]fa [E4]mi [D4]ré [C4]do [C4]do [D4]ré [E4]mi [E4:1.5]mi [D4:0.5]ré [D4:2]ré",
    ),
    (
        "F5. Radio Comms (FR)",
        VoicePreset::Radio,
        Lang::Fr,
        "Ici tour de contrôle ArnsOS. Tous les systèmes sont en ligne, douze coeurs actifs, zéro erreur.",
    ),
    (
        "F6. Deep Narrator",
        VoicePreset::DeepBass,
        Lang::En,
        "In a world written in C, a pure Rust kernel awakens on bare metal.",
    ),
];

struct StudioState {
    text: String,
    editing: bool,
    cfg: SynthConfig,
    detected_lang: Lang,
    phoneme_count: usize,

    // Playback buffer & synchronized telemetry
    pcm: Vec<i16>,
    telemetry: Vec<FrameTelemetry>,
    play_frame: usize, // stereo frame index (0..pcm.len()/2)
    playing: bool,
    last_tick: u64,
    anim_tick: u64,

    // Live visual buffers
    wave: [i16; 256],
    spec: Vec<u8>, // SPEC_W * SPEC_H grayscale/heat spectrogram
    spec_col: usize,
    cur_tel: FrameTelemetry,
    smooth_rms: f32,

    // UI state
    mx: i32,
    my: i32,
    prev_left: bool,
    toast: String,
    toast_until: u64,
}

static STATE: Mutex<Option<StudioState>> = Mutex::new(None);

impl StudioState {
    fn new(initial_text: Option<&str>) -> Self {
        let txt = initial_text
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| String::from(DEMOS[0].3));
        Self {
            text: txt,
            editing: false,
            cfg: SynthConfig::default(),
            detected_lang: Lang::En,
            phoneme_count: 0,
            pcm: Vec::new(),
            telemetry: Vec::new(),
            play_frame: 0,
            playing: false,
            last_tick: interrupts::ticks(),
            anim_tick: 0,
            wave: [0; 256],
            spec: vec![0; SPEC_W * SPEC_H],
            spec_col: 0,
            cur_tel: FrameTelemetry {
                rms: 0.0,
                f0: 0.0,
                f1: 500.0,
                f2: 1500.0,
                f3: 2500.0,
                voiced: 0.0,
                fric: 0.0,
                symbol: "_",
            },
            smooth_rms: 0.0,
            mx: 320,
            my: 240,
            prev_left: false,
            toast: String::new(),
            toast_until: 0,
        }
    }

    fn set_toast(&mut self, msg: impl Into<String>, now: u64) {
        self.toast = msg.into();
        self.toast_until = now + interrupts::TIMER_HZ * 3;
    }

    fn trigger_speak(&mut self, now: u64) {
        if self.text.trim().is_empty() {
            self.set_toast("Type some text first!", now);
            return;
        }
        let out = synthesize(&self.text, self.cfg);
        self.detected_lang = out.detected_lang;
        self.phoneme_count = out.phoneme_count;
        self.pcm = out.stereo_pcm;
        self.telemetry = out.telemetry;
        self.play_frame = 0;
        self.playing = !self.pcm.is_empty();
        self.last_tick = now;
        if self.playing {
            let wav = encode_wav_stereo_48k(&self.pcm);
            let _ = ac97::start_wav_bg_quiet("ArnsSpeak", &wav);
            let dur_s = (self.pcm.len() / 2) as f32 / 48_000.0;
            self.set_toast(
                format!(
                    "Speaking [{} | {}] {:.1}s ({} phonemes)",
                    self.cfg.voice.name(),
                    self.detected_lang.name(),
                    dur_s,
                    self.phoneme_count
                ),
                now,
            );
        }
    }

    fn stop_playback(&mut self) {
        self.playing = false;
        self.play_frame = 0;
        ac97::stop();
    }

    fn export_wav(&mut self, now: u64) {
        if self.pcm.is_empty() {
            let out = synthesize(&self.text, self.cfg);
            self.pcm = out.stereo_pcm;
            self.telemetry = out.telemetry;
            self.detected_lang = out.detected_lang;
            self.phoneme_count = out.phoneme_count;
        }
        if self.pcm.is_empty() {
            self.set_toast("Nothing to export!", now);
            return;
        }
        let wav = encode_wav_stereo_48k(&self.pcm);
        let path = format!("/speak_{}.wav", self.cfg.voice.short_id());
        ramfs::write(&path, &wav);
        self.set_toast(format!("Exported {} ({} KiB)", path, wav.len() / 1024), now);
    }

    fn push_spec_column(&mut self, t: FrameTelemetry) {
        let col = self.spec_col;
        for y in 0..SPEC_H {
            // Frequency axis: bottom = 100 Hz, top = 6500 Hz
            let freq = 100.0 + ((SPEC_H - 1 - y) as f32 / (SPEC_H - 1) as f32) * 6400.0;
            let mut energy = 0.0f32;
            if t.voiced > 0.02 {
                let d1 = (freq - t.f1) / 140.0;
                let d2 = (freq - t.f2) / 210.0;
                let d3 = (freq - t.f3) / 300.0;
                energy += t.voiced * (1.0 / (1.0 + d1 * d1) + 0.85 / (1.0 + d2 * d2) + 0.55 / (1.0 + d3 * d3));
            }
            if t.fric > 0.02 && freq > 2000.0 {
                let df = (freq - 4600.0) / 1400.0;
                energy += t.fric * 0.9 / (1.0 + df * df);
            }
            let v = ((energy * (0.35 + t.rms * 2.4)) * 255.0).clamp(0.0, 255.0) as u8;
            self.spec[y * SPEC_W + col] = v;
        }
        self.spec_col = (self.spec_col + 1) % SPEC_W;
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(initial_arg: &str) {
    if fb::dimensions().0 == 0 {
        println!("ArnsSpeak Studio requires a graphical framebuffer. Use 'say <text>' in text mode.");
        return;
    }
    let trimmed = initial_arg.trim().trim_matches('"');
    let mut st = StudioState::new(if trimmed.is_empty() { None } else { Some(trimmed) });
    let now = interrupts::ticks();
    st.trigger_speak(now);
    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::SeqCst);
    render();
}

pub fn exit() {
    ACTIVE.store(false, Ordering::SeqCst);
    ac97::stop();
    *STATE.lock() = None;
    vga_buffer::redraw_all();
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let now = interrupts::ticks();
    let mut should_exit = false;
    let mut need_render = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        let ctrl = interrupts::ctrl_held();

        if st.editing {
            match key {
                DecodedKey::RawKey(KeyCode::Escape) => {
                    st.editing = false;
                    need_render = true;
                }
                DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') => {
                    st.editing = false;
                    st.trigger_speak(now);
                    need_render = true;
                }
                DecodedKey::Unicode('\x08') => {
                    st.text.pop();
                    need_render = true;
                }
                DecodedKey::Unicode('\x03') => {
                    interrupts::clipboard_set(&st.text);
                    st.set_toast("Copied text to clipboard", now);
                    need_render = true;
                }
                DecodedKey::Unicode('\x16') => {
                    let clip = interrupts::clipboard_get();
                    if !clip.is_empty() {
                        for ch in clip.chars() {
                            if st.text.len() < 320 && !ch.is_control() {
                                st.text.push(ch);
                            }
                        }
                        st.set_toast("Pasted from clipboard", now);
                        need_render = true;
                    }
                }
                DecodedKey::Unicode(c) if !c.is_control() => {
                    if ctrl && (c == 'v' || c == 'V') {
                        let clip = interrupts::clipboard_get();
                        for ch in clip.chars() {
                            if st.text.len() < 320 && !ch.is_control() {
                                st.text.push(ch);
                            }
                        }
                        need_render = true;
                    } else if ctrl && (c == 'c' || c == 'C') {
                        interrupts::clipboard_set(&st.text);
                        st.set_toast("Copied text to clipboard", now);
                        need_render = true;
                    } else if st.text.len() < 320 {
                        st.text.push(c);
                        need_render = true;
                    }
                }
                _ => {}
            }
        } else {
            match key {
                DecodedKey::RawKey(KeyCode::Escape) => {
                    should_exit = true;
                }
                DecodedKey::Unicode('e') | DecodedKey::Unicode('E') => {
                    st.editing = true;
                    need_render = true;
                }
                DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') | DecodedKey::Unicode(' ') => {
                    if st.playing {
                        st.stop_playback();
                    } else {
                        st.trigger_speak(now);
                    }
                    need_render = true;
                }
                DecodedKey::Unicode('w') | DecodedKey::Unicode('W') => {
                    st.export_wav(now);
                    need_render = true;
                }
                DecodedKey::Unicode('l') | DecodedKey::Unicode('L') => {
                    st.cfg.lang = match st.cfg.lang {
                        Lang::Auto => Lang::Fr,
                        Lang::Fr => Lang::En,
                        Lang::En => Lang::Auto,
                    };
                    need_render = true;
                }
                DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
                    st.cfg.speed = (st.cfg.speed + 0.1).clamp(0.5, 2.0);
                    need_render = true;
                }
                DecodedKey::Unicode('-') => {
                    st.cfg.speed = (st.cfg.speed - 0.1).clamp(0.5, 2.0);
                    need_render = true;
                }
                DecodedKey::Unicode(']') => {
                    st.cfg.pitch = (st.cfg.pitch + 0.08).clamp(0.5, 1.8);
                    need_render = true;
                }
                DecodedKey::Unicode('[') => {
                    st.cfg.pitch = (st.cfg.pitch - 0.08).clamp(0.5, 1.8);
                    need_render = true;
                }
                DecodedKey::Unicode(c @ '1'..='8') => {
                    let idx = (c as usize) - ('1' as usize);
                    st.cfg.voice = VoicePreset::ALL[idx];
                    st.trigger_speak(now);
                    need_render = true;
                }
                DecodedKey::RawKey(KeyCode::F1) => { load_demo(st, 0, now); need_render = true; }
                DecodedKey::RawKey(KeyCode::F2) => { load_demo(st, 1, now); need_render = true; }
                DecodedKey::RawKey(KeyCode::F3) => { load_demo(st, 2, now); need_render = true; }
                DecodedKey::RawKey(KeyCode::F4) => { load_demo(st, 3, now); need_render = true; }
                DecodedKey::RawKey(KeyCode::F5) => { load_demo(st, 4, now); need_render = true; }
                DecodedKey::RawKey(KeyCode::F6) => { load_demo(st, 5, now); need_render = true; }
                _ => {}
            }
        }
    }

    if should_exit {
        exit();
    } else if need_render {
        render();
    }
}

fn load_demo(st: &mut StudioState, idx: usize, now: u64) {
    if let Some((_, voice, lang, text)) = DEMOS.get(idx) {
        st.cfg.voice = *voice;
        st.cfg.lang = *lang;
        st.text = String::from(*text);
        st.editing = false;
        st.trigger_speak(now);
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let now = interrupts::ticks();
    let (mx, my, buttons) = mouse::state_hd();
    let left = (buttons & 1) != 0;
    let (fb_w, _fb_h) = fb::dimensions();
    let left_w = 216usize.min(fb_w / 3);
    let cx = left_w + 12;
    let cw = fb_w.saturating_sub(left_w + 22);

    let mut need_render = false;
    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if mx != st.mx || my != st.my {
            st.mx = mx;
            st.my = my;
            need_render = true;
        }

        if left && !st.prev_left {
            let ux = mx.max(0) as usize;
            let uy = my.max(0) as usize;

            // Left sidebar: Voices (TOP_H+30 .. +30+8*24)
            if ux >= 10 && ux < left_w.saturating_sub(8) {
                let vy0 = TOP_H + 30;
                if uy >= vy0 && uy < vy0 + VoicePreset::ALL.len() * 24 {
                    let idx = (uy - vy0) / 24;
                    if idx < VoicePreset::ALL.len() {
                        st.cfg.voice = VoicePreset::ALL[idx];
                        st.editing = false;
                        st.trigger_speak(now);
                        need_render = true;
                    }
                }
                let dy0 = vy0 + VoicePreset::ALL.len() * 24 + 30;
                if uy >= dy0 && uy < dy0 + DEMOS.len() * 24 {
                    let idx = (uy - dy0) / 24;
                    if idx < DEMOS.len() {
                        load_demo(st, idx, now);
                        need_render = true;
                    }
                }
            }

            // Text bar + [SPEAK] / [STOP] / [WAV] buttons (TOP_H + 10 .. + 40)
            let wav_x = cx + cw.saturating_sub(56);
            let stop_x = wav_x.saturating_sub(58);
            let play_x = stop_x.saturating_sub(68);
            if uy >= TOP_H + 10 && uy < TOP_H + 40 {
                if ux >= wav_x && ux < cx + cw {
                    st.export_wav(now);
                    need_render = true;
                } else if ux >= stop_x && ux < wav_x.saturating_sub(4) {
                    st.stop_playback();
                    need_render = true;
                } else if ux >= play_x && ux < stop_x.saturating_sub(4) {
                    st.editing = false;
                    st.trigger_speak(now);
                    need_render = true;
                } else if ux >= cx && ux < play_x.saturating_sub(6) {
                    st.editing = true;
                    need_render = true;
                }
            }

            // Parameter pills row (TOP_H + 48 .. + 72)
            if uy >= TOP_H + 48 && uy < TOP_H + 72 && ux >= cx {
                let rel = ux - cx;
                if rel < 92 {
                    st.cfg.lang = match st.cfg.lang {
                        Lang::Auto => Lang::Fr,
                        Lang::Fr => Lang::En,
                        Lang::En => Lang::Auto,
                    };
                    need_render = true;
                } else if rel >= 100 && rel < 226 {
                    if rel < 163 {
                        st.cfg.speed = (st.cfg.speed - 0.1).clamp(0.5, 2.0);
                    } else {
                        st.cfg.speed = (st.cfg.speed + 0.1).clamp(0.5, 2.0);
                    }
                    need_render = true;
                } else if rel >= 234 && rel < 360 {
                    if rel < 297 {
                        st.cfg.pitch = (st.cfg.pitch - 0.08).clamp(0.5, 1.8);
                    } else {
                        st.cfg.pitch = (st.cfg.pitch + 0.08).clamp(0.5, 1.8);
                    }
                    need_render = true;
                } else if rel >= 368 && rel < 494 {
                    if rel < 431 {
                        st.cfg.reverb = (st.cfg.reverb - 0.08).clamp(0.0, 0.70);
                    } else {
                        st.cfg.reverb = (st.cfg.reverb + 0.08).clamp(0.0, 0.70);
                    }
                    need_render = true;
                }
            }
        }
        st.prev_left = left;

        // Sync visualizers cleanly with continuous DMA WAV playback (0 underrun clicks!)
        if now != st.last_tick {
            let dt = now.wrapping_sub(st.last_tick).min(3) as usize;
            st.last_tick = now;
            st.anim_tick = st.anim_tick.wrapping_add(1);

            if st.playing {
                let total_frames = st.pcm.len() / 2;
                let cur_frame = if let Some((pos, total, _)) = ac97::playback_progress() {
                    if total > 0 {
                        ((pos as u64 * total_frames as u64) / total as u64) as usize
                    } else {
                        (st.play_frame + dt * 800).min(total_frames)
                    }
                } else {
                    total_frames
                };

                let prev = st.play_frame;
                st.play_frame = cur_frame.min(total_frames);

                if st.play_frame < total_frames {
                    // Update oscilloscope from current playback window
                    let win_start = st.play_frame.saturating_sub(256);
                    let win_end = (win_start + 512).min(total_frames);
                    let avail = win_end.saturating_sub(win_start).max(1);
                    for i in 0..256 {
                        let idx = (win_start + (i * avail) / 256).min(total_frames.saturating_sub(1));
                        st.wave[i] = st.pcm[idx * 2];
                    }

                    // Update telemetry & spectrogram
                    let t_idx = (st.play_frame / TELEMETRY_STEP).min(st.telemetry.len().saturating_sub(1));
                    if let Some(&tel) = st.telemetry.get(t_idx) {
                        st.cur_tel = tel;
                        st.smooth_rms = st.smooth_rms * 0.55 + tel.rms * 0.45;
                        if st.play_frame != prev {
                            st.push_spec_column(tel);
                        }
                    }
                    need_render = true;
                } else {
                    st.playing = false;
                    st.smooth_rms *= 0.5;
                    need_render = true;
                }
            } else {
                // Gentle idle breathing decay for the vocal ring
                if st.smooth_rms > 0.002 || (st.anim_tick % 2 == 0) {
                    st.smooth_rms *= 0.85;
                    for w in st.wave.iter_mut() {
                        *w = (*w as i32 * 7 / 10) as i16;
                    }
                    need_render = true;
                }
            }
        }
    }

    ac97::poll();

    if need_render {
        render();
    }
}

#[inline]
fn heat_color(v: u8) -> (u8, u8, u8) {
    if v < 32 {
        (10 + v / 4, 14 + v / 3, 28 + v)
    } else if v < 110 {
        let u = (v - 32) as u16;
        (18 + (u * 50 / 78) as u8, 25 + (u * 160 / 78) as u8, 60 + (u * 195 / 78) as u8)
    } else if v < 190 {
        let u = (v - 110) as u16;
        (68 + (u * 180 / 80) as u8, 185 + (u * 55 / 80) as u8, 255 - (u * 90 / 80) as u8)
    } else {
        let u = (v - 190) as u16;
        (248, 240 - (u * 80 / 65) as u8, 165 + (u * 90 / 65) as u8)
    }
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };
    let now = interrupts::ticks();

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let theme = &crate::ui::TOKYO_NIGHT;

        f.fill_rect(0, 0, fb_w, fb_h, theme.bg.0, theme.bg.1, theme.bg.2);

        // Title bar
        let title = format!(
            "ArnsSpeak Studio — Klatt-80 Formant & Singing Synth | {} | {}",
            st.cfg.voice.name(),
            if st.playing { "SPEAKING" } else { "READY" }
        );
        crate::ui::draw_top_bar(f, TOP_H, &title, Some("48 kHz Stereo"), theme);

        // Left Sidebar
        let left_w = 216usize.min(fb_w / 3);
        f.fill_rect(0, TOP_H, left_w, fb_h.saturating_sub(TOP_H + BOT_H), theme.panel.0, theme.panel.1, theme.panel.2);
        f.fill_rect(left_w, TOP_H, 1, fb_h.saturating_sub(TOP_H + BOT_H), theme.border.0, theme.border.1, theme.border.2);

        f.draw_str_8x8(12, TOP_H + 12, "VOICES (1-8)", theme.accent.0, theme.accent.1, theme.accent.2, 1);
        for (i, &vp) in VoicePreset::ALL.iter().enumerate() {
            let y = TOP_H + 30 + i * 24;
            let sel = vp == st.cfg.voice;
            if sel {
                f.fill_rect(8, y, left_w.saturating_sub(16), 21, 46, 56, 92);
                f.draw_rect_outline(8, y, left_w.saturating_sub(16), 21, theme.accent.0, theme.accent.1, theme.accent.2);
            }
            let lbl = format!("{}. {}", i + 1, vp.name());
            let (r, g, b) = if sel { (255, 255, 255) } else { theme.text };
            f.draw_str_8x8(16, y + 6, &lbl, r, g, b, 1);
        }

        let dy0 = TOP_H + 30 + VoicePreset::ALL.len() * 24 + 12;
        f.draw_str_8x8(12, dy0, "SHOWCASE DEMOS (F1-F6)", 187, 154, 247, 1);
        for (i, (name, _, _, _)) in DEMOS.iter().enumerate() {
            let y = dy0 + 18 + i * 24;
            if y + 22 < fb_h.saturating_sub(BOT_H) {
                f.fill_rect(8, y, left_w.saturating_sub(16), 20, 26, 30, 46);
                f.draw_str_8x8(14, y + 6, name, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
            }
        }

        // Main Right Area
        let cx = left_w + 12;
        let cw = fb_w.saturating_sub(left_w + 22);

        // Text Input Bar + Action Buttons
        let wav_x = cx + cw.saturating_sub(56);
        let stop_x = wav_x.saturating_sub(58);
        let play_x = stop_x.saturating_sub(68);
        let box_w = play_x.saturating_sub(cx + 6);

        let bcol = if st.editing { theme.accent } else { theme.border };
        f.fill_rect(cx, TOP_H + 10, box_w, 28, 16, 18, 28);
        f.draw_rect_outline(cx, TOP_H + 10, box_w, 28, bcol.0, bcol.1, bcol.2);
        let max_chars = box_w.saturating_sub(16) / 8;
        let mut shown = st.text.clone();
        if st.editing {
            shown.push('_');
        }
        let char_count = shown.chars().count();
        let display_txt: String = if char_count > max_chars && max_chars > 3 {
            shown.chars().skip(char_count - max_chars).collect()
        } else {
            shown
        };
        f.draw_str_8x8(cx + 8, TOP_H + 20, &display_txt, 240, 245, 255, 1);

        // [SPEAK], [STOP], [WAV] buttons
        f.fill_rect(play_x, TOP_H + 10, 64, 28, 52, 140, 96);
        f.draw_str_8x8(play_x + 12, TOP_H + 20, "SPEAK", 255, 255, 255, 1);
        f.fill_rect(stop_x, TOP_H + 10, 54, 28, 160, 62, 78);
        f.draw_str_8x8(stop_x + 11, TOP_H + 20, "STOP", 255, 255, 255, 1);
        f.fill_rect(wav_x, TOP_H + 10, 56, 28, 70, 92, 160);
        f.draw_str_8x8(wav_x + 16, TOP_H + 20, "WAV", 255, 255, 255, 1);

        // Parameter Pills Row
        let py = TOP_H + 48;
        let pills = [
            (cx, 92usize, format!("Lang:{}", st.cfg.lang.name())),
            (cx + 100, 126, format!("Spd:{:.1}x -/+", st.cfg.speed)),
            (cx + 234, 126, format!("Pit:{:.2} -/+", st.cfg.pitch)),
            (cx + 368, 126, format!("Rev:{:2}% -/+", (st.cfg.reverb * 100.0) as u32)),
        ];
        for (px, pw, lbl) in &pills {
            if px + pw <= cx + cw {
                f.fill_rect(*px, py, *pw, 22, 28, 33, 52);
                f.draw_rect_outline(*px, py, *pw, 22, theme.border.0, theme.border.1, theme.border.2);
                f.draw_str_8x8(*px + 8, py + 7, lbl, theme.text.0, theme.text.1, theme.text.2, 1);
            }
        }

        // Visualizers Area
        let vy = TOP_H + 82;
        let total_vh = fb_h.saturating_sub(vy + BOT_H + 10);
        let scope_h = (total_vh / 4).clamp(64, 120);
        let top_vh = total_vh.saturating_sub(scope_h + 10);

        if top_vh > 80 {
            let ring_w = (cw * 46) / 100;
            let spec_x = cx + ring_w + 10;
            let spec_w = cw.saturating_sub(ring_w + 10);

            // 1) Reactive JARVIS / HAL Vocal Core Ring
            f.fill_rect(cx, vy, ring_w, top_vh, 10, 12, 22);
            f.draw_rect_outline(cx, vy, ring_w, top_vh, theme.border.0, theme.border.1, theme.border.2);
            f.draw_str_8x8(cx + 10, vy + 8, "VOCAL CORE (FORMANT-REACTIVE)", theme.accent.0, theme.accent.1, theme.accent.2, 1);

            let rcx = (cx + ring_w / 2) as i32;
            let rcy = (vy + top_vh / 2 + 6) as i32;
            let max_r = ((ring_w.min(top_vh) as f32) * 0.36).max(24.0);
            let energy = st.smooth_rms.clamp(0.0, 1.0);
            let idle_pulse = 0.04 * sinf(st.anim_tick as f32 * 0.08);
            let base_r = max_r * (0.52 + energy * 0.42 + idle_pulse);

            let ring_col = if st.cfg.voice == VoicePreset::Glados {
                (255, 190, 70)
            } else if st.cur_tel.fric > 0.25 {
                (247, 118, 142)
            } else if st.cfg.voice == VoicePreset::Choir {
                (187, 154, 247)
            } else {
                (125, 207, 255)
            };

            // Draw 48 radial frequency spokes + outer & inner rings
            let spokes = 48usize;
            let rot = st.anim_tick as f32 * 0.025;
            let mut prev_ox = 0i32;
            let mut prev_oy = 0i32;
            let mut first_ox = 0i32;
            let mut first_oy = 0i32;
            for k in 0..spokes {
                let ang = (k as f32 / spokes as f32) * 2.0 * PI + rot;
                let harm = sinf(ang * 3.0 + st.cur_tel.f1 * 0.01) * 0.5
                    + cosf(ang * 5.0 - st.cur_tel.f2 * 0.004) * 0.5;
                let spoke_len = base_r * (1.0 + energy * 0.45 * (0.5 + 0.5 * harm));
                let inner_r = base_r * 0.62;
                let ix = rcx + (cosf(ang) * inner_r) as i32;
                let iy = rcy + (sinf(ang) * inner_r) as i32;
                let ox = rcx + (cosf(ang) * spoke_len) as i32;
                let oy = rcy + (sinf(ang) * spoke_len) as i32;
                crate::ui::gdi::draw_line(f, ix, iy, ox, oy, ring_col);
                if k == 0 {
                    first_ox = ox;
                    first_oy = oy;
                } else {
                    crate::ui::gdi::draw_line(f, prev_ox, prev_oy, ox, oy, (220, 240, 255));
                }
                prev_ox = ox;
                prev_oy = oy;
            }
            crate::ui::gdi::draw_line(f, prev_ox, prev_oy, first_ox, first_oy, (220, 240, 255));

            // Center Phoneme + F0 readout
            let ph_txt = format!("[{}]", st.cur_tel.symbol);
            f.draw_str_8x8(
                (rcx - (ph_txt.len() as i32 * 4)) as usize,
                (rcy - 10) as usize,
                &ph_txt,
                255,
                255,
                255,
                1,
            );
            let f0_txt = format!("{:.0} Hz", st.cur_tel.f0);
            f.draw_str_8x8(
                (rcx - (f0_txt.len() as i32 * 4)) as usize,
                (rcy + 4) as usize,
                &f0_txt,
                ring_col.0,
                ring_col.1,
                ring_col.2,
                1,
            );

            // 2) Live Scrolling Formant Spectrogram
            f.fill_rect(spec_x, vy, spec_w, top_vh, 10, 12, 22);
            f.draw_rect_outline(spec_x, vy, spec_w, top_vh, theme.border.0, theme.border.1, theme.border.2);
            let iw = spec_w.saturating_sub(2);
            let ih = top_vh.saturating_sub(26);
            if iw > 8 && ih > 8 {
                for py_i in 0..ih {
                    let sy = (py_i * SPEC_H) / ih;
                    let row = sy * SPEC_W;
                    for px_i in 0..iw {
                        let sx = (st.spec_col + (px_i * SPEC_W) / iw) % SPEC_W;
                        let (r, g, b) = heat_color(st.spec[row + sx]);
                        f.put_pixel(spec_x + 1 + px_i, vy + 24 + py_i, r, g, b);
                    }
                }
            }
            let fmt_hdr = format!(
                "FORMANTS  F1:{:.0}  F2:{:.0}  F3:{:.0} Hz",
                st.cur_tel.f1, st.cur_tel.f2, st.cur_tel.f3
            );
            f.draw_str_8x8(spec_x + 10, vy + 8, &fmt_hdr, 240, 245, 255, 1);
        }

        // 3) Bottom 48 kHz Waveform Oscilloscope
        let scope_y = vy + top_vh + 10;
        if scope_h > 30 {
            f.fill_rect(cx, scope_y, cw, scope_h, 10, 12, 20);
            f.draw_rect_outline(cx, scope_y, cw, scope_h, theme.border.0, theme.border.1, theme.border.2);
            let mid = (scope_y + scope_h / 2) as i32;
            f.fill_rect(cx + 1, mid as usize, cw - 2, 1, 28, 34, 52);
            let mut px0 = cx as i32 + 2;
            let mut py0 = mid;
            for i in 0..256usize {
                let sx = cx as i32 + 2 + ((i * (cw - 4)) / 255) as i32;
                let v = st.wave[i] as i32;
                let sy = (mid - (v * ((scope_h as i32) / 2 - 6)) / 32768)
                    .clamp(scope_y as i32 + 2, (scope_y + scope_h - 3) as i32);
                if i > 0 {
                    crate::ui::gdi::draw_line(f, px0, py0, sx, sy, (125, 207, 255));
                }
                px0 = sx;
                py0 = sy;
            }
            let prog = if !st.pcm.is_empty() {
                (st.play_frame * 100) / (st.pcm.len() / 2).max(1)
            } else {
                0
            };
            let sc_lbl = format!("48 kHz STEREO OSCILLOSCOPE  ({}%)", prog);
            f.draw_str_8x8(cx + 10, scope_y + 8, &sc_lbl, theme.text_dim.0, theme.text_dim.1, theme.text_dim.2, 1);
        }

        // Bottom Status Bar
        let hints = if now < st.toast_until && !st.toast.is_empty() {
            st.toast.as_str()
        } else if st.editing {
            "TYPING MODE: Enter:Speak  Ctrl+V/C:Paste/Copy  Singing: [C4]la [E4]la  Esc:Done Editing"
        } else {
            "1-8:Voices  F1-F6:Demos  E:Edit Text  Space:Speak/Stop  W:Export WAV  L:Lang  +/-:Speed  [/]:Pitch  Esc:Quit"
        };
        crate::ui::draw_status_bar(f, BOT_H, hints, theme);
        crate::ui::draw_cursor(f, st.mx, st.my);
    });
}

// ================================ SHELL CLI (`say`) & AI STREAMING ================================

/// Streaming speech helper for `ArnsAI --speak` (non-blocking capped live buffer).
pub fn speak_ai_sentence(text: &str) {
    let cleaned = text.trim();
    if cleaned.is_empty() {
        return;
    }
    let cfg = SynthConfig {
        voice: VoicePreset::Aria,
        lang: Lang::Auto,
        speed: 1.08,
        pitch: 1.0,
        reverb: 0.14,
    };
    let out = synthesize(cleaned, cfg);
    if !out.stereo_pcm.is_empty() {
        ac97::push_live_pcm_48k_capped(&out.stereo_pcm, 1_152_000);
        ac97::poll();
    }
}

fn parse_f32_arg(s: &str) -> Option<f32> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut val = 0.0f32;
    let mut frac = 0.0f32;
    let mut div = 1.0f32;
    let mut in_frac = false;
    for b in s.bytes() {
        if b == b'.' && !in_frac {
            in_frac = true;
        } else if b.is_ascii_digit() {
            let d = (b - b'0') as f32;
            if in_frac {
                div *= 10.0;
                frac += d / div;
            } else {
                val = val * 10.0 + d;
            }
        } else {
            return None;
        }
    }
    Some(val + frac)
}

/// Shell command: `say [-v voice] [-fr|-en] [-s speed] [-p pitch] [-r reverb] [-o file.wav] <text>`
pub fn run_say(arg: &str) {
    let trimmed = arg.trim();
    if trimmed.is_empty() || trimmed == "-h" || trimmed == "--help" {
        vga_buffer::set_color(vga_buffer::Color::LightCyan, vga_buffer::Color::Black);
        println!("=== ArnsSpeak — Pure-Rust Klatt-80 Speech & Singing Synthesizer ===");
        vga_buffer::clear_color();
        println!("Usage:");
        println!("  say <text>                       Speak text (auto FR/EN detection)");
        println!("  say -v <voice> <text>            Choose voice: male, female, aria, glados, whisper, radio, bass, choir");
        println!("  say -fr / -en <text>             Force French or English phonetics");
        println!("  say -s <0.5..2.0> -p <0.5..1.8>  Adjust speed & pitch");
        println!("  say -o <file.wav> <text>         Save 48 kHz Stereo WAV to ArnsFS");
        println!("  say --sing                       Play built-in singing melody demo");
        println!("  speak / tts [text]               Launch HD ArnsSpeak Studio UI");
        println!("  cat file.txt | say               Speak piped shell output");
        println!("Singing syntax: say -v choir \"[C4]do [D4]ré [E4]mi [G4:2]sol\"");
        return;
    }

    let mut cfg = SynthConfig::default();
    let mut out_wav: Option<String> = None;
    let mut text_parts: Vec<String> = Vec::new();

    // Simple quote-aware tokenizer
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    for ch in trimmed.chars() {
        if ch == '"' {
            in_q = !in_q;
        } else if ch.is_whitespace() && !in_q {
            if !cur.is_empty() {
                tokens.push(core::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        match tok {
            "-v" | "--voice" if i + 1 < tokens.len() => {
                if let Some(vp) = VoicePreset::from_str(&tokens[i + 1]) {
                    cfg.voice = vp;
                } else {
                    println!("say: unknown voice '{}' (try: male, female, aria, glados, whisper, radio, bass, choir)", tokens[i + 1]);
                    return;
                }
                i += 2;
            }
            "-fr" => { cfg.lang = Lang::Fr; i += 1; }
            "-en" => { cfg.lang = Lang::En; i += 1; }
            "-l" | "--lang" if i + 1 < tokens.len() => {
                cfg.lang = match tokens[i + 1].to_ascii_lowercase().as_str() {
                    "fr" => Lang::Fr,
                    "en" => Lang::En,
                    _ => Lang::Auto,
                };
                i += 2;
            }
            "-s" | "--speed" if i + 1 < tokens.len() => {
                if let Some(v) = parse_f32_arg(&tokens[i + 1]) {
                    cfg.speed = v.clamp(0.5, 2.0);
                }
                i += 2;
            }
            "-p" | "--pitch" if i + 1 < tokens.len() => {
                if let Some(v) = parse_f32_arg(&tokens[i + 1]) {
                    cfg.pitch = v.clamp(0.5, 2.0);
                }
                i += 2;
            }
            "-r" | "--reverb" if i + 1 < tokens.len() => {
                if let Some(v) = parse_f32_arg(&tokens[i + 1]) {
                    cfg.reverb = v.clamp(0.0, 0.72);
                }
                i += 2;
            }
            "-o" | "--out" if i + 1 < tokens.len() => {
                out_wav = Some(tokens[i + 1].clone());
                i += 2;
            }
            "--sing" => {
                cfg.voice = VoicePreset::Choir;
                cfg.lang = Lang::Fr;
                text_parts.push(String::from(DEMOS[3].3));
                i += 1;
            }
            "--demo" => {
                cfg.voice = VoicePreset::Aria;
                cfg.lang = Lang::En;
                text_parts.push(String::from(DEMOS[0].3));
                i += 1;
            }
            _ => {
                text_parts.push(tokens[i].clone());
                i += 1;
            }
        }
    }

    let text = text_parts.join(" ");
    if text.trim().is_empty() {
        println!("say: no text provided.");
        return;
    }

    let out = synthesize(&text, cfg);
    if out.stereo_pcm.is_empty() {
        println!("say: nothing to synthesize.");
        return;
    }

    let wav = encode_wav_stereo_48k(&out.stereo_pcm);
    let dur_s = (out.stereo_pcm.len() / 2) as f32 / 48_000.0;

    if let Some(path) = out_wav {
        let resolved = crate::shell::resolve_arns_path(&path);
        ramfs::write(&resolved, &wav);
        println!(
            "ArnsSpeak: saved '{}' ({:.2}s, {} KiB | {} | {})",
            resolved,
            dur_s,
            wav.len() / 1024,
            cfg.voice.name(),
            out.detected_lang.name()
        );
    } else {
        println!(
            "ArnsSpeak [{} | {}]: {:.2}s ({} phonemes)",
            cfg.voice.name(),
            out.detected_lang.name(),
            dur_s,
            out.phoneme_count
        );
    }

    if ac97::is_present() {
        let _ = ac97::start_wav_bg_quiet("ArnsSpeak", &wav);
    } else {
        print!("");
        println!("(Note: no AC'97/HDA audio device detected; WAV synthesis succeeded)");
    }
}
