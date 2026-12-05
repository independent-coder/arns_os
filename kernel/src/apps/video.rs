use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{ac97, fat32, fb, interrupts, mouse, ramfs};

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoCodec {
    Mjpeg,
    Mpeg1,
}

struct AudioTrack {
    chunks: Vec<(usize, usize)>, // (offset, len) in `raw` — zero-copy!
    total_bytes: usize,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    is_mp3: bool,
}

struct VideoState {
    filename: String,
    container: &'static str,
    codec: VideoCodec,
    raw: Vec<u8>,
    frames: Vec<(usize, usize)>, // (offset, len) in `raw`
    mpeg_dec: Option<plmpeg::Decoder>,
    mpeg_push_idx: usize,
    mpeg_seq_hdr: Vec<u8>,
    width: usize,
    height: usize,
    fps_num: u64,
    fps_den: u64,
    audio: Option<AudioTrack>,
    // Playback state
    cur_frame: usize,
    last_decoded: Option<usize>,
    last_rgb: Vec<u8>,
    last_w: usize,
    last_h: usize,
    play_start_tick: u64,
    play_start_frame: usize,
    paused: bool,
    looping: bool,
    show_hud: bool,
    show_info: bool,
    dirty: bool,
    prev_mouse_left: bool,
    // Stats
    frames_rendered: u64,
    frames_dropped: u64,
    total_decode_cycles: u64,
    fps_win_tick: u64,
    fps_win_frames: u64,
    live_fps: u64,
}

static STATE: Mutex<Option<VideoState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[inline]
fn rd_u16_le(b: &[u8], off: usize) -> u16 {
    if off + 2 > b.len() {
        return 0;
    }
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn rd_u32_le(b: &[u8], off: usize) -> u32 {
    if off + 4 > b.len() {
        return 0;
    }
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

struct ParsedVideo {
    container: &'static str,
    codec: VideoCodec,
    frames: Vec<(usize, usize)>,
    width: usize,
    height: usize,
    fps_num: u64,
    fps_den: u64,
    audio: Option<AudioTrack>,
}

fn parse_avi_list(
    data: &[u8],
    start: usize,
    end: usize,
    out_frames: &mut Vec<(usize, usize)>,
    out_audio_chunks: &mut Vec<(usize, usize)>,
    out_audio_bytes: &mut usize,
    width: &mut usize,
    height: &mut usize,
    us_per_frame: &mut u32,
    in_audio_strl: &mut bool,
    aud_ch: &mut u16,
    aud_sr: &mut u32,
    aud_bits: &mut u16,
    aud_is_mp3: &mut bool,
) {
    let mut pos = start;
    while pos + 8 <= end {
        let fourcc = &data[pos..pos + 4];
        let size = rd_u32_le(data, pos + 4) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(end);

        if fourcc == b"LIST" && payload_start + 4 <= payload_end {
            let list_type = &data[payload_start..payload_start + 4];
            if list_type == b"hdrl" || list_type == b"strl" || list_type == b"movi" || list_type == b"rec " {
                let mut child_aud = *in_audio_strl;
                if list_type == b"strl" {
                    child_aud = false;
                }
                parse_avi_list(
                    data,
                    payload_start + 4,
                    payload_end,
                    out_frames,
                    out_audio_chunks,
                    out_audio_bytes,
                    width,
                    height,
                    us_per_frame,
                    &mut child_aud,
                    aud_ch,
                    aud_sr,
                    aud_bits,
                    aud_is_mp3,
                );
            }
        } else if fourcc == b"avih" && size >= 40 {
            let us = rd_u32_le(data, payload_start);
            if us > 0 {
                *us_per_frame = us;
            }
            let w = rd_u32_le(data, payload_start + 32) as usize;
            let h = rd_u32_le(data, payload_start + 36) as usize;
            if w > 0 && h > 0 {
                *width = w;
                *height = h;
            }
        } else if fourcc == b"strh" && size >= 4 {
            *in_audio_strl = &data[payload_start..payload_start + 4] == b"auds";
        } else if fourcc == b"strf" && *in_audio_strl && size >= 16 {
            let fmt_tag = rd_u16_le(data, payload_start);
            if fmt_tag == 1 || fmt_tag == 0xFFFE || fmt_tag == 0x0055 {
                // 1 / 0xFFFE = PCM, 0x0055 = MP3 (MPEG-1 Layer 3)
                *aud_is_mp3 = fmt_tag == 0x0055;
                *aud_ch = rd_u16_le(data, payload_start + 2);
                *aud_sr = rd_u32_le(data, payload_start + 4);
                *aud_bits = if *aud_is_mp3 { 16 } else { rd_u16_le(data, payload_start + 14) };
            } else {
                // Unsupported audio codec (e.g. 0x0050 MP2 or AAC): mark bits = 0 so we don't play raw noise as PCM
                *aud_is_mp3 = false;
                *aud_bits = 0;
            }
        } else if fourcc.len() == 4 && (&fourcc[2..4] == b"dc" || &fourcc[2..4] == b"db") {
            if size >= 2 && payload_end > payload_start {
                out_frames.push((payload_start, payload_end - payload_start));
            }
        } else if fourcc.len() == 4 && &fourcc[2..4] == b"wb" && payload_end > payload_start {
            let len = payload_end - payload_start;
            out_audio_chunks.push((payload_start, len));
            *out_audio_bytes = out_audio_bytes.saturating_add(len);
        }

        // RIFF chunks are padded to 2-byte boundaries
        let step = 8usize.saturating_add(size).saturating_add(size & 1);
        if step == 0 {
            break;
        }
        pos = pos.saturating_add(step);
    }
}

fn parse_video(data: &[u8]) -> Result<ParsedVideo, &'static str> {
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI " {
        let mut frames = Vec::new();
        let mut audio_chunks = Vec::new();
        let mut audio_bytes = 0usize;
        let mut width = 0usize;
        let mut height = 0usize;
        let mut us_per_frame = 41_667u32; // default 24 fps
        let mut in_aud = false;
        let mut aud_ch = 2u16;
        let mut aud_sr = 48_000u32;
        let mut aud_bits = 16u16;
        let mut aud_is_mp3 = false;

        parse_avi_list(
            data,
            12,
            data.len(),
            &mut frames,
            &mut audio_chunks,
            &mut audio_bytes,
            &mut width,
            &mut height,
            &mut us_per_frame,
            &mut in_aud,
            &mut aud_ch,
            &mut aud_sr,
            &mut aud_bits,
            &mut aud_is_mp3,
        );

        if frames.is_empty() {
            return Err("AVI contains no video frames (encode with -c:v mpeg1video or mjpeg)");
        }

        // Detect MJPEG (FF D8) vs MPEG-1 (00 00 01 ..) from first non-empty video chunk
        let (f0_off, f0_len) = frames[0];
        let codec = if f0_len >= 2 && data[f0_off] == 0xFF && data[f0_off + 1] == 0xD8 {
            VideoCodec::Mjpeg
        } else if f0_len >= 4 && data[f0_off] == 0x00 && data[f0_off + 1] == 0x00 && data[f0_off + 2] == 0x01 {
            VideoCodec::Mpeg1
        } else {
            return Err("Unsupported AVI video codec (use -c:v mpeg1video or -c:v mjpeg)");
        };

        let fps_num = (1_000_000u64 + (us_per_frame as u64 / 2)) / (us_per_frame as u64).max(1);
        let fps_num = fps_num.clamp(1, 60);
        let audio = if audio_bytes > 0 && aud_sr > 0 && aud_ch > 0 && (aud_is_mp3 || aud_bits == 8 || aud_bits == 16) {
            Some(AudioTrack {
                chunks: audio_chunks,
                total_bytes: audio_bytes,
                channels: aud_ch,
                sample_rate: aud_sr,
                bits_per_sample: aud_bits,
                is_mp3: aud_is_mp3,
            })
        } else {
            None
        };

        return Ok(ParsedVideo {
            container: "RIFF AVI",
            codec,
            frames,
            width,
            height,
            fps_num,
            fps_den: 1,
            audio,
        });
    }

    // MPEG-PS Program Stream (.mpg / .mpeg): starts with 00 00 01 BA pack start code
    if data.len() >= 16 && data[0] == 0x00 && data[1] == 0x00 && data[2] == 0x01 && data[3] == 0xBA {
        let mut vid_chunks = Vec::new();
        let mut i = 0usize;
        while i + 6 < data.len() {
            if data[i] == 0x00 && data[i + 1] == 0x00 && data[i + 2] == 0x01 {
                let code = data[i + 3];
                if code == 0xBA {
                    // MPEG-1 pack header (12 B) or MPEG-2 pack header (14+ B)
                    if i + 4 < data.len() && (data[i + 4] & 0xC0) == 0x40 && i + 14 <= data.len() {
                        let stuff = (data[i + 13] & 0x07) as usize;
                        i += 14 + stuff;
                    } else {
                        i += 12;
                    }
                    continue;
                } else if code >= 0xBB {
                    let pkt_len = u16::from_be_bytes([data[i + 4], data[i + 5]]) as usize;
                    let payload_start = i + 6;
                    let pkt_end = (payload_start + pkt_len).min(data.len());
                    if (0xE0..=0xEF).contains(&code) && payload_start < pkt_end {
                        // Skip PES header bytes (MPEG-1 stuffing 0xFF + STD + PTS/DTS, or MPEG-2 0x80..)
                        let mut p = payload_start;
                        if p + 3 <= pkt_end && (data[p] & 0xC0) == 0x80 {
                            let hdr_len = data[p + 2] as usize;
                            p = (p + 3 + hdr_len).min(pkt_end);
                        } else {
                            while p < pkt_end && data[p] == 0xFF {
                                p += 1;
                            }
                            if p < pkt_end && (data[p] & 0xC0) == 0x40 {
                                p = (p + 2).min(pkt_end);
                            }
                            if p < pkt_end {
                                let b = data[p];
                                if (b & 0xF0) == 0x20 {
                                    p = (p + 5).min(pkt_end);
                                } else if (b & 0xF0) == 0x30 {
                                    p = (p + 10).min(pkt_end);
                                } else if b == 0x0F {
                                    p = (p + 1).min(pkt_end);
                                }
                            }
                        }
                        if p < pkt_end {
                            vid_chunks.push((p, pkt_end - p));
                        }
                    }
                    i = pkt_end;
                    continue;
                }
            }
            i += 1;
        }
        if !vid_chunks.is_empty() {
            return Ok(ParsedVideo {
                container: "MPEG-PS",
                codec: VideoCodec::Mpeg1,
                frames: vid_chunks,
                width: 0,
                height: 0,
                fps_num: 24,
                fps_den: 1,
                audio: None,
            });
        }
    }

    // Raw MPEG-1 elementary stream (.m1v / .mpg) check: look for sequence header 00 00 01 B3
    if data.len() >= 12 && data[..data.len().min(64)].windows(4).any(|w| w == [0x00, 0x00, 0x01, 0xB3]) {
        let mut chunks = Vec::new();
        let mut off = 0usize;
        while off < data.len() {
            let len = (data.len() - off).min(32 * 1024);
            chunks.push((off, len));
            off += len;
        }
        return Ok(ParsedVideo {
            container: "Raw MPEG-1",
            codec: VideoCodec::Mpeg1,
            frames: chunks,
            width: 0,
            height: 0,
            fps_num: 24,
            fps_den: 1,
            audio: None,
        });
    }

    // Raw MJPEG stream fallback: scan for JPEG SOI (FF D8) .. EOI (FF D9)
    let mut frames = Vec::new();
    let mut i = 0usize;
    while i + 3 < data.len() {
        if data[i] == 0xFF && data[i + 1] == 0xD8 {
            let start = i;
            i += 2;
            let mut end = None;
            while i + 1 < data.len() {
                if data[i] == 0xFF && data[i + 1] == 0xD9 {
                    end = Some(i + 2);
                    i += 2;
                    break;
                }
                i += 1;
            }
            if let Some(e) = end {
                frames.push((start, e - start));
            } else {
                break;
            }
        } else {
            i += 1;
        }
    }

    if frames.is_empty() {
        return Err("Unsupported video format (supports AVI MJPEG + PCM and raw .mjpg)");
    }

    Ok(ParsedVideo {
        container: "Raw MJPEG",
        codec: VideoCodec::Mjpeg,
        frames,
        width: 0,
        height: 0,
        fps_num: 24,
        fps_den: 1,
        audio: None,
    })
}

fn build_wav_from_offset(raw: &[u8], aud: &AudioTrack, byte_offset: usize) -> Option<Vec<u8>> {
    let bytes_per_sample = (aud.bits_per_sample / 8).max(1) as usize;
    let block_align = (aud.channels as usize) * bytes_per_sample;
    let aligned_off = (byte_offset / block_align) * block_align;
    if aligned_off >= aud.total_bytes {
        return None;
    }
    let rem = aud.total_bytes - aligned_off;
    let (_, free, _) = crate::allocator::stats();
    // Reserve 6 MiB headroom; cap WAV copy to half of remaining free heap (since AC'97 resamples a copy)
    let avail = free.saturating_sub(6 * 1024 * 1024) / 2;
    let take_total = (rem.min(avail) / block_align) * block_align;
    if take_total < block_align * 1024 {
        return None;
    }
    let data_len = take_total as u32;
    let byte_rate = aud.sample_rate * (block_align as u32);

    let mut wav = Vec::with_capacity(44 + take_total);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.wrapping_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&aud.channels.to_le_bytes());
    wav.extend_from_slice(&aud.sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&(block_align as u16).to_le_bytes());
    wav.extend_from_slice(&aud.bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());

    let mut cursor = 0usize;
    let mut copied = 0usize;
    for &(off, len) in &aud.chunks {
        if copied >= take_total {
            break;
        }
        let end = cursor + len;
        if end > aligned_off {
            let skip = aligned_off.saturating_sub(cursor);
            let slice_start = off + skip;
            let slice_end = (off + len).min(raw.len());
            if slice_start < slice_end {
                let want = (slice_end - slice_start).min(take_total - copied);
                wav.extend_from_slice(&raw[slice_start..slice_start + want]);
                copied += want;
            }
        }
        cursor = end;
    }
    Some(wav)
}

fn build_mp3_from_offset(raw: &[u8], aud: &AudioTrack, byte_offset: usize) -> Option<Vec<u8>> {
    if byte_offset >= aud.total_bytes {
        return None;
    }
    let rem = aud.total_bytes - byte_offset;
    let (_, free, _) = crate::allocator::stats();
    // Cap MP3 buffer to available free heap minus 4 MiB headroom (never silently drop audio!)
    let avail = free.saturating_sub(4 * 1024 * 1024);
    let take_total = rem.min(avail);
    if take_total < 4096 {
        return None;
    }
    let mut mp3 = Vec::with_capacity(take_total);
    let mut cursor = 0usize;
    let mut copied = 0usize;
    for &(off, len) in &aud.chunks {
        if copied >= take_total {
            break;
        }
        let end = cursor + len;
        if end > byte_offset {
            let skip = byte_offset.saturating_sub(cursor);
            let slice_start = off + skip;
            let slice_end = (off + len).min(raw.len());
            if slice_start < slice_end {
                let want = (slice_end - slice_start).min(take_total - copied);
                mp3.extend_from_slice(&raw[slice_start..slice_start + want]);
                copied += want;
            }
        }
        cursor = end;
    }
    // Align to first MP3 frame sync (0xFF 0xE0..0xFF)
    if let Some(pos) = mp3.windows(2).position(|w| w[0] == 0xFF && (w[1] & 0xE0) == 0xE0) {
        if pos > 0 {
            mp3.drain(..pos);
        }
    }
    if mp3.is_empty() { None } else { Some(mp3) }
}

fn sync_audio_to_frame(st: &VideoState, frame_idx: usize) {
    ac97::stop();
    if st.paused || !ac97::is_present() {
        return;
    }
    let Some(ref aud) = st.audio else {
        return;
    };
    if aud.is_mp3 {
        let total_f = st.frames.len().max(1) as u64;
        let byte_off = ((aud.total_bytes as u64) * (frame_idx as u64)) / total_f;
        if let Some(mp3) = build_mp3_from_offset(&st.raw, aud, byte_off as usize) {
            let _ = ac97::start_mp3_bg_quiet(&st.filename, mp3);
        }
    } else {
        let bytes_per_sec = (aud.sample_rate as u64)
            * (aud.channels as u64)
            * ((aud.bits_per_sample / 8).max(1) as u64);
        let byte_off = ((frame_idx as u64) * bytes_per_sec * st.fps_den) / st.fps_num.max(1);
        if let Some(wav) = build_wav_from_offset(&st.raw, aud, byte_off as usize) {
            let _ = ac97::start_wav_bg_quiet(&st.filename, &wav);
        }
    }
}

fn yuv420_to_rgb(frame: &plmpeg::Frame, out: &mut Vec<u8>) {
    let w = frame.width;
    let h = frame.height;
    let needed = w * h * 3;
    if out.len() != needed {
        out.resize(needed, 0);
    }
    let y_stride = frame.y.width;
    let c_stride = frame.cb.width;
    let y_data = &frame.y.data;
    let cb_data = &frame.cb.data;
    let cr_data = &frame.cr.data;

    for y in 0..h {
        let y_row = y * y_stride;
        let c_row = (y >> 1) * c_stride;
        let dst_row = y * w * 3;
        for x in 0..w {
            let yv = y_data[y_row + x] as i32 - 16;
            let cx = x >> 1;
            let cb = cb_data[c_row + cx] as i32 - 128;
            let cr = cr_data[c_row + cx] as i32 - 128;
            let c298 = 298 * yv + 128;
            let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u8;
            let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u8;
            let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u8;
            let p = dst_row + x * 3;
            out[p] = r;
            out[p + 1] = g;
            out[p + 2] = b;
        }
    }
}

fn extract_mpeg1_seq_hdr(data: &[u8]) -> Vec<u8> {
    if let Some(pos) = data.windows(4).position(|w| w == [0x00, 0x00, 0x01, 0xB3]) {
        // Sequence header ends at the next start code (00 00 01 XX) after byte +12
        let tail = &data[pos..];
        let end = tail[12.min(tail.len())..]
            .windows(3)
            .position(|w| w == [0x00, 0x00, 0x01])
            .map(|p| p + 12)
            .unwrap_or(tail.len().min(140));
        return tail[..end].to_vec();
    }
    Vec::new()
}

fn decode_next_mpeg1_frame(st: &mut VideoState) -> bool {
    let Some(ref mut dec) = st.mpeg_dec else {
        return false;
    };
    loop {
        match dec.decode() {
            Ok(plmpeg::DecodeStatus::FrameReady) => {
                if let Some(seq) = dec.sequence() {
                    if st.width == 0 || st.height == 0 {
                        st.width = seq.width;
                        st.height = seq.height;
                    }
                    if seq.frame_rate.denominator > 0 {
                        let fps = (seq.frame_rate.numerator as u64 + (seq.frame_rate.denominator as u64 / 2))
                            / (seq.frame_rate.denominator as u64);
                        if fps > 0 && fps <= 60 {
                            st.fps_num = fps;
                            st.fps_den = 1;
                        }
                    }
                }
                if let Some(frame) = dec.frame() {
                    st.last_w = frame.width;
                    st.last_h = frame.height;
                    yuv420_to_rgb(frame, &mut st.last_rgb);
                    return true;
                }
                return false;
            }
            Ok(plmpeg::DecodeStatus::NeedMoreData) => {
                if st.mpeg_push_idx < st.frames.len() {
                    let (off, len) = st.frames[st.mpeg_push_idx];
                    st.mpeg_push_idx += 1;
                    let _ = dec.push(&st.raw[off..off + len]);
                } else {
                    dec.finish();
                }
            }
            Ok(plmpeg::DecodeStatus::EndOfStream) | Err(_) => {
                return false;
            }
        }
    }
}

fn seek_mpeg1_to_frame(st: &mut VideoState, target: usize) {
    let Some(ref mut dec) = st.mpeg_dec else {
        return;
    };
    dec.reset();
    // Find nearest preceding keyframe / GOP / sequence header chunk
    let mut key_idx = target.min(st.frames.len().saturating_sub(1));
    while key_idx > 0 {
        let (off, len) = st.frames[key_idx];
        let s = &st.raw[off..off + len];
        if s.len() >= 4
            && s[0] == 0x00
            && s[1] == 0x00
            && s[2] == 0x01
            && (s[3] == 0xB3 || s[3] == 0xB8)
        {
            break;
        }
        key_idx -= 1;
    }
    // If key chunk starts with GOP (B8) without sequence header (B3), prime with cached sequence header
    let (koff, klen) = st.frames[key_idx];
    let has_seq = st.raw[koff..koff + klen.min(16)]
        .windows(4)
        .any(|w| w == [0x00, 0x00, 0x01, 0xB3]);
    if !has_seq && !st.mpeg_seq_hdr.is_empty() {
        let _ = dec.push(&st.mpeg_seq_hdr);
    }
    st.mpeg_push_idx = key_idx;
    let steps = target.saturating_sub(key_idx).min(48);
    for _ in 0..=steps {
        if !decode_next_mpeg1_frame(st) {
            break;
        }
    }
    st.last_decoded = Some(target);
}

fn decode_jpeg_frame(slice: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let mut dec = zune_jpeg::JpegDecoder::new(slice);
    dec.decode_headers().ok()?;
    let info = dec.info()?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let mut pixels = dec.decode().ok()?;
    let needed = w * h * 3;
    if pixels.len() >= needed {
        pixels.truncate(needed);
        Some((w, h, pixels))
    } else if pixels.len() >= w * h {
        let mut out = vec![0u8; needed];
        for i in 0..(w * h) {
            let g = pixels[i];
            out[i * 3] = g;
            out[i * 3 + 1] = g;
            out[i * 3 + 2] = g;
        }
        Some((w, h, out))
    } else {
        None
    }
}

pub fn start(path: &str) {
    start_internal(path, None);
}

pub fn start_in_fat32(display_name: &str, fat_path: &str) {
    start_internal(display_name, Some(fat_path));
}

fn start_internal(display_name: &str, fat_path: Option<&str>) {
    let data_opt = if let Some(fp) = fat_path {
        fat32::read_file(fp).ok()
    } else {
        ramfs::read(display_name)
    };
    let Some(raw) = data_opt else {
        crate::println!("File not found: '{}'", display_name);
        return;
    };

    let parsed = match parse_video(&raw) {
        Ok(p) => p,
        Err(e) => {
            crate::println!("ArnsVideo error: {}", e);
            return;
        }
    };

    let is_mpeg1 = parsed.codec == VideoCodec::Mpeg1;
    let seq_hdr = if is_mpeg1 && !parsed.frames.is_empty() {
        let (o0, l0) = parsed.frames[0];
        extract_mpeg1_seq_hdr(&raw[o0..o0 + l0])
    } else {
        Vec::new()
    };

    let mut st = VideoState {
        filename: display_name.to_string(),
        container: parsed.container,
        codec: parsed.codec,
        raw,
        frames: parsed.frames,
        mpeg_dec: if is_mpeg1 { Some(plmpeg::Decoder::new()) } else { None },
        mpeg_push_idx: 0,
        mpeg_seq_hdr: seq_hdr,
        width: parsed.width,
        height: parsed.height,
        fps_num: parsed.fps_num,
        fps_den: parsed.fps_den,
        audio: parsed.audio,
        cur_frame: 0,
        last_decoded: None,
        last_rgb: Vec::new(),
        last_w: 0,
        last_h: 0,
        play_start_tick: interrupts::ticks(),
        play_start_frame: 0,
        paused: false,
        looping: true,
        show_hud: true,
        show_info: false,
        dirty: true,
        prev_mouse_left: false,
        frames_rendered: 0,
        frames_dropped: 0,
        total_decode_cycles: 0,
        fps_win_tick: interrupts::ticks(),
        fps_win_frames: 0,
        live_fps: parsed.fps_num,
    };

    // Decode first frame immediately so dimensions are known
    if st.codec == VideoCodec::Mpeg1 {
        if decode_next_mpeg1_frame(&mut st) {
            st.last_decoded = Some(0);
        }
    } else if let Some(&(off, len)) = st.frames.first() {
        if let Some((w, h, rgb)) = decode_jpeg_frame(&st.raw[off..off + len]) {
            st.width = w;
            st.height = h;
            st.last_w = w;
            st.last_h = h;
            st.last_rgb = rgb;
            st.last_decoded = Some(0);
        }
    }

    sync_audio_to_frame(&st, 0);
    st.play_start_tick = interrupts::ticks();

    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::Relaxed);
    render();
}

fn seek_to_frame(st: &mut VideoState, target: usize) {
    let max_f = st.frames.len().saturating_sub(1);
    let next = target.min(max_f);
    st.cur_frame = next;
    st.play_start_frame = next;
    st.play_start_tick = interrupts::ticks();
    st.last_decoded = None;
    if st.codec == VideoCodec::Mpeg1 {
        seek_mpeg1_to_frame(st, next);
    }
    sync_audio_to_frame(st, next);
    st.dirty = true;
}

pub fn handle_key(key: DecodedKey) {
    let mut seek_delta: Option<isize> = None;
    let mut seek_pct: Option<usize> = None;
    let mut toggle_pause = false;

    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ac97::stop();
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
            return;
        }
        DecodedKey::Unicode(' ') => {
            toggle_pause = true;
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            seek_delta = Some(5); // +5 seconds
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            seek_delta = Some(-5); // -5 seconds
        }
        DecodedKey::RawKey(KeyCode::PageUp) => {
            seek_delta = Some(30); // +30 seconds
        }
        DecodedKey::RawKey(KeyCode::PageDown) => {
            seek_delta = Some(-30); // -30 seconds
        }
        DecodedKey::Unicode(c @ '0'..='9') => {
            seek_pct = Some(((c as u8 - b'0') as usize) * 10);
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
            let v = ac97::volume().saturating_add(10).min(100);
            ac97::set_volume(v);
            if let Some(st) = STATE.lock().as_mut() {
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            let v = ac97::volume().saturating_sub(10);
            ac97::set_volume(v);
            if let Some(st) = STATE.lock().as_mut() {
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') | DecodedKey::Unicode('f') | DecodedKey::Unicode('F') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_hud = !st.show_hud;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('i') | DecodedKey::Unicode('I') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_info = !st.show_info;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('l') | DecodedKey::Unicode('L') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.looping = !st.looping;
                st.dirty = true;
            }
        }
        _ => {}
    }

    if toggle_pause {
        if let Some(st) = STATE.lock().as_mut() {
            st.paused = !st.paused;
            if st.paused {
                ac97::stop();
            } else {
                st.play_start_tick = interrupts::ticks();
                st.play_start_frame = st.cur_frame;
                sync_audio_to_frame(st, st.cur_frame);
            }
            st.dirty = true;
        }
    } else if let Some(delta_secs) = seek_delta {
        if let Some(st) = STATE.lock().as_mut() {
            let delta_frames = delta_secs * (st.fps_num as isize);
            let max_f = st.frames.len().saturating_sub(1) as isize;
            let next = (st.cur_frame as isize + delta_frames).clamp(0, max_f) as usize;
            seek_to_frame(st, next);
        }
    } else if let Some(pct) = seek_pct {
        if let Some(st) = STATE.lock().as_mut() {
            let next = (st.frames.len() * pct) / 100;
            seek_to_frame(st, next);
        }
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let mut should_render = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if !st.paused && !st.frames.is_empty() {
            let now = interrupts::ticks();
            let elapsed_ticks = now.wrapping_sub(st.play_start_tick);
            let target = st.play_start_frame
                + ((elapsed_ticks * st.fps_num) / (interrupts::TIMER_HZ * st.fps_den)) as usize;

            if target >= st.frames.len() {
                if st.looping {
                    st.cur_frame = 0;
                    st.play_start_frame = 0;
                    st.play_start_tick = now;
                    st.last_decoded = None;
                    if st.codec == VideoCodec::Mpeg1 {
                        seek_mpeg1_to_frame(st, 0);
                    }
                    sync_audio_to_frame(st, 0);
                } else {
                    st.cur_frame = st.frames.len() - 1;
                    st.paused = true;
                    ac97::stop();
                    st.dirty = true;
                }
            } else if target > st.cur_frame {
                if target > st.cur_frame + 1 {
                    st.frames_dropped += (target - st.cur_frame - 1) as u64;
                }
                st.cur_frame = target;
            }
        }

        // Mouse click on bottom progress bar to seek directly!
        let (mx_i, my_i, mbtn) = mouse::state_hd();
        let mx = mx_i.max(0) as usize;
        let my = my_i.max(0) as usize;
        let mleft = (mbtn & 1) != 0;
        let (fb_w, fb_h) = fb::dimensions();
        if mleft && !st.prev_mouse_left && st.show_hud && fb_w > 260 && fb_h > 44 {
            let bar_x = 120usize;
            let bar_w = fb_w.saturating_sub(240);
            let by = fb_h - 38;
            if mx >= bar_x && mx < bar_x + bar_w && my >= by && my <= by + 20 {
                let target = ((mx - bar_x) * st.frames.len()) / bar_w.max(1);
                seek_to_frame(st, target);
            }
        }
        st.prev_mouse_left = mleft;

        if st.last_decoded != Some(st.cur_frame) {
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            let mut decoded_ok = false;
            if st.codec == VideoCodec::Mpeg1 {
                let prev = st.last_decoded.unwrap_or(0);
                let steps = st.cur_frame.saturating_sub(prev).clamp(1, 6);
                for _ in 0..steps {
                    if decode_next_mpeg1_frame(st) {
                        decoded_ok = true;
                    } else {
                        break;
                    }
                }
            } else if let Some(&(off, len)) = st.frames.get(st.cur_frame) {
                if let Some((w, h, rgb)) = decode_jpeg_frame(&st.raw[off..off + len]) {
                    st.last_w = w;
                    st.last_h = h;
                    st.last_rgb = rgb;
                    decoded_ok = true;
                }
            }
            if decoded_ok {
                let t1 = unsafe { core::arch::x86_64::_rdtsc() };
                st.total_decode_cycles = st.total_decode_cycles.saturating_add(t1.wrapping_sub(t0));
                st.last_decoded = Some(st.cur_frame);
                st.frames_rendered += 1;
                st.fps_win_frames += 1;
                let now = interrupts::ticks();
                if now.wrapping_sub(st.fps_win_tick) >= interrupts::TIMER_HZ {
                    st.live_fps = st.fps_win_frames;
                    st.fps_win_frames = 0;
                    st.fps_win_tick = now;
                }
                should_render = true;
            }
        }

        if st.dirty {
            st.dirty = false;
            should_render = true;
        }
    }

    if should_render {
        render();
    }
}

fn fmt_mmss(secs: u64) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn render() {
    let guard = STATE.lock();
    let Some(st) = guard.as_ref() else {
        return;
    };

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let top_h = if st.show_hud { 28usize } else { 0 };
        let bot_h = if st.show_hud { 38usize } else { 0 };
        let view_h = fb_h.saturating_sub(top_h + bot_h);

        f.fill_rect(0, 0, fb_w, fb_h, 10, 12, 18);

        if st.last_w > 0 && st.last_h > 0 && st.last_rgb.len() >= st.last_w * st.last_h * 3 {
            let iw = st.last_w;
            let ih = st.last_h;
            let (draw_w, draw_h) = if iw * view_h >= ih * fb_w {
                (fb_w, (fb_w * ih / iw.max(1)).max(1))
            } else {
                ((view_h * iw / ih.max(1)).max(1), view_h)
            };
            let ox = (fb_w - draw_w) / 2;
            let oy = top_h + (view_h - draw_h) / 2;
            let is_u32 = f.is_u32_fb();
            let stride = f.stride();

            let mut x_lut = Vec::with_capacity(draw_w);
            for dx in 0..draw_w {
                x_lut.push(((dx * iw) / draw_w).min(iw - 1));
            }

            let rgb = &st.last_rgb;
            for dy in 0..draw_h {
                let sy = ((dy * ih) / draw_h).min(ih - 1);
                let row_off = sy * iw * 3;
                let py = oy + dy;
                if is_u32 {
                    let row_dst = py * stride + ox;
                    for dx in 0..draw_w {
                        let p = row_off + x_lut[dx] * 3;
                        let px = f.pack_rgb(rgb[p], rgb[p + 1], rgb[p + 2]);
                        if let Some(buf) = f.backbuffer_u32_mut() {
                            buf[row_dst + dx] = px;
                        }
                    }
                } else {
                    for dx in 0..draw_w {
                        let p = row_off + x_lut[dx] * 3;
                        f.put_pixel(ox + dx, py, rgb[p], rgb[p + 1], rgb[p + 2]);
                    }
                }
            }
        }

        if st.show_hud {
            // Top bar
            f.fill_rect(0, 0, fb_w, top_h, 20, 24, 38);
            f.fill_rect(0, top_h - 1, fb_w, 1, 122, 162, 247);

            let aud_lbl = if let Some(ref a) = st.audio {
                if a.is_mp3 {
                    format!("MP3 {}Hz {}ch", a.sample_rate, a.channels)
                } else {
                    format!("PCM {}Hz {}ch {}b", a.sample_rate, a.channels, a.bits_per_sample)
                }
            } else {
                String::from("No Audio")
            };
            let codec_lbl = match st.codec {
                VideoCodec::Mjpeg => "MJPEG",
                VideoCodec::Mpeg1 => "MPEG-1",
            };
            let left_hdr = format!(
                "ArnsVideo | {} | {} {}x{} @ {}fps | {}",
                st.filename, codec_lbl, st.width, st.height, st.fps_num, aud_lbl
            );
            f.draw_str_8x8(10, 10, &left_hdr, 125, 207, 255, 1);

            let status = if st.paused { "PAUSED" } else { "PLAYING" };
            let loop_s = if st.looping { "LOOP" } else { "ONCE" };
            let right_hdr = format!("Vol:{}% [{}|{}]", ac97::volume(), status, loop_s);
            let rx = fb_w.saturating_sub(right_hdr.len() * 8 + 10);
            f.draw_str_8x8(rx, 10, &right_hdr, 158, 206, 106, 1);

            // Bottom progress & controls bar
            let by = fb_h - bot_h;
            f.fill_rect(0, by, fb_w, bot_h, 20, 24, 38);
            f.fill_rect(0, by, fb_w, 1, 56, 66, 98);

            let cur_secs = (st.cur_frame as u64) / st.fps_num.max(1);
            let tot_secs = (st.frames.len() as u64) / st.fps_num.max(1);
            let time_s = format!("{} / {}", fmt_mmss(cur_secs), fmt_mmss(tot_secs));
            f.draw_str_8x8(10, by + 7, &time_s, 225, 232, 250, 1);

            let bar_x = 120usize;
            let bar_w = fb_w.saturating_sub(240);
            let bar_y = by + 8;
            f.fill_rect(bar_x, bar_y, bar_w, 8, 34, 40, 62);
            f.draw_rect_outline(bar_x, bar_y, bar_w, 8, 66, 78, 114);
            let fill = ((bar_w.saturating_sub(2) as u64 * (st.cur_frame as u64 + 1))
                / st.frames.len().max(1) as u64) as usize;
            if fill > 0 {
                f.fill_rect(bar_x + 1, bar_y + 1, fill, 6, 122, 162, 247);
            }

            let fr_s = format!("{}/{}", st.cur_frame + 1, st.frames.len());
            let fx = fb_w.saturating_sub(fr_s.len() * 8 + 10);
            f.draw_str_8x8(fx, by + 7, &fr_s, 187, 154, 247, 1);

            let hints = "Space:Play/Pause  <-/->:+/-5s  PgUp/Dn:+/-30s  0-9:Jump%  I:Info  H/F:HUD  L:Loop  Up/Dn:Vol  Esc:Quit";
            f.draw_str_8x8(10, by + 23, hints, 155, 168, 205, 1);
        }

        // Extensive toggleable Video & File Info Card (I)
        if st.show_info {
            let cw = 420usize.min(fb_w.saturating_sub(24));
            let ch = 224usize;
            let cx = 14usize;
            let cy = top_h + 14;
            f.fill_rect(cx, cy, cw, ch, 18, 22, 34);
            f.draw_rect_outline(cx, cy, cw, ch, 122, 162, 247);
            f.fill_rect(cx + 1, cy + 1, cw - 2, 20, 28, 34, 54);
            f.draw_str_8x8(cx + 10, cy + 7, "ArnsVideo Extensive Info (I to hide)", 125, 207, 255, 1);

            let total_secs = ((st.frames.len() as u64) / st.fps_num.max(1)).max(1);
            let file_kib = st.raw.len() / 1024;
            let file_mib = file_kib / 1024;
            let total_kbps = ((st.raw.len() as u64) * 8) / (total_secs * 1000).max(1);
            let (aud_desc, aud_bytes, aud_kbps) = if let Some(ref a) = st.audio {
                let kind = if a.is_mp3 { "MP3" } else { "PCM" };
                let kbps = ((a.total_bytes as u64) * 8) / (total_secs * 1000).max(1);
                (
                    format!("{} {}Hz {}ch {}b", kind, a.sample_rate, a.channels, a.bits_per_sample),
                    a.total_bytes,
                    kbps,
                )
            } else {
                (String::from("None"), 0usize, 0u64)
            };
            let vid_bytes = st.raw.len().saturating_sub(aud_bytes);
            let vid_kbps = ((vid_bytes as u64) * 8) / (total_secs * 1000).max(1);
            let avg_dec_us = if st.frames_rendered > 0 {
                let avg_cyc = st.total_decode_cycles / st.frames_rendered;
                (avg_cyc * 1000) / interrupts::tsc_per_ms()
            } else {
                0
            };
            let codec_s = match st.codec {
                VideoCodec::Mjpeg => "MJPEG (zune-jpeg)",
                VideoCodec::Mpeg1 => "MPEG-1 (plmpeg YUV420)",
            };
            let lines = [
                format!("File      : {}", st.filename),
                format!("Container : {} ({} MiB / {} KiB)", st.container, file_mib, file_kib),
                format!("Video     : {}", codec_s),
                format!("Res / FPS : {}x{} @ {}fps (live: {}fps)", st.width, st.height, st.fps_num, st.live_fps),
                format!("Bitrate   : {} kbps total ({}k vid / {}k aud)", total_kbps, vid_kbps, aud_kbps),
                format!("Audio     : {}", aud_desc),
                format!("Aud Track : {} KiB ({} chunks)", aud_bytes / 1024, st.audio.as_ref().map(|a| a.chunks.len()).unwrap_or(0)),
                format!("Position  : frame {}/{} ({}/{})", st.cur_frame + 1, st.frames.len(), fmt_mmss((st.cur_frame as u64) / st.fps_num.max(1)), fmt_mmss(total_secs)),
                format!("Decode    : {}.{:01} ms/frame avg", avg_dec_us / 1000, (avg_dec_us % 1000) / 100),
                format!("Counters  : {} rendered | {} dropped", st.frames_rendered, st.frames_dropped),
            ];
            let max_c = cw.saturating_sub(20) / 8;
            for (idx, line) in lines.iter().enumerate() {
                let trimmed = if line.len() > max_c { &line[..max_c] } else { line.as_str() };
                f.draw_str_8x8(cx + 10, cy + 28 + idx * 19, trimmed, 214, 222, 248, 1);
            }
        }

        f.present();
    });
}
