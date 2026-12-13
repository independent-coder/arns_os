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
    H264,
    H265,
}

struct AudioTrack {
    chunks: Vec<(usize, usize)>, // (offset, len) in `raw` — zero-copy!
    total_bytes: usize,
    channels: u16,
    sample_rate: u32,
    bits_per_sample: u16,
    is_mp3: bool,
    is_aac: bool,
    aac_config: Vec<u8>,
}

/// `rusty_h264::Decoder` uses a `no_std` single-threaded `RefCell` shim internally;
/// it is exclusively owned inside `STATE: Mutex<Option<VideoState>>` and never shared.
struct SendH264Decoder(rusty_h264::Decoder);
unsafe impl Send for SendH264Decoder {}

enum StreamBackend {
    ArnsFs(String),
    Http(String),
}

impl StreamBackend {
    fn read_slice(&self, offset: usize, len: usize) -> Option<Vec<u8>> {
        match self {
            StreamBackend::ArnsFs(name) => ramfs::read_slice(name, offset, len),
            StreamBackend::Http(url) => crate::http::fetch_range_with_total(url, offset, len)
                .ok()
                .map(|(b, _)| b),
        }
    }
}

struct VideoState {
    filename: String,
    container: &'static str,
    codec: VideoCodec,
    raw: Vec<u8>,
    stream_src: Option<StreamBackend>,
    stream_file_len: usize,
    stream_cache_off: usize,
    stream_cache: Vec<u8>,
    frames: Vec<(usize, usize)>, // (offset, len) in `raw` or `stream_src`
    mpeg_dec: Option<plmpeg::Decoder>,
    mpeg_push_idx: usize,
    mpeg_seq_hdr: Vec<u8>,
    h264_dec: Option<SendH264Decoder>,
    h265_dec: Option<rusty_h265::Decoder>,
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

#[inline]
fn rd_u32_be(b: &[u8], off: usize) -> u32 {
    if off + 4 > b.len() {
        return 0;
    }
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn rd_u64_be(b: &[u8], off: usize) -> u64 {
    if off + 8 > b.len() {
        return 0;
    }
    u64::from_be_bytes([
        b[off], b[off + 1], b[off + 2], b[off + 3],
        b[off + 4], b[off + 5], b[off + 6], b[off + 7],
    ])
}

#[inline]
fn rd_u16_be(b: &[u8], off: usize) -> u16 {
    if off + 2 > b.len() {
        return 0;
    }
    u16::from_be_bytes([b[off], b[off + 1]])
}

struct ParsedVideo {
    container: &'static str,
    codec: VideoCodec,
    frames: Vec<(usize, usize)>,
    h264_extradata: Vec<u8>,
    h264_nal_len_size: usize,
    h264_keyframes: Vec<usize>,
    width: usize,
    height: usize,
    fps_num: u64,
    fps_den: u64,
    audio: Option<AudioTrack>,
}

// ============================= MP4 / ISO-BMFF DEMUXER =============================

struct Mp4Track {
    is_video: bool,
    is_audio: bool,
    timescale: u32,
    sample_delta: u32,
    width: usize,
    height: usize,
    avcc_extradata: Vec<u8>,
    nal_len_size: usize,
    is_h265: bool,
    aud_is_mp3: bool,
    aud_is_pcm: bool,
    aud_is_aac: bool,
    aud_aac_config: Vec<u8>,
    aud_ch: u16,
    aud_sr: u32,
    aud_bits: u16,
    stsc: Vec<(u32, u32)>, // (first_chunk_1based, samples_per_chunk)
    stsz: Vec<u32>,
    stco: Vec<u64>,
    stss: Vec<usize>,      // 0-based keyframe sample indices
}

impl Mp4Track {
    fn new() -> Self {
        Self {
            is_video: false,
            is_audio: false,
            timescale: 0,
            sample_delta: 0,
            width: 0,
            height: 0,
            avcc_extradata: Vec::new(),
            nal_len_size: 4,
            is_h265: false,
            aud_is_mp3: false,
            aud_is_pcm: false,
            aud_is_aac: false,
            aud_aac_config: Vec::new(),
            aud_ch: 2,
            aud_sr: 48000,
            aud_bits: 16,
            stsc: Vec::new(),
            stsz: Vec::new(),
            stco: Vec::new(),
            stss: Vec::new(),
        }
    }

    fn build_samples(&self, data_len: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::with_capacity(self.stsz.len());
        if self.stsz.is_empty() || self.stco.is_empty() || self.stsc.is_empty() {
            return out;
        }
        let mut sample_idx = 0usize;
        let num_chunks = self.stco.len();
        for ci in 0..num_chunks {
            let chunk_1based = (ci + 1) as u32;
            // Find active stsc entry
            let mut spc = self.stsc[0].1;
            for &(fc, cnt) in &self.stsc {
                if fc <= chunk_1based {
                    spc = cnt;
                } else {
                    break;
                }
            }
            let mut off = self.stco[ci] as usize;
            for _ in 0..spc {
                if sample_idx >= self.stsz.len() {
                    break;
                }
                let sz = self.stsz[sample_idx] as usize;
                if off + sz <= data_len && sz > 0 {
                    out.push((off, sz));
                }
                off = off.saturating_add(sz);
                sample_idx += 1;
            }
        }
        out
    }
}

/// Parse ISO 14496-1 `esds` payload (after the 4-byte `"esds"` fourcc) to extract
/// `(objectTypeIndication, DecoderSpecificInfo bytes)`.
fn parse_esds_audio(es: &[u8]) -> Option<(u8, Vec<u8>)> {
    // Skip 4-byte FullBox version+flags
    let mut pos = 4usize;
    let read_desc_len = |b: &[u8], p: &mut usize| -> Option<usize> {
        let mut len = 0usize;
        for _ in 0..4 {
            if *p >= b.len() {
                return None;
            }
            let byte = b[*p];
            *p += 1;
            len = (len << 7) | ((byte & 0x7F) as usize);
            if (byte & 0x80) == 0 {
                break;
            }
        }
        Some(len)
    };

    let mut oti = 0u8;
    let mut dsi = Vec::new();
    while pos < es.len() {
        let tag = es[pos];
        pos += 1;
        let len = read_desc_len(es, &mut pos)?;
        let end = (pos + len).min(es.len());
        match tag {
            0x03 => {
                // ES_Descriptor: skip ES_ID (2) + flags (1) (+ optional fields)
                if pos + 3 <= end {
                    let flags = es[pos + 2];
                    pos += 3;
                    if (flags & 0x80) != 0 { pos += 2; }
                    if (flags & 0x40) != 0 && pos < end { let ulen = es[pos] as usize; pos += 1 + ulen; }
                    if (flags & 0x20) != 0 { pos += 2; }
                } else {
                    pos = end;
                }
            }
            0x04 => {
                // DecoderConfigDescriptor: oti (1) + streamType (1) + bufSize (3) + maxBr (4) + avgBr (4) = 13 bytes
                if pos + 13 <= end {
                    oti = es[pos];
                    pos += 13;
                } else {
                    pos = end;
                }
            }
            0x05 => {
                // DecoderSpecificInfo = AudioSpecificConfig!
                if pos < end {
                    dsi.extend_from_slice(&es[pos..end]);
                }
                break;
            }
            _ => {
                pos = end;
            }
        }
    }
    if oti != 0 { Some((oti, dsi)) } else { None }
}

fn parse_avcc(b: &[u8]) -> (Vec<u8>, usize) {
    let mut extradata = Vec::new();
    if b.len() < 7 || b[0] != 1 {
        return (extradata, 4);
    }
    let nal_len_size = ((b[4] & 0x03) + 1) as usize;
    let num_sps = (b[5] & 0x1F) as usize;
    let mut pos = 6usize;
    for _ in 0..num_sps {
        if pos + 2 > b.len() {
            break;
        }
        let len = rd_u16_be(b, pos) as usize;
        pos += 2;
        if pos + len <= b.len() {
            extradata.extend_from_slice(&[0, 0, 0, 1]);
            extradata.extend_from_slice(&b[pos..pos + len]);
        }
        pos += len;
    }
    if pos < b.len() {
        let num_pps = b[pos] as usize;
        pos += 1;
        for _ in 0..num_pps {
            if pos + 2 > b.len() {
                break;
            }
            let len = rd_u16_be(b, pos) as usize;
            pos += 2;
            if pos + len <= b.len() {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(&b[pos..pos + len]);
            }
            pos += len;
        }
    }
    (extradata, nal_len_size)
}

/// Parse ISO/IEC 14496-15 `hvcC` (HEVCDecoderConfigurationRecord) into Annex-B VPS/SPS/PPS extradata + `nal_len_size`.
fn parse_hvcc(b: &[u8]) -> (Vec<u8>, usize) {
    if b.len() < 23 {
        return (Vec::new(), 4);
    }
    let nal_len_size = ((b[21] & 0x03) as usize) + 1;
    let num_arrays = b[22] as usize;
    let mut extradata = Vec::new();
    let mut pos = 23usize;
    for _ in 0..num_arrays {
        if pos + 3 > b.len() {
            break;
        }
        let num_nalus = rd_u16_be(b, pos + 1) as usize;
        pos += 3;
        for _ in 0..num_nalus {
            if pos + 2 > b.len() {
                break;
            }
            let len = rd_u16_be(b, pos) as usize;
            pos += 2;
            if pos + len <= b.len() {
                extradata.extend_from_slice(&[0, 0, 0, 1]);
                extradata.extend_from_slice(&b[pos..pos + len]);
            }
            pos += len;
        }
    }
    (extradata, nal_len_size)
}

fn parse_mp4_trak(data: &[u8], start: usize, end: usize, trk: &mut Mp4Track) {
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
            b"mdia" | b"minf" | b"stbl" => parse_mp4_trak(data, p0, p1, trk),
            b"mdhd" => {
                if p0 + 20 <= p1 {
                    let ver = data[p0];
                    trk.timescale = if ver == 1 && p0 + 28 <= p1 {
                        rd_u32_be(data, p0 + 20)
                    } else {
                        rd_u32_be(data, p0 + 12)
                    };
                }
            }
            b"hdlr" => {
                if p0 + 12 <= p1 {
                    let h = &data[p0 + 8..p0 + 12];
                    if h == b"vide" {
                        trk.is_video = true;
                    } else if h == b"soun" {
                        trk.is_audio = true;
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
                        trk.width = rd_u16_be(data, e0 + 32) as usize;
                        trk.height = rd_u16_be(data, e0 + 34) as usize;
                        // Scan child boxes starting at VisualSampleEntry offset 86 for avcC
                        let mut cp = e0 + 86;
                        while cp + 8 <= e1 {
                            let csz = rd_u32_be(data, cp) as usize;
                            if csz < 8 || cp + csz > e1 {
                                break;
                            }
                            if &data[cp + 4..cp + 8] == b"avcC" {
                                let (ed, nls) = parse_avcc(&data[cp + 8..cp + csz]);
                                trk.avcc_extradata = ed;
                                trk.nal_len_size = nls;
                                trk.is_h265 = false;
                                break;
                            }
                            cp += csz;
                        }
                    } else if (etyp == b"hvc1" || etyp == b"hev1") && e0 + 86 <= e1 {
                        trk.width = rd_u16_be(data, e0 + 32) as usize;
                        trk.height = rd_u16_be(data, e0 + 34) as usize;
                        let mut cp = e0 + 86;
                        while cp + 8 <= e1 {
                            let csz = rd_u32_be(data, cp) as usize;
                            if csz < 8 || cp + csz > e1 {
                                break;
                            }
                            if &data[cp + 4..cp + 8] == b"hvcC" {
                                let (ed, nls) = parse_hvcc(&data[cp + 8..cp + csz]);
                                trk.avcc_extradata = ed;
                                trk.nal_len_size = nls;
                                trk.is_h265 = true;
                                break;
                            }
                            cp += csz;
                        }
                    } else if trk.is_audio && e0 + 36 <= e1 {
                        trk.aud_ch = rd_u16_be(data, e0 + 24);
                        trk.aud_bits = rd_u16_be(data, e0 + 26);
                        trk.aud_sr = rd_u16_be(data, e0 + 32) as u32;
                        if etyp == b".mp3" {
                            trk.aud_is_mp3 = true;
                        } else if etyp == b"sowt" || etyp == b"lpcm" {
                            trk.aud_is_pcm = true;
                        } else if etyp == b"mp4a" {
                            // Parse esds box for objectTypeIndication (0x40 = AAC, 0x6B/0x69 = MP3) and tag 0x05 AudioSpecificConfig
                            let tail = &data[e0 + 36..e1];
                            if let Some(ep) = tail.windows(4).position(|w| w == b"esds") {
                                let es = &tail[ep + 4..];
                                if let Some((oti, dsi)) = parse_esds_audio(es) {
                                    if oti == 0x6B || oti == 0x69 {
                                        trk.aud_is_mp3 = true;
                                    } else if oti == 0x40 && !dsi.is_empty() {
                                        trk.aud_is_aac = true;
                                        if let Ok(cfg) = rusty_aac::parse_audio_specific_config(&dsi) {
                                            if cfg.sample_rate > 0 {
                                                trk.aud_sr = cfg.sample_rate;
                                            }
                                            if cfg.channels > 0 {
                                                trk.aud_ch = cfg.channels;
                                            }
                                        }
                                        trk.aud_aac_config = dsi;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            b"stts" => {
                if p0 + 16 <= p1 {
                    let cnt = rd_u32_be(data, p0 + 4);
                    if cnt > 0 {
                        trk.sample_delta = rd_u32_be(data, p0 + 12);
                    }
                }
            }
            b"stss" => {
                if p0 + 8 <= p1 {
                    let cnt = rd_u32_be(data, p0 + 4) as usize;
                    let mut cp = p0 + 8;
                    for _ in 0..cnt {
                        if cp + 4 > p1 {
                            break;
                        }
                        let s1 = rd_u32_be(data, cp) as usize;
                        if s1 > 0 {
                            trk.stss.push(s1 - 1);
                        }
                        cp += 4;
                    }
                }
            }
            b"stsc" => {
                if p0 + 8 <= p1 {
                    let cnt = rd_u32_be(data, p0 + 4) as usize;
                    let mut cp = p0 + 8;
                    for _ in 0..cnt {
                        if cp + 12 > p1 {
                            break;
                        }
                        let fc = rd_u32_be(data, cp);
                        let spc = rd_u32_be(data, cp + 4);
                        trk.stsc.push((fc, spc));
                        cp += 12;
                    }
                }
            }
            b"stsz" => {
                if p0 + 12 <= p1 {
                    let uniform = rd_u32_be(data, p0 + 4);
                    let cnt = rd_u32_be(data, p0 + 8) as usize;
                    if uniform > 0 {
                        trk.stsz = vec![uniform; cnt.min(500_000)];
                    } else {
                        let mut cp = p0 + 12;
                        trk.stsz.reserve(cnt.min(500_000));
                        for _ in 0..cnt {
                            if cp + 4 > p1 {
                                break;
                            }
                            trk.stsz.push(rd_u32_be(data, cp));
                            cp += 4;
                        }
                    }
                }
            }
            b"stco" => {
                if p0 + 8 <= p1 {
                    let cnt = rd_u32_be(data, p0 + 4) as usize;
                    let mut cp = p0 + 8;
                    trk.stco.reserve(cnt.min(500_000));
                    for _ in 0..cnt {
                        if cp + 4 > p1 {
                            break;
                        }
                        trk.stco.push(rd_u32_be(data, cp) as u64);
                        cp += 4;
                    }
                }
            }
            b"co64" => {
                if p0 + 8 <= p1 {
                    let cnt = rd_u32_be(data, p0 + 4) as usize;
                    let mut cp = p0 + 8;
                    trk.stco.reserve(cnt.min(500_000));
                    for _ in 0..cnt {
                        if cp + 8 > p1 {
                            break;
                        }
                        trk.stco.push(rd_u64_be(data, cp));
                        cp += 8;
                    }
                }
            }
            _ => {}
        }
        pos += sz;
    }
}

fn parse_mp4_moov(moov_payload: &[u8], file_len: usize, container_name: &'static str) -> Result<ParsedVideo, &'static str> {
    let mut vid_trk: Option<Mp4Track> = None;
    let mut aud_trk: Option<Mp4Track> = None;
    let mut mp = 0usize;
    let mend = moov_payload.len();
    while mp + 8 <= mend {
        let mut msz = rd_u32_be(moov_payload, mp) as usize;
        let mtyp = &moov_payload[mp + 4..mp + 8];
        let mut mhdr = 8usize;
        if msz == 1 && mp + 16 <= mend {
            msz = rd_u64_be(moov_payload, mp + 8) as usize;
            mhdr = 16;
        } else if msz == 0 {
            msz = mend - mp;
        }
        if msz < mhdr || mp + msz > mend {
            break;
        }
        if mtyp == b"trak" {
            let mut trk = Mp4Track::new();
            parse_mp4_trak(moov_payload, mp + mhdr, mp + msz, &mut trk);
            if trk.is_video && !trk.avcc_extradata.is_empty() && vid_trk.is_none() {
                vid_trk = Some(trk);
            } else if trk.is_audio && (trk.aud_is_aac || trk.aud_is_mp3 || trk.aud_is_pcm) && aud_trk.is_none() {
                aud_trk = Some(trk);
            }
        }
        mp += msz;
    }

    let vtrk = vid_trk.ok_or("MP4 has no H.264 (avc1) or H.265/HEVC (hvc1/hev1) video track")?;
    let frames = vtrk.build_samples(file_len);
    if frames.is_empty() {
        return Err("MP4 video track has no frames");
    }
    let fps_num = if vtrk.timescale > 0 && vtrk.sample_delta > 0 {
        ((vtrk.timescale as u64 + (vtrk.sample_delta as u64 / 2)) / vtrk.sample_delta as u64).clamp(1, 60)
    } else {
        24
    };
    let audio = aud_trk.and_then(|at| {
        let chunks = at.build_samples(file_len);
        let total_bytes: usize = chunks.iter().map(|&(_, l)| l).sum();
        if total_bytes > 0 && at.aud_sr > 0 && at.aud_ch > 0 {
            Some(AudioTrack {
                chunks,
                total_bytes,
                channels: at.aud_ch,
                sample_rate: at.aud_sr,
                bits_per_sample: if at.aud_is_mp3 || at.aud_is_aac { 16 } else { at.aud_bits.max(8) },
                is_mp3: at.aud_is_mp3,
                is_aac: at.aud_is_aac,
                aac_config: at.aud_aac_config,
            })
        } else {
            None
        }
    });

    Ok(ParsedVideo {
        container: container_name,
        codec: if vtrk.is_h265 { VideoCodec::H265 } else { VideoCodec::H264 },
        frames,
        h264_extradata: vtrk.avcc_extradata,
        h264_nal_len_size: vtrk.nal_len_size,
        h264_keyframes: vtrk.stss,
        width: vtrk.width,
        height: vtrk.height,
        fps_num,
        fps_den: 1,
        audio,
    })
}

fn try_open_http_mp4(url: &str) -> Result<(ParsedVideo, usize), String> {
    let (head, total_opt) = crate::http::fetch_range_with_total(url, 0, 16)?;
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return Err("Remote stream is not an MP4/MOV container (missing ftyp)".to_string());
    }
    let file_len = total_opt.ok_or_else(|| "Server did not return Content-Range total size".to_string())?;
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos + 8 <= file_len && steps < 64 {
        steps += 1;
        let (hdr_bytes, _) = if pos == 0 {
            (head.clone(), Some(file_len))
        } else {
            crate::http::fetch_range_with_total(url, pos, 16)?
        };
        if hdr_bytes.len() < 8 {
            break;
        }
        let mut sz = rd_u32_be(&hdr_bytes, 0) as usize;
        let typ = [hdr_bytes[4], hdr_bytes[5], hdr_bytes[6], hdr_bytes[7]];
        let mut hdr = 8usize;
        if sz == 1 && hdr_bytes.len() >= 16 {
            sz = rd_u64_be(&hdr_bytes, 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = file_len - pos;
        }
        if sz < hdr || pos + sz > file_len {
            break;
        }
        if &typ == b"moov" {
            let moov_len = sz - hdr;
            if moov_len > 32 * 1024 * 1024 {
                return Err("Remote MP4 moov atom exceeds 32 MiB limit".to_string());
            }
            let (moov_bytes, _) = crate::http::fetch_range_with_total(url, pos + hdr, moov_len)?;
            let parsed = parse_mp4_moov(&moov_bytes, file_len, "MP4 (HTTP Stream)")
                .map_err(|e| e.to_string())?;
            return Ok((parsed, file_len));
        }
        pos += sz;
    }
    Err("Remote MP4 has no moov atom".to_string())
}

fn try_open_streaming_mp4(name: &str) -> Option<(ParsedVideo, usize)> {
    let file_len = ramfs::file_size(name)?;
    if file_len <= 32 * 1024 * 1024 {
        return None;
    }
    let head = ramfs::read_slice(name, 0, 12)?;
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return None;
    }
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos + 8 <= file_len && steps < 64 {
        steps += 1;
        let hdr_bytes = ramfs::read_slice(name, pos, 16)?;
        if hdr_bytes.len() < 8 {
            break;
        }
        let mut sz = rd_u32_be(&hdr_bytes, 0) as usize;
        let typ = [hdr_bytes[4], hdr_bytes[5], hdr_bytes[6], hdr_bytes[7]];
        let mut hdr = 8usize;
        if sz == 1 && hdr_bytes.len() >= 16 {
            sz = rd_u64_be(&hdr_bytes, 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = file_len - pos;
        }
        if sz < hdr || pos + sz > file_len {
            break;
        }
        if &typ == b"moov" {
            let moov_len = sz - hdr;
            if moov_len > 32 * 1024 * 1024 {
                return None;
            }
            let moov_bytes = ramfs::read_slice(name, pos + hdr, moov_len)?;
            let parsed = parse_mp4_moov(&moov_bytes, file_len, "MP4 (Disk Stream)").ok()?;
            return Some((parsed, file_len));
        }
        pos += sz;
    }
    None
}

fn parse_mp4(data: &[u8]) -> Result<ParsedVideo, &'static str> {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let mut sz = rd_u32_be(data, pos) as usize;
        let typ = &data[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= data.len() {
            sz = rd_u64_be(data, pos + 8) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = data.len() - pos;
        }
        if sz < hdr || pos + sz > data.len() {
            break;
        }
        if typ == b"moov" {
            return parse_mp4_moov(&data[pos + hdr..pos + sz], data.len(), "MP4 (ISO-BMFF)");
        }
        pos += sz;
    }
    Err("MP4 has no moov atom")
}

/// Split a raw Annex-B H.264 stream into access units `(offset, len)` and collect IDR keyframe indices.
fn split_annex_b_aus(data: &[u8]) -> (Vec<(usize, usize)>, Vec<usize>) {
    let mut nal_starts: Vec<(usize, u8)> = Vec::new();
    let mut i = 0usize;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 && i + 3 < data.len() {
                nal_starts.push((i, data[i + 3] & 0x1F));
                i += 3;
                continue;
            } else if data[i + 2] == 0 && data[i + 3] == 1 && i + 4 < data.len() {
                nal_starts.push((i, data[i + 4] & 0x1F));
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
    let mut is_idr = false;
    for &(off, ntype) in &nal_starts {
        let is_vcl = matches!(ntype, 1..=5);
        if has_vcl && (matches!(ntype, 6 | 7 | 8 | 9) || is_vcl) {
            if let Some(st) = au_start {
                if is_idr {
                    keys.push(aus.len());
                }
                aus.push((st, off - st));
            }
            au_start = Some(off);
            has_vcl = is_vcl;
            is_idr = ntype == 5;
        } else {
            if au_start.is_none() {
                au_start = Some(off);
            }
            if is_vcl {
                has_vcl = true;
            }
            if ntype == 5 {
                is_idr = true;
            }
        }
    }
    if has_vcl {
        if let Some(st) = au_start {
            if is_idr {
                keys.push(aus.len());
            }
            aus.push((st, data.len() - st));
        }
    }
    (aus, keys)
}

fn avcc_sample_to_annex_b_into(
    sample: &[u8],
    nal_len_size: usize,
    extradata: &[u8],
    include_extradata: bool,
    out: &mut Vec<u8>,
) {
    out.clear();
    if include_extradata && !extradata.is_empty() {
        out.extend_from_slice(extradata);
    }
    if nal_len_size == 0 {
        out.extend_from_slice(sample);
        return;
    }
    let mut pos = 0usize;
    while pos + nal_len_size <= sample.len() {
        let mut nlen = 0usize;
        for j in 0..nal_len_size {
            nlen = (nlen << 8) | (sample[pos + j] as usize);
        }
        pos += nal_len_size;
        if nlen == 0 || pos + nlen > sample.len() {
            break;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(&sample[pos..pos + nlen]);
        pos += nlen;
    }
}

fn avcc_sample_to_annex_b(sample: &[u8], nal_len_size: usize, extradata: &[u8], include_extradata: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(sample.len() + if include_extradata { extradata.len() } else { 0 } + 32);
    avcc_sample_to_annex_b_into(sample, nal_len_size, extradata, include_extradata, &mut out);
    out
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
    // 0. MP4 / MOV / M4V (ISO-BMFF): ftyp box at offset 4
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        return parse_mp4(data);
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

fn aac_f32_to_i16_interleaved(samples: &[f32], src_ch: u16, dst_ch: u16, out: &mut Vec<i16>) {
    let sc = src_ch.max(1) as usize;
    let dc = dst_ch.max(1) as usize;
    let frames = samples.len() / sc;
    out.reserve(frames * dc);
    for f in 0..frames {
        let base = f * sc;
        if dc == 1 {
            let mut sum = 0.0f32;
            for c in 0..sc {
                sum += samples[base + c];
            }
            let s = ((sum / sc as f32).clamp(-1.0, 1.0) * 32767.0) as i16;
            out.push(s);
        } else if sc == 1 {
            let s = (samples[base].clamp(-1.0, 1.0) * 32767.0) as i16;
            out.push(s);
            out.push(s);
        } else {
            let l = (samples[base].clamp(-1.0, 1.0) * 32767.0) as i16;
            let r = (samples[base + 1].clamp(-1.0, 1.0) * 32767.0) as i16;
            out.push(l);
            out.push(r);
        }
    }
}

fn build_wav_bytes(sr: u32, ch: u16, pcm: &[i16]) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let block_align = ch * 2;
    let byte_rate = sr * (block_align as u32);
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.wrapping_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&ch.to_le_bytes());
    wav.extend_from_slice(&sr.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for &s in pcm {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

fn build_aac_wav_from_chunk_stream(
    stream_src: Option<&StreamBackend>,
    raw: &[u8],
    aud: &AudioTrack,
    start_chunk: usize,
) -> Option<Vec<u8>> {
    if start_chunk >= aud.chunks.len() || aud.aac_config.is_empty() {
        return None;
    }
    let mut dec = rusty_aac::AacDecoder::with_config_bytes(&aud.aac_config).ok()?;
    let (_, free, _) = crate::allocator::stats();
    let max_samples = (free.saturating_sub(8 * 1024 * 1024) / 6).min(6 * 1024 * 1024);
    let mut pcm: Vec<i16> = Vec::new();
    let mut out_sr = aud.sample_rate;
    let mut out_ch = aud.channels.clamp(1, 2);

    let mut cache_off = 0usize;
    let mut cache: Vec<u8> = Vec::new();

    let prime_start = start_chunk.saturating_sub(2);
    for ci in prime_start..aud.chunks.len() {
        let (off, len) = aud.chunks[ci];
        let pkt: &[u8] = if let Some(backend) = stream_src {
            if off < cache_off || off + len > cache_off + cache.len() {
                let want = (1024 * 1024).max(len);
                cache = backend.read_slice(off, want)?;
                cache_off = off;
            }
            let rel = off - cache_off;
            if rel + len > cache.len() {
                break;
            }
            &cache[rel..rel + len]
        } else {
            if off + len > raw.len() {
                break;
            }
            &raw[off..off + len]
        };
        if let Ok(decoded) = dec.decode(pkt, None) {
            if decoded.sample_rate > 0 {
                out_sr = decoded.sample_rate;
            }
            if decoded.channels > 0 {
                out_ch = decoded.channels.clamp(1, 2);
            }
            if ci >= start_chunk {
                aac_f32_to_i16_interleaved(&decoded.samples, decoded.channels, out_ch, &mut pcm);
                if pcm.len() >= max_samples {
                    break;
                }
            }
        }
    }
    if pcm.is_empty() {
        return None;
    }
    Some(build_wav_bytes(out_sr, out_ch, &pcm))
}

/// Public helper: decode an ADTS `.aac` or MP4/M4A `.m4a` audio stream into interleaved 16-bit PCM.
pub fn decode_aac_to_pcm(data: &[u8]) -> Result<(u32, u16, Vec<i16>), &'static str> {
    // 1. MP4 / M4A container
    if data.len() >= 12 && &data[4..8] == b"ftyp" {
        let mut aud_trk: Option<Mp4Track> = None;
        let mut pos = 0usize;
        while pos + 8 <= data.len() {
            let mut sz = rd_u32_be(data, pos) as usize;
            let typ = &data[pos + 4..pos + 8];
            let mut hdr = 8usize;
            if sz == 1 && pos + 16 <= data.len() {
                sz = rd_u64_be(data, pos + 8) as usize;
                hdr = 16;
            } else if sz == 0 {
                sz = data.len() - pos;
            }
            if sz < hdr || pos + sz > data.len() {
                break;
            }
            if typ == b"moov" {
                let mut mp = pos + hdr;
                let mend = pos + sz;
                while mp + 8 <= mend {
                    let mut msz = rd_u32_be(data, mp) as usize;
                    let mtyp = &data[mp + 4..mp + 8];
                    let mut mhdr = 8usize;
                    if msz == 1 && mp + 16 <= mend {
                        msz = rd_u64_be(data, mp + 8) as usize;
                        mhdr = 16;
                    } else if msz == 0 {
                        msz = mend - mp;
                    }
                    if msz < mhdr || mp + msz > mend {
                        break;
                    }
                    if mtyp == b"trak" {
                        let mut trk = Mp4Track::new();
                        parse_mp4_trak(data, mp + mhdr, mp + msz, &mut trk);
                        if trk.is_audio && trk.aud_is_aac && !trk.aud_aac_config.is_empty() {
                            aud_trk = Some(trk);
                            break;
                        }
                    }
                    mp += msz;
                }
            }
            pos += sz;
        }
        let trk = aud_trk.ok_or("MP4/M4A contains no AAC audio track")?;
        let chunks = trk.build_samples(data.len());
        let mut dec = rusty_aac::AacDecoder::with_config_bytes(&trk.aud_aac_config)
            .map_err(|_| "Invalid AAC AudioSpecificConfig")?;
        let mut pcm = Vec::new();
        let mut out_sr = trk.aud_sr;
        let mut out_ch = trk.aud_ch.clamp(1, 2);
        for (off, len) in chunks {
            if off + len <= data.len() {
                if let Ok(d) = dec.decode(&data[off..off + len], None) {
                    if d.sample_rate > 0 { out_sr = d.sample_rate; }
                    if d.channels > 0 { out_ch = d.channels.clamp(1, 2); }
                    aac_f32_to_i16_interleaved(&d.samples, d.channels, out_ch, &mut pcm);
                }
            }
        }
        if pcm.is_empty() {
            return Err("AAC M4A decode produced no audio");
        }
        return Ok((out_sr, out_ch, pcm));
    }

    // 2. Raw ADTS `.aac` stream
    if !rusty_aac::is_adts(data) {
        return Err("Not a valid ADTS AAC or M4A stream");
    }
    let mut dec = rusty_aac::AacDecoder::new();
    let mut pcm = Vec::new();
    let mut out_sr = 44100u32;
    let mut out_ch = 2u16;
    let mut pos = 0usize;
    while pos + 7 <= data.len() {
        if !rusty_aac::is_adts(&data[pos..]) {
            pos += 1;
            continue;
        }
        let Ok(hdr) = rusty_aac::parse_adts(&data[pos..]) else {
            pos += 1;
            continue;
        };
        if hdr.frame_length < hdr.header_len || pos + hdr.frame_length > data.len() {
            break;
        }
        if let Ok(d) = dec.decode(&data[pos..pos + hdr.frame_length], None) {
            if d.sample_rate > 0 { out_sr = d.sample_rate; }
            if d.channels > 0 { out_ch = d.channels.clamp(1, 2); }
            aac_f32_to_i16_interleaved(&d.samples, d.channels, out_ch, &mut pcm);
        }
        pos += hdr.frame_length;
    }
    if pcm.is_empty() {
        return Err("ADTS AAC decode produced no audio");
    }
    Ok((out_sr, out_ch, pcm))
}

/// Public helper: decode `.aac` (ADTS) or `.m4a`/`.mp4` AAC audio and start background AC'97 playback.
pub fn start_aac_bg(name: &str, data: &[u8]) -> Result<(), &'static str> {
    let (sr, ch, pcm) = decode_aac_to_pcm(data)?;
    let wav = build_wav_bytes(sr, ch, &pcm);
    ac97::start_wav_bg(name, &wav)
}

fn sync_audio_to_frame(st: &VideoState, frame_idx: usize) {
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
                if st.h264_decode_idx < st.frames.len() {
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
    start_internal(path, None, false);
}

pub fn start_from_gui(path: &str) {
    start_internal(path, None, true);
}

pub fn start_in_fat32(display_name: &str, fat_path: &str) {
    start_internal(display_name, Some(fat_path), false);
}

fn draw_loading_overlay(filename: &str, stage: &str, pct: usize, detail: &str) {
    fb::with_fb(|f| {
        let fw = f.width();
        let fh = f.height();
        let cw = 500usize.min(fw.saturating_sub(32));
        let ch = 148usize;
        let cx = (fw.saturating_sub(cw)) / 2;
        let cy = (fh.saturating_sub(ch)) / 2;

        f.fill_rect(cx + 6, cy + 6, cw, ch, 6, 8, 12);
        f.fill_rect(cx, cy, cw, ch, 18, 22, 34);
        f.draw_rect_outline(cx, cy, cw, ch, 88, 166, 255);
        f.fill_rect(cx + 1, cy + 1, cw.saturating_sub(2), 28, 26, 33, 48);
        f.draw_str_8x8(cx + 14, cy + 11, "ArnsVideo | Loading Media (not frozen!)", 125, 207, 255, 1);

        let max_c = cw.saturating_sub(28) / 8;
        let f_line = alloc::format!("File  : {}", filename);
        let f_trim = if f_line.len() > max_c { &f_line[..max_c] } else { f_line.as_str() };
        f.draw_str_8x8(cx + 14, cy + 44, f_trim, 230, 236, 250, 1);

        let s_trim = if stage.len() > max_c { &stage[..max_c] } else { stage };
        f.draw_str_8x8(cx + 14, cy + 64, s_trim, 158, 206, 106, 1);

        let bx = cx + 14;
        let by = cy + 88;
        let bw = cw.saturating_sub(28);
        let bh = 16usize;
        f.fill_rect(bx, by, bw, bh, 12, 15, 24);
        f.draw_rect_outline(bx, by, bw, bh, 56, 68, 96);
        let fill_w = (bw.saturating_sub(4) * pct.min(100)) / 100;
        if fill_w > 0 {
            f.fill_rect(bx + 2, by + 2, fill_w, bh - 4, 88, 166, 255);
        }

        let d_trim = if detail.len() > max_c { &detail[..max_c] } else { detail };
        f.draw_str_8x8(cx + 14, cy + 116, d_trim, 148, 160, 188, 1);
    });
}

fn start_internal(display_name: &str, fat_path: Option<&str>, from_gui: bool) {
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

    // Fast zero-RAM Streaming path: HTTP/HTTPS Range stream OR large ArnsFS MP4 (> 32 MiB)!
    let is_http = display_name.starts_with("http://") || display_name.starts_with("https://");
    let (raw, parsed, stream_src, stream_file_len) = if is_http {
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
                if !from_gui {
                    crate::println!("ArnsVideo HTTP error: {}", e);
                }
                return;
            }
        }
    } else if fat_path.is_none() {
        if let Some((p, flen)) = try_open_streaming_mp4(display_name) {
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
                    let (_, free, _) = crate::allocator::stats();
                    crate::println!(
                        "ArnsVideo: Cannot load '{}' (not found or not enough free RAM — {} MiB free).",
                        display_name,
                        free / (1024 * 1024)
                    );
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

    let mut st = VideoState {
        filename: display_name.to_string(),
        container: parsed.container,
        codec: parsed.codec,
        raw,
        stream_src,
        stream_file_len,
        stream_cache_off: 0,
        stream_cache: Vec::new(),
        frames: parsed.frames,
        mpeg_dec: if is_mpeg1 { Some(plmpeg::Decoder::new()) } else { None },
        mpeg_push_idx: 0,
        mpeg_seq_hdr: seq_hdr,
        h264_dec: if is_h264 { Some(SendH264Decoder(rusty_h264::Decoder::new())) } else { None },
        h265_dec: if is_h265 { Some(rusty_h265::Decoder::new()) } else { None },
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
                    if let Some(f) = pop_next_h264_yuv(st, &mut skip_budget) {
                        final_f = Some(f);
                        decoded_in_step += 1;
                    }
                    ac97::poll();
                    // If still behind and no disposable B-frames were available, advance 1 extra frame
                    if skip_budget > 0 {
                        if let Some(f) = pop_next_h264_yuv(st, &mut skip_budget) {
                            final_f = Some(f);
                            decoded_in_step += 1;
                        }
                        ac97::poll();
                    }
                    if let Some(f) = final_f {
                        st.last_w = f.width;
                        st.last_h = f.height;
                        st.last_yuv = Some(f);
                        decoded_ok = true;
                    }
                }
            } else if st.codec == VideoCodec::H265 {
                let prev = st.last_decoded.unwrap_or(0);
                if st.cur_frame < prev || st.cur_frame.saturating_sub(prev) > 120 {
                    seek_h265_to_frame(st, st.cur_frame);
                    decoded_ok = st.last_hevc.is_some();
                    decoded_in_step = 1;
                } else {
                    let steps = st.cur_frame.saturating_sub(prev).clamp(1, 2);
                    let mut final_f = None;
                    for _ in 0..steps {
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
                                for dx in 0..draw_w {
                                    let sx = x_lut[dx];
                                    let y_raw = if downscale {
                                        let sx1 = (sx + 1).min(iw - 1);
                                        (((y_data[y_row + sx] >> y_shift) as i32
                                            + (y_data[y_row + sx1] >> y_shift) as i32
                                            + (y_data[y_row1 + sx] >> y_shift) as i32
                                            + (y_data[y_row1 + sx1] >> y_shift) as i32
                                            + 2) >> 2)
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
                        });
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

        if st.show_hud {
            // Top bar
            f.fill_rect(0, 0, fb_w, top_h, 20, 24, 38);
            f.fill_rect(0, top_h - 1, fb_w, 1, 122, 162, 247);

            let aud_lbl = if let Some(ref a) = st.audio {
                if a.is_aac {
                    format!("AAC {}Hz {}ch", a.sample_rate, a.channels)
                } else if a.is_mp3 {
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
                VideoCodec::H264 => "H.264",
                VideoCodec::H265 => "H.265/HEVC",
            };
            let status = if st.paused { "PAUSED" } else { "PLAYING" };
            let loop_s = if st.looping { "LOOP" } else { "ONCE" };
            let right_hdr = format!("Vol:{}% [{}|{}]", ac97::volume(), status, loop_s);
            let rx = fb_w.saturating_sub(right_hdr.len() * 8 + 10);

            let max_left_chars = rx.saturating_sub(26) / 8;
            let left_hdr_full = format!(
                "ArnsVideo | {} | {} {}x{} @ {}fps | {}",
                st.filename, codec_lbl, st.width, st.height, st.fps_num, aud_lbl
            );
            let left_hdr = if left_hdr_full.len() > max_left_chars && max_left_chars >= 4 {
                format!("{}...", &left_hdr_full[..max_left_chars - 3])
            } else if left_hdr_full.len() > max_left_chars {
                left_hdr_full[..max_left_chars].to_string()
            } else {
                left_hdr_full
            };
            f.draw_str_8x8(10, 10, &left_hdr, 125, 207, 255, 1);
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
                VideoCodec::H265 => "H.265/HEVC (rusty_h265 SIMD)",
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
