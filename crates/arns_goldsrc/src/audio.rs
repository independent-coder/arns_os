//! **ArnsGoldSrc Audio Engine** — 100% Pure-Rust `#![no_std]` RIFF/WAVE `.wav` Decoder + 48 kHz Polyphonic Mixer.
//!
//! Loads authentic Half-Life `.wav` sounds from `valve/sound/` (8-bit or 16-bit PCM, mono or stereo)
//! with crisp procedural fallbacks when external `.wav` files are not yet uploaded.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::wad3::{read_i16_le, read_u16_le, read_u32_le};

pub const OUT_RATE: u32 = 48_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HlSfx {
    CrowbarSwing,
    CrowbarHit,
    GlockFire,
    ShotgunFire,
    Mp5Fire,
    DoorOpen,
    Button,
    BreakCrate,
    Step,
    PickupItem,
    HevSuit,
    Flashlight,
    MonsterPain,
    MonsterDeath,
    PlayerPain,
    BarneyHello,
    BarneyFollow,
    SciHello,
    SciFollow,
}

impl HlSfx {
    /// Candidate relative paths under `valve/sound/`.
    pub fn sound_paths(self) -> &'static [&'static str] {
        match self {
            HlSfx::CrowbarSwing => &["sound/weapons/cbar_miss1.wav"],
            HlSfx::CrowbarHit => &["sound/weapons/cbar_hit1.wav", "sound/weapons/cbar_hitbod1.wav"],
            HlSfx::GlockFire => &["sound/weapons/pl_gun3.wav", "sound/weapons/pl_gun1.wav"],
            HlSfx::ShotgunFire => &["sound/weapons/sbarrel1.wav"],
            HlSfx::Mp5Fire => &["sound/weapons/hks1.wav"],
            HlSfx::DoorOpen => &["sound/doors/doormove2.wav", "sound/doors/doormove1.wav"],
            HlSfx::Button => &["sound/buttons/button3.wav", "sound/buttons/button9.wav"],
            HlSfx::BreakCrate => &["sound/debris/bustcrate1.wav", "sound/debris/wood1.wav"],
            HlSfx::Step => &["sound/player/pl_step1.wav"],
            HlSfx::PickupItem => &["sound/items/gunpickup2.wav", "sound/items/smallmedkit1.wav"],
            HlSfx::HevSuit => &["sound/fvox/bell.wav", "sound/items/suitchargeok1.wav"],
            HlSfx::Flashlight => &["sound/items/flashlight1.wav"],
            HlSfx::MonsterPain => &["sound/headcrab/hc_pain1.wav", "sound/zombie/zo_pain1.wav"],
            HlSfx::MonsterDeath => &["sound/headcrab/hc_die1.wav", "sound/zombie/zo_die1.wav"],
            HlSfx::PlayerPain => &["sound/player/pl_pain2.wav"],
            HlSfx::BarneyHello => &["sound/barney/howyoudoing.wav", "sound/barney/ba_another.wav"],
            HlSfx::BarneyFollow => &["sound/barney/imwithyou.wav", "sound/barney/letsgo.wav"],
            HlSfx::SciHello => &["sound/scientist/hello.wav", "sound/scientist/goodpaper.wav"],
            HlSfx::SciFollow => &["sound/scientist/yesletsgo.wav", "sound/scientist/leadtheway.wav"],
        }
    }

    pub const ALL: &'static [HlSfx] = &[
        HlSfx::CrowbarSwing,
        HlSfx::CrowbarHit,
        HlSfx::GlockFire,
        HlSfx::ShotgunFire,
        HlSfx::Mp5Fire,
        HlSfx::DoorOpen,
        HlSfx::Button,
        HlSfx::BreakCrate,
        HlSfx::Step,
        HlSfx::PickupItem,
        HlSfx::HevSuit,
        HlSfx::Flashlight,
        HlSfx::MonsterPain,
        HlSfx::MonsterDeath,
        HlSfx::PlayerPain,
        HlSfx::BarneyHello,
        HlSfx::BarneyFollow,
        HlSfx::SciHello,
        HlSfx::SciFollow,
    ];
}

pub struct WavSample {
    pub rate: u32,
    pub pcm: Vec<i16>,
}

#[derive(Clone, Copy)]
struct ActiveVoice {
    id: HlSfx,
    pos_fp: u64,
    step_fp: u64,
    gain: i32,
}

pub struct GoldSrcAudio {
    bank: BTreeMap<HlSfx, WavSample>,
    voices: Vec<ActiveVoice>,
}

impl GoldSrcAudio {
    pub fn new_with_fallbacks() -> Self {
        let mut bank = BTreeMap::new();
        bank.insert(HlSfx::CrowbarSwing, synth_noise(2800, 14000, true));
        bank.insert(HlSfx::CrowbarHit, synth_clang(3200, 22000));
        bank.insert(HlSfx::GlockFire, synth_noise(4000, 24000, false));
        bank.insert(HlSfx::ShotgunFire, synth_noise(7600, 28000, false));
        bank.insert(HlSfx::Mp5Fire, synth_noise(2800, 20000, false));
        bank.insert(HlSfx::DoorOpen, synth_tone(7200, 140, 110, 10000));
        bank.insert(HlSfx::Button, synth_tone(2400, 880, 660, 14000));
        bank.insert(HlSfx::BreakCrate, synth_noise(5600, 25000, false));
        bank.insert(HlSfx::Step, synth_noise(1200, 6500, true));
        bank.insert(HlSfx::PickupItem, synth_tone(3600, 520, 1040, 14000));
        bank.insert(HlSfx::HevSuit, synth_tone(6400, 440, 880, 16000));
        bank.insert(HlSfx::Flashlight, synth_tone(1200, 1400, 900, 12000));
        bank.insert(HlSfx::MonsterPain, synth_tone(3200, 320, 180, 16000));
        bank.insert(HlSfx::MonsterDeath, synth_tone(5200, 240, 90, 18000));
        bank.insert(HlSfx::PlayerPain, synth_tone(3200, 190, 110, 18000));
        bank.insert(HlSfx::BarneyHello, synth_tone(4200, 320, 420, 12000));
        bank.insert(HlSfx::BarneyFollow, synth_tone(4200, 360, 480, 12000));
        bank.insert(HlSfx::SciHello, synth_tone(4200, 460, 560, 12000));
        bank.insert(HlSfx::SciFollow, synth_tone(4200, 500, 620, 12000));
        Self {
            bank,
            voices: Vec::with_capacity(8),
        }
    }

    pub fn load_wav(&mut self, id: HlSfx, bytes: &[u8]) -> bool {
        if let Some(sample) = decode_wav(bytes) {
            self.bank.insert(id, sample);
            true
        } else {
            false
        }
    }

    pub fn play(&mut self, id: HlSfx) {
        let Some(sample) = self.bank.get(&id) else {
            return;
        };
        if sample.pcm.is_empty() {
            return;
        }
        if self.voices.len() >= 8 {
            self.voices.remove(0);
        }
        let step_fp = (((sample.rate as u64) << 16) / (OUT_RATE as u64)).max(1);
        self.voices.push(ActiveVoice {
            id,
            pos_fp: 0,
            step_fp,
            gain: 220,
        });
    }

    pub fn has_active_voices(&self) -> bool {
        !self.voices.is_empty()
    }

    /// Mix interleaved 48 kHz stereo PCM (`out_stereo.len() / 2` frames).
    pub fn mix_stereo_48k(&mut self, out_stereo: &mut [i16]) {
        let frames = out_stereo.len() / 2;
        if self.voices.is_empty() {
            out_stereo.fill(0);
            return;
        }
        for f in 0..frames {
            let mut acc = 0i32;
            let mut i = 0;
            while i < self.voices.len() {
                let v = &mut self.voices[i];
                let mut done = true;
                if let Some(sample) = self.bank.get(&v.id) {
                    let idx = (v.pos_fp >> 16) as usize;
                    if idx < sample.pcm.len() {
                        let s0 = sample.pcm[idx] as i32;
                        let s1 = sample.pcm.get(idx + 1).copied().unwrap_or(sample.pcm[idx]) as i32;
                        let frac = (v.pos_fp & 0xFFFF) as i32;
                        let interp = s0 + (((s1 - s0) * frac) >> 16);
                        acc += (interp * v.gain) >> 8;
                        v.pos_fp += v.step_fp;
                        done = false;
                    }
                }
                if done {
                    self.voices.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            let s = acc.clamp(-30_000, 30_000) as i16;
            out_stereo[f * 2] = s;
            out_stereo[f * 2 + 1] = s;
        }
    }
}

/// Decode a standard RIFF/WAVE PCM file (8-bit unsigned or 16-bit signed, mono or stereo).
pub fn decode_wav(bytes: &[u8]) -> Option<WavSample> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut off = 12usize;
    let mut rate = 22050u32;
    let mut channels = 1u16;
    let mut bits = 8u16;
    let mut data_slice: Option<&[u8]> = None;

    while off + 8 <= bytes.len() {
        let id = &bytes[off..off + 4];
        let sz = read_u32_le(bytes, off + 4) as usize;
        off += 8;
        if off + sz > bytes.len() {
            break;
        }
        if id == b"fmt " && sz >= 16 {
            let fmt = read_u16_le(bytes, off);
            if fmt != 1 {
                return None; // PCM only
            }
            channels = read_u16_le(bytes, off + 2).max(1);
            rate = read_u32_le(bytes, off + 4).clamp(4000, 48000);
            bits = read_u16_le(bytes, off + 14);
        } else if id == b"data" {
            data_slice = Some(&bytes[off..off + sz]);
            break;
        }
        off += sz + (sz & 1);
    }

    let raw = data_slice?;
    let mut pcm = Vec::new();
    match (bits, channels) {
        (8, 1) => {
            pcm.reserve(raw.len());
            for &b in raw {
                pcm.push(((b as i32 - 128) * 240).clamp(-32767, 32767) as i16);
            }
        }
        (8, 2) => {
            pcm.reserve(raw.len() / 2);
            for ch in raw.chunks_exact(2) {
                let m = ((ch[0] as i32 + ch[1] as i32) / 2 - 128) * 240;
                pcm.push(m.clamp(-32767, 32767) as i16);
            }
        }
        (16, 1) => {
            pcm.reserve(raw.len() / 2);
            for ch in raw.chunks_exact(2) {
                pcm.push(read_i16_le(ch, 0));
            }
        }
        (16, 2) => {
            pcm.reserve(raw.len() / 4);
            for ch in raw.chunks_exact(4) {
                let l = read_i16_le(ch, 0) as i32;
                let r = read_i16_le(ch, 2) as i32;
                pcm.push(((l + r) / 2) as i16);
            }
        }
        _ => return None,
    }
    if pcm.is_empty() {
        return None;
    }
    Some(WavSample { rate, pcm })
}

fn synth_noise(len: usize, amp: i32, soft: bool) -> WavSample {
    let mut pcm = Vec::with_capacity(len);
    let mut rng = 0x1998_1119u32;
    for i in 0..len {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let n = ((rng >> 16) as i16) as i32;
        let env = if soft && i < len / 4 {
            (i * 256) / (len / 4).max(1)
        } else {
            ((len - i) * 256) / len
        } as i32;
        let s = (((n * env) >> 8) * amp / 32768).clamp(-30000, 30000) as i16;
        pcm.push(s);
    }
    WavSample { rate: OUT_RATE, pcm }
}

fn synth_clang(len: usize, amp: i32) -> WavSample {
    let mut pcm = Vec::with_capacity(len);
    let mut p1 = 0u32;
    let mut p2 = 0u32;
    for i in 0..len {
        p1 = p1.wrapping_add(62_000_000);
        p2 = p2.wrapping_add(97_000_000);
        let w = (if (p1 >> 31) != 0 { amp } else { -amp } + if (p2 >> 31) != 0 { amp / 2 } else { -amp / 2 }) / 2;
        let env = (((len - i) as i32) * 256) / len as i32;
        pcm.push(((w * env) >> 8).clamp(-30000, 30000) as i16);
    }
    WavSample { rate: OUT_RATE, pcm }
}

fn synth_tone(len: usize, f0: u32, f1: u32, amp: i32) -> WavSample {
    let mut pcm = Vec::with_capacity(len);
    let mut phase = 0u32;
    for i in 0..len {
        let hz = f0 as i32 + ((f1 as i32 - f0 as i32) * i as i32) / len.max(1) as i32;
        let inc = ((hz.max(40) as u64) << 32) / (OUT_RATE as u64);
        phase = phase.wrapping_add(inc as u32);
        let w = if (phase >> 31) != 0 { amp } else { -amp };
        let env = (((len - i) as i32) * 256) / len as i32;
        pcm.push(((w * env) >> 8).clamp(-30000, 30000) as i16);
    }
    WavSample { rate: OUT_RATE, pcm }
}
