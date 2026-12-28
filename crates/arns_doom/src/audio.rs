//! **ArnsDoom Audio Engine** — 100% Pure-Rust `#![no_std]` DMX `DS*` SFX Decoder + `D_*` MUS Synthesizer.
//!
//! - Decodes real WAD DMX PCM sound effects (`DSPISTOL`, `DSSHOTGN`, `DSDOROPN`, `DSBAREXP`, etc.)
//!   with polyphonic linear resampling to 48 kHz stereo.
//! - Decodes & plays real WAD DMX MUS music lumps (`D_E1M1`, `D_E1M2`, etc.) at 140 Hz tick rate
//!   with General-MIDI-inspired instrument waveforms (overdriven guitar, bass, brass, drums).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::vec::Vec;
use libm::powf;

use crate::wad::{Wad, read_u16_le, read_u32_le};

pub const OUT_RATE: u32 = 48_000;
const MUS_TIC_HZ: u32 = 140;
const SAMPLES_PER_MUS_TIC: u32 = OUT_RATE / MUS_TIC_HZ; // ~342 samples per 1/140s tic

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SfxId {
    Pistol,
    Shotgun,
    Punch,
    DoorOpen,
    DoorClose,
    Lift,
    ItemUp,
    WeaponUp,
    BarrelExplode,
    MonsterAlert,
    MonsterPain,
    MonsterDeath,
    ImpFire,
    PlayerPain,
    PlayerDeath,
    Switch,
}

impl SfxId {
    fn lump_name(self) -> &'static str {
        match self {
            SfxId::Pistol => "DSPISTOL",
            SfxId::Shotgun => "DSSHOTGN",
            SfxId::Punch => "DSPUNCH",
            SfxId::DoorOpen => "DSDOROPN",
            SfxId::DoorClose => "DSDORCLS",
            SfxId::Lift => "DSPSTART",
            SfxId::ItemUp => "DSITEMUP",
            SfxId::WeaponUp => "DSWPNUP",
            SfxId::BarrelExplode => "DSBAREXP",
            SfxId::MonsterAlert => "DSPOSIT1",
            SfxId::MonsterPain => "DSPOPAIN",
            SfxId::MonsterDeath => "DSPODTH1",
            SfxId::ImpFire => "DSFIRSHT",
            SfxId::PlayerPain => "DSPLPAIN",
            SfxId::PlayerDeath => "DSPLDETH",
            SfxId::Switch => "DSSWTCHN",
        }
    }

    const ALL: &'static [SfxId] = &[
        SfxId::Pistol,
        SfxId::Shotgun,
        SfxId::Punch,
        SfxId::DoorOpen,
        SfxId::DoorClose,
        SfxId::Lift,
        SfxId::ItemUp,
        SfxId::WeaponUp,
        SfxId::BarrelExplode,
        SfxId::MonsterAlert,
        SfxId::MonsterPain,
        SfxId::MonsterDeath,
        SfxId::ImpFire,
        SfxId::PlayerPain,
        SfxId::PlayerDeath,
        SfxId::Switch,
    ];
}

pub struct SfxSample {
    pub rate: u32,
    /// Signed 16-bit mono samples decoded from 8-bit unsigned DMX PCM.
    pub pcm: Vec<i16>,
}

#[derive(Clone, Copy)]
struct ActiveSfx {
    id: SfxId,
    pos_fp: u64, // 16.16 fixed-point index into SfxSample::pcm
    step_fp: u64,
    gain: i32,   // 0..256
}

#[derive(Clone, Copy)]
struct SynthVoice {
    active: bool,
    channel: u8,
    note: u8,
    is_drum: bool,
    patch: u8,
    phase: u32,
    phase_inc: u32,
    env: i32,       // 0..65536
    releasing: bool,
    vel: i32,       // 0..127
    age: u32,
}

impl SynthVoice {
    const EMPTY: Self = Self {
        active: false,
        channel: 0,
        note: 0,
        is_drum: false,
        patch: 0,
        phase: 0,
        phase_inc: 0,
        env: 0,
        releasing: false,
        vel: 0,
        age: 0,
    };
}

pub struct MusPlayer {
    score: Vec<u8>,
    pos: usize,
    delay_samples: u32,
    ch_vol: [i32; 16],
    ch_last_vel: [i32; 16],
    ch_patch: [u8; 16],
    ch_bend: [i32; 16], // -128..127
    ch_pan: [i32; 16],  // 0..127 (64 = center)
    voices: [SynthVoice; 16],
    note_inc: [u32; 128],
    rng: u32,
    pub enabled: bool,
}

impl MusPlayer {
    pub fn new() -> Self {
        let mut note_inc = [0u32; 128];
        for n in 0..128usize {
            let hz = 440.0 * powf(2.0, (n as f32 - 69.0) / 12.0);
            let inc = (hz * 4_294_967_296.0 / (OUT_RATE as f32)) as u32;
            note_inc[n] = inc;
        }
        Self {
            score: Vec::new(),
            pos: 0,
            delay_samples: 0,
            ch_vol: [100; 16],
            ch_last_vel: [100; 16],
            ch_patch: [30; 16],
            ch_bend: [0; 16],
            ch_pan: [64; 16],
            voices: [SynthVoice::EMPTY; 16],
            note_inc,
            rng: 0x1993_D00Du32,
            enabled: true,
        }
    }

    pub fn load_from_lump(&mut self, data: &[u8]) -> bool {
        self.score.clear();
        self.pos = 0;
        self.delay_samples = 0;
        self.voices = [SynthVoice::EMPTY; 16];
        self.ch_vol = [100; 16];
        self.ch_last_vel = [100; 16];
        self.ch_patch = [30; 16];
        self.ch_bend = [0; 16];
        self.ch_pan = [64; 16];

        if data.len() < 16 || &data[0..4] != b"MUS\x1a" {
            return false;
        }
        let score_len = read_u16_le(data, 4) as usize;
        let score_start = read_u16_le(data, 6) as usize;
        if score_start >= data.len() {
            return false;
        }
        let end = (score_start + score_len).min(data.len());
        self.score.extend_from_slice(&data[score_start..end]);
        !self.score.is_empty()
    }

    fn process_events(&mut self) {
        if self.score.is_empty() {
            return;
        }
        for _ in 0..64 {
            if self.pos >= self.score.len() {
                self.pos = 0;
                return;
            }
            let desc = self.score[self.pos];
            self.pos += 1;
            let last = (desc & 0x80) != 0;
            let ev_type = (desc >> 4) & 0x07;
            let ch = (desc & 0x0F) as usize;

            match ev_type {
                0 => {
                    // Release note
                    if self.pos >= self.score.len() {
                        self.pos = 0;
                        return;
                    }
                    let note = self.score[self.pos] & 0x7F;
                    self.pos += 1;
                    for v in &mut self.voices {
                        if v.active && v.channel as usize == ch && v.note == note {
                            v.releasing = true;
                        }
                    }
                }
                1 => {
                    // Play note
                    if self.pos >= self.score.len() {
                        self.pos = 0;
                        return;
                    }
                    let b = self.score[self.pos];
                    self.pos += 1;
                    let note = b & 0x7F;
                    let vel = if (b & 0x80) != 0 {
                        if self.pos >= self.score.len() {
                            self.pos = 0;
                            return;
                        }
                        let v = (self.score[self.pos] & 0x7F) as i32;
                        self.pos += 1;
                        self.ch_last_vel[ch] = v;
                        v
                    } else {
                        self.ch_last_vel[ch]
                    };
                    self.trigger_voice(ch as u8, note, vel);
                }
                2 => {
                    // Pitch wheel
                    if self.pos >= self.score.len() {
                        self.pos = 0;
                        return;
                    }
                    let wheel = self.score[self.pos] as i32 - 128;
                    self.pos += 1;
                    self.ch_bend[ch] = wheel;
                }
                3 => {
                    // System event (1 byte)
                    if self.pos < self.score.len() {
                        let sys = self.score[self.pos];
                        self.pos += 1;
                        if sys == 10 || sys == 11 {
                            for v in &mut self.voices {
                                if v.channel as usize == ch {
                                    v.active = false;
                                }
                            }
                        }
                    }
                }
                4 => {
                    // Controller change (2 bytes)
                    if self.pos + 1 >= self.score.len() {
                        self.pos = 0;
                        return;
                    }
                    let ctrl = self.score[self.pos];
                    let val = self.score[self.pos + 1];
                    self.pos += 2;
                    match ctrl {
                        0 => self.ch_patch[ch] = val & 0x7F,
                        3 => self.ch_vol[ch] = (val & 0x7F) as i32,
                        4 => self.ch_pan[ch] = (val & 0x7F) as i32,
                        _ => {}
                    }
                }
                6 => {
                    // End of score -> seamless loop
                    self.pos = 0;
                    self.delay_samples = SAMPLES_PER_MUS_TIC * 4;
                    return;
                }
                _ => {
                    // Skip unknown
                }
            }

            if last {
                // Read variable-length 7-bit delay in 1/140s tics
                let mut tics = 0u32;
                for _ in 0..4 {
                    if self.pos >= self.score.len() {
                        self.pos = 0;
                        break;
                    }
                    let b = self.score[self.pos];
                    self.pos += 1;
                    tics = (tics << 7) | (b & 0x7F) as u32;
                    if (b & 0x80) == 0 {
                        break;
                    }
                }
                self.delay_samples = tics.saturating_mul(SAMPLES_PER_MUS_TIC);
                return;
            }
        }
    }

    fn trigger_voice(&mut self, ch: u8, note: u8, vel: i32) {
        // Find free slot or steal oldest voice
        let mut slot = 0usize;
        let mut max_age = 0u32;
        for (i, v) in self.voices.iter().enumerate() {
            if !v.active {
                slot = i;
                break;
            }
            if v.age >= max_age {
                max_age = v.age;
                slot = i;
            }
        }
        let is_drum = ch == 15;
        let base_inc = self.note_inc[(note as usize).min(127)];
        self.voices[slot] = SynthVoice {
            active: true,
            channel: ch,
            note,
            is_drum,
            patch: self.ch_patch[ch as usize],
            phase: 0,
            phase_inc: base_inc,
            env: 65_536,
            releasing: false,
            vel,
            age: 0,
        };
    }

    #[inline]
    fn next_sample(&mut self) -> (i32, i32) {
        if !self.enabled || self.score.is_empty() {
            return (0, 0);
        }
        if self.delay_samples == 0 {
            self.process_events();
        } else {
            self.delay_samples -= 1;
        }

        let mut acc_l = 0i32;
        let mut acc_r = 0i32;
        for v in &mut self.voices {
            if !v.active {
                continue;
            }
            v.age = v.age.wrapping_add(1);
            let ch = v.channel as usize;
            let s: i32 = if v.is_drum {
                // Synthesized Doom percussion (kick / snare / hi-hat / crash)
                self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((self.rng >> 16) as i16) as i32;
                let n = v.note;
                let out = if n == 35 || n == 36 {
                    // Kick drum: fast pitch-dropping triangle
                    let f = 14_000_000u32.saturating_sub(v.age.saturating_mul(2200)).max(3_500_000);
                    v.phase = v.phase.wrapping_add(f);
                    let tri = ((v.phase >> 16) as i16) as i32;
                    v.env = (v.env - 12).max(0);
                    tri
                } else if n == 38 || n == 40 {
                    // Snare: noise + low body
                    v.phase = v.phase.wrapping_add(16_000_000);
                    let body = ((v.phase >> 16) as i16) as i32;
                    v.env = (v.env - 10).max(0);
                    (noise * 2 + body) / 3
                } else {
                    // Hi-hat / cymbal: crisp short noise
                    v.env = (v.env - if n == 42 || n == 44 { 28 } else { 6 }).max(0);
                    noise / 2
                };
                if v.env <= 0 {
                    v.active = false;
                }
                out
            } else {
                // Pitch bend
                let bend = self.ch_bend[ch];
                let inc = if bend != 0 {
                    let delta = ((v.phase_inc as i64) * (bend as i64)) >> 10;
                    (v.phase_inc as i64 + delta).max(1000) as u32
                } else {
                    v.phase_inc
                };
                v.phase = v.phase.wrapping_add(inc);
                let p = (v.phase >> 16) as i32; // 0..65535
                let raw = match v.patch {
                    // Overdriven / Distortion electric guitars (Doom E1M1 signature!)
                    24..=31 => {
                        let saw = p - 32768;
                        let sq = if p < 24576 { 24000 } else { -24000 };
                        let mix = (saw * 2 + sq) / 2;
                        mix.clamp(-22000, 22000)
                    }
                    // Bass (32..=39)
                    32..=39 => {
                        let tri = if p < 32768 { (p << 1) - 32768 } else { 98303 - (p << 1) };
                        let sq = if p < 32768 { 14000 } else { -14000 };
                        (tri + sq) / 2
                    }
                    // Brass / Synth Lead / Strings
                    _ => {
                        let saw = p - 32768;
                        let tri = if p < 32768 { (p << 1) - 32768 } else { 98303 - (p << 1) };
                        (saw + tri) / 2
                    }
                };
                let decay = if v.releasing { 18 } else { 2 };
                v.env = (v.env - decay).max(0);
                if v.env <= 0 {
                    v.active = false;
                }
                raw
            };

            let gain = ((v.vel * self.ch_vol[ch]) >> 7).clamp(0, 127);
            let amp = (((s as i64) * (v.env as i64) * (gain as i64)) >> 25) as i32;
            let pan = self.ch_pan[ch];
            acc_l += (amp * (127 - pan)) >> 7;
            acc_r += (amp * pan) >> 7;
        }
        (acc_l, acc_r)
    }
}

pub struct DoomAudio {
    sfx_bank: BTreeMap<SfxId, SfxSample>,
    active_sfx: Vec<ActiveSfx>,
    pub music: MusPlayer,
}

impl DoomAudio {
    pub fn from_wad(wad: &Wad, map_name: &str) -> Self {
        let mut sfx_bank = BTreeMap::new();
        for &id in SfxId::ALL {
            if let Some(bytes) = wad.find_lump_bytes(id.lump_name()) {
                if let Some(sample) = decode_dmx_sfx(bytes) {
                    sfx_bank.insert(id, sample);
                }
            }
        }
        // Procedural fallback SFX when running without an external WAD
        if sfx_bank.is_empty() {
            sfx_bank.insert(SfxId::Pistol, synth_fallback_shot(4200, 1.0));
            sfx_bank.insert(SfxId::Shotgun, synth_fallback_shot(6800, 1.35));
            sfx_bank.insert(SfxId::BarrelExplode, synth_fallback_shot(9600, 1.5));
        }

        let mut music = MusPlayer::new();
        Self::load_music_into(&mut music, wad, map_name);

        Self {
            sfx_bank,
            active_sfx: Vec::with_capacity(8),
            music,
        }
    }

    pub fn load_music(&mut self, wad: &Wad, map_name: &str) {
        Self::load_music_into(&mut self.music, wad, map_name);
    }

    fn load_music_into(music: &mut MusPlayer, wad: &Wad, map_name: &str) {
        let lump_name = format!("D_{}", map_name);
        if let Some(bytes) = wad.find_lump_bytes(&lump_name) {
            if music.load_from_lump(bytes) {
                return;
            }
        }
        // Fallback to D_E1M1 or D_RUNNIN if present
        if let Some(bytes) = wad.find_lump_bytes("D_E1M1").or_else(|| wad.find_lump_bytes("D_RUNNIN")) {
            music.load_from_lump(bytes);
        }
    }

    pub fn sfx_count(&self) -> usize {
        self.sfx_bank.len()
    }

    pub fn has_music(&self) -> bool {
        !self.music.score.is_empty()
    }

    pub fn play_sfx(&mut self, id: SfxId) {
        let Some(sample) = self.sfx_bank.get(&id) else {
            return;
        };
        if sample.pcm.is_empty() {
            return;
        }
        if self.active_sfx.len() >= 8 {
            self.active_sfx.remove(0);
        }
        let step_fp = (((sample.rate as u64) << 16) / (OUT_RATE as u64)).max(1);
        self.active_sfx.push(ActiveSfx {
            id,
            pos_fp: 0,
            step_fp,
            gain: 210,
        });
    }

    /// Mix `out_stereo.len() / 2` stereo frames at 48 kHz (interleaved `[L, R, L, R, ...]`).
    pub fn mix_stereo_48k(&mut self, out_stereo: &mut [i16]) {
        let frames = out_stereo.len() / 2;
        for f in 0..frames {
            let (mut l, mut r) = self.music.next_sample();

            // Mix active WAD SFX voices with linear interpolation
            let mut i = 0;
            while i < self.active_sfx.len() {
                let v = &mut self.active_sfx[i];
                let mut done = true;
                if let Some(sample) = self.sfx_bank.get(&v.id) {
                    let idx = (v.pos_fp >> 16) as usize;
                    if idx < sample.pcm.len() {
                        let s0 = sample.pcm[idx] as i32;
                        let s1 = sample.pcm.get(idx + 1).copied().unwrap_or(sample.pcm[idx]) as i32;
                        let frac = (v.pos_fp & 0xFFFF) as i32;
                        let interp = s0 + (((s1 - s0) * frac) >> 16);
                        let scaled = (interp * v.gain) >> 8;
                        l += scaled;
                        r += scaled;
                        v.pos_fp += v.step_fp;
                        done = false;
                    }
                }
                if done {
                    self.active_sfx.swap_remove(i);
                } else {
                    i += 1;
                }
            }

            out_stereo[f * 2] = l.clamp(-30_000, 30_000) as i16;
            out_stereo[f * 2 + 1] = r.clamp(-30_000, 30_000) as i16;
        }
    }
}

/// Decode a standard Doom DMX PCM lump (`format=3, rate: u16, count: u32, unsigned 8-bit PCM`).
pub fn decode_dmx_sfx(bytes: &[u8]) -> Option<SfxSample> {
    if bytes.len() < 8 {
        return None;
    }
    let fmt = read_u16_le(bytes, 0);
    if fmt != 3 {
        return None;
    }
    let rate = (read_u16_le(bytes, 2) as u32).clamp(4000, 48000);
    let count = read_u32_le(bytes, 4) as usize;
    let avail = bytes.len() - 8;
    let n = count.min(avail);
    if n == 0 {
        return None;
    }
    // DMX pads 16 silent bytes before and after when n > 32
    let (start, end) = if n > 32 { (8 + 16, 8 + n - 16) } else { (8, 8 + n) };
    let mut pcm = Vec::with_capacity(end - start);
    for &b in &bytes[start..end] {
        pcm.push(((b as i32 - 128) * 240).clamp(-32767, 32767) as i16);
    }
    Some(SfxSample { rate, pcm })
}

fn synth_fallback_shot(len: usize, boost: f32) -> SfxSample {
    let mut pcm = Vec::with_capacity(len);
    let mut rng = 0xDEAD_BEEFu32;
    for i in 0..len {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let noise = ((rng >> 16) as i16) as i32;
        let env = ((len - i) as i32 * 256) / (len as i32);
        let s = ((((noise * env * env) >> 17) as f32) * boost).clamp(-26000.0, 26000.0) as i16;
        pcm.push(s);
    }
    SfxSample { rate: OUT_RATE, pcm }
}
