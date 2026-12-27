use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::{Mutex, Once};

use crate::{ac97, fat32, fb, interrupts, mouse, ramfs};

static ACTIVE: AtomicBool = AtomicBool::new(false);

pub use crate::codecs::mp4::decode_aac_to_pcm;
use crate::codecs::avi::{decode_jpeg_frame, parse_video};
use crate::codecs::mkv::{
    MkvAudioCodec, StreamingMkv, try_open_arnsfs_streaming_mkv, try_open_http_streaming_mkv,
    try_open_ntfs_streaming_mkv,
};
use crate::codecs::mp4::{
    AudioTrack, StreamBackend, VideoCodec, avcc_sample_to_annex_b, avcc_sample_to_annex_b_into,
    build_aac_wav_from_chunk_stream, build_mp3_from_offset, build_wav_bytes, build_wav_from_offset,
    try_open_http_mp4, try_open_streaming_mp4, try_open_streaming_mp4_ntfs,
};

/// Precomputed 10-bit SMPTE ST.2084 (PQ) EOTF -> linear luminance + linear -> sRGB gamma LUTs
/// for cinema-grade, zero-`powf`-per-pixel HDR10 BT.2020 -> SDR Rec.709 tone-mapping!
struct HdrLuts {
    pq_to_lin: [f32; 1024],
    lin_to_srgb: [u8; 4096],
}

static HDR_LUTS: Once<HdrLuts> = Once::new();

fn hdr_luts() -> &'static HdrLuts {
    HDR_LUTS.call_once(|| {
        const M1: f32 = 2610.0 / 16384.0;
        const M2: f32 = 2523.0 / 32.0;
        const C1: f32 = 3424.0 / 4096.0;
        const C2: f32 = 2413.0 / 128.0;
        const C3: f32 = 2392.0 / 128.0;
        // Scale 10,000-nit PQ peak relative to 203-nit SDR reference white (~49.26x)
        const PQ_SCALE: f32 = 10000.0 / 203.0;

        let mut pq_to_lin = [0.0f32; 1024];
        for i in 0..1024 {
            let n = (i as f32) / 1023.0;
            let np = libm::powf(n, 1.0 / M2);
            let num = (np - C1).max(0.0);
            let den = (C2 - C3 * np).max(1e-6);
            pq_to_lin[i] = libm::powf(num / den, 1.0 / M1) * PQ_SCALE;
        }

        let mut lin_to_srgb = [0u8; 4096];
        for i in 0..4096 {
            let x = (i as f32) / 4095.0;
            let s = if x <= 0.0031308 {
                12.92 * x
            } else {
                1.055 * libm::powf(x, 1.0 / 2.4) - 0.055
            };
            lin_to_srgb[i] = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        HdrLuts { pq_to_lin, lin_to_srgb }
    })
}

#[inline]
fn tonemap_hdr10_bt2020_pixel(y10: i32, cb10: i32, cr10: i32, luts: &HdrLuts) -> (u32, u32, u32) {
    // Limited-range 10-bit BT.2020 YCbCr -> non-linear R'G'B' [0..1]
    let y = ((y10 - 64) as f32) * (1.0 / 876.0);
    let cb = ((cb10 - 512) as f32) * (1.0 / 896.0);
    let cr = ((cr10 - 512) as f32) * (1.0 / 896.0);

    let r_p = (y + 1.4746 * cr).clamp(0.0, 1.0);
    let g_p = (y - 0.16455 * cb - 0.57135 * cr).clamp(0.0, 1.0);
    let b_p = (y + 1.8814 * cb).clamp(0.0, 1.0);

    // PQ EOTF lookup (10-bit) -> linear BT.2020 light
    let r_lin2020 = luts.pq_to_lin[(r_p * 1023.0) as usize];
    let g_lin2020 = luts.pq_to_lin[(g_p * 1023.0) as usize];
    let b_lin2020 = luts.pq_to_lin[(b_p * 1023.0) as usize];

    // BT.2020 -> BT.709 linear gamut conversion
    let r_lin = (1.6605 * r_lin2020 - 0.5876 * g_lin2020 - 0.0728 * b_lin2020).max(0.0);
    let g_lin = (-0.1246 * r_lin2020 + 1.1329 * g_lin2020 - 0.0083 * b_lin2020).max(0.0);
    let b_lin = (-0.0182 * r_lin2020 - 0.1006 * g_lin2020 + 1.1187 * b_lin2020).max(0.0);

    // ACES filmic tone-mapping curve (preserves highlights & contrast)
    #[inline]
    fn aces(x: f32) -> f32 {
        let a = 2.51;
        let b = 0.03;
        let c = 2.43;
        let d = 0.59;
        let e = 0.14;
        ((x * (a * x + b)) / (x * (c * x + d) + e)).clamp(0.0, 1.0)
    }

    let r_tm = aces(r_lin);
    let g_tm = aces(g_lin);
    let b_tm = aces(b_lin);

    (
        luts.lin_to_srgb[(r_tm * 4095.0) as usize] as u32,
        luts.lin_to_srgb[(g_tm * 4095.0) as usize] as u32,
        luts.lin_to_srgb[(b_tm * 4095.0) as usize] as u32,
    )
}
/// `rusty_h264::Decoder` uses a `no_std` single-threaded `RefCell` shim internally;
/// it is exclusively owned inside `STATE: Mutex<Option<VideoState>>` and never shared.
struct SendH264Decoder(rusty_h264::Decoder);
unsafe impl Send for SendH264Decoder {}


enum HlsBgFetch {
    Idle,
    VideoPl(crate::http::IncrementalHttpsFetch),
    VideoSeg(crate::http::IncrementalHttpsFetch),
    AudioPl(crate::http::IncrementalHttpsFetch),
    AudioSeg(crate::http::IncrementalHttpsFetch),
}

struct HlsLiveState {
    media_url: String,
    audio_playlist_url: Option<String>,
    origin: Option<String>,
    referer: Option<String>,
    video_fmp4: Option<arns_media::hls::Fmp4Init>,
    audio_fmp4: Option<arns_media::hls::Fmp4Init>,
    seen_segments: Vec<String>,
    seen_audio_segments: Vec<String>,
    is_vod: bool,
    last_poll_tick: u64,
    audio_started: bool,
    bg_fetch: HlsBgFetch,
}

struct VideoState {
    filename: String,
    container: &'static str,
    codec: VideoCodec,
    raw: Vec<u8>,
    stream_src: Option<StreamBackend>,
    mkv_stream: Option<StreamingMkv>,
    hls: Option<HlsLiveState>,
    stream_file_len: usize,
    stream_cache_off: usize,
    stream_cache: Vec<u8>,
    frames: Vec<(usize, usize)>, // (offset, len) in `raw` or `stream_src`
    mpeg_dec: Option<plmpeg::Decoder>,
    mpeg_push_idx: usize,
    mpeg_seq_hdr: Vec<u8>,
    h264_dec: Option<SendH264Decoder>,
    h265_dec: Option<rusty_h265::Decoder>,
    ac3_dec: Option<oxideav_ac3::Ac3StereoDecoder>,
    mkv_pcm_scratch: Vec<i16>,
    mkv_aud_bytes: u64,
    mkv_aud_pkts: u64,
    mkv_bg_fetch: Option<(usize, crate::http::IncrementalHttpRange)>,
    h264_extradata: Vec<u8>,   // Annex-B SPS + PPS (or VPS + SPS + PPS for HEVC)
    h264_nal_len_size: usize,  // 0 = Annex-B, 1..=4 = MP4 length-prefixed AVCC/HVCC
    h264_keyframes: Vec<usize>,
    h264_primed: bool,
    h264_decode_idx: usize,
    h264_gop: u32,
    h264_reorder: Vec<(u32, i32, rusty_h264::YuvFrame)>,
    h264_au_buf: Vec<u8>,
    last_yuv: Option<rusty_h264::YuvFrame>,
    last_hevc: Option<rusty_h265::Frame>,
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
    hdr_tonemap: bool,
    fast_hevc_lf: bool,
    dirty: bool,
    prev_mouse_left: bool,
    // Stats
    frames_rendered: u64,
    frames_decoded: u64,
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

pub fn uses_net() -> bool {
    is_active()
}

/// Public helper: decode `.aac` (ADTS) or `.m4a`/`.mp4` AAC audio and start background AC'97 playback.
pub fn start_aac_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    let (sr, ch, pcm) = decode_aac_to_pcm(data)?;
    let wav = build_wav_bytes(sr, ch, &pcm);
    ac97::start_wav_bg(name, &wav)
}

fn sync_audio_to_frame(st: &VideoState, frame_idx: usize) {
    if st.hls.is_some() {
        return;
    }
    ac97::stop();
    if st.paused || !ac97::is_present() {
        return;
    }
    let Some(ref aud) = st.audio else {
        return;
    };
    if aud.is_aac {
        let total_f = st.frames.len().max(1) as u64;
        let start_chunk = ((aud.chunks.len() as u64) * (frame_idx as u64) / total_f) as usize;
        if let Some(wav) = build_aac_wav_from_chunk_stream(st.stream_src.as_ref(), &st.raw, aud, start_chunk) {
            let _ = ac97::start_wav_bg_quiet(&st.filename, &wav);
        }
    } else if aud.is_mp3 {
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

fn h264_yuv_to_rgb(frame: &rusty_h264::YuvFrame, out: &mut Vec<u8>) {
    let w = frame.width;
    let h = frame.height;
    let needed = w * h * 3;
    if out.len() != needed {
        out.resize(needed, 0);
    }
    let cw = (w + 1) / 2;
    let y_data = &frame.y;
    let u_data = &frame.u;
    let v_data = &frame.v;
    if y_data.len() < w * h || u_data.len() < cw * ((h + 1) / 2) || v_data.len() < cw * ((h + 1) / 2) {
        return;
    }

    for y in 0..h {
        let y_row = y * w;
        let c_row = (y >> 1) * cw;
        let dst_row = y * w * 3;
        for x in 0..w {
            let yv = y_data[y_row + x] as i32 - 16;
            let cx = x >> 1;
            let cb = u_data[c_row + cx] as i32 - 128;
            let cr = v_data[c_row + cx] as i32 - 128;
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

fn annex_b_has_idr(au: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 4 <= au.len() {
        if au[i] == 0 && au[i + 1] == 0 {
            if au[i + 2] == 1 && i + 3 < au.len() {
                if (au[i + 3] & 0x1F) == 5 {
                    return true;
                }
                i += 3;
                continue;
            } else if au[i + 2] == 0 && au[i + 3] == 1 && i + 4 < au.len() {
                if (au[i + 4] & 0x1F) == 5 {
                    return true;
                }
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    false
}

/// Returns true if the Annex-B access unit contains only disposable non-reference VCL slices
/// (`nal_ref_idc == 0` and `nal_type == 1`), which can be safely skipped when falling behind
/// with zero reference-picture corruption (same strategy as VLC/mpv/FFmpeg `-skip_frame nonref`).
fn annex_b_is_disposable_nonref(au: &[u8]) -> bool {
    let mut i = 0usize;
    let mut saw_vcl = false;
    while i + 4 <= au.len() {
        if au[i] == 0 && au[i + 1] == 0 {
            let nb = if au[i + 2] == 1 && i + 3 < au.len() {
                i += 3;
                au[i]
            } else if au[i + 2] == 0 && au[i + 3] == 1 && i + 4 < au.len() {
                i += 4;
                au[i]
            } else {
                i += 1;
                continue;
            };
            let ntype = nb & 0x1F;
            let nri = (nb >> 5) & 0x03;
            if matches!(ntype, 1..=5) {
                saw_vcl = true;
                if nri != 0 || ntype != 1 {
                    return false;
                }
            }
            continue;
        }
        i += 1;
    }
    saw_vcl
}

/// Push one H.264 access unit into the decoder and buffer `(gop, poc, YuvFrame)` for B-frame reordering.
/// If `*skip_budget > 0` and the AU is a disposable non-reference B-frame (`nal_ref_idc == 0`),
/// skip decoding it completely (0 ms cost, zero artifacts) and decrement `*skip_budget` so we
/// catch up cleanly without ever overshooting the timeline!
fn fetch_sample_into_au(st: &mut VideoState, off: usize, len: usize, prime: bool) -> bool {
    if let Some(ref backend) = st.stream_src {
        if off < st.stream_cache_off || off + len > st.stream_cache_off + st.stream_cache.len() {
            let want = (2 * 1024 * 1024).max(len);
            let Some(buf) = backend.read_slice(off, want) else {
                return false;
            };
            st.stream_cache = buf;
            st.stream_cache_off = off;
        }
        let rel = off - st.stream_cache_off;
        if rel + len > st.stream_cache.len() {
            return false;
        }
        avcc_sample_to_annex_b_into(
            &st.stream_cache[rel..rel + len],
            st.h264_nal_len_size,
            &st.h264_extradata,
            prime,
            &mut st.h264_au_buf,
        );
        true
    } else {
        if off + len > st.raw.len() {
            return false;
        }
        avcc_sample_to_annex_b_into(
            &st.raw[off..off + len],
            st.h264_nal_len_size,
            &st.h264_extradata,
            prime,
            &mut st.h264_au_buf,
        );
        true
    }
}

fn push_next_h264_au(st: &mut VideoState, skip_budget: &mut usize) -> bool {
    if st.h264_decode_idx >= st.frames.len() {
        return false;
    }
    let (off, len) = st.frames[st.h264_decode_idx];
    st.h264_decode_idx += 1;
    let prime = !st.h264_primed;
    if !fetch_sample_into_au(st, off, len, prime) {
        return false;
    }
    st.h264_primed = true;
    if *skip_budget > 0 && annex_b_is_disposable_nonref(&st.h264_au_buf) {
        *skip_budget -= 1;
        return false;
    }
    let is_idr = annex_b_has_idr(&st.h264_au_buf);
    if is_idr && (!st.h264_reorder.is_empty() || st.h264_decode_idx > 1) {
        st.h264_gop = st.h264_gop.wrapping_add(1);
    }
    let Some(ref mut dec) = st.h264_dec else {
        return false;
    };
    if let Ok(Some(frame)) = dec.0.decode(&st.h264_au_buf) {
        let poc = dec.0.last_poc();
        st.h264_reorder.push((st.h264_gop, poc, frame));
        return true;
    }
    false
}

/// Pop the next H.264 `YuvFrame` in exact display order (zero RGB conversion!).
fn pop_next_h264_yuv(st: &mut VideoState, skip_budget: &mut usize) -> Option<rusty_h264::YuvFrame> {
    const REORDER_DEPTH: usize = 6;
    while st.h264_reorder.len() < REORDER_DEPTH && st.h264_decode_idx < st.frames.len() {
        let _ = push_next_h264_au(st, skip_budget);
    }
    if st.h264_reorder.is_empty() {
        return None;
    }
    let mut best_i = 0usize;
    let mut best_key = (st.h264_reorder[0].0, st.h264_reorder[0].1);
    for i in 1..st.h264_reorder.len() {
        let k = (st.h264_reorder[i].0, st.h264_reorder[i].1);
        if k < best_key {
            best_key = k;
            best_i = i;
        }
    }
    let (_, _, frame) = st.h264_reorder.swap_remove(best_i);
    if st.width == 0 || st.height == 0 {
        st.width = frame.width;
        st.height = frame.height;
    }
    Some(frame)
}

/// Decode and store the next H.264 frame in exact display order (zero-copy YUV -> direct scaled blit in render()).
fn decode_next_h264_display_frame(st: &mut VideoState) -> bool {
    let mut zero = 0usize;
    if let Some(frame) = pop_next_h264_yuv(st, &mut zero) {
        st.last_w = frame.width;
        st.last_h = frame.height;
        st.last_yuv = Some(frame);
        true
    } else {
        false
    }
}

fn seek_h264_to_frame(st: &mut VideoState, target: usize) {
    st.h264_dec = Some(SendH264Decoder(rusty_h264::Decoder::new()));
    st.h264_primed = false;
    st.h264_reorder.clear();
    st.h264_gop = 0;
    let key_idx = if !st.h264_keyframes.is_empty() {
        let mut k = 0usize;
        for &kf in &st.h264_keyframes {
            if kf <= target {
                k = kf;
            } else {
                break;
            }
        }
        k
    } else {
        0
    };
    st.h264_decode_idx = key_idx;
    let steps = target.saturating_sub(key_idx).min(90);
    let mut final_frame = None;
    let mut seek_budget = steps;
    for _ in 0..=steps {
        if let Some(f) = pop_next_h264_yuv(st, &mut seek_budget) {
            final_frame = Some(f);
        } else {
            break;
        }
    }
    if let Some(f) = final_frame {
        st.last_w = f.width;
        st.last_h = f.height;
        st.last_yuv = Some(f);
    }
    st.last_decoded = Some(target);
}

fn hevc_frame_to_rgb(frame: &rusty_h265::Frame, out: &mut Vec<u8>) {
    let p = &frame.picture;
    let (cx, cy, w, h) = p.crop;
    if w == 0 || h == 0 {
        return;
    }
    let needed = w * h * 3;
    if out.len() != needed {
        out.resize(needed, 0);
    }
    let y_shift = p.bit_depth_luma.saturating_sub(8);
    let c_shift = p.bit_depth_chroma.saturating_sub(8);
    let (sw, sh) = match p.chroma_format_idc {
        1 => (2usize, 2usize),
        2 => (2usize, 1usize),
        _ => (1usize, 1usize),
    };
    let yp = &p.planes[0];
    let up = &p.planes[1];
    let vp = &p.planes[2];
    let mono = p.chroma_format_idc == 0 || up.data.is_empty() || vp.data.is_empty();
    for y in 0..h {
        let y_row = (cy + y) * yp.stride + cx;
        let c_row_y = (cy + y) / sh;
        let dst_row = y * w * 3;
        for x in 0..w {
            let yv = ((yp.data[y_row + x] >> y_shift) as i32) - 16;
            let (cb, cr) = if mono {
                (0i32, 0i32)
            } else {
                let c_off = c_row_y * up.stride + (cx + x) / sw;
                (
                    ((up.data[c_off] >> c_shift) as i32) - 128,
                    ((vp.data[c_off] >> c_shift) as i32) - 128,
                )
            };
            let c298 = 298 * yv + 128;
            let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u8;
            let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u8;
            let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u8;
            let q = dst_row + x * 3;
            out[q] = r;
            out[q + 1] = g;
            out[q + 2] = b;
        }
    }
}

fn drain_mkv_audio(st: &mut VideoState) {
    let Some(ref mut mst) = st.mkv_stream else { return };
    if matches!(mst.audio_codec, MkvAudioCodec::Ac3 | MkvAudioCodec::Eac3) {
        let Some(ref mut dec) = st.ac3_dec else { return };
        for _ in 0..8 {
            let Some(pkt) = mst.pop_audio_packet() else { break };
            let pkt_len = pkt.len() as u64;
            st.mkv_pcm_scratch.clear();
            if let Some(_sr) = dec.decode_frame_stereo(&pkt, &mut st.mkv_pcm_scratch) {
                st.mkv_aud_bytes = st.mkv_aud_bytes.saturating_add(pkt_len);
                st.mkv_aud_pkts = st.mkv_aud_pkts.saturating_add(1);
                if !st.mkv_pcm_scratch.is_empty() {
                    ac97::push_live_pcm_48k_capped(&st.mkv_pcm_scratch, 1_152_000);
                }
            }
            ac97::poll();
        }
    }
}

fn step_mkv_bg_prefetch(st: &mut VideoState, max_packets: usize) {
    if !st.filename.starts_with("http://") {
        return;
    }
    if st.mkv_bg_fetch.is_none() {
        let req = st.mkv_stream.as_ref().and_then(|m| m.prefetch_request());
        if let Some((off, len)) = req {
            if let Some(f) = crate::http::IncrementalHttpRange::start(&st.filename, off, len) {
                st.mkv_bg_fetch = Some((off, f));
            }
        }
    }
    if let Some((off, ref mut f)) = st.mkv_bg_fetch {
        match f.step(max_packets) {
            crate::http::FetchStep::Pending => {}
            crate::http::FetchStep::Done(body) => {
                if let Some(ref mut mst) = st.mkv_stream {
                    mst.install_prefetch(off, body);
                }
                st.mkv_bg_fetch = None;
            }
            crate::http::FetchStep::Failed => {
                st.mkv_bg_fetch = None;
            }
        }
    }
}

/// If the active MKV window is almost exhausted and a background prefetch is already in flight,
/// finish draining it cleanly instead of letting `ensure_window` open a competing TCP socket.
fn finish_mkv_bg_if_near_end(st: &mut VideoState) {
    let near_end = st
        .mkv_stream
        .as_ref()
        .map(|m| m.win_remaining() < 512 * 1024)
        .unwrap_or(false);
    if near_end && st.mkv_bg_fetch.is_some() {
        let start = interrupts::ticks();
        while st.mkv_bg_fetch.is_some()
            && interrupts::ticks().wrapping_sub(start) < interrupts::TIMER_HZ * 2
        {
            ac97::poll();
            step_mkv_bg_prefetch(st, 512);
        }
    }
}

fn seek_mkv_to_secs(st: &mut VideoState, target_secs: u64) {
    st.mkv_bg_fetch = None;
    let Some(ref mut mst) = st.mkv_stream else { return };
    let clamped = if mst.duration_secs > 0 {
        target_secs.min(mst.duration_secs.saturating_sub(1))
    } else {
        target_secs
    };
    if !mst.seek_to_secs(clamped) {
        return;
    }
    let has_ac3 = matches!(mst.audio_codec, MkvAudioCodec::Ac3 | MkvAudioCodec::Eac3);
    if st.codec == VideoCodec::H265 {
        let mut d = rusty_h265::Decoder::new();
        d.skip_nonref_loop_filter = st.fast_hevc_lf;
        st.h265_dec = Some(d);
    } else if st.codec == VideoCodec::H264 {
        st.h264_dec = Some(SendH264Decoder(rusty_h264::Decoder::new()));
        st.h264_reorder.clear();
    }
    if let Some(ref mut adec) = st.ac3_dec {
        adec.reset();
    }
    st.h264_primed = false;
    st.last_decoded = None;
    st.play_start_tick = interrupts::ticks();
    st.play_start_frame = st.cur_frame;
    if has_ac3 {
        ac97::start_live_stream(&st.filename);
    }
    // Decode first frame at the new Cue position immediately
    if st.codec == VideoCodec::H265 {
        let _ = decode_next_h265_display_frame(st);
    }
    drain_mkv_audio(st);
    st.dirty = true;
}

fn pop_next_h265_frame(st: &mut VideoState) -> Option<rusty_h265::Frame> {
    for _ in 0..16 {
        let next_res = st.h265_dec.as_mut()?.next_frame();
        match next_res {
            Ok(frame) => {
                if st.width == 0 || st.height == 0 {
                    st.width = frame.width;
                    st.height = frame.height;
                }
                return Some(frame);
            }
            Err(rusty_h265::Error::Again) => {
                if st.mkv_stream.is_some() {
                    let pkt = st.mkv_stream.as_mut()?.next_video_packet();
                    if let Some(pkt) = pkt {
                        let prime = !st.h264_primed;
                        avcc_sample_to_annex_b_into(
                            &pkt,
                            st.h264_nal_len_size,
                            &st.h264_extradata,
                            prime,
                            &mut st.h264_au_buf,
                        );
                        st.h264_primed = true;
                        let _ = st.h265_dec.as_mut()?.push_annexb(&st.h264_au_buf, None);
                    } else {
                        let dec = st.h265_dec.as_mut()?;
                        dec.flush();
                        return dec.next_frame().ok();
                    }
                } else if st.h264_decode_idx < st.frames.len() {
                    let (off, len) = st.frames[st.h264_decode_idx];
                    st.h264_decode_idx += 1;
                    let prime = !st.h264_primed;
                    if !fetch_sample_into_au(st, off, len, prime) {
                        return None;
                    }
                    st.h264_primed = true;
                    let _ = st.h265_dec.as_mut()?.push_annexb(&st.h264_au_buf, None);
                } else {
                    let dec = st.h265_dec.as_mut()?;
                    dec.flush();
                    return dec.next_frame().ok();
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn decode_next_h265_display_frame(st: &mut VideoState) -> bool {
    if let Some(frame) = pop_next_h265_frame(st) {
        st.last_w = frame.width;
        st.last_h = frame.height;
        st.last_hevc = Some(frame);
        true
    } else {
        false
    }
}

fn seek_h265_to_frame(st: &mut VideoState, target: usize) {
    st.h265_dec = Some(rusty_h265::Decoder::new());
    st.h264_primed = false;
    let key_idx = if !st.h264_keyframes.is_empty() {
        let mut k = 0usize;
        for &kf in &st.h264_keyframes {
            if kf <= target {
                k = kf;
            } else {
                break;
            }
        }
        k
    } else {
        0
    };
    st.h264_decode_idx = key_idx;
    let steps = target.saturating_sub(key_idx).min(90);
    let mut final_frame = None;
    for _ in 0..=steps {
        if let Some(f) = pop_next_h265_frame(st) {
            final_frame = Some(f);
        } else {
            break;
        }
    }
    if let Some(f) = final_frame {
        st.last_w = f.width;
        st.last_h = f.height;
        st.last_hevc = Some(f);
    }
    st.last_decoded = Some(target);
}

/// Public helper for ArnsMPEG: decode a single frame from MP4 / H.264 / AVI / MPEG-1 into RGB24.
pub fn decode_video_frame_rgb(data: &[u8], frame_idx: usize) -> Result<(usize, usize, Vec<u8>), &'static str> {
    let parsed = parse_video(data)?;
    if parsed.frames.is_empty() {
        return Err("Video contains no frames");
    }
    let target = frame_idx.min(parsed.frames.len() - 1);
    match parsed.codec {
        VideoCodec::H264 => {
            let mut dec = rusty_h264::Decoder::new();
            let key_idx = parsed
                .h264_keyframes
                .iter()
                .copied()
                .take_while(|&k| k <= target)
                .last()
                .unwrap_or(0);
            let mut last: Option<rusty_h264::YuvFrame> = None;
            let end = (key_idx + target.saturating_sub(key_idx).min(90)).min(parsed.frames.len() - 1);
            for i in key_idx..=end {
                let (off, len) = parsed.frames[i];
                let au = avcc_sample_to_annex_b(
                    &data[off..off + len],
                    parsed.h264_nal_len_size,
                    &parsed.h264_extradata,
                    i == key_idx,
                );
                if let Ok(Some(f)) = dec.decode(&au) {
                    last = Some(f);
                }
            }
            let f = last.ok_or("Failed to decode H.264 frame")?;
            let mut rgb = Vec::new();
            h264_yuv_to_rgb(&f, &mut rgb);
            Ok((f.width, f.height, rgb))
        }
        VideoCodec::H265 => {
            let mut dec = rusty_h265::Decoder::new();
            let key_idx = parsed
                .h264_keyframes
                .iter()
                .copied()
                .take_while(|&k| k <= target)
                .last()
                .unwrap_or(0);
            let mut last: Option<rusty_h265::Frame> = None;
            let end = (key_idx + target.saturating_sub(key_idx).min(90)).min(parsed.frames.len() - 1);
            for i in key_idx..=end {
                let (off, len) = parsed.frames[i];
                let au = avcc_sample_to_annex_b(
                    &data[off..off + len],
                    parsed.h264_nal_len_size,
                    &parsed.h264_extradata,
                    i == key_idx,
                );
                let _ = dec.push_annexb(&au, None);
                while let Ok(f) = dec.next_frame() {
                    last = Some(f);
                }
            }
            dec.flush();
            while let Ok(f) = dec.next_frame() {
                last = Some(f);
            }
            let f = last.ok_or("Failed to decode H.265/HEVC frame")?;
            let mut rgb = Vec::new();
            hevc_frame_to_rgb(&f, &mut rgb);
            Ok((f.width, f.height, rgb))
        }
        VideoCodec::Mjpeg => {
            let (off, len) = parsed.frames[target];
            decode_jpeg_frame(&data[off..off + len]).ok_or("Failed to decode MJPEG frame")
        }
        VideoCodec::Mpeg1 => {
            let mut dec = plmpeg::Decoder::new();
            let mut push_idx = 0usize;
            let mut decoded = 0usize;
            let mut rgb = Vec::new();
            while decoded <= target {
                match dec.decode() {
                    Ok(plmpeg::DecodeStatus::FrameReady) => {
                        if let Some(f) = dec.frame() {
                            if decoded == target {
                                yuv420_to_rgb(f, &mut rgb);
                                return Ok((f.width, f.height, rgb));
                            }
                            decoded += 1;
                        }
                    }
                    Ok(plmpeg::DecodeStatus::NeedMoreData) => {
                        if push_idx < parsed.frames.len() {
                            let (o, l) = parsed.frames[push_idx];
                            push_idx += 1;
                            let _ = dec.push(&data[o..o + l]);
                        } else {
                            dec.finish();
                        }
                    }
                    _ => break,
                }
            }
            Err("Failed to decode MPEG-1 frame")
        }
    }
}


pub fn start(path: &str) {
    start_internal(path, None, None, None, None, false);
}

pub fn start_with_headers(path: &str, origin: Option<&str>, referer: Option<&str>) {
    start_internal(path, None, None, origin, referer, false);
}

pub fn start_from_gui(path: &str) {
    start_internal(path, None, None, None, None, true);
}

pub fn start_in_fat32(display_name: &str, fat_path: &str) {
    start_internal(display_name, Some(fat_path), None, None, None, false);
}

pub fn start_in_ntfs(display_name: &str, ntfs_path: &str) {
    start_internal(display_name, None, Some(ntfs_path), None, None, false);
}

fn draw_loading_overlay(filename: &str, stage: &str, pct: usize, detail: &str) {
    fb::with_fb(|f| {
        crate::ui::video::draw_loading_card(
            f,
            "ArnsVideo | Loading Media (not frozen!)",
            filename,
            stage,
            pct,
            detail,
            &crate::ui::TOKYO_NIGHT,
        );
    });
}

fn push_hls_audio_pcm(pcm: &[i16], started: &mut bool) {
    if pcm.is_empty() {
        return;
    }
    if !*started {
        ac97::start_live_stream("HLS Live Audio");
        *started = true;
    }
    // 12 seconds @ 48 kHz stereo = 1,152,000 samples (prevents dropping multi-second HLS segments!)
    ac97::push_live_pcm_48k_capped(pcm, 1_152_000);
    ac97::poll();
}

fn open_hls_live(
    url: &str,
    origin: Option<&str>,
    referer: Option<&str>,
    from_gui: bool,
) -> Result<(Vec<u8>, crate::codecs::mp4::ParsedVideo, HlsLiveState), String> {
    if !from_gui {
        crate::println!("ArnsVideo: Fetching HLS playlist '{}'...", url);
    }
    let body = crate::http::fetch_body_with_headers(url, origin, referer)
        .ok_or_else(|| String::from("Failed to fetch HLS playlist"))?;
    let text = String::from_utf8_lossy(&body).into_owned();
    let kind = arns_media::hls::parse_m3u8(url, &text).map_err(|e| String::from(e))?;

    let (media_url, audio_playlist_url, chosen_w, init_url, segments, is_vod) = match kind {
        arns_media::hls::M3u8Kind::Master { variants, audio_url } => {
            let (vw, best) = arns_media::hls::pick_best_variant(&variants)
                .ok_or_else(|| String::from("No usable HLS stream variant"))?;
            if !from_gui {
                crate::println!(
                    "ArnsVideo: Selected {}p HLS variant ({} variants, audio={})",
                    if vw > 0 { (vw * 9) / 16 } else { 1080 },
                    variants.len(),
                    if audio_url.is_some() { "demuxed AAC" } else { "muxed" }
                );
            }
            let mb = crate::http::fetch_body_with_headers(&best, origin, referer)
                .ok_or_else(|| String::from("Failed to fetch HLS media playlist"))?;
            let mt = String::from_utf8_lossy(&mb).into_owned();
            match arns_media::hls::parse_m3u8(&best, &mt).map_err(|e| String::from(e))? {
                arns_media::hls::M3u8Kind::Media { init_url, segments, is_vod, .. } => {
                    (best, audio_url, vw, init_url, segments, is_vod)
                }
                _ => return Err(String::from("Nested master HLS playlist not supported")),
            }
        }
        arns_media::hls::M3u8Kind::Media { init_url, segments, is_vod, .. } => {
            (url.to_string(), None, 1920, init_url, segments, is_vod)
        }
    };

    // Fetch fMP4/CMAF initialization segment (#EXT-X-MAP) if present
    let mut video_fmp4: Option<arns_media::hls::Fmp4Init> = None;
    if let Some(ref map_url) = init_url {
        if !from_gui {
            crate::println!("ArnsVideo: Fetching fMP4 init segment (#EXT-X-MAP)...");
        }
        if let Some(init_bytes) = crate::http::fetch_body_with_headers(map_url, origin, referer) {
            let parsed_init = arns_media::hls::parse_fmp4_init(&init_bytes);
            if !from_gui {
                crate::println!(
                    "ArnsVideo: fMP4 video init {}x{} (avcC={} B)",
                    parsed_init.width,
                    parsed_init.height,
                    parsed_init.avcc_extradata.len()
                );
            }
            video_fmp4 = Some(parsed_init);
        }
    }

    let mut raw = Vec::new();
    let mut frames = Vec::new();
    let mut keyframes = Vec::new();
    let mut seen = Vec::new();
    let mut seen_aud = Vec::new();
    let mut muxed_adts = Vec::new();
    let mut audio_started = false;
    let mut audio_fmp4: Option<arns_media::hls::Fmp4Init> = None;
    let mut detected_fps: u64 = 30;

    let start_idx = if is_vod { 0 } else { segments.len().saturating_sub(2) };
    let end_idx = (start_idx + 2).min(segments.len());

    // Mark all earlier live segments as seen so poll_hls_next_segment never rolls back in time!
    for old_seg in &segments[..start_idx] {
        seen.push(old_seg.clone());
    }

    for seg_url in &segments[start_idx..end_idx] {
        if !from_gui {
            crate::println!("ArnsVideo: Buffering HLS video segment...");
        }
        if let Some(seg_bytes) = crate::http::fetch_body_with_headers(seg_url, origin, referer) {
            let n = if let Some(ref finit) = video_fmp4 {
                if let Some(fps) = arns_media::hls::detect_fmp4_fps(&seg_bytes, finit) {
                    detected_fps = fps;
                }
                arns_media::hls::demux_fmp4_video_append(
                    &seg_bytes,
                    finit,
                    &mut raw,
                    &mut frames,
                    &mut keyframes,
                )
            } else if arns_media::hls::is_fmp4_segment(&seg_bytes) {
                let finit = arns_media::hls::parse_fmp4_init(&seg_bytes);
                let cnt = arns_media::hls::demux_fmp4_video_append(
                    &seg_bytes,
                    &finit,
                    &mut raw,
                    &mut frames,
                    &mut keyframes,
                );
                video_fmp4 = Some(finit);
                cnt
            } else {
                arns_media::hls::demux_mpeg_ts_append(
                    &seg_bytes,
                    &mut raw,
                    &mut frames,
                    &mut keyframes,
                    &mut muxed_adts,
                )
            };
            if !from_gui {
                crate::println!("ArnsVideo: Demuxed {} H.264 frames ({} KiB)", n, seg_bytes.len() / 1024);
            }
        }
        seen.push(seg_url.clone());
    }

    if !muxed_adts.is_empty() {
        let pcm = arns_media::hls::decode_hls_audio_to_48k_stereo(&muxed_adts);
        push_hls_audio_pcm(&pcm, &mut audio_started);
    } else if let Some(ref aud_pl_url) = audio_playlist_url {
        // Fetch matching segments from separate HLS audio playlist (MPEG-TS or fMP4/CMAF AAC)
        if let Some(ab) = crate::http::fetch_body_with_headers(aud_pl_url, origin, referer) {
            let at = String::from_utf8_lossy(&ab).into_owned();
            if let Ok(arns_media::hls::M3u8Kind::Media {
                init_url: ainit_url,
                segments: aseg,
                is_vod: avod,
                ..
            }) = arns_media::hls::parse_m3u8(aud_pl_url, &at)
            {
                if let Some(ref amap) = ainit_url {
                    if let Some(ib) = crate::http::fetch_body_with_headers(amap, origin, referer) {
                        audio_fmp4 = Some(arns_media::hls::parse_fmp4_init(&ib));
                    }
                }
                let a_start = if avod { 0 } else { aseg.len().saturating_sub(2) };
                let a_end = (a_start + 2).min(aseg.len());
                // Mark earlier live audio segments as seen to prevent audio rollback
                for old_a in &aseg[..a_start] {
                    seen_aud.push(old_a.clone());
                }
                for aurl in &aseg[a_start..a_end] {
                    if let Some(abytes) = crate::http::fetch_body_with_headers(aurl, origin, referer) {
                        let pcm = if let Some(ref af) = audio_fmp4 {
                            arns_media::hls::decode_fmp4_audio_to_48k_stereo(&abytes, af)
                        } else {
                            arns_media::hls::decode_hls_audio_to_48k_stereo(&abytes)
                        };
                        push_hls_audio_pcm(&pcm, &mut audio_started);
                    }
                    seen_aud.push(aurl.clone());
                }
            }
        }
    }

    if frames.is_empty() {
        return Err(String::from("No H.264 video frames found in HLS segments"));
    }

    let (eff_w, eff_h) = if let Some(ref vf) = video_fmp4 {
        (
            if vf.width > 0 { vf.width } else { chosen_w },
            vf.height,
        )
    } else {
        (chosen_w, 0)
    };
    let parsed = arns_media::hls::build_hls_parsed_video(
        frames,
        keyframes,
        eff_w,
        eff_h,
        detected_fps,
        video_fmp4.is_some(),
    );
    let hls_state = HlsLiveState {
        media_url,
        audio_playlist_url,
        origin: origin.map(|s| s.to_string()),
        referer: referer.map(|s| s.to_string()),
        video_fmp4,
        audio_fmp4,
        seen_segments: seen,
        seen_audio_segments: seen_aud,
        is_vod,
        last_poll_tick: interrupts::ticks(),
        audio_started,
        bg_fetch: HlsBgFetch::Idle,
    };
    Ok((raw, parsed, hls_state))
}

/// Advance non-blocking background HLS prefetching by `max_reads` TLS chunks (~2-5 ms)
/// between rendered video frames so multi-megabyte segments download invisibly at 30 FPS!
fn step_hls_bg_fetch(st: &mut VideoState, max_reads: usize) {
    let Some(ref mut hls) = st.hls else { return; };
    let now = interrupts::ticks();
    let low_buf = st.frames.len().saturating_sub(st.h264_decode_idx) < 120;

    let cur = core::mem::replace(&mut hls.bg_fetch, HlsBgFetch::Idle);
    match cur {
        HlsBgFetch::Idle => {
            if low_buf && now.saturating_sub(hls.last_poll_tick) >= (interrupts::TIMER_HZ / 4).max(1) {
                hls.last_poll_tick = now;
                if let Some(f) = crate::http::IncrementalHttpsFetch::start(
                    &hls.media_url,
                    hls.origin.as_deref(),
                    hls.referer.as_deref(),
                ) {
                    hls.bg_fetch = HlsBgFetch::VideoPl(f);
                }
            }
        }
        HlsBgFetch::VideoPl(mut f) => match f.step(max_reads) {
            crate::http::FetchStep::Pending => {
                hls.bg_fetch = HlsBgFetch::VideoPl(f);
            }
            crate::http::FetchStep::Done(body) => {
                let text = String::from_utf8_lossy(&body).into_owned();
                if let Ok(arns_media::hls::M3u8Kind::Media { segments, is_vod, .. }) =
                    arns_media::hls::parse_m3u8(&hls.media_url, &text)
                {
                    hls.is_vod = is_vod;
                    if let Some(seg_url) = segments
                        .iter()
                        .find(|s| !hls.seen_segments.iter().any(|old| old == *s))
                        .cloned()
                    {
                        hls.seen_segments.push(seg_url.clone());
                        if hls.seen_segments.len() > 48 {
                            hls.seen_segments.remove(0);
                        }
                        if let Some(sf) = crate::http::IncrementalHttpsFetch::start(
                            &seg_url,
                            hls.origin.as_deref(),
                            hls.referer.as_deref(),
                        ) {
                            hls.bg_fetch = HlsBgFetch::VideoSeg(sf);
                        }
                    }
                }
            }
            crate::http::FetchStep::Failed => {}
        },
        HlsBgFetch::VideoSeg(mut f) => match f.step(max_reads) {
            crate::http::FetchStep::Pending => {
                hls.bg_fetch = HlsBgFetch::VideoSeg(f);
            }
            crate::http::FetchStep::Done(seg_bytes) => {
                let video_fmp4 = hls.video_fmp4.clone();
                let audio_pl_url = hls.audio_playlist_url.clone();
                let origin = hls.origin.clone();
                let referer = hls.referer.clone();

                let mut muxed_adts = Vec::new();
                if let Some(ref vf) = video_fmp4 {
                    arns_media::hls::demux_fmp4_video_append(
                        &seg_bytes,
                        vf,
                        &mut st.raw,
                        &mut st.frames,
                        &mut st.h264_keyframes,
                    );
                } else {
                    arns_media::hls::demux_mpeg_ts_append(
                        &seg_bytes,
                        &mut st.raw,
                        &mut st.frames,
                        &mut st.h264_keyframes,
                        &mut muxed_adts,
                    );
                }
                ac97::poll();

                if let Some(ref mut hls2) = st.hls {
                    if !muxed_adts.is_empty() {
                        let pcm = arns_media::hls::decode_hls_audio_to_48k_stereo(&muxed_adts);
                        push_hls_audio_pcm(&pcm, &mut hls2.audio_started);
                    } else if let Some(ref a_pl) = audio_pl_url {
                        if let Some(af) = crate::http::IncrementalHttpsFetch::start(
                            a_pl,
                            origin.as_deref(),
                            referer.as_deref(),
                        ) {
                            hls2.bg_fetch = HlsBgFetch::AudioPl(af);
                        }
                    }
                }
            }
            crate::http::FetchStep::Failed => {}
        },
        HlsBgFetch::AudioPl(mut f) => match f.step(max_reads) {
            crate::http::FetchStep::Pending => {
                hls.bg_fetch = HlsBgFetch::AudioPl(f);
            }
            crate::http::FetchStep::Done(ab) => {
                if let Some(ref a_pl) = hls.audio_playlist_url {
                    let at = String::from_utf8_lossy(&ab).into_owned();
                    if let Ok(arns_media::hls::M3u8Kind::Media { segments: aseg, .. }) =
                        arns_media::hls::parse_m3u8(a_pl, &at)
                    {
                        if let Some(next_a) = aseg
                            .iter()
                            .find(|s| !hls.seen_audio_segments.iter().any(|old| old == *s))
                            .cloned()
                        {
                            hls.seen_audio_segments.push(next_a.clone());
                            if hls.seen_audio_segments.len() > 48 {
                                hls.seen_audio_segments.remove(0);
                            }
                            if let Some(af) = crate::http::IncrementalHttpsFetch::start(
                                &next_a,
                                hls.origin.as_deref(),
                                hls.referer.as_deref(),
                            ) {
                                hls.bg_fetch = HlsBgFetch::AudioSeg(af);
                            }
                        }
                    }
                }
            }
            crate::http::FetchStep::Failed => {}
        },
        HlsBgFetch::AudioSeg(mut f) => match f.step(max_reads) {
            crate::http::FetchStep::Pending => {
                hls.bg_fetch = HlsBgFetch::AudioSeg(f);
            }
            crate::http::FetchStep::Done(abytes) => {
                let pcm = if let Some(ref af) = hls.audio_fmp4 {
                    arns_media::hls::decode_fmp4_audio_to_48k_stereo(&abytes, af)
                } else {
                    arns_media::hls::decode_hls_audio_to_48k_stereo(&abytes)
                };
                push_hls_audio_pcm(&pcm, &mut hls.audio_started);
            }
            crate::http::FetchStep::Failed => {}
        },
    }
}

fn poll_hls_next_segment(st: &mut VideoState) -> bool {
    let now = interrupts::ticks();
    let Some(ref mut hls) = st.hls else { return false; };
    if now.saturating_sub(hls.last_poll_tick) < interrupts::TIMER_HZ {
        return false;
    }
    hls.last_poll_tick = now;

    let media_url = hls.media_url.clone();
    let audio_pl_url = hls.audio_playlist_url.clone();
    let origin = hls.origin.clone();
    let referer = hls.referer.clone();
    let video_fmp4 = hls.video_fmp4.clone();
    let audio_fmp4 = hls.audio_fmp4.clone();

    let Some(body) = crate::http::fetch_body_quiet(&media_url, origin.as_deref(), referer.as_deref()) else {
        return false;
    };
    let text = String::from_utf8_lossy(&body).into_owned();
    let Ok(arns_media::hls::M3u8Kind::Media { segments, is_vod, .. }) =
        arns_media::hls::parse_m3u8(&media_url, &text)
    else {
        return false;
    };
    hls.is_vod = is_vod;

    let next_seg = segments
        .iter()
        .find(|s| !hls.seen_segments.iter().any(|old| old == *s))
        .cloned();
    let Some(seg_url) = next_seg else {
        return false;
    };
    hls.seen_segments.push(seg_url.clone());
    if hls.seen_segments.len() > 32 {
        hls.seen_segments.remove(0);
    }

    let Some(seg_bytes) = crate::http::fetch_body_quiet(&seg_url, origin.as_deref(), referer.as_deref()) else {
        return false;
    };
    ac97::poll();

    if st.raw.len() > 24 * 1024 * 1024 && st.cur_frame + 4 >= st.frames.len() {
        st.raw.clear();
        st.frames.clear();
        st.h264_keyframes.clear();
        st.cur_frame = 0;
        st.play_start_frame = 0;
        st.play_start_tick = interrupts::ticks();
        st.h264_decode_idx = 0;
        st.h264_primed = false;
        st.h264_reorder.clear();
    }

    let mut muxed_adts = Vec::new();
    let added = if let Some(ref vf) = video_fmp4 {
        arns_media::hls::demux_fmp4_video_append(
            &seg_bytes,
            vf,
            &mut st.raw,
            &mut st.frames,
            &mut st.h264_keyframes,
        )
    } else {
        arns_media::hls::demux_mpeg_ts_append(
            &seg_bytes,
            &mut st.raw,
            &mut st.frames,
            &mut st.h264_keyframes,
            &mut muxed_adts,
        )
    };
    ac97::poll();

    // Push live AAC audio for this segment (muxed TS or separate TS/fMP4 audio playlist)
    if let Some(ref mut hls) = st.hls {
        if !muxed_adts.is_empty() {
            let pcm = arns_media::hls::decode_hls_audio_to_48k_stereo(&muxed_adts);
            push_hls_audio_pcm(&pcm, &mut hls.audio_started);
        } else if let Some(ref a_pl) = audio_pl_url {
            if let Some(ab) = crate::http::fetch_body_quiet(a_pl, origin.as_deref(), referer.as_deref()) {
                let at = String::from_utf8_lossy(&ab).into_owned();
                if let Ok(arns_media::hls::M3u8Kind::Media { segments: aseg, .. }) =
                    arns_media::hls::parse_m3u8(a_pl, &at)
                {
                    if let Some(next_a) = aseg
                        .iter()
                        .find(|s| !hls.seen_audio_segments.iter().any(|old| old == *s))
                        .cloned()
                    {
                        hls.seen_audio_segments.push(next_a.clone());
                        if hls.seen_audio_segments.len() > 32 {
                            hls.seen_audio_segments.remove(0);
                        }
                        if let Some(abytes) = crate::http::fetch_body_quiet(&next_a, origin.as_deref(), referer.as_deref()) {
                            let pcm = if let Some(ref af) = audio_fmp4 {
                                arns_media::hls::decode_fmp4_audio_to_48k_stereo(&abytes, af)
                            } else {
                                arns_media::hls::decode_hls_audio_to_48k_stereo(&abytes)
                            };
                            push_hls_audio_pcm(&pcm, &mut hls.audio_started);
                        }
                    }
                }
            }
        }
    }

    added > 0
}

fn start_internal(
    display_name: &str,
    fat_path: Option<&str>,
    ntfs_path: Option<&str>,
    origin: Option<&str>,
    referer: Option<&str>,
    from_gui: bool,
) {
    // Always release any previous video & audio buffers BEFORE allocating a new one!
    ac97::stop();
    ACTIVE.store(false, Ordering::Relaxed);
    *STATE.lock() = None;

    if from_gui {
        draw_loading_overlay(
            display_name,
            "[1/3] Reading video stream from storage (AHCI DMA)...",
            22,
            "Large 1080p/4K files may take a few seconds to buffer into RAM.",
        );
    } else {
        crate::vga_buffer::set_color(crate::vga_buffer::Color::LightCyan, crate::vga_buffer::Color::Black);
        crate::println!("ArnsVideo: Loading '{}' — reading disk & indexing tracks, please wait...", display_name);
        crate::vga_buffer::clear_color();
    }

    // Auto-prefix `http://` for bare `host:port/path` URLs (e.g. `video 10.0.2.2:8000/1`)
    let auto_http_owned;
    let display_name = if fat_path.is_none()
        && ntfs_path.is_none()
        && !display_name.starts_with("http://")
        && !display_name.starts_with("https://")
        && display_name
            .split('/')
            .next()
            .map(|host| host.contains(':') && host.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false))
            .unwrap_or(false)
    {
        auto_http_owned = alloc::format!("http://{}", display_name);
        auto_http_owned.as_str()
    } else {
        display_name
    };

    // Fast zero-RAM Streaming path: HTTP/HTTPS Range stream OR large ArnsFS MP4/MKV (> 32 MiB)!
    let is_http = display_name.starts_with("http://") || display_name.starts_with("https://");
    let mut hls_live_state: Option<HlsLiveState> = None;
    let mut mkv_stream: Option<StreamingMkv> = None;
    let (raw, parsed, stream_src, stream_file_len) = if is_http && display_name.to_ascii_lowercase().contains(".m3u8") {
        if from_gui {
            draw_loading_overlay(
                display_name,
                "[1/3] Connecting to HLS (.m3u8) live stream...",
                35,
                "Fetching playlist and initial MPEG-TS segments...",
            );
        }
        match open_hls_live(display_name, origin, referer, from_gui) {
            Ok((r, p, hs)) => {
                let flen = r.len();
                hls_live_state = Some(hs);
                (r, p, None, flen)
            }
            Err(e) => {
                if !from_gui {
                    crate::println!("ArnsVideo HLS error: {}", e);
                }
                return;
            }
        }
    } else if is_http {
        if from_gui {
            draw_loading_overlay(
                display_name,
                "[1/3] Connecting to HTTP/HTTPS Range media server...",
                35,
                "Probing MP4 moov index over Ethernet (zero full-file download)...",
            );
        } else {
            crate::println!("ArnsVideo: Connecting to '{}' via HTTP Range streaming...", display_name);
        }
        match try_open_http_mp4(display_name) {
            Ok((p, flen)) => {
                let sz_str = crate::shell::fmt_size(flen as u64);
                if from_gui {
                    draw_loading_overlay(
                        display_name,
                        &alloc::format!("[2/3] Streaming {} live over HTTP Range (0 MiB RAM)...", sz_str),
                        78,
                        "MP4 moov index ready — buffering initial 2 MiB window...",
                    );
                } else {
                    crate::println!("ArnsVideo: Streaming {} live over HTTP Range ({} frames)!", sz_str, p.frames.len());
                }
                (Vec::new(), p, Some(StreamBackend::Http(display_name.to_string())), flen)
            }
            Err(e) => {
                // Automatic Zero-RAM Streaming Matroska (`.mkv`) HTTP Range fallback (supports 60+ GB 4K Blu-ray remuxes!)
                if e.contains("missing ftyp") {
                    if !from_gui {
                        crate::println!("ArnsVideo: Detected Matroska (.mkv) stream — opening 0-RAM HTTP Range streamer...");
                    }
                    match try_open_http_streaming_mkv(display_name) {
                        Ok((mst, p, total_len)) => {
                            let tot_sz = crate::shell::fmt_size(total_len as u64);
                            if !from_gui {
                                crate::println!(
                                    "ArnsVideo: Streaming MKV {} ({}x{}, 0 MiB full-file RAM)!",
                                    tot_sz, p.width, p.height
                                );
                            }
                            mkv_stream = Some(mst);
                            (Vec::new(), p, None, total_len)
                        }
                        Err(e2) => {
                            if !from_gui {
                                crate::println!("ArnsVideo HTTP error: {} ({})", e, e2);
                            }
                            return;
                        }
                    }
                } else {
                    if !from_gui {
                        crate::println!("ArnsVideo HTTP error: {}", e);
                    }
                    return;
                }
            }
        }
    } else if fat_path.is_none() && ntfs_path.is_none() {
        if let Some((mst, p, flen)) = try_open_arnsfs_streaming_mkv(display_name) {
            let sz_str = crate::shell::fmt_size(flen as u64);
            if !from_gui {
                crate::println!("ArnsVideo: Streaming MKV {} directly from disk (0 MiB full-file RAM)...", sz_str);
            }
            mkv_stream = Some(mst);
            (Vec::new(), p, None, flen)
        } else if let Some((p, flen)) = try_open_streaming_mp4(display_name) {
            let sz_str = crate::shell::fmt_size(flen as u64);
            if from_gui {
                draw_loading_overlay(
                    display_name,
                    &alloc::format!("[2/3] Streaming {} directly from AHCI disk (0 MiB RAM)...", sz_str),
                    75,
                    "Instant MP4 moov index loaded — zero full-file buffering!",
                );
            } else {
                crate::println!("ArnsVideo: Streaming {} directly from disk (zero full-file RAM buffer)...", sz_str);
            }
            (Vec::new(), p, Some(StreamBackend::ArnsFs(display_name.to_string())), flen)
        } else {
            let Some(r) = ramfs::read(display_name) else {
                if !from_gui {
                    if ramfs::file_size(display_name).is_none() {
                        crate::println!("ArnsVideo: File not found: '{}'", display_name);
                    } else {
                        let (_, free, _) = crate::allocator::stats();
                        crate::println!(
                            "ArnsVideo: Not enough free RAM to buffer '{}' ({} MiB free).",
                            display_name,
                            free / (1024 * 1024)
                        );
                    }
                }
                return;
            };
            let sz_str = crate::shell::fmt_size(r.len() as u64);
            if from_gui {
                draw_loading_overlay(
                    display_name,
                    &alloc::format!("[2/3] Parsing container & indexing frames ({})...", sz_str),
                    68,
                    "Demuxing MP4/AVI/MPG video & audio tracks...",
                );
            } else {
                crate::println!("ArnsVideo: Buffered {} — parsing container & indexing tracks...", sz_str);
            }
            let p = match parse_video(&r) {
                Ok(p) => p,
                Err(e) => {
                    if !from_gui {
                        crate::println!("ArnsVideo error: {}", e);
                    }
                    return;
                }
            };
            let flen = r.len();
            (r, p, None, flen)
        }
    } else if let Some(np) = ntfs_path {
        if let Some((mst, p, flen)) = try_open_ntfs_streaming_mkv(np) {
            let sz_str = crate::shell::fmt_size(flen as u64);
            if !from_gui {
                crate::println!("ArnsVideo: Streaming MKV {} directly from NTFS (0 MiB full-file RAM)...", sz_str);
            }
            mkv_stream = Some(mst);
            (Vec::new(), p, None, flen)
        } else if let Some((p, flen)) = try_open_streaming_mp4_ntfs(np) {
            let sz_str = crate::shell::fmt_size(flen as u64);
            if !from_gui {
                crate::println!("ArnsVideo: Streaming MP4 {} directly from NTFS (0 MiB full-file RAM)...", sz_str);
            }
            (Vec::new(), p, Some(StreamBackend::Ntfs(np.to_string())), flen)
        } else {
            let r = match crate::ntfs::read_file(np) {
                Ok(data) => data,
                Err(e) => {
                    if !from_gui {
                        crate::println!("ArnsVideo: Cannot load '{}' from NTFS ({}).", display_name, e);
                    }
                    return;
                }
            };
            let sz_str = crate::shell::fmt_size(r.len() as u64);
            if !from_gui {
                crate::println!("ArnsVideo: Buffered {} from NTFS — parsing container & indexing tracks...", sz_str);
            }
            let p = match parse_video(&r) {
                Ok(p) => p,
                Err(e) => {
                    if !from_gui {
                        crate::println!("ArnsVideo error: {}", e);
                    }
                    return;
                }
            };
            let flen = r.len();
            (r, p, None, flen)
        }
    } else {
        let Some(r) = fat_path.and_then(|fp| fat32::read_file(fp).ok()) else {
            if !from_gui {
                crate::println!("ArnsVideo: Cannot load '{}' from FAT32.", display_name);
            }
            return;
        };
        let p = match parse_video(&r) {
            Ok(p) => p,
            Err(e) => {
                if !from_gui {
                    crate::println!("ArnsVideo error: {}", e);
                }
                return;
            }
        };
        let flen = r.len();
        (r, p, None, flen)
    };

    if from_gui {
        draw_loading_overlay(
            display_name,
            &alloc::format!(
                "[3/3] Ready: {}x{} ({} frames) — initializing decoder...",
                parsed.width,
                parsed.height,
                parsed.frames.len()
            ),
            95,
            "Launching hardware-accelerated playback...",
        );
    }

    let is_mpeg1 = parsed.codec == VideoCodec::Mpeg1;
    let is_h264 = parsed.codec == VideoCodec::H264;
    let is_h265 = parsed.codec == VideoCodec::H265;
    let seq_hdr = if is_mpeg1 && !parsed.frames.is_empty() {
        let (o0, l0) = parsed.frames[0];
        extract_mpeg1_seq_hdr(&raw[o0..o0 + l0])
    } else {
        Vec::new()
    };

    let fast_hevc_lf = is_h265 && parsed.width >= 2560;
    let h265_dec = if is_h265 {
        let mut d = rusty_h265::Decoder::new();
        d.skip_nonref_loop_filter = fast_hevc_lf;
        Some(d)
    } else {
        None
    };
    let mkv_has_ac3 = mkv_stream
        .as_ref()
        .map(|m| matches!(m.audio_codec, MkvAudioCodec::Ac3 | MkvAudioCodec::Eac3))
        .unwrap_or(false);
    if mkv_has_ac3 {
        ac97::start_live_stream(display_name);
    }

    let mut st = VideoState {
        filename: display_name.to_string(),
        container: parsed.container,
        codec: parsed.codec,
        raw,
        stream_src,
        mkv_stream,
        hls: hls_live_state,
        stream_file_len,
        stream_cache_off: 0,
        stream_cache: Vec::new(),
        frames: parsed.frames,
        mpeg_dec: if is_mpeg1 { Some(plmpeg::Decoder::new()) } else { None },
        mpeg_push_idx: 0,
        mpeg_seq_hdr: seq_hdr,
        h264_dec: if is_h264 { Some(SendH264Decoder(rusty_h264::Decoder::new())) } else { None },
        h265_dec,
        ac3_dec: if mkv_has_ac3 { Some(oxideav_ac3::Ac3StereoDecoder::new()) } else { None },
        mkv_pcm_scratch: Vec::with_capacity(4096),
        mkv_aud_bytes: 0,
        mkv_aud_pkts: 0,
        mkv_bg_fetch: None,
        h264_extradata: parsed.h264_extradata,
        h264_nal_len_size: parsed.h264_nal_len_size,
        h264_keyframes: parsed.h264_keyframes,
        h264_primed: false,
        h264_decode_idx: 0,
        h264_gop: 0,
        h264_reorder: Vec::with_capacity(8),
        h264_au_buf: Vec::with_capacity(64 * 1024),
        last_yuv: None,
        last_hevc: None,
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
        hdr_tonemap: true,
        fast_hevc_lf,
        dirty: true,
        prev_mouse_left: false,
        frames_rendered: 0,
        frames_decoded: 0,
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
    } else if st.codec == VideoCodec::H264 {
        if decode_next_h264_display_frame(&mut st) {
            st.last_decoded = Some(0);
        }
    } else if st.codec == VideoCodec::H265 {
        if decode_next_h265_display_frame(&mut st) {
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
    } else if st.codec == VideoCodec::H264 {
        seek_h264_to_frame(st, next);
    } else if st.codec == VideoCodec::H265 {
        seek_h265_to_frame(st, next);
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
        DecodedKey::Unicode('t') | DecodedKey::Unicode('T') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.hdr_tonemap = !st.hdr_tonemap;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fast_hevc_lf = !st.fast_hevc_lf;
                if let Some(ref mut dec) = st.h265_dec {
                    dec.skip_nonref_loop_filter = st.fast_hevc_lf;
                }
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
            if let Some(ref mst) = st.mkv_stream {
                let cur_s = (mst.cur_time_ms / 1000) as isize;
                let next_s = (cur_s + delta_secs).max(0) as u64;
                seek_mkv_to_secs(st, next_s);
            } else {
                let delta_frames = delta_secs * ((st.fps_num / st.fps_den.max(1)).max(1) as isize);
                let max_f = st.frames.len().saturating_sub(1) as isize;
                let next = (st.cur_frame as isize + delta_frames).clamp(0, max_f) as usize;
                seek_to_frame(st, next);
            }
        }
    } else if let Some(pct) = seek_pct {
        if let Some(st) = STATE.lock().as_mut() {
            if let Some(ref mst) = st.mkv_stream {
                let dur = mst.duration_secs;
                if dur > 0 {
                    seek_mkv_to_secs(st, (dur * pct as u64) / 100);
                }
            } else {
                let next = (st.frames.len() * pct) / 100;
                seek_to_frame(st, next);
            }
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

        if !st.paused && st.mkv_stream.is_some() {
            let now = interrupts::ticks();
            let elapsed_ticks = now.wrapping_sub(st.play_start_tick);
            let target = st.play_start_frame
                + ((elapsed_ticks * st.fps_num) / (interrupts::TIMER_HZ * st.fps_den)) as usize;
            if target > st.cur_frame {
                st.cur_frame = st.cur_frame.saturating_add(1);
                // Re-anchor clock on >1 frame drift so playback never bursts at 2x speed after a stall
                if target > st.cur_frame + 1 {
                    st.play_start_frame = st.cur_frame;
                    st.play_start_tick = now;
                }
            }
        } else if !st.paused && !st.frames.is_empty() {
            let now = interrupts::ticks();
            let elapsed_ticks = now.wrapping_sub(st.play_start_tick);
            let target = st.play_start_frame
                + ((elapsed_ticks * st.fps_num) / (interrupts::TIMER_HZ * st.fps_den)) as usize;

            if target >= st.frames.len() {
                if st.hls.is_some() {
                    // For HTTPS streams, advance background fetch; for plain HTTP fallback to sync poll
                    let is_https = st.hls.as_ref().map(|h| h.media_url.starts_with("https://")).unwrap_or(false);
                    if is_https {
                        step_hls_bg_fetch(st, 8);
                        if target < st.frames.len() {
                            st.play_start_frame = st.cur_frame;
                            st.play_start_tick = interrupts::ticks();
                        } else {
                            st.cur_frame = st.frames.len().saturating_sub(1);
                        }
                    } else if poll_hls_next_segment(st) {
                        st.play_start_frame = st.cur_frame;
                        st.play_start_tick = interrupts::ticks();
                    } else {
                        st.cur_frame = st.frames.len().saturating_sub(1);
                    }
                } else if st.looping {
                    st.cur_frame = 0;
                    st.play_start_frame = 0;
                    st.play_start_tick = now;
                    st.last_decoded = None;
                    if st.codec == VideoCodec::Mpeg1 {
                        seek_mpeg1_to_frame(st, 0);
                    } else if st.codec == VideoCodec::H264 {
                        seek_h264_to_frame(st, 0);
                    } else if st.codec == VideoCodec::H265 {
                        seek_h265_to_frame(st, 0);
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
            let tot_secs_click = if let Some(ref mst) = st.mkv_stream {
                mst.duration_secs
            } else {
                let fps = (st.fps_num / st.fps_den.max(1)).max(1);
                (st.frames.len() as u64) / fps
            };
            let bar_x = if tot_secs_click >= 3600 { 172usize } else { 120usize };
            let bar_w = fb_w.saturating_sub(bar_x + 140);
            let by = fb_h - 38;
            if mx >= bar_x && mx < bar_x + bar_w && my >= by && my <= by + 20 {
                if let Some(ref mst) = st.mkv_stream {
                    let dur = mst.duration_secs;
                    if dur > 0 {
                        let target_s = ((mx - bar_x) as u64 * dur) / (bar_w.max(1) as u64);
                        seek_mkv_to_secs(st, target_s);
                    }
                } else {
                    let target = ((mx - bar_x) * st.frames.len()) / bar_w.max(1);
                    seek_to_frame(st, target);
                }
            }
        }
        st.prev_mouse_left = mleft;

        if st.last_decoded != Some(st.cur_frame) {
            let t0 = unsafe { core::arch::x86_64::_rdtsc() };
            let mut decoded_ok = false;
            let mut decoded_in_step = 0u64;
            if st.codec == VideoCodec::Mpeg1 {
                let prev = st.last_decoded.unwrap_or(0);
                let steps = st.cur_frame.saturating_sub(prev).clamp(1, 6);
                for _ in 0..steps {
                    if decode_next_mpeg1_frame(st) {
                        decoded_ok = true;
                        decoded_in_step += 1;
                    } else {
                        break;
                    }
                    ac97::poll();
                }
            } else if st.codec == VideoCodec::H264 {
                let prev = st.last_decoded.unwrap_or(0);
                // NEVER trigger a full keyframe-reset seek on small forward drift (that caused a 1fps 90-frame seek loop in 4K!)
                if st.cur_frame < prev || st.cur_frame.saturating_sub(prev) > 120 {
                    seek_h264_to_frame(st, st.cur_frame);
                    decoded_ok = st.last_yuv.is_some();
                    decoded_in_step = 1;
                } else {
                    let behind = st.cur_frame.saturating_sub(prev);
                    let mut skip_budget = behind.saturating_sub(1);
                    let mut final_f = None;
                    let max_catchup = if st.hls.is_some() { behind.clamp(1, 4) } else { behind.clamp(1, 2) };
                    for _ in 0..max_catchup {
                        if let Some(f) = pop_next_h264_yuv(st, &mut skip_budget) {
                            final_f = Some(f);
                            decoded_in_step += 1;
                        } else {
                            break;
                        }
                        ac97::poll();
                        if skip_budget == 0 && decoded_in_step >= 1 {
                            break;
                        }
                    }
                    if let Some(f) = final_f {
                        st.last_w = f.width;
                        st.last_h = f.height;
                        st.last_yuv = Some(f);
                        decoded_ok = true;
                    }
                    // Keep HLS cur_frame locked near actual decoder position so we never drift
                    if st.hls.is_some() && st.cur_frame > st.h264_decode_idx + 12 {
                        st.cur_frame = st.h264_decode_idx;
                        st.play_start_frame = st.cur_frame;
                        st.play_start_tick = interrupts::ticks();
                    }
                }
            } else if st.codec == VideoCodec::H265 {
                let prev = st.last_decoded.unwrap_or(0);
                if st.mkv_stream.is_none() && (st.cur_frame < prev || st.cur_frame.saturating_sub(prev) > 120) {
                    seek_h265_to_frame(st, st.cur_frame);
                    decoded_ok = st.last_hevc.is_some();
                    decoded_in_step = 1;
                } else {
                    let steps = if st.mkv_stream.is_some() { 1 } else { st.cur_frame.saturating_sub(prev).clamp(1, 2) };
                    let mut final_f = None;
                    for _ in 0..steps {
                        finish_mkv_bg_if_near_end(st);
                        if let Some(f) = pop_next_h265_frame(st) {
                            final_f = Some(f);
                            decoded_in_step += 1;
                        } else {
                            break;
                        }
                        ac97::poll();
                    }
                    if let Some(f) = final_f {
                        st.last_w = f.width;
                        st.last_h = f.height;
                        st.last_hevc = Some(f);
                        decoded_ok = true;
                        drain_mkv_audio(st);
                        step_mkv_bg_prefetch(st, 512);
                    } else if st.mkv_stream.as_ref().map(|m| m.eof).unwrap_or(false) {
                        if st.looping {
                            st.mkv_bg_fetch = None;
                            if let Some(ref mut mst) = st.mkv_stream {
                                mst.seek_to_start();
                            }
                            let mut d = rusty_h265::Decoder::new();
                            d.skip_nonref_loop_filter = st.fast_hevc_lf;
                            st.h265_dec = Some(d);
                            st.h264_primed = false;
                            st.cur_frame = 0;
                            st.play_start_frame = 0;
                            st.play_start_tick = interrupts::ticks();
                        } else {
                            st.paused = true;
                            st.dirty = true;
                        }
                    }
                }
            } else if let Some(&(off, len)) = st.frames.get(st.cur_frame) {
                if let Some((w, h, rgb)) = decode_jpeg_frame(&st.raw[off..off + len]) {
                    st.last_w = w;
                    st.last_h = h;
                    st.last_rgb = rgb;
                    decoded_ok = true;
                    decoded_in_step = 1;
                }
            }
            if decoded_ok {
                let t1 = unsafe { core::arch::x86_64::_rdtsc() };
                st.total_decode_cycles = st.total_decode_cycles.saturating_add(t1.wrapping_sub(t0));
                st.last_decoded = Some(st.cur_frame);
                st.frames_rendered += 1;
                st.frames_decoded += decoded_in_step.max(1);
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

        // Between rendered frames (idle time!), advance truly non-blocking background downloads (0 ms wait!)
        if !should_render && !st.paused {
            if st.mkv_stream.is_some() {
                step_mkv_bg_prefetch(st, 512);
            } else if st.hls.as_ref().map(|h| h.media_url.starts_with("https://")).unwrap_or(false) {
                step_hls_bg_fetch(st, 12);
            }
        }
    }

    if should_render {
        render();
    }
}

fn fmt_mmss(secs: u64) -> String {
    if secs >= 3600 {
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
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

        // Direct scaled YUV420 -> u32 backbuffer blit for H.264 (zero intermediate 6 MiB RGB copy!)
        if let Some(ref yuv) = st.last_yuv {
            let iw = yuv.width;
            let ih = yuv.height;
            let cw = (iw + 1) / 2;
            if iw > 0 && ih > 0 && yuv.y.len() >= iw * ih && yuv.u.len() >= cw * ((ih + 1) / 2) && yuv.v.len() >= cw * ((ih + 1) / 2) {
                let (draw_w, draw_h) = if iw * view_h >= ih * fb_w {
                    (fb_w, (fb_w * ih / iw.max(1)).max(1))
                } else {
                    ((view_h * iw / ih.max(1)).max(1), view_h)
                };
                let ox = (fb_w - draw_w) / 2;
                let oy = top_h + (view_h - draw_h) / 2;
                // Only clear letterbox margins instead of whole screen
                if oy > top_h {
                    f.fill_rect(0, top_h, fb_w, oy - top_h, 10, 12, 18);
                    f.fill_rect(0, oy + draw_h, fb_w, (top_h + view_h).saturating_sub(oy + draw_h), 10, 12, 18);
                }
                if ox > 0 {
                    f.fill_rect(0, oy, ox, draw_h, 10, 12, 18);
                    f.fill_rect(ox + draw_w, oy, fb_w.saturating_sub(ox + draw_w), draw_h, 10, 12, 18);
                }

                let is_u32 = f.is_u32_fb();
                let stride = f.stride();
                let is_rgb_order = f.pack_rgb(1, 0, 0) == 1;
                let mut x_lut = Vec::with_capacity(draw_w);
                for dx in 0..draw_w {
                    x_lut.push(((dx * iw) / draw_w).min(iw - 1));
                }
                let y_data = &yuv.y;
                let u_data = &yuv.u;
                let v_data = &yuv.v;

                if is_u32 {
                    if let Some(buf) = f.backbuffer_u32_mut() {
                        let buf_ptr = buf.as_mut_ptr() as usize;
                        let downscale = iw > draw_w && ih > draw_h;
                        crate::smp::parallel_for(draw_h, |y0, y1| {
                            let base_ptr = buf_ptr as *mut u32;
                            for dy in y0..y1 {
                                let sy = ((dy * ih) / draw_h).min(ih - 1);
                                let sy1 = (sy + 1).min(ih - 1);
                                let y_row = sy * iw;
                                let y_row1 = sy1 * iw;
                                let c_row = (sy >> 1) * cw;
                                let row_dst = (oy + dy) * stride + ox;
                                let dst = unsafe { core::slice::from_raw_parts_mut(base_ptr.add(row_dst), draw_w) };
                                for dx in 0..draw_w {
                                    let sx = x_lut[dx];
                                    let y_raw = if downscale {
                                        let sx1 = (sx + 1).min(iw - 1);
                                        (y_data[y_row + sx] as i32
                                            + y_data[y_row + sx1] as i32
                                            + y_data[y_row1 + sx] as i32
                                            + y_data[y_row1 + sx1] as i32
                                            + 2) >> 2
                                    } else {
                                        y_data[y_row + sx] as i32
                                    };
                                    let yv = y_raw - 16;
                                    let cx = sx >> 1;
                                    let cb = u_data[c_row + cx] as i32 - 128;
                                    let cr = v_data[c_row + cx] as i32 - 128;
                                    let c298 = 298 * yv + 128;
                                    let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u32;
                                    let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u32;
                                    let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u32;
                                    dst[dx] = if is_rgb_order {
                                        r | (g << 8) | (b << 16)
                                    } else {
                                        b | (g << 8) | (r << 16)
                                    };
                                }
                            }
                        });
                    }
                } else {
                    for dy in 0..draw_h {
                        let sy = ((dy * ih) / draw_h).min(ih - 1);
                        let y_row = sy * iw;
                        let c_row = (sy >> 1) * cw;
                        let py = oy + dy;
                        for dx in 0..draw_w {
                            let sx = x_lut[dx];
                            let yv = y_data[y_row + sx] as i32 - 16;
                            let cx = sx >> 1;
                            let cb = u_data[c_row + cx] as i32 - 128;
                            let cr = v_data[c_row + cx] as i32 - 128;
                            let c298 = 298 * yv + 128;
                            let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u8;
                            let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u8;
                            let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u8;
                            f.put_pixel(ox + dx, py, r, g, b);
                        }
                    }
                }
            }
        } else if let Some(ref hf) = st.last_hevc {
            // Fast path for H.265/HEVC (8-bit, 10-bit & 12-bit): SMP-parallel YUV -> u32 scaled framebuffer blit!
            let p = &hf.picture;
            let (cx0, cy0, iw, ih) = p.crop;
            let yp = &p.planes[0];
            let up = &p.planes[1];
            let vp = &p.planes[2];
            if iw > 0 && ih > 0 && !yp.data.is_empty() {
                let (draw_w, draw_h) = if iw * view_h >= ih * fb_w {
                    (fb_w, (fb_w * ih / iw.max(1)).max(1))
                } else {
                    ((view_h * iw / ih.max(1)).max(1), view_h)
                };
                let ox = (fb_w - draw_w) / 2;
                let oy = top_h + (view_h - draw_h) / 2;
                if oy > top_h {
                    f.fill_rect(0, top_h, fb_w, oy - top_h, 10, 12, 18);
                }
                let vid_bot = oy + draw_h;
                let view_end = top_h + view_h;
                if vid_bot < view_end {
                    f.fill_rect(0, vid_bot, fb_w, view_end - vid_bot, 10, 12, 18);
                }
                if ox > 0 {
                    f.fill_rect(0, oy, ox, draw_h, 10, 12, 18);
                    f.fill_rect(ox + draw_w, oy, fb_w.saturating_sub(ox + draw_w), draw_h, 10, 12, 18);
                }

                let is_u32 = f.is_u32_fb();
                let stride = f.stride();
                let is_rgb_order = f.pack_rgb(1, 0, 0) == 1;
                let y_shift = p.bit_depth_luma.saturating_sub(8);
                let c_shift = p.bit_depth_chroma.saturating_sub(8);
                let (sw, sh) = match p.chroma_format_idc {
                    1 => (2usize, 2usize),
                    2 => (2usize, 1usize),
                    _ => (1usize, 1usize),
                };
                let mono = p.chroma_format_idc == 0 || up.data.is_empty() || vp.data.is_empty();

                let mut x_lut = Vec::with_capacity(draw_w);
                for dx in 0..draw_w {
                    x_lut.push(((dx * iw) / draw_w).min(iw - 1));
                }

                if is_u32 {
                    if let Some(buf) = f.backbuffer_u32_mut() {
                        let buf_ptr = buf.as_mut_ptr() as usize;
                        let y_data = &yp.data;
                        let u_data = &up.data;
                        let v_data = &vp.data;
                        let y_stride = yp.stride;
                        let c_stride = up.stride;
                        let downscale = iw > draw_w && ih > draw_h;
                        let is_hdr10 = st.hdr_tonemap
                            && p.bit_depth_luma >= 10
                            && (p.transfer_characteristics == 16 || p.matrix_coeffs == 9);
                        let luts = if is_hdr10 { Some(hdr_luts()) } else { None };
                        let y_to10 = p.bit_depth_luma.saturating_sub(10);
                        let c_to10 = p.bit_depth_chroma.saturating_sub(10);
                        crate::smp::parallel_for(draw_h, |y0, y1| {
                            let base_ptr = buf_ptr as *mut u32;
                            for dy in y0..y1 {
                                let sy = ((dy * ih) / draw_h).min(ih - 1);
                                let sy1 = (sy + 1).min(ih - 1);
                                let y_row = (cy0 + sy) * y_stride + cx0;
                                let y_row1 = (cy0 + sy1) * y_stride + cx0;
                                let c_row = ((cy0 + sy) / sh) * c_stride;
                                let row_dst = (oy + dy) * stride + ox;
                                let dst = unsafe { core::slice::from_raw_parts_mut(base_ptr.add(row_dst), draw_w) };
                                if let Some(hlut) = luts {
                                    for dx in 0..draw_w {
                                        let sx = x_lut[dx];
                                        let y10 = if downscale {
                                            let sx1 = (sx + 1).min(iw - 1);
                                            ((y_data[y_row + sx] >> y_to10) as i32
                                                + (y_data[y_row + sx1] >> y_to10) as i32
                                                + (y_data[y_row1 + sx] >> y_to10) as i32
                                                + (y_data[y_row1 + sx1] >> y_to10) as i32
                                                + 2) >> 2
                                        } else {
                                            (y_data[y_row + sx] >> y_to10) as i32
                                        };
                                        let (cb10, cr10) = if mono {
                                            (512i32, 512i32)
                                        } else {
                                            let co = c_row + (cx0 + sx) / sw;
                                            (
                                                (u_data[co] >> c_to10) as i32,
                                                (v_data[co] >> c_to10) as i32,
                                            )
                                        };
                                        let (r, g, b) = tonemap_hdr10_bt2020_pixel(y10, cb10, cr10, hlut);
                                        dst[dx] = if is_rgb_order {
                                            r | (g << 8) | (b << 16)
                                        } else {
                                            b | (g << 8) | (r << 16)
                                        };
                                    }
                                } else {
                                    for dx in 0..draw_w {
                                        let sx = x_lut[dx];
                                        let y_raw = if downscale {
                                            let sx1 = (sx + 1).min(iw - 1);
                                            ((y_data[y_row + sx] >> y_shift) as i32
                                                + (y_data[y_row + sx1] >> y_shift) as i32
                                                + (y_data[y_row1 + sx] >> y_shift) as i32
                                                + (y_data[y_row1 + sx1] >> y_shift) as i32
                                                + 2) >> 2
                                        } else {
                                            (y_data[y_row + sx] >> y_shift) as i32
                                        };
                                        let yv = y_raw - 16;
                                        let (cb, cr) = if mono {
                                            (0i32, 0i32)
                                        } else {
                                            let co = c_row + (cx0 + sx) / sw;
                                            (
                                                ((u_data[co] >> c_shift) as i32) - 128,
                                                ((v_data[co] >> c_shift) as i32) - 128,
                                            )
                                        };
                                        let c298 = 298 * yv + 128;
                                        let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u32;
                                        let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u32;
                                        let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u32;
                                        dst[dx] = if is_rgb_order {
                                            r | (g << 8) | (b << 16)
                                        } else {
                                            b | (g << 8) | (r << 16)
                                        };
                                    }
                                }
                            }
                        });
                    }
                } else {
                    let is_hdr10 = st.hdr_tonemap
                        && p.bit_depth_luma >= 10
                        && (p.transfer_characteristics == 16 || p.matrix_coeffs == 9);
                    let luts = if is_hdr10 { Some(hdr_luts()) } else { None };
                    let y_to10 = p.bit_depth_luma.saturating_sub(10);
                    let c_to10 = p.bit_depth_chroma.saturating_sub(10);
                    let y_data = &yp.data;
                    let u_data = &up.data;
                    let v_data = &vp.data;
                    let y_stride = yp.stride;
                    let c_stride = up.stride;
                    for dy in 0..draw_h {
                        let sy = ((dy * ih) / draw_h).min(ih - 1);
                        let y_row = (cy0 + sy) * y_stride + cx0;
                        let c_row = ((cy0 + sy) / sh) * c_stride;
                        let py = oy + dy;
                        if let Some(hlut) = luts {
                            for dx in 0..draw_w {
                                let sx = x_lut[dx];
                                let y10 = (y_data[y_row + sx] >> y_to10) as i32;
                                let (cb10, cr10) = if mono {
                                    (512i32, 512i32)
                                } else {
                                    let co = c_row + (cx0 + sx) / sw;
                                    (
                                        (u_data[co] >> c_to10) as i32,
                                        (v_data[co] >> c_to10) as i32,
                                    )
                                };
                                let (r, g, b) = tonemap_hdr10_bt2020_pixel(y10, cb10, cr10, hlut);
                                f.put_pixel(ox + dx, py, r as u8, g as u8, b as u8);
                            }
                        } else {
                            for dx in 0..draw_w {
                                let sx = x_lut[dx];
                                let yv = ((y_data[y_row + sx] >> y_shift) as i32) - 16;
                                let (cb, cr) = if mono {
                                    (0i32, 0i32)
                                } else {
                                    let co = c_row + (cx0 + sx) / sw;
                                    (
                                        ((u_data[co] >> c_shift) as i32) - 128,
                                        ((v_data[co] >> c_shift) as i32) - 128,
                                    )
                                };
                                let c298 = 298 * yv + 128;
                                let r = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u8;
                                let g = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u8;
                                let b = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u8;
                                f.put_pixel(ox + dx, py, r, g, b);
                            }
                        }
                    }
                }
            }
        } else if st.last_w > 0 && st.last_h > 0 && st.last_rgb.len() >= st.last_w * st.last_h * 3 {
            f.fill_rect(0, 0, fb_w, fb_h, 10, 12, 18);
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
            let is_rgb_order = f.pack_rgb(1, 0, 0) == 1;

            let mut x_lut = Vec::with_capacity(draw_w);
            for dx in 0..draw_w {
                x_lut.push(((dx * iw) / draw_w).min(iw - 1));
            }

            let rgb = &st.last_rgb;
            if is_u32 {
                if let Some(buf) = f.backbuffer_u32_mut() {
                    for dy in 0..draw_h {
                        let sy = ((dy * ih) / draw_h).min(ih - 1);
                        let row_off = sy * iw * 3;
                        let row_dst = (oy + dy) * stride + ox;
                        let dst = &mut buf[row_dst..row_dst + draw_w];
                        for dx in 0..draw_w {
                            let p = row_off + x_lut[dx] * 3;
                            let r = rgb[p] as u32;
                            let g = rgb[p + 1] as u32;
                            let b = rgb[p + 2] as u32;
                            dst[dx] = if is_rgb_order {
                                r | (g << 8) | (b << 16)
                            } else {
                                b | (g << 8) | (r << 16)
                            };
                        }
                    }
                }
            } else {
                for dy in 0..draw_h {
                    let sy = ((dy * ih) / draw_h).min(ih - 1);
                    let row_off = sy * iw * 3;
                    let py = oy + dy;
                    for dx in 0..draw_w {
                        let p = row_off + x_lut[dx] * 3;
                        f.put_pixel(ox + dx, py, rgb[p], rgb[p + 1], rgb[p + 2]);
                    }
                }
            }
        } else {
            f.fill_rect(0, 0, fb_w, fb_h, 10, 12, 18);
        }

        let theme = &crate::ui::TOKYO_NIGHT;
        if st.show_hud {
            let aud_lbl = if let Some(ref a) = st.audio {
                if a.is_aac {
                    format!("AAC {}Hz {}ch", a.sample_rate, a.channels)
                } else if a.is_mp3 {
                    format!("MP3 {}Hz {}ch", a.sample_rate, a.channels)
                } else {
                    format!("PCM {}Hz {}ch {}b", a.sample_rate, a.channels, a.bits_per_sample)
                }
            } else if st.hls.as_ref().map(|h| h.audio_started).unwrap_or(false) {
                String::from("HLS AAC 48kHz")
            } else if let Some(ref mst) = st.mkv_stream {
                if mst.audio_codec != MkvAudioCodec::None {
                    format!("{} {}Hz {}ch", mst.audio_codec.name(), mst.audio_sample_rate, mst.audio_channels)
                } else {
                    String::from("No Audio")
                }
            } else {
                String::from("No Audio")
            };
            let codec_lbl = match st.codec {
                VideoCodec::Mjpeg => "MJPEG",
                VideoCodec::Mpeg1 => "MPEG-1",
                VideoCodec::H264 => "H.264",
                VideoCodec::H265 => "H.265/HEVC",
            };
            let status = if st.paused { "PAUSED" } else { "PLAYING" };
            let loop_s = if st.looping { "LOOP" } else { "ONCE" };
            let hdr_tag = if let Some(ref hf) = st.last_hevc {
                if hf.picture.bit_depth_luma >= 10
                    && (hf.picture.transfer_characteristics == 16 || hf.picture.matrix_coeffs == 9)
                {
                    if st.hdr_tonemap { " HDR10->SDR" } else { " HDR10-RAW" }
                } else {
                    ""
                }
            } else {
                ""
            };
            let right_hdr = format!("Vol:{}% [{}|{}]{}", ac97::volume(), status, loop_s, hdr_tag);
            let display_title = st
                .mkv_stream
                .as_ref()
                .filter(|m| !m.title.is_empty())
                .map(|m| m.title.as_str())
                .unwrap_or(st.filename.as_str());
            let short_name = if display_title.len() > 36 {
                format!("{}...", &display_title[..33])
            } else {
                String::from(display_title)
            };
            let disp_fps = (st.fps_num + st.fps_den / 2) / st.fps_den.max(1);
            let left_hdr_full = format!(
                "ArnsVideo | {} | {} {}x{} @ {}fps | {}",
                short_name, codec_lbl, st.width, st.height, disp_fps, aud_lbl
            );
            crate::ui::draw_top_bar(f, top_h, &left_hdr_full, Some(&right_hdr), theme);

            let by = fb_h - bot_h;
            let (cur_secs, tot_secs, bar_cur, bar_tot) = if let Some(ref mst) = st.mkv_stream {
                let cur_s = mst.cur_time_ms / 1000;
                let tot_s = mst.duration_secs;
                let est_cur = ((mst.cur_time_ms.saturating_mul(st.fps_num)) / (1000 * st.fps_den.max(1))) as usize;
                let est_tot = ((tot_s.saturating_mul(st.fps_num)) / st.fps_den.max(1)).max(1) as usize;
                (cur_s, tot_s, est_cur.min(est_tot.saturating_sub(1)), est_tot)
            } else {
                let fps = (st.fps_num / st.fps_den.max(1)).max(1);
                (
                    (st.cur_frame as u64) / fps,
                    (st.frames.len() as u64) / fps,
                    st.cur_frame,
                    st.frames.len(),
                )
            };
            crate::ui::video::draw_transport_bar(
                f,
                by,
                bot_h,
                &crate::ui::VideoTransportState {
                    cur_secs,
                    total_secs: tot_secs,
                    cur_frame: bar_cur,
                    total_frames: bar_tot,
                    hints: "Space:Play/Pause  <-/->:+/-5s  T:HDR10->SDR  D:4KFastLF  I:Info  H/F:HUD  L:Loop  Esc:Quit",
                },
                theme,
            );
        }

        // Extensive toggleable Video & File Info Card (I)
        if st.show_info {
            let fps_int = (st.fps_num / st.fps_den.max(1)).max(1);
            let fps_x100 = (st.fps_num * 100 + st.fps_den / 2) / st.fps_den.max(1);
            let fps_str = if st.fps_den > 1 && (fps_x100 % 100) != 0 {
                format!("{}.{:02}", fps_x100 / 100, fps_x100 % 100)
            } else {
                format!("{}", fps_x100 / 100)
            };
            let (cur_secs_info, total_secs, tot_frames_info) = if let Some(ref mst) = st.mkv_stream {
                let dur = mst.duration_secs.max(1);
                let est_frames = ((dur * st.fps_num) / st.fps_den.max(1)) as usize;
                (mst.cur_time_ms / 1000, dur, est_frames)
            } else {
                let dur = ((st.frames.len() as u64) / fps_int).max(1);
                ((st.cur_frame as u64) / fps_int, dur, st.frames.len())
            };
            let file_kib = st.stream_file_len / 1024;
            let file_mib = file_kib / 1024;
            let total_kbps = ((st.stream_file_len as u64) * 8) / (total_secs * 1000).max(1);
            let (aud_desc, aud_bytes, aud_kbps) = if let Some(ref a) = st.audio {
                let kind = if a.is_aac { "AAC" } else if a.is_mp3 { "MP3" } else { "PCM" };
                let kbps = ((a.total_bytes as u64) * 8) / (total_secs * 1000).max(1);
                (
                    format!("{} {}Hz {}ch {}b", kind, a.sample_rate, a.channels, a.bits_per_sample),
                    a.total_bytes,
                    kbps,
                )
            } else if st.hls.as_ref().map(|h| h.audio_started).unwrap_or(false) {
                (String::from("HLS AAC 48kHz 2ch (live)"), 0usize, 0u64)
            } else if let Some(ref mst) = st.mkv_stream {
                if mst.audio_codec != MkvAudioCodec::None {
                    (
                        format!("{} {}Hz {}ch (live)", mst.audio_codec.name(), mst.audio_sample_rate, mst.audio_channels),
                        0usize,
                        0u64,
                    )
                } else {
                    (String::from("None"), 0usize, 0u64)
                }
            } else {
                (String::from("None"), 0usize, 0u64)
            };
            let vid_bytes = st.stream_file_len.saturating_sub(aud_bytes);
            let vid_kbps = ((vid_bytes as u64) * 8) / (total_secs * 1000).max(1);
            let avg_dec_us = if st.frames_decoded > 0 {
                let avg_cyc = st.total_decode_cycles / st.frames_decoded;
                (avg_cyc * 1000) / interrupts::tsc_per_ms()
            } else {
                0
            };
            let codec_s = match st.codec {
                VideoCodec::Mjpeg => "MJPEG (zune-jpeg)",
                VideoCodec::Mpeg1 => "MPEG-1 (plmpeg YUV420)",
                VideoCodec::H264 => "H.264/AVC (rusty_h264 YUV420)",
                VideoCodec::H265 => "H.265/HEVC (rusty_h265 SIMD+SMP)",
            };
            let aud_track_line = if let Some(ref a) = st.audio {
                format!("Aud Track : {} KiB ({} chunks)", a.total_bytes / 1024, a.chunks.len())
            } else if st.mkv_stream.is_some() {
                format!("Aud Track : {} KiB ({} pkts decoded)", st.mkv_aud_bytes / 1024, st.mkv_aud_pkts)
            } else {
                String::from("Aud Track : 0 KiB (0 chunks)")
            };
            let pos_frame = if let Some(ref mst) = st.mkv_stream {
                ((mst.cur_time_ms.saturating_mul(st.fps_num)) / (1000 * st.fps_den.max(1))) as usize + 1
            } else {
                st.cur_frame + 1
            };
            let file_display = if let Some(ref mst) = st.mkv_stream {
                if !mst.title.is_empty() {
                    format!("{} ({})", mst.title, st.filename)
                } else {
                    st.filename.clone()
                }
            } else {
                st.filename.clone()
            };
            let lines = [
                format!("File      : {}", file_display),
                format!("Container : {} ({} MiB / {} KiB)", st.container, file_mib, file_kib),
                format!("Video     : {}", codec_s),
                format!("Res / FPS : {}x{} @ {}fps (live: {}fps)", st.width, st.height, fps_str, st.live_fps),
                format!("Bitrate   : {} kbps total ({}k vid / {}k aud)", total_kbps, vid_kbps, aud_kbps),
                format!("Audio     : {}", aud_desc),
                aud_track_line,
                format!("Position  : frame {}/{} ({}/{})", pos_frame, tot_frames_info, fmt_mmss(cur_secs_info), fmt_mmss(total_secs)),
                format!("Decode    : {}.{:01} ms/frame avg", avg_dec_us / 1000, (avg_dec_us % 1000) / 100),
                format!("Counters  : {} rendered | {} dropped", st.frames_rendered, st.frames_dropped),
            ];
            crate::ui::video::draw_info_card(
                f,
                14,
                top_h + 14,
                "ArnsVideo Extensive Info (I to hide)",
                &lines,
                theme,
            );
        }

        // Note: fb::with_fb automatically calls f.present() once on closure return!
    });
}
