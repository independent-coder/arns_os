//! Pure-Rust `#![no_std]` **AC-3 (Dolby Digital)** + **E-AC-3 (Dolby Digital Plus)** stereo decoder.
//!
//! Ported from `OxideAV/oxideav-ac3` (MIT License, Copyright (c) 2026 Karpelès Lab Inc.).

#![no_std]
#![allow(unused, clippy::all)]

extern crate alloc;

#[macro_export]
#[doc(hidden)]
macro_rules! eprintln { ($($t:tt)*) => {}; }
#[macro_export]
#[doc(hidden)]
macro_rules! eprint { ($($t:tt)*) => {}; }

pub mod oxideav_core;
pub mod audblk;
pub mod bsi;
pub mod crc;
pub mod downmix;
pub mod drc;
pub mod eac3;
pub mod imdct;
pub mod syncinfo;
pub mod tables;
pub mod wave_order;

use alloc::vec;
use alloc::vec::Vec;

use crate::audblk::{Ac3State, SAMPLES_PER_BLOCK};
use crate::downmix::{Downmix, DownmixMode};
use crate::eac3::decoder::Eac3DecoderState;

/// Standalone `#![no_std]` AC-3 / E-AC-3 decoder outputting 16-bit interleaved stereo PCM.
pub struct Ac3StereoDecoder {
    ac3_state: Ac3State,
    eac3_state: Eac3DecoderState,
    f32_scratch: Vec<f32>,
    out_f32: Vec<f32>,
}

impl Default for Ac3StereoDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Ac3StereoDecoder {
    pub fn new() -> Self {
        Self {
            ac3_state: Ac3State::new(),
            eac3_state: Eac3DecoderState::default(),
            f32_scratch: Vec::new(),
            out_f32: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.ac3_state = Ac3State::new();
        self.eac3_state = Eac3DecoderState::default();
    }

    /// Decode one AC-3 or E-AC-3 syncframe packet into interleaved 16-bit stereo PCM (`[L, R, ...]`).
    /// Returns `Some(sample_rate_hz)` on success.
    pub fn decode_frame_stereo(&mut self, packet: &[u8], out_pcm: &mut Vec<i16>) -> Option<u32> {
        if packet.len() < 7 {
            return None;
        }
        // Check syncword 0x0B77
        let pos = packet.windows(2).position(|w| w[0] == 0x0B && w[1] == 0x77)?;
        let data = &packet[pos..];
        if data.len() < 7 {
            return None;
        }
        let bsid = (data[5] >> 3) & 0x1F;
        if bsid > 10 {
            self.decode_eac3(data, out_pcm)
        } else {
            self.decode_ac3(data, out_pcm)
        }
    }

    fn decode_ac3(&mut self, data: &[u8], out_pcm: &mut Vec<i16>) -> Option<u32> {
        let si = syncinfo::parse(data).ok()?;
        let flen = si.frame_length as usize;
        if flen > data.len() {
            return None;
        }
        let frame = &data[..flen];
        let bsi = bsi::parse(&frame[5..]).ok()?;
        let nchans = bsi.nchans as usize;
        let nfchans = bsi.nfchans as usize;
        let n_samples = 1536usize; // 6 blocks * 256
        let total = n_samples * nchans;
        self.f32_scratch.clear();
        self.f32_scratch.resize(total, 0.0);

        audblk::decode_frame(&mut self.ac3_state, &si, &bsi, frame, &mut self.f32_scratch).ok()?;

        let dmx = Downmix::from_bsi(&bsi, DownmixMode::Stereo);
        let out_ch = dmx.output_channels() as usize;
        self.out_f32.clear();
        self.out_f32.resize(n_samples * out_ch, 0.0);

        for blk in 0..6 {
            let mut per_ch = [[0.0f32; SAMPLES_PER_BLOCK]; 5];
            let base = blk * SAMPLES_PER_BLOCK * nchans;
            for n in 0..SAMPLES_PER_BLOCK {
                for ch in 0..nfchans.min(5).min(nchans) {
                    per_ch[ch][n] = self.f32_scratch[base + n * nchans + ch];
                }
            }
            let obase = blk * SAMPLES_PER_BLOCK * out_ch;
            dmx.apply(&per_ch, SAMPLES_PER_BLOCK, &mut self.out_f32[obase..obase + SAMPLES_PER_BLOCK * out_ch]);
        }

        append_stereo_i16(&self.out_f32, out_ch, out_pcm);
        Some(si.sample_rate)
    }

    fn decode_eac3(&mut self, data: &[u8], out_pcm: &mut Vec<i16>) -> Option<u32> {
        let decoded = crate::eac3::decoder::decode_eac3_packet(&mut self.eac3_state, data).ok()?;
        let n_frames = decoded.samples as usize;
        let nchans = decoded.channels as usize;
        let nfchans = decoded.nfchans as usize;
        let src_f32 = self.eac3_state.indep_pcm_f32();
        if src_f32.len() < n_frames * nchans || n_frames == 0 {
            return None;
        }

        let dmx = Downmix::from_eac3_fields(
            decoded.acmod,
            decoded.nfchans,
            nchans as u8,
            decoded.lfeon,
            decoded.annex_e_mix_levels,
            DownmixMode::Stereo,
        );
        let out_ch = dmx.output_channels() as usize;
        self.out_f32.clear();
        self.out_f32.resize(n_frames * out_ch, 0.0);

        let nblocks = n_frames / SAMPLES_PER_BLOCK;
        for blk in 0..nblocks {
            let mut per_ch = [[0.0f32; SAMPLES_PER_BLOCK]; 5];
            let base = blk * SAMPLES_PER_BLOCK * nchans;
            for n in 0..SAMPLES_PER_BLOCK {
                for ch in 0..nfchans.min(5).min(nchans) {
                    per_ch[ch][n] = src_f32[base + n * nchans + ch];
                }
            }
            let obase = blk * SAMPLES_PER_BLOCK * out_ch;
            dmx.apply(&per_ch, SAMPLES_PER_BLOCK, &mut self.out_f32[obase..obase + SAMPLES_PER_BLOCK * out_ch]);
        }

        append_stereo_i16(&self.out_f32, out_ch, out_pcm);
        Some(decoded.sample_rate)
    }
}

#[inline]
fn append_stereo_i16(src: &[f32], ch: usize, out: &mut Vec<i16>) {
    if ch == 1 {
        out.reserve(src.len() * 2);
        for &s in src {
            let v = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            out.push(v);
            out.push(v);
        }
    } else if ch >= 2 {
        let frames = src.len() / ch;
        out.reserve(frames * 2);
        for i in 0..frames {
            let l = (src[i * ch].clamp(-1.0, 1.0) * 32767.0) as i16;
            let r = (src[i * ch + 1].clamp(-1.0, 1.0) * 32767.0) as i16;
            out.push(l);
            out.push(r);
        }
    }
}
