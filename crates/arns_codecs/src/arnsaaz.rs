use alloc::vec::Vec;

/// IMA-ADPCM step size table (89 entries)
const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31,
    34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143,
    157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658,
    724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024,
    3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493, 10442, 11487, 12635,
    13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

/// Index adjustment table for 4-bit ADPCM nibbles
const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Copy)]
struct AdpcmState {
    predictor: i32,
    index: i32,
}

impl AdpcmState {
    const fn new() -> Self {
        Self {
            predictor: 0,
            index: 0,
        }
    }

    #[inline]
    fn encode(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.index as usize];
        let mut diff = (sample as i32) - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }

        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        if diff >= (step >> 1) {
            nibble |= 2;
            diff -= step >> 1;
            delta += step >> 1;
        }
        if diff >= (step >> 2) {
            nibble |= 1;
            delta += step >> 2;
        }

        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    #[inline]
    fn decode(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.index as usize];
        let mut delta = step >> 3;
        if (nibble & 4) != 0 {
            delta += step;
        }
        if (nibble & 2) != 0 {
            delta += step >> 1;
        }
        if (nibble & 1) != 0 {
            delta += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor -= delta;
        } else {
            self.predictor += delta;
        }
        self.predictor = self.predictor.clamp(-32768, 32767);
        self.index = (self.index + INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// Encode interleaved 16-bit PCM (`ch` = 1 or 2) directly into `AAZ1` (ArnsAudioZip 4:1 ADPCM).
pub fn encode_pcm_to_aaz(sample_rate: u32, channels: u16, pcm: &[i16]) -> Result<Vec<u8>, &'static str> {
    if sample_rate == 0 || (channels != 1 && channels != 2) || pcm.is_empty() {
        return Err("Invalid PCM parameters for AAZ1 encoding.");
    }
    let ch = channels as usize;
    let num_frames = pcm.len() / ch;
    let mut out = Vec::with_capacity(14 + (num_frames * ch + 1) / 2);
    out.extend_from_slice(b"AAZ1");
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&(num_frames as u32).to_le_bytes());
    let mut st_l = AdpcmState::new();
    let mut st_r = AdpcmState::new();
    if ch == 2 {
        for fi in 0..num_frames {
            let nl = st_l.encode(pcm[fi * 2]);
            let nr = st_r.encode(pcm[fi * 2 + 1]);
            out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
        }
    } else {
        let mut fi = 0usize;
        while fi < num_frames {
            let n0 = st_l.encode(pcm[fi]);
            let n1 = if fi + 1 < num_frames { st_l.encode(pcm[fi + 1]) } else { 0 };
            out.push((n0 & 0x0F) | ((n1 & 0x0F) << 4));
            fi += 2;
        }
    }
    Ok(out)
}

/// Encode a standard RIFF WAVE (8-bit or 16-bit PCM, mono or stereo) into ArnsOS's custom
/// `AAZ1` (ArnsAudioZip) 4-bit adaptive delta format (~4:1 compression ratio).
pub fn encode_wav_to_aaz(wav: &[u8]) -> Result<Vec<u8>, &'static str> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err("Input is not a valid RIFF WAVE file.");
    }

    let mut pos = 12usize;
    let mut audio_fmt = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut pcm_data: Option<&[u8]> = None;

    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + size).min(wav.len());
        if id == b"fmt " && size >= 16 {
            audio_fmt = u16::from_le_bytes([wav[pos], wav[pos + 1]]);
            channels = u16::from_le_bytes([wav[pos + 2], wav[pos + 3]]);
            sample_rate = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]);
            bits_per_sample = u16::from_le_bytes([wav[pos + 14], wav[pos + 15]]);
        } else if id == b"data" {
            pcm_data = Some(&wav[pos..end]);
            break;
        }
        pos = end + (size & 1);
    }

    if audio_fmt != 1 || (channels != 1 && channels != 2) || (bits_per_sample != 8 && bits_per_sample != 16) || sample_rate == 0 {
        return Err("Only uncompressed 8/16-bit mono/stereo PCM WAV is supported.");
    }
    let raw = pcm_data.ok_or("WAV file missing 'data' chunk.")?;
    let bytes_per_frame = (channels as usize) * (bits_per_sample as usize / 8);
    let num_frames = raw.len() / bytes_per_frame.max(1);
    if num_frames == 0 {
        return Err("WAV file has 0 frames.");
    }

    let total_samples = num_frames * (channels as usize);
    let packed_len = (total_samples + 1) / 2;
    let mut out = Vec::with_capacity(14 + packed_len);
    out.extend_from_slice(b"AAZ1");
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&(num_frames as u32).to_le_bytes());

    let mut st_l = AdpcmState::new();
    let mut st_r = AdpcmState::new();

    if channels == 2 {
        for fi in 0..num_frames {
            let off = fi * bytes_per_frame;
            let (l, r) = if bits_per_sample == 16 {
                (
                    i16::from_le_bytes([raw[off], raw[off + 1]]),
                    i16::from_le_bytes([raw[off + 2], raw[off + 3]]),
                )
            } else {
                (((raw[off] as i16) - 128) << 8, ((raw[off + 1] as i16) - 128) << 8)
            };
            let nl = st_l.encode(l);
            let nr = st_r.encode(r);
            out.push((nl & 0x0F) | ((nr & 0x0F) << 4));
        }
    } else {
        let mut fi = 0usize;
        while fi < num_frames {
            let s0 = if bits_per_sample == 16 {
                let off = fi * 2;
                i16::from_le_bytes([raw[off], raw[off + 1]])
            } else {
                ((raw[fi] as i16) - 128) << 8
            };
            let n0 = st_l.encode(s0);
            let n1 = if fi + 1 < num_frames {
                let s1 = if bits_per_sample == 16 {
                    let off = (fi + 1) * 2;
                    i16::from_le_bytes([raw[off], raw[off + 1]])
                } else {
                    ((raw[fi + 1] as i16) - 128) << 8
                };
                st_l.encode(s1)
            } else {
                0
            };
            out.push((n0 & 0x0F) | ((n1 & 0x0F) << 4));
            fi += 2;
        }
    }

    Ok(out)
}

/// Decode an `AAZ1` file into 48 kHz 16-bit stereo PCM samples ready for AC'97 DMA.
/// Returns `(sample_rate, channels, num_frames, stereo_48k_samples)`.
pub fn decode_aaz_to_48k(aaz: &[u8]) -> Result<(u32, u16, u32, Vec<i16>), &'static str> {
    if aaz.len() < 14 || &aaz[0..4] != b"AAZ1" {
        return Err("Not a valid AAZ1 (ArnsAudioZip) file.");
    }
    let sample_rate = u32::from_le_bytes([aaz[4], aaz[5], aaz[6], aaz[7]]);
    let channels = u16::from_le_bytes([aaz[8], aaz[9]]);
    let num_frames = u32::from_le_bytes([aaz[10], aaz[11], aaz[12], aaz[13]]);
    if sample_rate == 0 || (channels != 1 && channels != 2) || num_frames == 0 {
        return Err("Corrupted AAZ1 header.");
    }

    let payload = &aaz[14..];
    let mut st_l = AdpcmState::new();
    let mut st_r = AdpcmState::new();

    // First decode to native rate stereo pairs
    let src_frames = num_frames as usize;
    let mut native = Vec::with_capacity(src_frames * 2);

    if channels == 2 {
        let count = src_frames.min(payload.len());
        for &byte in &payload[..count] {
            let l = st_l.decode(byte & 0x0F);
            let r = st_r.decode((byte >> 4) & 0x0F);
            native.push(l);
            native.push(r);
        }
    } else {
        for &byte in payload {
            if native.len() >= src_frames * 2 {
                break;
            }
            let s0 = st_l.decode(byte & 0x0F);
            native.push(s0);
            native.push(s0);
            if native.len() < src_frames * 2 {
                let s1 = st_l.decode((byte >> 4) & 0x0F);
                native.push(s1);
                native.push(s1);
            }
        }
    }

    let actual_src_frames = native.len() / 2;
    if actual_src_frames == 0 {
        return Err("AAZ1 file contains no audio frames.");
    }

    // Resample to 48 kHz if needed
    if sample_rate == 48_000 {
        return Ok((sample_rate, channels, num_frames, native));
    }

    let dst_frames = ((actual_src_frames as u64 * 48_000) / sample_rate as u64) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    for di in 0..dst_frames {
        let si = (((di as u64 * sample_rate as u64) / 48_000) as usize).min(actual_src_frames - 1);
        out.push(native[si * 2]);
        out.push(native[si * 2 + 1]);
    }
    Ok((sample_rate, channels, num_frames, out))
}
