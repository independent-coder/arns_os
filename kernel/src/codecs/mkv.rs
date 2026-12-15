//! Pure-Rust `#![no_std]` Matroska / EBML (`.mkv` / `.webm`) demuxer.
//!
//! Parses EBML headers, `Info`, `Tracks` (`V_MPEGH/ISO/HEVC` with `hvcC`,
//! `V_MPEG4/ISO/AVC` with `avcC`, `V_MJPEG`, `A_AAC`, `A_MPEG/L3`, `A_PCM/INT/LIT`),
//! and `Cluster` (`SimpleBlock` / `BlockGroup` with full Xiph, Fixed, and EBML lacing).

use alloc::string::String;
use alloc::vec::Vec;

use crate::codecs::mp4::{AudioTrack, ParsedVideo, VideoCodec, parse_avcc, parse_hvcc};

/// Returns `true` if `data` starts with the 4-byte EBML magic (`0x1A 0x45 0xDF 0xA3`).
#[inline]
pub fn is_mkv(data: &[u8]) -> bool {
    data.len() >= 4 && data[0] == 0x1A && data[1] == 0x45 && data[2] == 0xDF && data[3] == 0xA3
}

/// Read an EBML Element ID (preserves the leading length-marker bit, per EBML spec).
#[inline]
fn read_ebml_id(b: &[u8], pos: usize) -> Option<(u32, usize)> {
    if pos >= b.len() {
        return None;
    }
    let first = b[pos];
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || pos + len > b.len() {
        return None;
    }
    let mut val = 0u32;
    for i in 0..len {
        val = (val << 8) | (b[pos + i] as u32);
    }
    Some((val, len))
}

/// Read an EBML VINT unsigned data size (strips the leading length-marker bit).
/// Returns `(size_opt, bytes_consumed)` where `size_opt == None` means "unknown size" (all 1s).
#[inline]
fn read_vint_size(b: &[u8], pos: usize) -> Option<(Option<usize>, usize)> {
    if pos >= b.len() {
        return None;
    }
    let first = b[pos];
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > b.len() {
        return None;
    }
    let mask = if len == 8 { 0u8 } else { (1u8 << (8 - len)) - 1 };
    let mut val = (first & mask) as u64;
    let all_ones = (1u64 << (7 * len)) - 1;
    for i in 1..len {
        val = (val << 8) | (b[pos + i] as u64);
    }
    if val == all_ones {
        Some((None, len))
    } else {
        Some((Some(val as usize), len))
    }
}

/// Read an EBML signed VINT (used for EBML lacing deltas).
#[inline]
fn read_vint_signed(b: &[u8], pos: usize) -> Option<(i64, usize)> {
    let (u_opt, len) = read_vint_size(b, pos)?;
    let u = u_opt? as i64;
    let bias = (1i64 << (7 * len - 1)) - 1;
    Some((u - bias, len))
}

#[inline]
fn read_uint_be(b: &[u8]) -> u64 {
    let mut v = 0u64;
    for &x in b.iter().take(8) {
        v = (v << 8) | (x as u64);
    }
    v
}

#[inline]
fn read_float_be(b: &[u8]) -> f64 {
    if b.len() == 4 {
        f32::from_be_bytes([b[0], b[1], b[2], b[3]]) as f64
    } else if b.len() == 8 {
        f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    } else {
        0.0
    }
}

#[derive(Default)]
struct MkvTrackInfo {
    number: u64,
    track_type: u8, // 1=video, 2=audio
    codec_id: String,
    codec_private: Vec<u8>,
    default_duration_ns: u64,
    width: usize,
    height: usize,
    sample_rate: u32,
    channels: u16,
    bit_depth: u16,
}

fn parse_track_entry(data: &[u8], start: usize, end: usize) -> MkvTrackInfo {
    let mut t = MkvTrackInfo {
        channels: 2,
        sample_rate: 48000,
        bit_depth: 16,
        ..Default::default()
    };
    let mut pos = start;
    while pos < end {
        let Some((id, id_len)) = read_ebml_id(data, pos) else { break };
        pos += id_len;
        let Some((sz_opt, sz_len)) = read_vint_size(data, pos) else { break };
        pos += sz_len;
        let sz = sz_opt.unwrap_or(end.saturating_sub(pos));
        let elem_end = pos.saturating_add(sz).min(end);
        let payload = &data[pos..elem_end];

        match id {
            0xD7 => t.number = read_uint_be(payload),
            0x83 => t.track_type = read_uint_be(payload) as u8,
            0x23E383 => t.default_duration_ns = read_uint_be(payload),
            0x86 => {
                if let Ok(s) = core::str::from_utf8(payload) {
                    t.codec_id = String::from(s.trim_end_matches('\0'));
                }
            }
            0x63A2 => t.codec_private = payload.to_vec(),
            // Video settings master
            0xE0 => {
                let mut vp = pos;
                while vp < elem_end {
                    let Some((vid, vl)) = read_ebml_id(data, vp) else { break };
                    vp += vl;
                    let Some((vsz_opt, vsl)) = read_vint_size(data, vp) else { break };
                    vp += vsl;
                    let vsz = vsz_opt.unwrap_or(elem_end.saturating_sub(vp));
                    let vend = vp.saturating_add(vsz).min(elem_end);
                    match vid {
                        0xB0 => t.width = read_uint_be(&data[vp..vend]) as usize,
                        0xBA => t.height = read_uint_be(&data[vp..vend]) as usize,
                        _ => {}
                    }
                    vp = vend;
                }
            }
            // Audio settings master
            0xE1 => {
                let mut ap = pos;
                while ap < elem_end {
                    let Some((aid, al)) = read_ebml_id(data, ap) else { break };
                    ap += al;
                    let Some((asz_opt, asl)) = read_vint_size(data, ap) else { break };
                    ap += asl;
                    let asz = asz_opt.unwrap_or(elem_end.saturating_sub(ap));
                    let aend = ap.saturating_add(asz).min(elem_end);
                    match aid {
                        0xB5 => {
                            let sr = read_float_be(&data[ap..aend]);
                            if sr >= 8000.0 && sr <= 192000.0 {
                                t.sample_rate = sr as u32;
                            }
                        }
                        0x9F => t.channels = (read_uint_be(&data[ap..aend]) as u16).max(1),
                        0x6264 => t.bit_depth = (read_uint_be(&data[ap..aend]) as u16).clamp(8, 32),
                        _ => {}
                    }
                    ap = aend;
                }
            }
            _ => {}
        }
        pos = elem_end;
    }
    t
}

/// Extract individual frame `(offset, len)` slices from a Matroska `SimpleBlock` or `Block`
/// (handles unlaced, Xiph, Fixed-size, and EBML lacing).
fn extract_block_frames(
    data: &[u8],
    block_start: usize,
    block_end: usize,
    out: &mut Vec<(usize, usize)>,
) -> Option<(u64, bool)> {
    let (trk_opt, tlen) = read_vint_size(data, block_start)?;
    let track_num = trk_opt? as u64;
    let hdr_end = block_start + tlen + 3; // +2 bytes rel timecode +1 byte flags
    if hdr_end > block_end {
        return None;
    }
    let flags = data[block_start + tlen + 2];
    let keyframe = (flags & 0x80) != 0;
    let lacing = (flags >> 1) & 0x03;

    if lacing == 0 {
        let len = block_end - hdr_end;
        if len > 0 {
            out.push((hdr_end, len));
        }
        return Some((track_num, keyframe));
    }

    if hdr_end >= block_end {
        return Some((track_num, keyframe));
    }
    let num_frames = (data[hdr_end] as usize) + 1;
    let mut p = hdr_end + 1;

    match lacing {
        // Xiph lacing
        1 => {
            let mut sizes = Vec::with_capacity(num_frames);
            for _ in 0..num_frames.saturating_sub(1) {
                let mut sz = 0usize;
                while p < block_end {
                    let byte = data[p] as usize;
                    p += 1;
                    sz += byte;
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(sz);
            }
            for sz in sizes {
                let take = sz.min(block_end.saturating_sub(p));
                if take > 0 {
                    out.push((p, take));
                }
                p += take;
            }
            if p < block_end {
                out.push((p, block_end - p));
            }
        }
        // Fixed-size lacing
        2 => {
            let rem = block_end.saturating_sub(p);
            let fsz = rem / num_frames.max(1);
            if fsz > 0 {
                for _ in 0..num_frames {
                    if p + fsz <= block_end {
                        out.push((p, fsz));
                        p += fsz;
                    }
                }
            }
        }
        // EBML lacing
        3 => {
            let mut sizes = Vec::with_capacity(num_frames);
            if let Some((Some(first_sz), l)) = read_vint_size(data, p) {
                p += l;
                sizes.push(first_sz);
                let mut cur = first_sz as i64;
                for _ in 1..num_frames.saturating_sub(1) {
                    if let Some((delta, dl)) = read_vint_signed(data, p) {
                        p += dl;
                        cur = (cur + delta).max(0);
                        sizes.push(cur as usize);
                    } else {
                        break;
                    }
                }
            }
            for sz in sizes {
                let take = sz.min(block_end.saturating_sub(p));
                if take > 0 {
                    out.push((p, take));
                }
                p += take;
            }
            if p < block_end {
                out.push((p, block_end - p));
            }
        }
        _ => {}
    }

    Some((track_num, keyframe))
}

/// Parse an in-memory Matroska / WebM (`.mkv`) container into `ParsedVideo`.
pub fn parse_mkv(data: &[u8]) -> Result<ParsedVideo, &'static str> {
    if !is_mkv(data) {
        return Err("Not a Matroska/EBML container");
    }

    let mut pos = 0usize;
    let total = data.len();

    // 1. Skip EBML header element
    let (ebml_id, id_len) = read_ebml_id(data, pos).ok_or("Invalid EBML header")?;
    if ebml_id != 0x1A45DFA3 {
        return Err("Missing EBML header");
    }
    pos += id_len;
    let (ebml_sz, sz_len) = read_vint_size(data, pos).ok_or("Invalid EBML size")?;
    pos += sz_len + ebml_sz.unwrap_or(0);

    // 2. Locate Segment (0x18538067)
    let mut seg_end = total;
    while pos < total {
        let Some((id, il)) = read_ebml_id(data, pos) else { break };
        pos += il;
        let Some((sz_opt, sl)) = read_vint_size(data, pos) else { break };
        pos += sl;
        if id == 0x18538067 {
            if let Some(s) = sz_opt {
                seg_end = pos.saturating_add(s).min(total);
            }
            break;
        }
        pos = pos.saturating_add(sz_opt.unwrap_or(0)).min(total);
    }

    let mut tracks: Vec<MkvTrackInfo> = Vec::new();
    let mut video_trk_num: Option<u64> = None;
    let mut audio_trk_num: Option<u64> = None;
    let mut video_frames: Vec<(usize, usize)> = Vec::new();
    let mut keyframes: Vec<usize> = Vec::new();
    let mut audio_chunks: Vec<(usize, usize)> = Vec::new();
    let mut audio_total_bytes: usize = 0;

    let mut blk_scratch: Vec<(usize, usize)> = Vec::with_capacity(8);

    // 3. Walk Segment top-level elements (Tracks + Clusters)
    while pos < seg_end {
        let Some((id, il)) = read_ebml_id(data, pos) else { break };
        pos += il;
        let Some((sz_opt, sl)) = read_vint_size(data, pos) else { break };
        pos += sl;
        let elem_end = match sz_opt {
            Some(s) => pos.saturating_add(s).min(seg_end),
            None => seg_end,
        };

        match id {
            // Tracks (0x1654AE6B)
            0x1654AE6B => {
                let mut tp = pos;
                while tp < elem_end {
                    let Some((tid, tl)) = read_ebml_id(data, tp) else { break };
                    tp += tl;
                    let Some((tsz_opt, tsl)) = read_vint_size(data, tp) else { break };
                    tp += tsl;
                    let tend = tp.saturating_add(tsz_opt.unwrap_or(elem_end.saturating_sub(tp))).min(elem_end);
                    if tid == 0xAE {
                        let trk = parse_track_entry(data, tp, tend);
                        if trk.track_type == 1 && video_trk_num.is_none() {
                            if trk.codec_id == "V_MPEGH/ISO/HEVC"
                                || trk.codec_id == "V_MPEG4/ISO/AVC"
                                || trk.codec_id == "V_MJPEG"
                            {
                                video_trk_num = Some(trk.number);
                            }
                        } else if trk.track_type == 2 && audio_trk_num.is_none() {
                            if trk.codec_id.starts_with("A_AAC")
                                || trk.codec_id == "A_MPEG/L3"
                                || trk.codec_id == "A_PCM/INT/LIT"
                            {
                                audio_trk_num = Some(trk.number);
                            }
                        }
                        tracks.push(trk);
                    }
                    tp = tend;
                }
            }
            // Cluster (0x1F43B675)
            0x1F43B675 => {
                let mut cp = pos;
                while cp < elem_end {
                    let Some((cid, cl)) = read_ebml_id(data, cp) else { break };
                    // Stop if an unknown-size Cluster runs into the next top-level element
                    if sz_opt.is_none() && (cid == 0x1F43B675 || cid == 0x1C53BB6B || cid == 0x1254C367) {
                        pos = cp;
                        break;
                    }
                    cp += cl;
                    let Some((csz_opt, csl)) = read_vint_size(data, cp) else { break };
                    cp += csl;
                    let csz = csz_opt.unwrap_or(elem_end.saturating_sub(cp));
                    let cend = cp.saturating_add(csz).min(elem_end);

                    let handle_block = |b_start: usize,
                                        b_end: usize,
                                        blk_scratch: &mut Vec<(usize, usize)>,
                                        video_frames: &mut Vec<(usize, usize)>,
                                        keyframes: &mut Vec<usize>,
                                        audio_chunks: &mut Vec<(usize, usize)>,
                                        audio_total_bytes: &mut usize| {
                        blk_scratch.clear();
                        if let Some((tnum, kf)) = extract_block_frames(data, b_start, b_end, blk_scratch) {
                            if Some(tnum) == video_trk_num {
                                for &(fo, fl) in blk_scratch.iter() {
                                    if kf {
                                        keyframes.push(video_frames.len());
                                    }
                                    video_frames.push((fo, fl));
                                }
                            } else if Some(tnum) == audio_trk_num {
                                for &(ao, al) in blk_scratch.iter() {
                                    audio_chunks.push((ao, al));
                                    *audio_total_bytes += al;
                                }
                            }
                        }
                    };

                    if cid == 0xA3 {
                        // SimpleBlock
                        handle_block(
                            cp,
                            cend,
                            &mut blk_scratch,
                            &mut video_frames,
                            &mut keyframes,
                            &mut audio_chunks,
                            &mut audio_total_bytes,
                        );
                    } else if cid == 0xA0 {
                        // BlockGroup -> find Block (0xA1)
                        let mut bp = cp;
                        while bp < cend {
                            let Some((bid, bl)) = read_ebml_id(data, bp) else { break };
                            bp += bl;
                            let Some((bsz_opt, bsl)) = read_vint_size(data, bp) else { break };
                            bp += bsl;
                            let bend = bp.saturating_add(bsz_opt.unwrap_or(cend.saturating_sub(bp))).min(cend);
                            if bid == 0xA1 {
                                handle_block(
                                    bp,
                                    bend,
                                    &mut blk_scratch,
                                    &mut video_frames,
                                    &mut keyframes,
                                    &mut audio_chunks,
                                    &mut audio_total_bytes,
                                );
                            }
                            bp = bend;
                        }
                    }
                    cp = cend;
                }
                if sz_opt.is_none() && pos < elem_end {
                    continue;
                }
            }
            _ => {}
        }
        pos = elem_end;
    }

    let vtrk = video_trk_num
        .and_then(|n| tracks.iter().find(|t| t.number == n))
        .ok_or("MKV: no supported video track (HEVC/H.264/MJPEG)")?;

    if video_frames.is_empty() {
        return Err("MKV: no video frames found in clusters");
    }

    let (codec, extradata, nal_len_size) = match vtrk.codec_id.as_str() {
        "V_MPEGH/ISO/HEVC" => {
            let (ed, nls) = parse_hvcc(&vtrk.codec_private);
            (VideoCodec::H265, ed, nls)
        }
        "V_MPEG4/ISO/AVC" => {
            let (ed, nls) = parse_avcc(&vtrk.codec_private);
            (VideoCodec::H264, ed, nls)
        }
        _ => (VideoCodec::Mjpeg, Vec::new(), 4),
    };

    // Derive exact FPS from DefaultDuration (nanoseconds per frame)
    let (fps_num, fps_den) = if vtrk.default_duration_ns >= 4_000_000 && vtrk.default_duration_ns <= 200_000_000 {
        let num = (1_000_000_000_000u64 / vtrk.default_duration_ns).max(1000);
        (num, 1000u64)
    } else {
        (24000, 1001)
    };

    let audio = audio_trk_num
        .and_then(|n| tracks.iter().find(|t| t.number == n))
        .and_then(|atrk| {
            if audio_chunks.is_empty() {
                return None;
            }
            let is_aac = atrk.codec_id.starts_with("A_AAC");
            let is_mp3 = atrk.codec_id == "A_MPEG/L3";
            Some(AudioTrack {
                chunks: audio_chunks,
                total_bytes: audio_total_bytes,
                channels: atrk.channels,
                sample_rate: atrk.sample_rate,
                bits_per_sample: atrk.bit_depth,
                is_mp3,
                is_aac,
                aac_config: if is_aac { atrk.codec_private.clone() } else { Vec::new() },
            })
        });

    Ok(ParsedVideo {
        container: "MKV (Matroska)",
        codec,
        frames: video_frames,
        h264_extradata: extradata,
        h264_nal_len_size: nal_len_size,
        h264_keyframes: keyframes,
        width: vtrk.width.max(16),
        height: vtrk.height.max(16),
        fps_num,
        fps_den,
        audio,
    })
}

/// Download an HTTP/HTTPS Matroska (`.mkv`) stream via Range requests (up to 128 MiB buffer)
/// and demux all complete Clusters for immediate playback.
pub fn try_open_http_mkv(url: &str) -> Result<(Vec<u8>, ParsedVideo, usize), &'static str> {
    let (head, total_opt) = crate::http::fetch_range_with_total(url, 0, 65536)
        .map_err(|_| "HTTP Range probe failed")?;
    if !is_mkv(&head) {
        return Err("Remote stream is not MKV/Matroska");
    }
    let total_len = total_opt.unwrap_or(head.len());
    let (_, free_ram, _) = crate::allocator::stats();
    let max_buf = (free_ram / 4).min(128 * 1024 * 1024).max(8 * 1024 * 1024);
    let target_len = total_len.min(max_buf);

    let mut raw = Vec::with_capacity(target_len);
    raw.extend_from_slice(&head);

    const CHUNK: usize = 2 * 1024 * 1024;
    while raw.len() < target_len {
        let want = (target_len - raw.len()).min(CHUNK);
        match crate::http::fetch_range_with_total(url, raw.len(), want) {
            Ok((seg, _)) if !seg.is_empty() => raw.extend_from_slice(&seg),
            _ => break,
        }
    }

    let parsed = parse_mkv(&raw)?;
    Ok((raw, parsed, total_len))
}
