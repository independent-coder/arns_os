//! WAV 16-bit 48 kHz Stereo PCM encoder.

use alloc::vec::Vec;

pub fn encode_wav_stereo_48k(stereo_pcm: &[i16]) -> Vec<u8> {
    let data_bytes = (stereo_pcm.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let mut out = Vec::with_capacity(44 + stereo_pcm.len() * 2);

    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    // fmt chunk
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes());  // PCM format
    out.extend_from_slice(&2u16.to_le_bytes());  // 2 channels (stereo)
    out.extend_from_slice(&48_000u32.to_le_bytes()); // 48 kHz
    out.extend_from_slice(&(48_000u32 * 4).to_le_bytes()); // byte rate
    out.extend_from_slice(&4u16.to_le_bytes());  // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample

    // data chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in stereo_pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}
