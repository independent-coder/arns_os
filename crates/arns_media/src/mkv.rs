//! Pure-Rust `#![no_std]` Matroska / EBML (`.mkv` / `.webm`) demuxer.
//!
//! Parses EBML headers, `Info`, `Tracks` (`V_MPEGH/ISO/HEVC` with `hvcC`,
//! `V_MPEG4/ISO/AVC` with `avcC`, `V_MJPEG`, `A_AAC`, `A_MPEG/L3`, `A_PCM/INT/LIT`),
//! and `Cluster` (`SimpleBlock` / `BlockGroup` with full Xiph, Fixed, and EBML lacing).

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use crate::mp4::{AudioTrack, ParsedVideo, StreamBackend, VideoCodec, parse_avcc, parse_hvcc};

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
    let (head, total_opt) = crate::host::http_fetch_range_with_total(url, 0, 65536)
        .map_err(|_| "HTTP Range probe failed")?;
    if !is_mkv(&head) {
        return Err("Remote stream is not MKV/Matroska");
    }
    let total_len = total_opt.unwrap_or(head.len());
    let free_ram = crate::host::free_ram_bytes();
    let max_buf = (free_ram / 4).min(128 * 1024 * 1024).max(8 * 1024 * 1024);
    let target_len = total_len.min(max_buf);

    let mut raw = Vec::with_capacity(target_len);
    raw.extend_from_slice(&head);

    const CHUNK: usize = 2 * 1024 * 1024;
    while raw.len() < target_len {
        let want = (target_len - raw.len()).min(CHUNK);
        match crate::host::http_fetch_range_with_total(url, raw.len(), want) {
            Ok((seg, _)) if !seg.is_empty() => raw.extend_from_slice(&seg),
            _ => break,
        }
    }

    let parsed = parse_mkv(&raw)?;
    Ok((raw, parsed, total_len))
}

// ============================= ZERO-RAM STREAMING MKV DEMUXER =============================
// Streams multi-tens-of-GB Matroska files (e.g. 60+ GB 4K Blu-ray HEVC Remuxes)
// directly from HTTP Range, NTFS, or ArnsFS using a 4 MiB sliding window.

const MKV_WIN_SIZE: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MkvAudioCodec {
    None,
    Ac3,
    Eac3,
    Aac,
    Mp3,
    Pcm,
}

impl MkvAudioCodec {
    pub fn name(self) -> &'static str {
        match self {
            MkvAudioCodec::None => "No Audio",
            MkvAudioCodec::Ac3 => "Dolby AC-3",
            MkvAudioCodec::Eac3 => "Dolby E-AC-3",
            MkvAudioCodec::Aac => "AAC",
            MkvAudioCodec::Mp3 => "MP3",
            MkvAudioCodec::Pcm => "PCM",
        }
    }
}

pub struct StreamingMkv {
    src: StreamBackend,
    pub total_len: usize,
    pub title: String,
    seg_start: usize,
    seg_end: usize,
    timecode_scale_ns: u64,
    pub duration_secs: u64,
    pub cur_time_ms: u64,
    video_trk_num: u64,
    audio_trk_num: Option<u64>,
    pub audio_codec: MkvAudioCodec,
    pub audio_sample_rate: u32,
    pub audio_channels: u16,
    pub audio_config: Vec<u8>,
    first_cluster_off: usize,
    /// Sorted `(time_ms, abs_cluster_offset)` entries parsed from Matroska `Cues`.
    cues: Vec<(u64, usize)>,
    cluster_pos: usize,
    cluster_end: usize,
    next_elem_off: usize,
    in_cluster: bool,
    win_off: usize,
    win: Vec<u8>,
    next_win_off: usize,
    next_win: Vec<u8>,
    pending_video: VecDeque<Vec<u8>>,
    pending_audio: VecDeque<Vec<u8>>,
    pub eof: bool,
}

impl StreamingMkv {
    fn ensure_window(&mut self, abs_off: usize, need: usize) -> bool {
        if abs_off >= self.total_len {
            return false;
        }
        let want = need.min(self.total_len - abs_off);
        if abs_off >= self.win_off && abs_off + want <= self.win_off + self.win.len() {
            return true;
        }
        // Zero-stall double-buffer swap if background prefetch already has the requested range!
        if !self.next_win.is_empty() {
            let n_start = self.next_win_off;
            let n_end = n_start + self.next_win.len();
            if abs_off >= n_start && abs_off + want <= n_end {
                self.win_off = n_start;
                self.win = core::mem::take(&mut self.next_win);
                self.next_win_off = 0;
                return true;
            }
            // Seamless stitch when a block straddles the boundary between `win` and `next_win`!
            let w_end = self.win_off + self.win.len();
            if abs_off >= self.win_off && abs_off < w_end && n_start == w_end && abs_off + want <= n_end {
                let tail_off = abs_off - self.win_off;
                let tail_len = self.win.len() - tail_off;
                let mut combined = Vec::with_capacity(tail_len + self.next_win.len());
                combined.extend_from_slice(&self.win[tail_off..]);
                combined.extend_from_slice(&self.next_win);
                self.win_off = abs_off;
                self.win = combined;
                self.next_win.clear();
                self.next_win_off = 0;
                return true;
            }
        }
        let fetch_len = want.max(MKV_WIN_SIZE).min(self.total_len - abs_off);
        match self.src.read_slice(abs_off, fetch_len) {
            Some(buf) if !buf.is_empty() => {
                self.win_off = abs_off;
                self.win = buf;
                self.next_win.clear();
                self.next_win_off = 0;
                abs_off + want <= self.win_off + self.win.len()
            }
            _ => false,
        }
    }

    /// Returns `(abs_offset, len)` of the next sequential window to prefetch in the background, if any.
    pub fn prefetch_request(&self) -> Option<(usize, usize)> {
        if !self.next_win.is_empty() || self.win.is_empty() {
            return None;
        }
        let next_off = self.win_off + self.win.len();
        if next_off >= self.total_len {
            return None;
        }
        let len = MKV_WIN_SIZE.min(self.total_len - next_off);
        Some((next_off, len))
    }

    /// Bytes remaining in the currently active sliding window ahead of the read cursor.
    pub fn win_remaining(&self) -> usize {
        (self.win_off + self.win.len()).saturating_sub(self.next_elem_off)
    }

    /// Install a completed background prefetch buffer for zero-stall window swapping.
    pub fn install_prefetch(&mut self, off: usize, data: Vec<u8>) {
        if !data.is_empty() && off == self.win_off + self.win.len() {
            self.next_win_off = off;
            self.next_win = data;
        }
    }

    fn read_header_at(&mut self, abs_off: usize) -> Option<(u32, Option<usize>, usize)> {
        if !self.ensure_window(abs_off, 16) {
            return None;
        }
        let rel = abs_off - self.win_off;
        let (id, id_len) = read_ebml_id(&self.win, rel)?;
        let (sz_opt, sz_len) = read_vint_size(&self.win, rel + id_len)?;
        Some((id, sz_opt, id_len + sz_len))
    }

    fn read_exact_bytes(&mut self, abs_off: usize, len: usize) -> Option<Vec<u8>> {
        if len == 0 || abs_off >= self.total_len {
            return Some(Vec::new());
        }
        let take = len.min(self.total_len - abs_off);
        if abs_off >= self.win_off && abs_off + take <= self.win_off + self.win.len() {
            let rel = abs_off - self.win_off;
            return Some(self.win[rel..rel + take].to_vec());
        }
        if take <= MKV_WIN_SIZE && self.ensure_window(abs_off, take) {
            let rel = abs_off - self.win_off;
            return Some(self.win[rel..rel + take].to_vec());
        }
        self.src.read_slice(abs_off, take)
    }

    fn parse_cues_at(&mut self, cues_abs_off: usize) {
        let Some((cid, csz_opt, chlen)) = self.read_header_at(cues_abs_off) else { return };
        if cid != 0x1C53BB6B {
            return;
        }
        let payload = cues_abs_off + chlen;
        let cues_len = csz_opt
            .unwrap_or(self.seg_end.saturating_sub(payload))
            .min(2 * 1024 * 1024);
        let Some(buf) = self.read_exact_bytes(payload, cues_len) else { return };
        let scale_ns = self.timecode_scale_ns;
        let seg_start = self.seg_start;

        let mut p = 0usize;
        while p < buf.len() {
            let Some((id, il)) = read_ebml_id(&buf, p) else { break };
            p += il;
            let Some((sz_opt, sl)) = read_vint_size(&buf, p) else { break };
            p += sl;
            let pend = p.saturating_add(sz_opt.unwrap_or(buf.len() - p)).min(buf.len());
            if id == 0xBB {
                // CuePoint
                let mut cp = p;
                let mut cue_time: Option<u64> = None;
                let mut cue_cluster_rel: Option<usize> = None;
                while cp < pend {
                    let Some((sub_id, sil)) = read_ebml_id(&buf, cp) else { break };
                    cp += sil;
                    let Some((ssz_opt, ssl)) = read_vint_size(&buf, cp) else { break };
                    cp += ssl;
                    let send = cp.saturating_add(ssz_opt.unwrap_or(pend - cp)).min(pend);
                    match sub_id {
                        0xB3 => cue_time = Some(read_uint_be(&buf[cp..send])),
                        0xB7 => {
                            // CueTrackPositions
                            let mut tp = cp;
                            while tp < send {
                                let Some((tid, til)) = read_ebml_id(&buf, tp) else { break };
                                tp += til;
                                let Some((tsz_opt, tsl)) = read_vint_size(&buf, tp) else { break };
                                tp += tsl;
                                let tend = tp.saturating_add(tsz_opt.unwrap_or(send - tp)).min(send);
                                if tid == 0xF1 && cue_cluster_rel.is_none() {
                                    cue_cluster_rel = Some(read_uint_be(&buf[tp..tend]) as usize);
                                }
                                tp = tend;
                            }
                        }
                        _ => {}
                    }
                    cp = send;
                }
                if let (Some(t), Some(rel)) = (cue_time, cue_cluster_rel) {
                    let ms = (t.saturating_mul(scale_ns)) / 1_000_000;
                    let abs_off = seg_start.saturating_add(rel);
                    if abs_off < self.seg_end {
                        self.cues.push((ms, abs_off));
                    }
                }
            }
            p = pend;
        }
        self.cues.sort_by_key(|&(ms, _)| ms);
    }

    /// Open a Matroska stream (HTTP Range, NTFS, or ArnsFS) with 0 full-file buffering.
    /// Parses EBML Header + SeekHead + Info + Tracks + Cues (for instant seeking) up to first Cluster.
    pub fn open(src: StreamBackend, total_len: usize, container_label: &'static str) -> Result<(Self, ParsedVideo), &'static str> {
        let mut st = Self {
            src,
            total_len,
            title: String::new(),
            seg_start: 0,
            seg_end: total_len,
            timecode_scale_ns: 1_000_000,
            duration_secs: 0,
            cur_time_ms: 0,
            video_trk_num: 0,
            audio_trk_num: None,
            audio_codec: MkvAudioCodec::None,
            audio_sample_rate: 48000,
            audio_channels: 2,
            audio_config: Vec::new(),
            first_cluster_off: 0,
            cues: Vec::new(),
            cluster_pos: 0,
            cluster_end: 0,
            next_elem_off: 0,
            in_cluster: false,
            win_off: 0,
            win: Vec::new(),
            next_win_off: 0,
            next_win: Vec::new(),
            pending_video: VecDeque::new(),
            pending_audio: VecDeque::new(),
            eof: false,
        };

        if !st.ensure_window(0, 64) || !is_mkv(&st.win) {
            return Err("MKV Stream: missing EBML magic");
        }

        // 1. Skip EBML header (0x1A45DFA3) and enter Segment (0x18538067)
        let mut pos = 0usize;
        let mut seg_start = None;
        let mut seg_end = total_len;
        for _ in 0..8 {
            let Some((id, sz_opt, hlen)) = st.read_header_at(pos) else { break };
            let payload_start = pos + hlen;
            let elem_end = sz_opt.map(|s| payload_start.saturating_add(s).min(total_len)).unwrap_or(total_len);
            if id == 0x18538067 {
                seg_start = Some(payload_start);
                seg_end = elem_end;
                break;
            }
            if elem_end <= pos {
                break;
            }
            pos = elem_end;
        }
        let seg_pos = seg_start.ok_or("MKV Stream: no Segment element")?;
        st.seg_start = seg_pos;
        st.seg_end = seg_end;

        // 2. Scan Segment top-level elements until the first Cluster (0x1F43B675)
        let mut tracks: Vec<MkvTrackInfo> = Vec::new();
        let mut timecode_scale_ns: u64 = 1_000_000;
        let mut duration_ticks: f64 = 0.0;
        let mut cues_rel_off: Option<usize> = None;
        let mut cur = seg_pos;
        let mut first_cluster = None;

        for _ in 0..512 {
            if cur >= seg_end {
                break;
            }
            let Some((id, sz_opt, hlen)) = st.read_header_at(cur) else { break };
            let payload_start = cur + hlen;
            let elem_end = sz_opt.map(|s| payload_start.saturating_add(s).min(seg_end)).unwrap_or(seg_end);

            match id {
                // SeekHead (0x114D9B74) -> grab Cues offset for instant seeking!
                0x114D9B74 => {
                    let sh_len = (elem_end - payload_start).min(64 * 1024);
                    if let Some(buf) = st.read_exact_bytes(payload_start, sh_len) {
                        let mut sp = 0usize;
                        while sp < buf.len() {
                            let Some((sid, sl)) = read_ebml_id(&buf, sp) else { break };
                            sp += sl;
                            let Some((ssz_opt, ssl)) = read_vint_size(&buf, sp) else { break };
                            sp += ssl;
                            let send = sp.saturating_add(ssz_opt.unwrap_or(buf.len() - sp)).min(buf.len());
                            if sid == 0x4DBB {
                                let mut ep = sp;
                                let mut seek_id: u32 = 0;
                                let mut seek_pos: Option<usize> = None;
                                while ep < send {
                                    let Some((eid, el)) = read_ebml_id(&buf, ep) else { break };
                                    ep += el;
                                    let Some((esz_opt, esl)) = read_vint_size(&buf, ep) else { break };
                                    ep += esl;
                                    let eend = ep.saturating_add(esz_opt.unwrap_or(send - ep)).min(send);
                                    match eid {
                                        0x53AB => seek_id = read_uint_be(&buf[ep..eend]) as u32,
                                        0x53AC => seek_pos = Some(read_uint_be(&buf[ep..eend]) as usize),
                                        _ => {}
                                    }
                                    ep = eend;
                                }
                                if seek_id == 0x1C53BB6B {
                                    cues_rel_off = seek_pos;
                                }
                            }
                            sp = send;
                        }
                    }
                }
                // Info (0x1549A966)
                0x1549A966 => {
                    let info_len = (elem_end - payload_start).min(256 * 1024);
                    if let Some(buf) = st.read_exact_bytes(payload_start, info_len) {
                        let mut ip = 0usize;
                        while ip < buf.len() {
                            let Some((iid, il)) = read_ebml_id(&buf, ip) else { break };
                            ip += il;
                            let Some((isz_opt, isl)) = read_vint_size(&buf, ip) else { break };
                            ip += isl;
                            let iend = ip.saturating_add(isz_opt.unwrap_or(buf.len() - ip)).min(buf.len());
                            match iid {
                                0x2AD7B1 => {
                                    let sc = read_uint_be(&buf[ip..iend]);
                                    if sc > 0 {
                                        timecode_scale_ns = sc;
                                    }
                                }
                                0x4489 => {
                                    duration_ticks = read_float_be(&buf[ip..iend]);
                                }
                                0x7BA9 => {
                                    if let Ok(s) = core::str::from_utf8(&buf[ip..iend]) {
                                        let trimmed = s.trim_end_matches('\0').trim();
                                        if !trimmed.is_empty() {
                                            st.title = String::from(trimmed);
                                        }
                                    }
                                }
                                _ => {}
                            }
                            ip = iend;
                        }
                    }
                }
                // Tracks (0x1654AE6B)
                0x1654AE6B => {
                    let trk_len = (elem_end - payload_start).min(4 * 1024 * 1024);
                    if let Some(buf) = st.read_exact_bytes(payload_start, trk_len) {
                        let mut tp = 0usize;
                        while tp < buf.len() {
                            let Some((tid, tl)) = read_ebml_id(&buf, tp) else { break };
                            tp += tl;
                            let Some((tsz_opt, tsl)) = read_vint_size(&buf, tp) else { break };
                            tp += tsl;
                            let tend = tp.saturating_add(tsz_opt.unwrap_or(buf.len() - tp)).min(buf.len());
                            if tid == 0xAE {
                                tracks.push(parse_track_entry(&buf, tp, tend));
                            }
                            tp = tend;
                        }
                    }
                }
                // Cluster (0x1F43B675) -> stop header scan immediately!
                0x1F43B675 => {
                    first_cluster = Some(cur);
                    break;
                }
                _ => {}
            }
            if elem_end <= cur {
                break;
            }
            cur = elem_end;
        }

        let vtrk = tracks
            .iter()
            .find(|t| {
                t.track_type == 1
                    && matches!(
                        t.codec_id.as_str(),
                        "V_MPEGH/ISO/HEVC" | "V_MPEG4/ISO/AVC" | "V_MJPEG"
                    )
            })
            .ok_or("MKV Stream: no supported video track (HEVC/H.264/MJPEG)")?;

        // Select best supported audio track (AC-3 / E-AC-3 / AAC / MP3 / PCM — skips TrueHD/DTS cleanly)
        if let Some(atrk) = tracks.iter().find(|t| {
            t.track_type == 2
                && (t.codec_id == "A_AC3"
                    || t.codec_id == "A_EAC3"
                    || t.codec_id.starts_with("A_AAC")
                    || t.codec_id == "A_MPEG/L3"
                    || t.codec_id == "A_PCM/INT/LIT")
        }) {
            st.audio_trk_num = Some(atrk.number);
            st.audio_codec = if atrk.codec_id == "A_AC3" {
                MkvAudioCodec::Ac3
            } else if atrk.codec_id == "A_EAC3" {
                MkvAudioCodec::Eac3
            } else if atrk.codec_id.starts_with("A_AAC") {
                MkvAudioCodec::Aac
            } else if atrk.codec_id == "A_MPEG/L3" {
                MkvAudioCodec::Mp3
            } else {
                MkvAudioCodec::Pcm
            };
            st.audio_sample_rate = atrk.sample_rate;
            st.audio_channels = atrk.channels;
            st.audio_config = atrk.codec_private.clone();
        }

        let first_c = first_cluster.ok_or("MKV Stream: no Cluster found")?;
        st.timecode_scale_ns = timecode_scale_ns;
        st.video_trk_num = vtrk.number;
        st.first_cluster_off = first_c;
        st.next_elem_off = first_c;

        if duration_ticks > 0.0 {
            let dur_sec = (duration_ticks * (timecode_scale_ns as f64)) / 1_000_000_000.0;
            st.duration_secs = dur_sec.max(1.0) as u64;
        }

        // Load Matroska Cues index (single Range read at end of file) for instant keyframe seeking!
        if let Some(rel) = cues_rel_off {
            st.parse_cues_at(seg_pos.saturating_add(rel));
            // Reposition sliding window back to first cluster
            st.win.clear();
            st.win_off = 0;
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

        let (fps_num, fps_den) =
            if vtrk.default_duration_ns >= 4_000_000 && vtrk.default_duration_ns <= 200_000_000 {
                let num = (1_000_000_000_000u64 / vtrk.default_duration_ns).max(1000);
                (num, 1000u64)
            } else {
                (24000, 1001)
            };

        let parsed = ParsedVideo {
            container: container_label,
            codec,
            frames: Vec::new(),
            h264_extradata: extradata,
            h264_nal_len_size: nal_len_size,
            h264_keyframes: Vec::new(),
            width: vtrk.width.max(16),
            height: vtrk.height.max(16),
            fps_num,
            fps_den,
            audio: None,
        };

        Ok((st, parsed))
    }

    pub fn seek_to_start(&mut self) {
        self.in_cluster = false;
        self.next_elem_off = self.first_cluster_off;
        self.cur_time_ms = 0;
        self.next_win.clear();
        self.next_win_off = 0;
        self.pending_video.clear();
        self.pending_audio.clear();
        self.eof = false;
    }

    /// Seek instantly to `target_secs` using Matroska `Cues` (exact keyframe Cluster) or byte-offset scan fallback!
    pub fn seek_to_secs(&mut self, target_secs: u64) -> bool {
        let target_ms = target_secs.saturating_mul(1000);
        self.in_cluster = false;
        self.next_win.clear();
        self.next_win_off = 0;
        self.pending_video.clear();
        self.pending_audio.clear();
        self.eof = false;

        if !self.cues.is_empty() {
            let idx = self
                .cues
                .partition_point(|&(ms, _)| ms <= target_ms)
                .saturating_sub(1);
            let (cue_ms, abs_off) = self.cues[idx];
            self.next_elem_off = abs_off;
            self.cur_time_ms = cue_ms;
            return true;
        }

        // Fallback if no Cues: proportional byte jump + scan for Cluster magic `1F 43 B6 75`
        if self.duration_secs > 0 && self.seg_end > self.first_cluster_off {
            let data_span = (self.seg_end - self.first_cluster_off) as u64;
            let approx = self.first_cluster_off
                + ((data_span * target_secs.min(self.duration_secs)) / self.duration_secs) as usize;
            if self.ensure_window(approx, 1024 * 1024) {
                let rel_start = approx.saturating_sub(self.win_off);
                if let Some(found) = self.win[rel_start..]
                    .windows(4)
                    .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
                {
                    self.next_elem_off = self.win_off + rel_start + found;
                    self.cur_time_ms = target_ms;
                    return true;
                }
            }
        }
        false
    }

    /// Current playback progress in permille (`0..=1000`).
    pub fn progress_permille(&self) -> usize {
        if self.duration_secs > 0 {
            let secs = self.cur_time_ms / 1000;
            ((secs * 1000) / self.duration_secs).min(1000) as usize
        } else if self.total_len > 0 {
            let pos = if self.in_cluster { self.cluster_pos } else { self.next_elem_off };
            ((pos as u64 * 1000) / (self.total_len as u64)).min(1000) as usize
        } else {
            0
        }
    }

    pub fn pop_audio_packet(&mut self) -> Option<Vec<u8>> {
        self.pending_audio.pop_front()
    }

    /// Pull the next video access unit directly from the Matroska stream (also queues interleaved audio).
    pub fn next_video_packet(&mut self) -> Option<Vec<u8>> {
        if let Some(pkt) = self.pending_video.pop_front() {
            return Some(pkt);
        }
        if self.eof {
            return None;
        }

        let mut scratch = Vec::new();
        for _ in 0..8192 {
            if !self.in_cluster {
                if self.next_elem_off >= self.seg_end {
                    self.eof = true;
                    return None;
                }
                let Some((id, sz_opt, hlen)) = self.read_header_at(self.next_elem_off) else {
                    self.eof = true;
                    return None;
                };
                let payload_start = self.next_elem_off + hlen;
                let elem_end = sz_opt
                    .map(|s| payload_start.saturating_add(s).min(self.seg_end))
                    .unwrap_or(self.seg_end);

                if id == 0x1F43B675 {
                    self.in_cluster = true;
                    self.cluster_pos = payload_start;
                    self.cluster_end = elem_end;
                    self.next_elem_off = elem_end;
                } else {
                    if elem_end <= self.next_elem_off {
                        self.eof = true;
                        return None;
                    }
                    self.next_elem_off = elem_end;
                }
                continue;
            }

            if self.cluster_pos >= self.cluster_end {
                self.in_cluster = false;
                continue;
            }

            let Some((cid, csz_opt, chlen)) = self.read_header_at(self.cluster_pos) else {
                self.in_cluster = false;
                continue;
            };
            if cid == 0x1F43B675 || cid == 0x1C53BB6B || cid == 0x1254C367 || cid == 0x114D9B74 {
                self.in_cluster = false;
                self.next_elem_off = self.cluster_pos;
                continue;
            }

            let cpayload = self.cluster_pos + chlen;
            let cend = csz_opt
                .map(|s| cpayload.saturating_add(s).min(self.cluster_end))
                .unwrap_or(self.cluster_end);
            self.cluster_pos = cend;

            if cid == 0xE7 {
                // Cluster Timecode -> update live playback clock!
                let tlen = cend.saturating_sub(cpayload).min(8);
                if let Some(tb) = self.read_exact_bytes(cpayload, tlen) {
                    let tc = read_uint_be(&tb);
                    self.cur_time_ms = (tc.saturating_mul(self.timecode_scale_ns)) / 1_000_000;
                }
            } else if cid == 0xA3 {
                // SimpleBlock
                let block_len = cend.saturating_sub(cpayload);
                if block_len < 4 || block_len > 16 * 1024 * 1024 {
                    continue;
                }
                if !self.ensure_window(cpayload, 16.min(block_len)) {
                    continue;
                }
                let rel = cpayload - self.win_off;
                if let Some((Some(trk), _)) = read_vint_size(&self.win, rel) {
                    let trk_u64 = trk as u64;
                    if trk_u64 != self.video_trk_num && Some(trk_u64) != self.audio_trk_num {
                        continue;
                    }
                }
                if let Some(blk) = self.read_exact_bytes(cpayload, block_len) {
                    scratch.clear();
                    if let Some((trk, _)) = extract_block_frames(&blk, 0, blk.len(), &mut scratch) {
                        if trk == self.video_trk_num {
                            for &(off, len) in &scratch {
                                self.pending_video.push_back(blk[off..off + len].to_vec());
                            }
                            if let Some(pkt) = self.pending_video.pop_front() {
                                return Some(pkt);
                            }
                        } else if Some(trk) == self.audio_trk_num && self.pending_audio.len() < 128 {
                            for &(off, len) in &scratch {
                                self.pending_audio.push_back(blk[off..off + len].to_vec());
                            }
                        }
                    }
                }
            } else if cid == 0xA0 {
                // BlockGroup -> locate Block (0xA1)
                let grp_len = cend.saturating_sub(cpayload);
                if grp_len < 4 || grp_len > 16 * 1024 * 1024 {
                    continue;
                }
                if let Some(grp) = self.read_exact_bytes(cpayload, grp_len) {
                    let mut bp = 0usize;
                    while bp < grp.len() {
                        let Some((bid, bl)) = read_ebml_id(&grp, bp) else { break };
                        bp += bl;
                        let Some((bsz_opt, bsl)) = read_vint_size(&grp, bp) else { break };
                        bp += bsl;
                        let bend = bp.saturating_add(bsz_opt.unwrap_or(grp.len() - bp)).min(grp.len());
                        if bid == 0xA1 {
                            scratch.clear();
                            if let Some((trk, _)) = extract_block_frames(&grp, bp, bend, &mut scratch) {
                                if trk == self.video_trk_num {
                                    for &(off, len) in &scratch {
                                        self.pending_video.push_back(grp[off..off + len].to_vec());
                                    }
                                } else if Some(trk) == self.audio_trk_num && self.pending_audio.len() < 128 {
                                    for &(off, len) in &scratch {
                                        self.pending_audio.push_back(grp[off..off + len].to_vec());
                                    }
                                }
                            }
                        }
                        bp = bend;
                    }
                    if let Some(pkt) = self.pending_video.pop_front() {
                        return Some(pkt);
                    }
                }
            }
        }
        None
    }
}

/// Open a remote HTTP/HTTPS Matroska stream (e.g. 60+ GB 4K Blu-ray Remux) with 0-RAM sliding window.
pub fn try_open_http_streaming_mkv(url: &str) -> Result<(StreamingMkv, ParsedVideo, usize), &'static str> {
    let (head, total_opt) = crate::host::http_fetch_range_with_total(url, 0, 65536)
        .map_err(|_| "HTTP Range probe failed")?;
    if !is_mkv(&head) {
        return Err("Remote stream is not MKV/Matroska");
    }
    let total_len = total_opt.unwrap_or(head.len());
    let (st, parsed) = StreamingMkv::open(
        StreamBackend::Http(String::from(url)),
        total_len,
        "MKV (HTTP Stream)",
    )?;
    Ok((st, parsed, total_len))
}

/// Open a Matroska file directly from NTFS using zero-RAM sliding-window streaming.
pub fn try_open_ntfs_streaming_mkv(path: &str) -> Option<(StreamingMkv, ParsedVideo, usize)> {
    let total_len = crate::host::ntfs_file_size(path)?;
    if total_len <= 32 * 1024 * 1024 {
        return None;
    }
    let head = crate::host::ntfs_read_file_range(path, 0, 16)?;
    if !is_mkv(&head) {
        return None;
    }
    let (st, parsed) = StreamingMkv::open(
        StreamBackend::Ntfs(String::from(path)),
        total_len,
        "MKV (NTFS Stream)",
    )
    .ok()?;
    Some((st, parsed, total_len))
}

/// Open a Matroska file directly from ArnsFS using zero-RAM sliding-window streaming.
pub fn try_open_arnsfs_streaming_mkv(name: &str) -> Option<(StreamingMkv, ParsedVideo, usize)> {
    let total_len = crate::host::file_size(name)?;
    if total_len <= 32 * 1024 * 1024 {
        return None;
    }
    let head = crate::host::read_file_range(name, 0, 16)?;
    if !is_mkv(&head) {
        return None;
    }
    let (st, parsed) = StreamingMkv::open(
        StreamBackend::ArnsFs(String::from(name)),
        total_len,
        "MKV (Disk Stream)",
    )
    .ok()?;
    Some((st, parsed, total_len))
}
