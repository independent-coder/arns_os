//! **ArnsHLS** — Pure-Rust `#![no_std]` HLS (`.m3u8`) Playlist Parser & MPEG-TS (`.ts`) Demuxer
//!
//! Supports:
//! - HLS Master Playlists (`#EXT-X-STREAM-INF` bandwidth/resolution selection)
//! - HLS Media Playlists (`#EXTINF`, `#EXT-X-MEDIA-SEQUENCE`, `#EXT-X-ENDLIST`, relative/absolute URLs)
//! - 188-byte MPEG-TS packet demuxer (PAT -> PMT -> H.264 PID `0x1B` PES reassembly into Annex-B frames)

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::mp4::{ParsedVideo, VideoCodec};

// ============================================================================
// URL Resolution & M3U8 Playlist Parsing
// ============================================================================

pub fn resolve_hls_url(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    if rel.starts_with("//") {
        let proto = if base.starts_with("http://") { "http:" } else { "https:" };
        return format!("{}{}", proto, rel);
    }
    let clean_base = base.split('?').next().unwrap_or(base);
    if rel.starts_with('/') {
        if let Some(scheme_end) = clean_base.find("://") {
            let after = &clean_base[scheme_end + 3..];
            let host_end = after.find('/').map(|p| scheme_end + 3 + p).unwrap_or(clean_base.len());
            return format!("{}{}", &clean_base[..host_end], rel);
        }
        return rel.to_string();
    }
    if let Some(slash) = clean_base.rfind('/') {
        format!("{}{}", &clean_base[..=slash], rel)
    } else {
        rel.to_string()
    }
}

pub enum M3u8Kind {
    /// Master playlist with `(bandwidth, width, url)` variants.
    Master(Vec<(u32, usize, String)>),
    /// Media playlist with `(segment_urls, target_duration_sec, is_vod)`.
    Media {
        segments: Vec<String>,
        target_dur: u32,
        is_vod: bool,
    },
}

pub fn parse_m3u8(base_url: &str, text: &str) -> Result<M3u8Kind, &'static str> {
    if !text.contains("#EXTM3U") {
        return Err("Not a valid #EXTM3U HLS playlist");
    }

    let mut variants: Vec<(u32, usize, String)> = Vec::new();
    let mut segments: Vec<String> = Vec::new();
    let mut target_dur: u32 = 4;
    let mut is_vod = false;

    let mut pending_variant: Option<(u32, usize)> = None;
    let mut pending_seg = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let mut bw: u32 = 1_000_000;
            let mut width: usize = 0;
            for part in rest.split(',') {
                let p = part.trim();
                if let Some(v) = p.strip_prefix("BANDWIDTH=") {
                    bw = v.trim().parse::<u32>().unwrap_or(bw);
                } else if let Some(v) = p.strip_prefix("RESOLUTION=") {
                    if let Some((w_s, _)) = v.split_once('x') {
                        width = w_s.trim().parse::<usize>().unwrap_or(0);
                    }
                }
            }
            pending_variant = Some((bw, width));
        } else if let Some(rest) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target_dur = rest.trim().parse::<u32>().unwrap_or(4).max(1);
        } else if line.starts_with("#EXTINF:") {
            pending_seg = true;
        } else if line.starts_with("#EXT-X-ENDLIST") {
            is_vod = true;
        } else if line.starts_with('#') {
            continue;
        } else if let Some((bw, w)) = pending_variant.take() {
            variants.push((bw, w, resolve_hls_url(base_url, line)));
        } else if pending_seg {
            pending_seg = false;
            segments.push(resolve_hls_url(base_url, line));
        }
    }

    if !variants.is_empty() {
        return Ok(M3u8Kind::Master(variants));
    }
    if !segments.is_empty() {
        return Ok(M3u8Kind::Media {
            segments,
            target_dur,
            is_vod,
        });
    }
    Err("HLS playlist has no variants or segments")
}

/// Pick the best variant for smooth real-time software H.264 decoding (prefers 480p–720p).
pub fn pick_best_variant(variants: &[(u32, usize, String)]) -> Option<String> {
    if variants.is_empty() {
        return None;
    }
    // Prefer width closest to 854px (480p) or lowest bandwidth <= 2 Mbps
    let mut best = &variants[0];
    let mut best_score = i64::MAX;
    for v in variants {
        let score = if v.1 > 0 {
            (v.1 as i64 - 854).abs() * 1000 + if v.1 > 1280 { 500_000 } else { 0 }
        } else {
            (v.0 as i64 - 1_200_000).abs()
        };
        if score < best_score {
            best_score = score;
            best = v;
        }
    }
    Some(best.2.clone())
}

// ============================================================================
// 188-Byte MPEG-TS Demuxer (PAT -> PMT -> H.264 Video Annex-B Frames)
// ============================================================================

fn annexb_has_idr(au: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 < au.len() {
        if au[i] == 0 && au[i + 1] == 0 {
            let (sc_len, ok) = if au[i + 2] == 1 {
                (3, true)
            } else if au[i + 2] == 0 && au[i + 3] == 1 {
                (4, true)
            } else {
                (0, false)
            };
            if ok && i + sc_len < au.len() {
                let nal_type = au[i + sc_len] & 0x1F;
                if nal_type == 5 || nal_type == 7 {
                    return true;
                }
                i += sc_len;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// Demux a single MPEG-TS (`.ts`) segment, appending raw Annex-B H.264 frames into `out_raw`,
/// frame `(offset, len)` tuples into `out_frames`, and keyframe indices into `out_keyframes`.
/// Returns number of video frames extracted.
pub fn demux_mpeg_ts_append(
    ts: &[u8],
    out_raw: &mut Vec<u8>,
    out_frames: &mut Vec<(usize, usize)>,
    out_keyframes: &mut Vec<usize>,
) -> usize {
    // Find first 0x47 sync byte (verified 188 bytes later if possible)
    let mut start = 0usize;
    while start + 188 <= ts.len() {
        if ts[start] == 0x47 && (start + 376 > ts.len() || ts[start + 188] == 0x47) {
            break;
        }
        start += 1;
    }

    let mut pmt_pid: Option<u16> = None;
    let mut video_pid: Option<u16> = None;
    let mut cur_pes: Vec<u8> = Vec::new();
    let mut in_pes = false;
    let mut added = 0usize;

    let flush_pes = |pes: &mut Vec<u8>,
                     raw: &mut Vec<u8>,
                     frames: &mut Vec<(usize, usize)>,
                     kfs: &mut Vec<usize>,
                     cnt: &mut usize| {
        if pes.len() < 9 {
            pes.clear();
            return;
        }
        // PES start code: 0x00 0x00 0x01 <stream_id>
        if pes[0] == 0x00 && pes[1] == 0x00 && pes[2] == 0x01 {
            let hdr_data_len = pes[8] as usize;
            let pay_off = 9 + hdr_data_len;
            if pay_off < pes.len() {
                let payload = &pes[pay_off..];
                if payload.len() >= 5 {
                    let frame_idx = frames.len();
                    let off = raw.len();
                    raw.extend_from_slice(payload);
                    frames.push((off, payload.len()));
                    if annexb_has_idr(payload) {
                        kfs.push(frame_idx);
                    }
                    *cnt += 1;
                }
            }
        }
        pes.clear();
    };

    let mut pos = start;
    while pos + 188 <= ts.len() {
        let pkt = &ts[pos..pos + 188];
        pos += 188;
        if pkt[0] != 0x47 {
            continue;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
        if (afc & 0x01) == 0 {
            continue; // no payload
        }
        let mut off = 4usize;
        if (afc & 0x02) != 0 {
            let af_len = pkt[4] as usize;
            off = 5 + af_len;
            if off >= 188 {
                continue;
            }
        }
        let payload = &pkt[off..];

        // PAT (PID 0) -> find PMT PID
        if pid == 0 && pusi && payload.len() >= 13 {
            let ptr = payload[0] as usize;
            let sec = &payload[1 + ptr..];
            if sec.len() >= 12 && sec[0] == 0x00 {
                let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize).min(sec.len().saturating_sub(3));
                let mut p = 8usize;
                let end = (3 + sec_len).saturating_sub(4).min(sec.len());
                while p + 4 <= end {
                    let prog_num = u16::from_be_bytes([sec[p], sec[p + 1]]);
                    let pid_val = (((sec[p + 2] & 0x1F) as u16) << 8) | (sec[p + 3] as u16);
                    if prog_num != 0 {
                        pmt_pid = Some(pid_val);
                        break;
                    }
                    p += 4;
                }
            }
            continue;
        }

        // PMT -> find H.264 video PID (stream_type 0x1B)
        if Some(pid) == pmt_pid && pusi && payload.len() >= 16 {
            let ptr = payload[0] as usize;
            if 1 + ptr < payload.len() {
                let sec = &payload[1 + ptr..];
                if sec.len() >= 12 && sec[0] == 0x02 {
                    let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | sec[2] as usize).min(sec.len().saturating_sub(3));
                    let prog_info_len = (((sec[10] & 0x0F) as usize) << 8) | (sec[11] as usize);
                    let mut p = 12 + prog_info_len;
                    let end = (3 + sec_len).saturating_sub(4).min(sec.len());
                    while p + 5 <= end {
                        let stype = sec[p];
                        let ep_pid = (((sec[p + 1] & 0x1F) as u16) << 8) | (sec[p + 2] as u16);
                        let es_info_len = (((sec[p + 3] & 0x0F) as usize) << 8) | (sec[p + 4] as usize);
                        if stype == 0x1B {
                            video_pid = Some(ep_pid);
                            break;
                        }
                        p += 5 + es_info_len;
                    }
                }
            }
            continue;
        }

        // Video PID PES reassembly (fallback: if PMT wasn't seen yet, detect PES stream_id 0xE0)
        if video_pid.is_none() && pusi && payload.len() >= 4 && payload[0] == 0 && payload[1] == 0 && payload[2] == 1 && (payload[3] & 0xF0) == 0xE0 {
            video_pid = Some(pid);
        }

        if Some(pid) == video_pid {
            if pusi {
                if in_pes {
                    flush_pes(&mut cur_pes, out_raw, out_frames, out_keyframes, &mut added);
                }
                in_pes = true;
            }
            if in_pes {
                cur_pes.extend_from_slice(payload);
            }
        }
    }

    if in_pes {
        flush_pes(&mut cur_pes, out_raw, out_frames, out_keyframes, &mut added);
    }

    added
}

/// Build an initial `ParsedVideo` from demuxed HLS/MPEG-TS Annex-B frames.
pub fn build_hls_parsed_video(
    frames: Vec<(usize, usize)>,
    keyframes: Vec<usize>,
) -> ParsedVideo {
    ParsedVideo {
        container: "HLS/TS",
        codec: VideoCodec::H264,
        frames,
        h264_extradata: Vec::new(), // Annex-B stream already carries inline SPS/PPS!
        h264_nal_len_size: 0,       // 0 = Annex-B
        h264_keyframes: keyframes,
        width: 1280,
        height: 720,
        fps_num: 30,
        fps_den: 1,
        audio: None,
    }
}
