//! Klatt-80 Cascade/Parallel Formant Synthesizer + LF Glottal Source + Stereo FX Engine (48 kHz).

use alloc::vec;
use alloc::vec::Vec;
use core::f32::consts::PI;
use libm::{cosf, expf, log2f, powf, roundf, sinf, sqrtf, tanhf};

use crate::g2p::{Lang, PhonemeEvent, text_to_phonemes};

pub const SAMPLE_RATE: f32 = 48_000.0;
pub const TELEMETRY_STEP: usize = 480; // 10 ms per telemetry frame (100 Hz)

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoicePreset {
    StudioMale,
    StudioFemale,
    Aria,
    Glados,
    Whisper,
    Radio,
    DeepBass,
    Choir,
}

impl VoicePreset {
    pub const ALL: [VoicePreset; 8] = [
        Self::StudioMale,
        Self::StudioFemale,
        Self::Aria,
        Self::Glados,
        Self::Whisper,
        Self::Radio,
        Self::DeepBass,
        Self::Choir,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::StudioMale => "Studio Male",
            Self::StudioFemale => "Studio Female",
            Self::Aria => "Aria AI",
            Self::Glados => "GLaDOS",
            Self::Whisper => "Whisper",
            Self::Radio => "Radio HQ",
            Self::DeepBass => "Deep Bass",
            Self::Choir => "Choir 3x",
        }
    }

    pub fn short_id(self) -> &'static str {
        match self {
            Self::StudioMale => "male",
            Self::StudioFemale => "female",
            Self::Aria => "aria",
            Self::Glados => "glados",
            Self::Whisper => "whisper",
            Self::Radio => "radio",
            Self::DeepBass => "bass",
            Self::Choir => "choir",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "male" | "m" | "homme" | "studio" => Some(Self::StudioMale),
            "female" | "f" | "femme" => Some(Self::StudioFemale),
            "aria" | "ai" | "jarvis" => Some(Self::Aria),
            "glados" | "robot" | "auto" => Some(Self::Glados),
            "whisper" | "murmure" | "chuchote" => Some(Self::Whisper),
            "radio" | "walkie" | "comms" => Some(Self::Radio),
            "bass" | "deep" | "narrator" => Some(Self::DeepBass),
            "choir" | "chorus" | "sing" | "chant" => Some(Self::Choir),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SynthConfig {
    pub voice: VoicePreset,
    pub lang: Lang,
    /// Speech rate multiplier (0.5..2.0, default 1.0)
    pub speed: f32,
    /// Pitch multiplier (0.5..2.0, default 1.0)
    pub pitch: f32,
    /// Reverb wet mix (0.0..0.75)
    pub reverb: f32,
}

impl Default for SynthConfig {
    fn default() -> Self {
        Self {
            voice: VoicePreset::Aria,
            lang: Lang::Auto,
            speed: 1.0,
            pitch: 1.0,
            reverb: 0.18,
        }
    }
}

/// 10 ms telemetry snapshot for ArnsSpeak Studio visualizers.
#[derive(Clone, Copy, Debug)]
pub struct FrameTelemetry {
    pub rms: f32,
    pub f0: f32,
    pub f1: f32,
    pub f2: f32,
    pub f3: f32,
    pub voiced: f32,
    pub fric: f32,
    pub symbol: &'static str,
}

pub struct SynthOutput {
    /// Interleaved 48 kHz stereo 16-bit PCM (`[L, R, L, R, ...]`)
    pub stereo_pcm: Vec<i16>,
    /// 100 Hz telemetry frames aligned with `stereo_pcm`
    pub telemetry: Vec<FrameTelemetry>,
    /// Resolved language (FR or EN)
    pub detected_lang: Lang,
    /// Total phoneme count
    pub phoneme_count: usize,
}

// ================================ DSP FILTERS ================================

#[derive(Clone, Copy, Default)]
struct Resonator {
    a: f32,
    b: f32,
    c: f32,
    y1: f32,
    y2: f32,
}

impl Resonator {
    fn set(&mut self, freq: f32, bw: f32) {
        let f = freq.clamp(60.0, SAMPLE_RATE * 0.44);
        let b = bw.clamp(25.0, 4500.0);
        let r = expf(-PI * b / SAMPLE_RATE);
        self.c = -(r * r);
        self.b = 2.0 * r * cosf(2.0 * PI * f / SAMPLE_RATE);
        self.a = 1.0 - self.b - self.c;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.a * x + self.b * self.y1 + self.c * self.y2;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

#[derive(Clone, Copy, Default)]
struct AntiResonator {
    a: f32,
    b: f32,
    c: f32,
    x1: f32,
    x2: f32,
}

impl AntiResonator {
    fn set(&mut self, freq: f32, bw: f32) {
        let f = freq.clamp(120.0, SAMPLE_RATE * 0.44);
        let b = bw.clamp(40.0, 3000.0);
        let r = expf(-PI * b / SAMPLE_RATE);
        let c_p = -(r * r);
        let b_p = 2.0 * r * cosf(2.0 * PI * f / SAMPLE_RATE);
        // Normalize so max gain across the spectrum is <= 1.0 (never explodes on nasals!)
        let norm = 1.0 / (1.0 + b_p.abs() + c_p.abs());
        self.a = norm;
        self.b = -b_p * norm;
        self.c = -c_p * norm;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.a * x + self.b * self.x1 + self.c * self.x2;
        self.x2 = self.x1;
        self.x1 = x;
        y
    }
}

/// 2-pole constant-0dB-peak Bandpass filter (zeros at DC & Nyquist) for clean, non-harsh fricatives.
#[derive(Clone, Copy, Default)]
struct Bandpass {
    a: f32,
    b: f32,
    c: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Bandpass {
    fn set(&mut self, freq: f32, bw: f32) {
        let f = freq.clamp(200.0, SAMPLE_RATE * 0.42);
        let b = bw.clamp(80.0, 5000.0);
        let r = expf(-PI * b / SAMPLE_RATE);
        self.c = -(r * r);
        self.b = 2.0 * r * cosf(2.0 * PI * f / SAMPLE_RATE);
        // Exact unity peak gain at center frequency
        self.a = (1.0 - r * r) * 0.5;
    }

    #[inline(always)]
    fn process(&mut self, x: f32) -> f32 {
        let y = self.a * (x - self.x2) + self.b * self.y1 + self.c * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

struct XorShift32(u32);
impl XorShift32 {
    #[inline(always)]
    fn next_f32(&mut self) -> f32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        ((x as i32) as f32) * (1.0 / 2_147_483_648.0)
    }
}

/// Lightweight Schroeder Stereo Reverb (4 comb + 2 allpass).
struct StereoReverb {
    comb_l: [Vec<f32>; 2],
    comb_r: [Vec<f32>; 2],
    idx_l: [usize; 2],
    idx_r: [usize; 2],
    ap_l: Vec<f32>,
    ap_r: Vec<f32>,
    ap_idx_l: usize,
    ap_idx_r: usize,
}

impl StereoReverb {
    fn new() -> Self {
        Self {
            comb_l: [vec![0.0; 1687], vec![0.0; 2053]],
            comb_r: [vec![0.0; 1741], vec![0.0; 2111]],
            idx_l: [0; 2],
            idx_r: [0; 2],
            ap_l: vec![0.0; 557],
            ap_r: vec![0.0; 593],
            ap_idx_l: 0,
            ap_idx_r: 0,
        }
    }

    #[inline(always)]
    fn process(&mut self, in_l: f32, in_r: f32, wet: f32) -> (f32, f32) {
        if wet <= 0.005 {
            return (in_l, in_r);
        }
        let fb = 0.72f32;
        let mut acc_l = 0.0f32;
        let mut acc_r = 0.0f32;

        for k in 0..2 {
            let il = self.idx_l[k];
            let yl = self.comb_l[k][il];
            self.comb_l[k][il] = in_l + yl * fb;
            self.idx_l[k] = (il + 1) % self.comb_l[k].len();
            acc_l += yl;

            let ir = self.idx_r[k];
            let yr = self.comb_r[k][ir];
            self.comb_r[k][ir] = in_r + yr * fb;
            self.idx_r[k] = (ir + 1) % self.comb_r[k].len();
            acc_r += yr;
        }
        acc_l *= 0.5;
        acc_r *= 0.5;

        // Allpass diffusion
        let al_buf = self.ap_l[self.ap_idx_l];
        let al_out = -0.5 * acc_l + al_buf;
        self.ap_l[self.ap_idx_l] = acc_l + 0.5 * al_out;
        self.ap_idx_l = (self.ap_idx_l + 1) % self.ap_l.len();

        let ar_buf = self.ap_r[self.ap_idx_r];
        let ar_out = -0.5 * acc_r + ar_buf;
        self.ap_r[self.ap_idx_r] = acc_r + 0.5 * ar_out;
        self.ap_idx_r = (self.ap_idx_r + 1) % self.ap_r.len();

        let dry = 1.0 - wet * 0.45;
        (in_l * dry + al_out * wet, in_r * dry + ar_out * wet)
    }
}

/// Rosenberg / LF-inspired smooth glottal derivative pulse (phase in 0.0..1.0).
#[inline(always)]
fn glottal_pulse(phase: f32, oq: f32) -> f32 {
    if phase < oq {
        let u = phase / oq;
        // Asymmetric opening (smooth) and steeper closing (rich harmonics)
        if u < 0.72 {
            let t = u / 0.72;
            0.5 * sinf(PI * t)
        } else {
            let t = (u - 0.72) / 0.28;
            -1.15 * sinf(PI * t)
        }
    } else {
        0.0
    }
}

/// Quantize frequency to nearest musical semitone (GLaDOS / Auto-Tune effect).
fn quantize_semitone(hz: f32) -> f32 {
    let midi = 69.0 + 12.0 * log2f((hz.max(40.0)) / 440.0);
    let q = roundf(midi);
    440.0 * powf(2.0, (q - 69.0) / 12.0)
}

struct VoiceParams {
    base_f0: f32,
    formant_scale: f32,
    open_quotient: f32,
    breathiness: f32,
    voicing_scale: f32,
    tilt_alpha: f32,
    quantize_f0: bool,
    ring_mod_hz: f32,
    radio_fx: bool,
    choir_detune: f32,
    extra_reverb: f32,
}

fn preset_params(v: VoicePreset) -> VoiceParams {
    match v {
        VoicePreset::StudioMale => VoiceParams {
            base_f0: 118.0, formant_scale: 1.00, open_quotient: 0.58, breathiness: 0.04,
            voicing_scale: 1.0, tilt_alpha: 0.55, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.0, extra_reverb: 0.0,
        },
        VoicePreset::StudioFemale => VoiceParams {
            base_f0: 215.0, formant_scale: 1.18, open_quotient: 0.68, breathiness: 0.09,
            voicing_scale: 1.0, tilt_alpha: 0.48, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.0, extra_reverb: 0.04,
        },
        VoicePreset::Aria => VoiceParams {
            base_f0: 192.0, formant_scale: 1.13, open_quotient: 0.64, breathiness: 0.06,
            voicing_scale: 1.0, tilt_alpha: 0.45, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.004, extra_reverb: 0.14,
        },
        VoicePreset::Glados => VoiceParams {
            base_f0: 208.0, formant_scale: 1.16, open_quotient: 0.52, breathiness: 0.03,
            voicing_scale: 1.0, tilt_alpha: 0.35, quantize_f0: true, ring_mod_hz: 42.0,
            radio_fx: false, choir_detune: 0.006, extra_reverb: 0.22,
        },
        VoicePreset::Whisper => VoiceParams {
            base_f0: 165.0, formant_scale: 1.08, open_quotient: 0.70, breathiness: 0.88,
            voicing_scale: 0.0, tilt_alpha: 0.25, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.0, extra_reverb: 0.12,
        },
        VoicePreset::Radio => VoiceParams {
            base_f0: 132.0, formant_scale: 1.03, open_quotient: 0.55, breathiness: 0.05,
            voicing_scale: 1.0, tilt_alpha: 0.35, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: true, choir_detune: 0.0, extra_reverb: 0.02,
        },
        VoicePreset::DeepBass => VoiceParams {
            base_f0: 78.0, formant_scale: 0.87, open_quotient: 0.52, breathiness: 0.03,
            voicing_scale: 1.0, tilt_alpha: 0.62, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.003, extra_reverb: 0.24,
        },
        VoicePreset::Choir => VoiceParams {
            base_f0: 185.0, formant_scale: 1.10, open_quotient: 0.66, breathiness: 0.08,
            voicing_scale: 1.0, tilt_alpha: 0.50, quantize_f0: false, ring_mod_hz: 0.0,
            radio_fx: false, choir_detune: 0.012, extra_reverb: 0.42,
        },
    }
}

/// Synthesize text into 48 kHz Stereo PCM + 100 Hz live visualizer telemetry.
pub fn synthesize(text: &str, cfg: SynthConfig) -> SynthOutput {
    let (detected_lang, events) = text_to_phonemes(text, cfg.lang);
    let phoneme_count = events.len();
    if events.is_empty() {
        return SynthOutput {
            stereo_pcm: Vec::new(),
            telemetry: Vec::new(),
            detected_lang,
            phoneme_count: 0,
        };
    }

    let vp = preset_params(cfg.voice);
    let speed = cfg.speed.clamp(0.45, 2.2);
    let pitch = cfg.pitch.clamp(0.5, 2.0);
    let reverb_wet = (cfg.reverb + vp.extra_reverb).clamp(0.0, 0.72);

    // Estimate total samples for single allocation
    let mut total_frames = 0usize;
    for ev in &events {
        total_frames += ((ev.dur_ms / speed) * (SAMPLE_RATE / 1000.0)) as usize;
    }
    // Add 350 ms reverb tail
    let tail_frames = if reverb_wet > 0.02 { (0.35 * SAMPLE_RATE) as usize } else { 240 };
    let cap_frames = total_frames + tail_frames;
    let mut float_l = Vec::with_capacity(cap_frames);
    let mut float_r = Vec::with_capacity(cap_frames);
    let mut telemetry = Vec::with_capacity(cap_frames / TELEMETRY_STEP + 2);

    // Klatt-80 Resonator Bank
    let mut r1 = Resonator::default();
    let mut r2 = Resonator::default();
    let mut r3 = Resonator::default();
    let mut r4 = Resonator::default();
    let mut r5 = Resonator::default();
    let mut r_nasal_pole = Resonator::default();
    let mut r_nasal_zero = AntiResonator::default();
    let mut r_fric = Bandpass::default();
    let mut r_radio = Bandpass::default();

    r4.set(3550.0 * vp.formant_scale, 220.0);
    r5.set(4450.0 * vp.formant_scale, 320.0);
    r_nasal_pole.set(270.0, 95.0);
    r_nasal_zero.set(780.0, 140.0);
    r_radio.set(1450.0, 1500.0);

    let mut reverb = StereoReverb::new();
    let mut rng = XorShift32(0xA512_7731);

    // Smoothly interpolated state (coarticulation)
    let mut cur_f1 = 500.0f32;
    let mut cur_f2 = 1500.0f32;
    let mut cur_f3 = 2500.0f32;
    let mut cur_b1 = 80.0f32;
    let mut cur_b2 = 120.0f32;
    let mut cur_b3 = 180.0f32;
    let mut cur_f0 = vp.base_f0 * pitch;
    let mut cur_av = 0.0f32;
    let mut cur_ah = 0.0f32;
    let mut cur_af = 0.0f32;
    let mut cur_nasal = 0.0f32;
    let mut cur_ffric = 3500.0f32;
    let mut cur_bfric = 900.0f32;

    let mut phase1 = 0.0f32;
    let mut phase2 = 0.33f32;
    let mut phase3 = 0.67f32;
    let mut vib_phase = 0.0f32;
    let mut ring_phase = 0.0f32;
    let mut tilt_lp = 0.0f32;
    let mut prev_noise = 0.0f32;
    let mut warmth_lp = 0.0f32;
    let mut dc_x1 = 0.0f32;
    let mut dc_y1 = 0.0f32;

    let mut sample_idx = 0usize;
    let mut rms_acc = 0.0f32;
    let mut rms_cnt = 0usize;

    let ctrl_step = 48usize; // Update filter coefficients every 1 ms (48 samples)

    for ev_idx in 0..events.len() {
        let ev: PhonemeEvent = events[ev_idx];
        let sp = ev.phoneme.spec();
        let dur_samples = (((ev.dur_ms / speed) * (SAMPLE_RATE / 1000.0)) as usize).max(ctrl_step);

        for s in 0..dur_samples {
            if s % ctrl_step == 0 {
                let frac = s as f32 / dur_samples as f32;

                // Target formants (with diphthong glide if applicable)
                let (mut tf1, mut tf2, mut tf3) = if sp.f1_end > 1.0 {
                    let g = (frac * 1.25 - 0.1).clamp(0.0, 1.0);
                    let smooth_g = g * g * (3.0 - 2.0 * g);
                    (
                        sp.f1 + (sp.f1_end - sp.f1) * smooth_g,
                        sp.f2 + (sp.f2_end - sp.f2) * smooth_g,
                        sp.f3 + (sp.f3_end - sp.f3) * smooth_g,
                    )
                } else {
                    (sp.f1, sp.f2, sp.f3)
                };

                tf1 *= vp.formant_scale;
                tf2 *= vp.formant_scale;
                tf3 *= vp.formant_scale;

                // Target pitch
                let mut tf0 = if ev.note_hz > 1.0 {
                    ev.note_hz * pitch
                } else {
                    vp.base_f0 * pitch * ev.pitch_mul
                };
                if vp.quantize_f0 {
                    tf0 = quantize_semitone(tf0);
                }

                // Plosive envelope: closure (first 50%) -> controlled burst (50%..70%) -> gentle aspiration
                let (mut tav, mut tah, mut taf) = (sp.av, sp.ah, sp.af);
                if sp.is_plosive {
                    if frac < 0.50 {
                        tav *= 0.22;
                        tah = 0.0;
                        taf = 0.0;
                    } else if frac < 0.70 {
                        let b = 1.0 - (frac - 0.50) / 0.20;
                        taf *= 0.85 * b;
                        tah *= 0.75;
                    } else {
                        taf *= 0.12;
                    }
                }

                // Natural vibrato (stronger when singing)
                let vib_hz = if ev.note_hz > 1.0 { 5.4 } else { 4.8 };
                let vib_depth = if ev.note_hz > 1.0 { 0.018 } else { 0.005 };
                vib_phase += vib_hz * (ctrl_step as f32 / SAMPLE_RATE);
                if vib_phase >= 1.0 {
                    vib_phase -= 1.0;
                }
                tf0 *= 1.0 + vib_depth * sinf(2.0 * PI * vib_phase);

                // Smooth coarticulation smoothing factor (~18 ms time constant)
                let alpha_f = 0.22f32;
                let alpha_a = 0.34f32;
                cur_f1 += (tf1 - cur_f1) * alpha_f;
                cur_f2 += (tf2 - cur_f2) * alpha_f;
                cur_f3 += (tf3 - cur_f3) * alpha_f;
                cur_b1 += (sp.b1 - cur_b1) * alpha_f;
                cur_b2 += (sp.b2 - cur_b2) * alpha_f;
                cur_b3 += (sp.b3 - cur_b3) * alpha_f;
                cur_f0 += (tf0 - cur_f0) * if vp.quantize_f0 { 0.55 } else { 0.20 };
                cur_av += (tav * ev.stress - cur_av) * alpha_a;
                cur_ah += ((tah + vp.breathiness * tav) - cur_ah) * alpha_a;
                cur_af += (taf - cur_af) * alpha_a;
                cur_nasal += (sp.nasal - cur_nasal) * alpha_a;
                cur_ffric += (sp.f_fric - cur_ffric) * 0.35;
                cur_bfric += (sp.b_fric - cur_bfric) * 0.35;

                r1.set(cur_f1, cur_b1);
                r2.set(cur_f2, cur_b2);
                r3.set(cur_f3, cur_b3);
                r_fric.set(cur_ffric, cur_bfric);
            }

            // Glottal source (with subtle jitter & optional 3-voice choir detune)
            let jitter = 1.0 + rng.next_f32() * 0.003;
            let inc1 = (cur_f0 * jitter) / SAMPLE_RATE;
            phase1 += inc1;
            if phase1 >= 1.0 { phase1 -= 1.0; }

            let mut glot = glottal_pulse(phase1, vp.open_quotient);
            let mut glot_r = glot;

            if vp.choir_detune > 0.0 {
                phase2 += (cur_f0 * (1.0 + vp.choir_detune)) / SAMPLE_RATE;
                if phase2 >= 1.0 { phase2 -= 1.0; }
                phase3 += (cur_f0 * (1.0 - vp.choir_detune)) / SAMPLE_RATE;
                if phase3 >= 1.0 { phase3 -= 1.0; }
                let g2 = glottal_pulse(phase2, vp.open_quotient);
                let g3 = glottal_pulse(phase3, vp.open_quotient);
                glot = glot * 0.52 + g2 * 0.34 + g3 * 0.14;
                glot_r = glot_r * 0.52 + g3 * 0.34 + g2 * 0.14;
            }

            // Spectral tilt low-pass on glottal pulse
            tilt_lp = tilt_lp * vp.tilt_alpha + glot * (1.0 - vp.tilt_alpha);

            // White noise (softened) for aspiration & frication
            let wn = rng.next_f32();
            let soft_noise = 0.5 * (wn + prev_noise);
            prev_noise = wn;

            // Voice source = voiced glottal + subtle modulated aspiration
            let breath_mod = 0.65 + 0.35 * sinf(2.0 * PI * phase1);
            let voice_in = tilt_lp * cur_av * vp.voicing_scale * 1.05
                + soft_noise * cur_ah * breath_mod * 0.14;

            // Klatt-80 Cascade Vocal Tract: F1 -> F2 -> F3 -> F4 -> F5
            // Scale down gently between stages so resonant peaks never explode
            let mut tract = r1.process(voice_in) * 0.35;
            tract = r2.process(tract) * 0.55;
            tract = r3.process(tract) * 0.75;
            tract = r4.process(tract) * 0.85;
            tract = r5.process(tract);

            // Nasal coupling (normalized zero + pole) for smooth French nasals & M/N
            if cur_nasal > 0.01 {
                let n_branch = r_nasal_pole.process(r_nasal_zero.process(voice_in)) * 0.35;
                tract = tract * (1.0 - cur_nasal * 0.40) + n_branch * cur_nasal * 0.80;
            }

            // Soft knee on vocal tract so close formants never clip
            tract = tanhf(tract * 0.85);

            // Parallel Frication Branch (unity-gain bandpass: crisp, zero harsh sibilance)
            let fric_out = r_fric.process(wn) * cur_af * 0.14;

            // Combine, gentle warmth low-pass (~5.2 kHz de-esser) & remove DC
            let raw_mono = tract * 0.72 + fric_out;
            warmth_lp = warmth_lp * 0.45 + raw_mono * 0.55;
            let hp = warmth_lp - dc_x1 + 0.995 * dc_y1;
            dc_x1 = warmth_lp;
            dc_y1 = hp;

            let mut out_l = hp;
            let mut out_r = hp + (glot_r - glot) * cur_av * 0.05;

            // GLaDOS subtle metallic ring-mod sheen
            if vp.ring_mod_hz > 0.1 {
                ring_phase += vp.ring_mod_hz / SAMPLE_RATE;
                if ring_phase >= 1.0 { ring_phase -= 1.0; }
                let rm = 0.88 + 0.12 * sinf(2.0 * PI * ring_phase);
                out_l *= rm;
                out_r *= rm;
            }

            // Radio HQ bandpass + warm overdrive + tiny static
            if vp.radio_fx {
                let rad = r_radio.process(out_l);
                let sat = tanhf(rad * 1.8) * 0.65 + rng.next_f32() * 0.005;
                out_l = sat;
                out_r = sat;
            }

            // Stereo Reverb
            let (rev_l, rev_r) = reverb.process(out_l, out_r, reverb_wet);
            float_l.push(rev_l);
            float_r.push(rev_r);

            let m = 0.5 * (rev_l + rev_r);
            rms_acc += m * m;
            rms_cnt += 1;
            sample_idx += 1;

            if rms_cnt >= TELEMETRY_STEP {
                let rms = (sqrtf(rms_acc / rms_cnt as f32) * 1.8).min(1.0);
                telemetry.push(FrameTelemetry {
                    rms,
                    f0: cur_f0,
                    f1: cur_f1,
                    f2: cur_f2,
                    f3: cur_f3,
                    voiced: cur_av * vp.voicing_scale,
                    fric: cur_af,
                    symbol: ev.phoneme.symbol(),
                });
                rms_acc = 0.0;
                rms_cnt = 0;
            }
        }
    }

    // Reverb decay tail
    for _ in 0..tail_frames {
        let (rev_l, rev_r) = reverb.process(0.0, 0.0, reverb_wet);
        float_l.push(rev_l);
        float_r.push(rev_r);

        let m = 0.5 * (rev_l + rev_r);
        rms_acc += m * m;
        rms_cnt += 1;
        sample_idx += 1;
        if rms_cnt >= TELEMETRY_STEP {
            telemetry.push(FrameTelemetry {
                rms: (sqrtf(rms_acc / rms_cnt as f32) * 1.8).min(1.0),
                f0: 0.0,
                f1: cur_f1,
                f2: cur_f2,
                f3: cur_f3,
                voiced: 0.0,
                fric: 0.0,
                symbol: "_",
            });
            rms_acc = 0.0;
            rms_cnt = 0;
        }
    }

    // Smooth 15 ms click-free fade-in & fade-out + True-Peak Normalization (-3.5 dBFS headroom, 0% clipping)
    let n_frames = float_l.len();
    let fade = 720usize.min(n_frames / 4);
    for i in 0..fade {
        let g = i as f32 / fade.max(1) as f32;
        float_l[i] *= g;
        float_r[i] *= g;
        let j = n_frames - 1 - i;
        float_l[j] *= g;
        float_r[j] *= g;
    }

    let mut peak = 0.001f32;
    for i in 0..n_frames {
        let al = float_l[i].abs();
        let ar = float_r[i].abs();
        if al > peak { peak = al; }
        if ar > peak { peak = ar; }
    }
    // Target peak ~20,500 (comfortable, punchy, zero distortion/clipping)
    let gain = (20_500.0 / peak).min(24_000.0);

    let mut stereo_pcm = Vec::with_capacity(n_frames * 2);
    for i in 0..n_frames {
        let sl = (float_l[i] * gain).clamp(-30_000.0, 30_000.0) as i16;
        let sr = (float_r[i] * gain).clamp(-30_000.0, 30_000.0) as i16;
        stereo_pcm.push(sl);
        stereo_pcm.push(sr);
    }

    let _ = sample_idx;

    SynthOutput {
        stereo_pcm,
        telemetry,
        detected_lang,
        phoneme_count,
    }
}
