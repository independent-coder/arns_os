//! **ArnsHLS** — Pure-Rust `#![no_std]` HLS / LL-HLS (`.m3u8`), MPEG-TS (`.ts`) & fMP4/CMAF (`.m4s`) Demuxer
//!
//! Supports:
//! - HLS Master Playlists (`#EXT-X-STREAM-INF` 1080p selection + `#EXT-X-MEDIA:TYPE=AUDIO` demuxed audio)
//! - HLS / LL-HLS Media Playlists (`#EXT-X-MAP`, `#EXTINF`, `#EXT-X-PART`, `#EXT-X-ENDLIST`)
//! - 188-byte MPEG-TS packet demuxer (PAT -> PMT -> H.264 PID `0x1B` + AAC ADTS PID `0x0F`)
//! - ISO-BMFF fMP4 / CMAF (`.m4s`) demuxer (`moov` init + `moof`/`tfhd`/`trun`/`mdat` H.264 & AAC)
//! - Live AAC ADTS / M4A / fMP4 -> 48 kHz Stereo PCM decoder for gapless audio playback!

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::mp4::{
    aac_f32_to_i16_interleaved, avcc_sample_to_annex_b_into, decode_aac_to_pcm, parse_avcc,
    parse_esds_audio, rd_u16_be, rd_u32_be, rd_u64_be, ParsedVideo, VideoCodec,
};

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
    /// Master playlist with `(bandwidth, width, url)` video variants + optional separate audio playlist URL.
    Master {
        variants: Vec<(u32, usize, String)>,
        audio_url: Option<String>,
    },
    /// Media playlist with optional fMP4 init segment (`#EXT-X-MAP`) and segment URLs.
    Media {
        init_url: Option<String>,
        segments: Vec<String>,
        target_dur: u32,
        is_vod: bool,
    },
}

fn extract_quoted_attr(line: &str, key: &str) -> Option<String> {
    let pat = format!("{}=\"", key);
    let pos = line.find(&pat)?;
    let rest = &line[pos + pat.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

pub fn parse_m3u8(base_url: &str, text: &str) -> Result<M3u8Kind, &'static str> {
    if !text.contains("#EXTM3U") {
        return Err("Not a valid #EXTM3U HLS playlist");
    }

    let mut variants: Vec<(u32, usize, String)> = Vec::new();
    let mut audio_url: Option<String> = None;
    let mut init_url: Option<String> = None;
    let mut segments: Vec<String> = Vec::new();
    let mut parts: Vec<String> = Vec::new();
    let mut target_dur: u32 = 4;
    let mut is_vod = false;

    let mut pending_variant: Option<(u32, usize)> = None;
    let mut pending_seg = false;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            if rest.contains("TYPE=AUDIO") {
                if let Some(uri) = extract_quoted_attr(rest, "URI") {
                    // Prefer DEFAULT=YES audio track, or take first audio track found
                    if audio_url.is_none() || rest.contains("DEFAULT=YES") {
                        audio_url = Some(resolve_hls_url(base_url, &uri));
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = extract_quoted_attr(rest, "URI") {
                init_url = Some(resolve_hls_url(base_url, &uri));
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-PART:") {
            if let Some(uri) = extract_quoted_attr(rest, "URI") {
                parts.push(resolve_hls_url(base_url, &uri));
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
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
        return Ok(M3u8Kind::Master { variants, audio_url });
    }
    if segments.is_empty() && !parts.is_empty() {
        segments = parts;
    }
    if !segments.is_empty() {
        return Ok(M3u8Kind::Media {
            init_url,
            segments,
            target_dur,
            is_vod,
        });
    }
    Err("HLS playlist has no variants or segments")
}

/// Pick the best **1080p** variant (prefers 1920px width, or highest resolution <= 1920px).
pub fn pick_best_variant(variants: &[(u32, usize, String)]) -> Option<(usize, String)> {
    if variants.is_empty() {
        return None;
    }
    let mut best = &variants[0];
    let mut best_score = i64::MAX;
    for v in variants {
        let score = if v.1 > 0 {
            // Closest to 1920px (1080p), strongly penalizing > 1920p (4K) so H.264 stays smooth
            (v.1 as i64 - 1920).abs() * 1000 + if v.1 > 1920 { 2_000_000 } else { 0 }
        } else {
            // Highest bandwidth up to ~6 Mbps
            (v.0 as i64 - 5_000_000).abs()
        };
        if score < best_score {
            best_score = score;
            best = v;
        }
    }
    Some((best.1, best.2.clone()))
}

// ============================================================================
// 188-Byte MPEG-TS Demuxer (PAT -> PMT -> H.264 Video + AAC ADTS Audio)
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

/// Demux a single MPEG-TS (`.ts`) segment, extracting:
/// - H.264 Annex-B video frames into `(out_raw, out_frames, out_keyframes)`
/// - AAC ADTS audio bytes (if muxed in this TS) into `out_aac_adts`
pub fn demux_mpeg_ts_append(
    ts: &[u8],
    out_raw: &mut Vec<u8>,
    out_frames: &mut Vec<(usize, usize)>,
    out_keyframes: &mut Vec<usize>,
    out_aac_adts: &mut Vec<u8>,
) -> usize {
    let mut start = 0usize;
    while start + 188 <= ts.len() {
        if ts[start] == 0x47 && (start + 376 > ts.len() || ts[start + 188] == 0x47) {
            break;
        }
        start += 1;
    }

    let mut pmt_pid: Option<u16> = None;
    let mut video_pid: Option<u16> = None;
    let mut audio_pid: Option<u16> = None;
    let mut cur_vpes: Vec<u8> = Vec::new();
    let mut in_vpes = false;
    let mut cur_apes: Vec<u8> = Vec::new();
    let mut in_apes = false;
    let mut added = 0usize;

    let flush_vpes = |pes: &mut Vec<u8>,
                      raw: &mut Vec<u8>,
                      frames: &mut Vec<(usize, usize)>,
                      kfs: &mut Vec<usize>,
                      cnt: &mut usize| {
        if pes.len() >= 9 && pes[0] == 0x00 && pes[1] == 0x00 && pes[2] == 0x01 {
            let pay_off = 9 + pes[8] as usize;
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

    let flush_apes = |pes: &mut Vec<u8>, adts_out: &mut Vec<u8>| {
        if pes.len() >= 9 && pes[0] == 0x00 && pes[1] == 0x00 && pes[2] == 0x01 {
            let pay_off = 9 + pes[8] as usize;
            if pay_off < pes.len() {
                adts_out.extend_from_slice(&pes[pay_off..]);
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
            continue;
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

        // PAT (PID 0)
        if pid == 0 && pusi && payload.len() >= 13 {
            let ptr = payload[0] as usize;
            if 1 + ptr < payload.len() {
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
            }
            continue;
        }

        // PMT -> H.264 (0x1B) and AAC ADTS (0x0F)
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
                        if stype == 0x1B && video_pid.is_none() {
                            video_pid = Some(ep_pid);
                        } else if stype == 0x0F && audio_pid.is_none() {
                            audio_pid = Some(ep_pid);
                        }
                        p += 5 + es_info_len;
                    }
                }
            }
            continue;
        }

        // Fallback PID auto-detection if PMT hasn't appeared yet
        if pusi && payload.len() >= 4 && payload[0] == 0 && payload[1] == 0 && payload[2] == 1 {
            let sid = payload[3];
            if video_pid.is_none() && (sid & 0xF0) == 0xE0 {
                video_pid = Some(pid);
            } else if audio_pid.is_none() && (sid & 0xE0) == 0xC0 {
                audio_pid = Some(pid);
            }
        }

        if Some(pid) == video_pid {
            if pusi {
                if in_vpes {
                    flush_vpes(&mut cur_vpes, out_raw, out_frames, out_keyframes, &mut added);
                }
                in_vpes = true;
            }
            if in_vpes {
                cur_vpes.extend_from_slice(payload);
            }
        } else if Some(pid) == audio_pid {
            if pusi {
                if in_apes {
                    flush_apes(&mut cur_apes, out_aac_adts);
                }
                in_apes = true;
            }
            if in_apes {
                cur_apes.extend_from_slice(payload);
            }
        }
    }

    if in_vpes {
        flush_vpes(&mut cur_vpes, out_raw, out_frames, out_keyframes, &mut added);
    }
    if in_apes {
        flush_apes(&mut cur_apes, out_aac_adts);
    }

    added
}

// ============================================================================
// ISO-BMFF fMP4 / CMAF (.m4s) Init + Fragment Demuxer (H.264 & AAC)
// ============================================================================

#[derive(Clone, Default)]
pub struct Fmp4Init {
    pub width: usize,
    pub height: usize,
    pub timescale: u32,
    pub default_sample_duration: u32,
    pub avcc_extradata: Vec<u8>,
    pub nal_len_size: usize,
    pub aac_config: Vec<u8>,
    pub audio_sr: u32,
    pub audio_ch: u16,
    pub default_sample_size: u32,
}

fn scan_fmp4_boxes(data: &[u8], start: usize, end: usize, out: &mut Fmp4Init) {
    let mut pos = start;
    while pos + 8 <= end {
        let mut sz = rd_u32_be(data, pos) as usize;
        let typ = &data[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= end {
            sz = rd_u64_be(data, pos + 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = end - pos;
        }
        if sz < hdr || pos + sz > end {
            break;
        }
        let p0 = pos + hdr;
        let p1 = pos + sz;
        match typ {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"mvex" => {
                scan_fmp4_boxes(data, p0, p1, out);
            }
            b"mdhd" => {
                if p0 + 20 <= p1 {
                    let ver = data[p0];
                    let ts = if ver == 1 && p0 + 28 <= p1 {
                        rd_u32_be(data, p0 + 20)
                    } else {
                        rd_u32_be(data, p0 + 12)
                    };
                    if ts > 0 {
                        out.timescale = ts;
                    }
                }
            }
            b"trex" => {
                // FullBox (4) + track_ID (4) + default_sample_desc_idx (4) + default_dur (4) + default_size (4)
                if p0 + 20 <= p1 {
                    let ddur = rd_u32_be(data, p0 + 12);
                    if ddur > 0 {
                        out.default_sample_duration = ddur;
                    }
                    let dsz = rd_u32_be(data, p0 + 16);
                    if dsz > 0 {
                        out.default_sample_size = dsz;
                    }
                }
            }
            b"stsd" => {
                if p0 + 16 <= p1 {
                    let e0 = p0 + 8;
                    let esz = rd_u32_be(data, e0) as usize;
                    let etyp = &data[e0 + 4..e0 + 8];
                    let e1 = (e0 + esz).min(p1);
                    if (etyp == b"avc1" || etyp == b"avc3") && e0 + 86 <= e1 {
                        out.width = rd_u16_be(data, e0 + 32) as usize;
                        out.height = rd_u16_be(data, e0 + 34) as usize;
                        let mut cp = e0 + 86;
                        while cp + 8 <= e1 {
                            let csz = rd_u32_be(data, cp) as usize;
                            if csz < 8 || cp + csz > e1 {
                                break;
                            }
                            if &data[cp + 4..cp + 8] == b"avcC" {
                                let (ed, nls) = parse_avcc(&data[cp + 8..cp + csz]);
                                out.avcc_extradata = ed;
                                out.nal_len_size = nls;
                                break;
                            }
                            cp += csz;
                        }
                    } else if etyp == b"mp4a" && e0 + 36 <= e1 {
                        out.audio_ch = rd_u16_be(data, e0 + 24).clamp(1, 2);
                        out.audio_sr = rd_u16_be(data, e0 + 32) as u32;
                        let tail = &data[e0 + 36..e1];
                        if let Some(ep) = tail.windows(4).position(|w| w == b"esds") {
                            if let Some((oti, dsi)) = parse_esds_audio(&tail[ep + 4..]) {
                                if oti == 0x40 && !dsi.is_empty() {
                                    out.aac_config = dsi;
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        pos += sz;
    }
}

/// Parse an fMP4/CMAF initialization segment (`#EXT-X-MAP` `.mp4`/`.m4s` containing `moov`).
pub fn parse_fmp4_init(data: &[u8]) -> Fmp4Init {
    let mut init = Fmp4Init {
        nal_len_size: 4,
        audio_sr: 48_000,
        audio_ch: 2,
        ..Fmp4Init::default()
    };
    scan_fmp4_boxes(data, 0, data.len(), &mut init);
    init
}

/// Returns true if `data` looks like an ISO-BMFF fMP4/CMAF segment (`styp`/`ftyp`/`moof`/`sidx`/`emsg`).
pub fn is_fmp4_segment(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let t = &data[4..8];
    t == b"styp" || t == b"ftyp" || t == b"moof" || t == b"sidx" || t == b"emsg" || t == b"prft"
}

fn extract_fmp4_samples(seg: &[u8], default_sample_size: u32) -> Vec<(usize, usize)> {
    let mut samples: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    let mut pending_moof: Option<(usize, usize, usize)> = None; // (moof_start, moof_p0, moof_p1)

    while pos + 8 <= seg.len() {
        let mut sz = rd_u32_be(seg, pos) as usize;
        let typ = &seg[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= seg.len() {
            sz = rd_u64_be(seg, pos + 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = seg.len() - pos;
        }
        if sz < hdr || pos + sz > seg.len() {
            break;
        }
        let p0 = pos + hdr;
        let p1 = pos + sz;

        if typ == b"moof" {
            pending_moof = Some((pos, p0, p1));
        } else if typ == b"mdat" {
            if let Some((moof_start, mp0, mp1)) = pending_moof.take() {
                let mdat_data_start = p0;
                // Walk traf boxes inside moof
                let mut tp = mp0;
                while tp + 8 <= mp1 {
                    let tsz = rd_u32_be(seg, tp) as usize;
                    if tsz < 8 || tp + tsz > mp1 {
                        break;
                    }
                    if &seg[tp + 4..tp + 8] == b"traf" {
                        let mut def_sz = default_sample_size;
                        let mut base_off: Option<usize> = None;
                        let mut cp = tp + 8;
                        let cend = tp + tsz;
                        while cp + 8 <= cend {
                            let csz = rd_u32_be(seg, cp) as usize;
                            if csz < 8 || cp + csz > cend {
                                break;
                            }
                            let ctyp = &seg[cp + 4..cp + 8];
                            let bp0 = cp + 8;
                            let bp1 = cp + csz;
                            if ctyp == b"tfhd" && bp0 + 8 <= bp1 {
                                let flags = rd_u32_be(seg, bp0) & 0x00FF_FFFF;
                                let mut o = bp0 + 8;
                                if (flags & 0x000001) != 0 && o + 8 <= bp1 {
                                    base_off = Some(rd_u64_be(seg, o) as usize);
                                    o += 8;
                                }
                                if (flags & 0x000002) != 0 {
                                    o += 4;
                                }
                                if (flags & 0x000008) != 0 {
                                    o += 4;
                                }
                                if (flags & 0x000010) != 0 && o + 4 <= bp1 {
                                    def_sz = rd_u32_be(seg, o);
                                }
                            } else if ctyp == b"trun" && bp0 + 8 <= bp1 {
                                let flags = rd_u32_be(seg, bp0) & 0x00FF_FFFF;
                                let count = rd_u32_be(seg, bp0 + 4) as usize;
                                let mut o = bp0 + 8;
                                let mut cur_off = if (flags & 0x000001) != 0 && o + 4 <= bp1 {
                                    let rel = rd_u32_be(seg, o) as i32;
                                    o += 4;
                                    let anchor = base_off.unwrap_or(moof_start) as isize;
                                    (anchor + rel as isize).max(0) as usize
                                } else {
                                    mdat_data_start
                                };
                                if (flags & 0x000004) != 0 {
                                    o += 4; // first_sample_flags
                                }
                                for _ in 0..count {
                                    if (flags & 0x000100) != 0 {
                                        o += 4; // sample_duration
                                    }
                                    let ssz = if (flags & 0x000200) != 0 && o + 4 <= bp1 {
                                        let v = rd_u32_be(seg, o) as usize;
                                        o += 4;
                                        v
                                    } else {
                                        def_sz as usize
                                    };
                                    if (flags & 0x000400) != 0 {
                                        o += 4; // sample_flags
                                    }
                                    if (flags & 0x000800) != 0 {
                                        o += 4; // sample_composition_time_offset
                                    }
                                    if ssz > 0 && cur_off + ssz <= seg.len() {
                                        samples.push((cur_off, ssz));
                                    }
                                    cur_off = cur_off.saturating_add(ssz);
                                }
                            }
                            cp += csz;
                        }
                    }
                    tp += tsz;
                }
            }
        }
        pos += sz;
    }
    samples
}

/// Demux an fMP4/CMAF (`.m4s`) video segment into Annex-B H.264 frames.
pub fn demux_fmp4_video_append(
    seg: &[u8],
    init: &Fmp4Init,
    out_raw: &mut Vec<u8>,
    out_frames: &mut Vec<(usize, usize)>,
    out_keyframes: &mut Vec<usize>,
) -> usize {
    let local_init;
    let eff_init = if init.avcc_extradata.is_empty() && seg.windows(4).any(|w| w == b"moov") {
        local_init = parse_fmp4_init(seg);
        &local_init
    } else {
        init
    };
    let samples = extract_fmp4_samples(seg, eff_init.default_sample_size);
    let nal_len_size = eff_init.nal_len_size.clamp(1, 4);
    let mut au = Vec::new();
    let mut added = 0usize;

    for (idx, (off, len)) in samples.into_iter().enumerate() {
        let sample = &seg[off..off + len];
        let prime = idx == 0;
        avcc_sample_to_annex_b_into(sample, nal_len_size, &eff_init.avcc_extradata, prime, &mut au);
        if au.len() >= 5 {
            let is_idr = annexb_has_idr(&au);
            if is_idr && !prime && !eff_init.avcc_extradata.is_empty() {
                avcc_sample_to_annex_b_into(sample, nal_len_size, &eff_init.avcc_extradata, true, &mut au);
            }
            let frame_idx = out_frames.len();
            let raw_off = out_raw.len();
            out_raw.extend_from_slice(&au);
            out_frames.push((raw_off, au.len()));
            if is_idr {
                out_keyframes.push(frame_idx);
            }
            added += 1;
        }
    }
    added
}

fn resample_to_48k_stereo(pcm: &[i16], sr: u32, ch: u16) -> Vec<i16> {
    if pcm.is_empty() || sr == 0 {
        return Vec::new();
    }
    let ch = (ch as usize).clamp(1, 2);
    let in_frames = pcm.len() / ch;
    if sr == 48_000 && ch == 2 {
        return pcm.to_vec();
    }
    let out_frames = ((in_frames as u64) * 48_000 / (sr as u64)) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for i in 0..out_frames {
        let src_pos = ((i as u64) * (in_frames as u64)) / (out_frames.max(1) as u64);
        let idx = (src_pos as usize).min(in_frames.saturating_sub(1));
        if ch == 2 {
            out.push(pcm[idx * 2]);
            out.push(pcm[idx * 2 + 1]);
        } else {
            let s = pcm[idx];
            out.push(s);
            out.push(s);
        }
    }
    out
}

/// Demux & decode an fMP4/CMAF (`.m4s`) AAC audio segment into 48 kHz interleaved Stereo `i16` PCM.
pub fn decode_fmp4_audio_to_48k_stereo(seg: &[u8], init: &Fmp4Init) -> Vec<i16> {
    if seg.is_empty() || init.aac_config.is_empty() {
        return Vec::new();
    }
    let samples = extract_fmp4_samples(seg, init.default_sample_size);
    if samples.is_empty() {
        return Vec::new();
    }
    let Ok(mut dec) = rusty_aac::AacDecoder::with_config_bytes(&init.aac_config) else {
        return Vec::new();
    };
    let mut pcm = Vec::new();
    let mut out_sr = init.audio_sr.max(8000);
    let mut out_ch = init.audio_ch.clamp(1, 2);
    for (off, len) in samples {
        if let Ok(d) = dec.decode(&seg[off..off + len], None) {
            if d.sample_rate > 0 {
                out_sr = d.sample_rate;
            }
            if d.channels > 0 {
                out_ch = d.channels.clamp(1, 2);
            }
            aac_f32_to_i16_interleaved(&d.samples, d.channels, out_ch, &mut pcm);
        }
    }
    resample_to_48k_stereo(&pcm, out_sr, out_ch)
}

/// Decode raw AAC ADTS bytes (or an MPEG-TS audio-only segment) to 48 kHz interleaved Stereo `i16` PCM.
pub fn decode_hls_audio_to_48k_stereo(data: &[u8]) -> Vec<i16> {
    if data.is_empty() {
        return Vec::new();
    }
    // If this is an MPEG-TS audio segment, demux AAC ADTS payload first
    let mut demuxed_adts = Vec::new();
    let adts_slice: &[u8] = if data.len() >= 188 && data[0] == 0x47 {
        let mut dummy_raw = Vec::new();
        let mut dummy_fr = Vec::new();
        let mut dummy_kf = Vec::new();
        demux_mpeg_ts_append(data, &mut dummy_raw, &mut dummy_fr, &mut dummy_kf, &mut demuxed_adts);
        &demuxed_adts
    } else {
        data
    };

    let Ok((sr, ch, pcm)) = decode_aac_to_pcm(adts_slice) else {
        return Vec::new();
    };
    resample_to_48k_stereo(&pcm, sr, ch)
}

/// Estimate FPS from an fMP4 init (`mdhd.timescale`) and a media segment (`tfhd`/`trun` sample_duration).
pub fn detect_fmp4_fps(seg: &[u8], init: &Fmp4Init) -> Option<u64> {
    if init.timescale == 0 {
        return None;
    }
    let mut dur = init.default_sample_duration;
    // Scan first moof -> traf -> tfhd/trun for sample_duration
    let mut pos = 0usize;
    while pos + 8 <= seg.len() {
        let mut sz = rd_u32_be(seg, pos) as usize;
        let typ = &seg[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= seg.len() {
            sz = rd_u64_be(seg, pos + 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = seg.len() - pos;
        }
        if sz < hdr || pos + sz > seg.len() {
            break;
        }
        if typ == b"moof" {
            let mut tp = pos + hdr;
            let tend = pos + sz;
            while tp + 8 <= tend {
                let tsz = rd_u32_be(seg, tp) as usize;
                if tsz < 8 || tp + tsz > tend { break; }
                if &seg[tp + 4..tp + 8] == b"traf" {
                    let mut cp = tp + 8;
                    let cend = tp + tsz;
                    while cp + 8 <= cend {
                        let csz = rd_u32_be(seg, cp) as usize;
                        if csz < 8 || cp + csz > cend { break; }
                        let ctyp = &seg[cp + 4..cp + 8];
                        let bp0 = cp + 8;
                        let bp1 = cp + csz;
                        if ctyp == b"tfhd" && bp0 + 8 <= bp1 {
                            let flags = rd_u32_be(seg, bp0) & 0x00FF_FFFF;
                            let mut o = bp0 + 8;
                            if (flags & 0x000001) != 0 { o += 8; }
                            if (flags & 0x000002) != 0 { o += 4; }
                            if (flags & 0x000008) != 0 && o + 4 <= bp1 {
                                let d = rd_u32_be(seg, o);
                                if d > 0 { dur = d; }
                            }
                        } else if ctyp == b"trun" && bp0 + 8 <= bp1 {
                            let flags = rd_u32_be(seg, bp0) & 0x00FF_FFFF;
                            let count = rd_u32_be(seg, bp0 + 4);
                            let mut o = bp0 + 8;
                            if (flags & 0x000001) != 0 { o += 4; }
                            if (flags & 0x000004) != 0 { o += 4; }
                            if count > 0 && (flags & 0x000100) != 0 && o + 4 <= bp1 {
                                let d = rd_u32_be(seg, o);
                                if d > 0 { dur = d; }
                            }
                        }
                        cp += csz;
                    }
                }
                tp += tsz;
            }
            break;
        }
        pos += sz;
    }
    if dur > 0 {
        let fps = ((init.timescale as u64) + (dur as u64 / 2)) / (dur as u64);
        if (15..=60).contains(&fps) {
            return Some(fps);
        }
    }
    None
}

/// Build an initial `ParsedVideo` from demuxed HLS (MPEG-TS or fMP4/CMAF) Annex-B frames.
pub fn build_hls_parsed_video(
    frames: Vec<(usize, usize)>,
    keyframes: Vec<usize>,
    width: usize,
    height: usize,
    fps_num: u64,
    is_fmp4: bool,
) -> ParsedVideo {
    let w = if width > 0 { width } else { 1920 };
    let h = if height > 0 {
        height
    } else if w == 1920 {
        1080
    } else {
        (w * 9) / 16
    };
    ParsedVideo {
        container: if is_fmp4 { "HLS/fMP4" } else { "HLS/TS" },
        codec: VideoCodec::H264,
        frames,
        h264_extradata: Vec::new(),
        h264_nal_len_size: 0,
        h264_keyframes: keyframes,
        width: w,
        height: h,
        fps_num: fps_num.clamp(15, 60),
        fps_den: 1,
        audio: None,
    }
}
