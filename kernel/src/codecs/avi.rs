use alloc::vec;
use alloc::vec::Vec;

use crate::codecs::mp4::{
    AudioTrack, ParsedVideo, VideoCodec, parse_mp4, rd_u16_le, rd_u32_le, split_annex_b_aus,
};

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

pub fn parse_video(data: &[u8]) -> Result<ParsedVideo, &'static str> {
    // 0. MP4 / MOV / M4V (ISO-BMFF): ftyp box at offset 4
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        return parse_mp4(data);
    }
    // 0b. MKV / WebM (Matroska EBML): 0x1A45DFA3 magic
    if crate::codecs::mkv::is_mkv(data) {
        return crate::codecs::mkv::parse_mkv(data);
    }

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

        // Detect MJPEG (FF D8) vs H.264 Annex-B (00 00 00 01 / 00 00 01 + SPS/IDR/SEI/AUD) vs MPEG-1 (00 00 01 B3/B8/00)
        let (f0_off, f0_len) = frames[0];
        let s0 = &data[f0_off..f0_off + f0_len.min(16)];
        let is_h264_nal = (s0.len() >= 5 && s0[0] == 0 && s0[1] == 0 && s0[2] == 0 && s0[3] == 1 && matches!(s0[4] & 0x1F, 1 | 5 | 6 | 7 | 8 | 9))
            || (s0.len() >= 4 && s0[0] == 0 && s0[1] == 0 && s0[2] == 1 && matches!(s0[3] & 0x1F, 5 | 6 | 7 | 8 | 9) && s0[3] != 0xB3 && s0[3] != 0xB8 && s0[3] != 0x00);
        let codec = if f0_len >= 2 && data[f0_off] == 0xFF && data[f0_off + 1] == 0xD8 {
            VideoCodec::Mjpeg
        } else if is_h264_nal {
            VideoCodec::H264
        } else if f0_len >= 4 && data[f0_off] == 0x00 && data[f0_off + 1] == 0x00 && data[f0_off + 2] == 0x01 {
            VideoCodec::Mpeg1
        } else {
            return Err("Unsupported AVI video codec (use -c:v libx264, mpeg1video, or mjpeg)");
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
                is_aac: false,
                aac_config: Vec::new(),
            })
        } else {
            None
        };

        return Ok(ParsedVideo {
            container: "RIFF AVI",
            codec,
            frames,
            h264_extradata: Vec::new(),
            h264_nal_len_size: 0,
            h264_keyframes: Vec::new(),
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
                h264_extradata: Vec::new(),
                h264_nal_len_size: 0,
                h264_keyframes: Vec::new(),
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
            h264_extradata: Vec::new(),
            h264_nal_len_size: 0,
            h264_keyframes: Vec::new(),
            width: 0,
            height: 0,
            fps_num: 24,
            fps_den: 1,
            audio: None,
        });
    }

/// Split a raw Annex-B H.265/HEVC stream into access units `(offset, len)` and collect IRAP keyframe indices.
fn split_hevc_annex_b_aus(data: &[u8]) -> (Vec<(usize, usize)>, Vec<usize>) {
    let mut nal_starts: Vec<(usize, u8)> = Vec::new();
    let mut i = 0usize;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 && i + 3 < data.len() {
                nal_starts.push((i, (data[i + 3] >> 1) & 0x3F));
                i += 3;
                continue;
            } else if data[i + 2] == 0 && data[i + 3] == 1 && i + 4 < data.len() {
                nal_starts.push((i, (data[i + 4] >> 1) & 0x3F));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut aus = Vec::new();
    let mut keys = Vec::new();
    let mut au_start: Option<usize> = None;
    let mut has_vcl = false;
    let mut is_irap = false;
    for &(off, ntype) in &nal_starts {
        let is_vcl = ntype <= 31;
        let is_key = matches!(ntype, 16..=21); // BLA/IDR/CRA
        if has_vcl && (matches!(ntype, 32 | 33 | 34 | 35) || is_vcl) {
            if let Some(st) = au_start {
                if is_irap {
                    keys.push(aus.len());
                }
                aus.push((st, off - st));
            }
            au_start = Some(off);
            has_vcl = is_vcl;
            is_irap = is_key;
        } else {
            if au_start.is_none() {
                au_start = Some(off);
            }
            if is_vcl {
                has_vcl = true;
            }
            if is_key {
                is_irap = true;
            }
        }
    }
    if has_vcl {
        if let Some(st) = au_start {
            if is_irap {
                keys.push(aus.len());
            }
            aus.push((st, data.len() - st));
        }
    }
    (aus, keys)
}

    // Raw Annex-B H.265/HEVC elementary stream (.h265 / .hevc / .265): VPS (32) or SPS (33) or AUD (35)
    if data.len() >= 12
        && data[..data.len().min(64)]
            .windows(5)
            .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 0 && w[3] == 1 && matches!((w[4] >> 1) & 0x3F, 32 | 33 | 35))
    {
        let (aus, keys) = split_hevc_annex_b_aus(data);
        if !aus.is_empty() {
            return Ok(ParsedVideo {
                container: "Raw H.265",
                codec: VideoCodec::H265,
                frames: aus,
                h264_extradata: Vec::new(),
                h264_nal_len_size: 0,
                h264_keyframes: keys,
                width: 0,
                height: 0,
                fps_num: 24,
                fps_den: 1,
                audio: None,
            });
        }
    }

    // Raw Annex-B H.264 elementary stream (.h264 / .264): look for SPS (NAL type 7) or AUD (9)
    if data.len() >= 12
        && data[..data.len().min(64)]
            .windows(5)
            .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 0 && w[3] == 1 && matches!(w[4] & 0x1F, 7 | 9))
    {
        let (aus, keys) = split_annex_b_aus(data);
        if !aus.is_empty() {
            return Ok(ParsedVideo {
                container: "Raw H.264",
                codec: VideoCodec::H264,
                frames: aus,
                h264_extradata: Vec::new(),
                h264_nal_len_size: 0,
                h264_keyframes: keys,
                width: 0,
                height: 0,
                fps_num: 24,
                fps_den: 1,
                audio: None,
            });
        }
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
        h264_extradata: Vec::new(),
        h264_nal_len_size: 0,
        h264_keyframes: Vec::new(),
        width: 0,
        height: 0,
        fps_num: 24,
        fps_den: 1,
        audio: None,
    })
}

pub fn decode_jpeg_frame(slice: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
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
