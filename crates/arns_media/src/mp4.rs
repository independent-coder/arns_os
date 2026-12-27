use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::host;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    Mjpeg,
    Mpeg1,
    H264,
    H265,
}

pub struct AudioTrack {
    pub chunks: Vec<(usize, usize)>, // (offset, len) in `raw` — zero-copy!
    pub total_bytes: usize,
    pub channels: u16,
    pub sample_rate: u32,
    pub bits_per_sample: u16,
    pub is_mp3: bool,
    pub is_aac: bool,
    pub aac_config: Vec<u8>,
}


pub enum StreamBackend {
    ArnsFs(String),
    Ntfs(String),
    Http(String),
}

impl StreamBackend {
    pub fn read_slice(&self, offset: usize, len: usize) -> Option<Vec<u8>> {
        match self {
            StreamBackend::ArnsFs(name) => host::read_file_range(name, offset, len),
            StreamBackend::Ntfs(path) => host::ntfs_read_file_range(path, offset, len),
            StreamBackend::Http(url) => host::http_fetch_range_with_total(url, offset, len)
                .ok()
                .map(|(b, _)| b),
        }
    }
}

#[inline]
pub fn rd_u16_le(b: &[u8], off: usize) -> u16 {
    if off + 2 > b.len() {
        return 0;
    }
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
pub fn rd_u32_le(b: &[u8], off: usize) -> u32 {
    if off + 4 > b.len() {
        return 0;
    }
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub fn rd_u32_be(b: &[u8], off: usize) -> u32 {
    if off + 4 > b.len() {
        return 0;
    }
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub fn rd_u64_be(b: &[u8], off: usize) -> u64 {
    if off + 8 > b.len() {
        return 0;
    }
    u64::from_be_bytes([
        b[off], b[off + 1], b[off + 2], b[off + 3],
        b[off + 4], b[off + 5], b[off + 6], b[off + 7],
    ])
}

#[inline]
pub fn rd_u16_be(b: &[u8], off: usize) -> u16 {
    if off + 2 > b.len() {
        return 0;
    }
    u16::from_be_bytes([b[off], b[off + 1]])
}

pub struct ParsedVideo {
    pub container: &'static str,
    pub codec: VideoCodec,
    pub frames: Vec<(usize, usize)>,
    pub h264_extradata: Vec<u8>,
    pub h264_nal_len_size: usize,
    pub h264_keyframes: Vec<usize>,
    pub width: usize,
    pub height: usize,
    pub fps_num: u64,
    pub fps_den: u64,
    pub audio: Option<AudioTrack>,
}

// ============================= MP4 / ISO-BMFF DEMUXER =============================

struct Mp4Track {
    is_video: bool,
    is_audio: bool,
    timescale: u32,
    sample_delta: u32,
    pub width: usize,
    pub height: usize,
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
pub(crate) fn parse_esds_audio(es: &[u8]) -> Option<(u8, Vec<u8>)> {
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

pub(crate) fn parse_avcc(b: &[u8]) -> (Vec<u8>, usize) {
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
pub(crate) fn parse_hvcc(b: &[u8]) -> (Vec<u8>, usize) {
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

pub fn try_open_http_mp4(url: &str) -> Result<(ParsedVideo, usize), String> {
    let (head, total_opt) = host::http_fetch_range_with_total(url, 0, 16)?;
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
            host::http_fetch_range_with_total(url, pos, 16)?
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
            let (moov_bytes, _) = host::http_fetch_range_with_total(url, pos + hdr, moov_len)?;
            let parsed = parse_mp4_moov(&moov_bytes, file_len, "MP4 (HTTP Stream)")
                .map_err(|e| e.to_string())?;
            return Ok((parsed, file_len));
        }
        pos += sz;
    }
    Err("Remote MP4 has no moov atom".to_string())
}

pub fn try_open_streaming_mp4(name: &str) -> Option<(ParsedVideo, usize)> {
    let file_len = host::file_size(name)?;
    if file_len <= 32 * 1024 * 1024 {
        return None;
    }
    try_open_streaming_mp4_with(
        file_len,
        "MP4 (Disk Stream)",
        |off, len| host::read_file_range(name, off, len),
    )
}

pub fn try_open_streaming_mp4_ntfs(path: &str) -> Option<(ParsedVideo, usize)> {
    let file_len = host::ntfs_file_size(path)?;
    if file_len <= 32 * 1024 * 1024 {
        return None;
    }
    try_open_streaming_mp4_with(
        file_len,
        "MP4 (NTFS Stream)",
        |off, len| host::ntfs_read_file_range(path, off, len),
    )
}

fn try_open_streaming_mp4_with<F>(
    file_len: usize,
    label: &'static str,
    read_range: F,
) -> Option<(ParsedVideo, usize)>
where
    F: Fn(usize, usize) -> Option<Vec<u8>>,
{
    let head = read_range(0, 12)?;
    if head.len() < 12 || &head[4..8] != b"ftyp" {
        return None;
    }
    let mut pos = 0usize;
    let mut steps = 0usize;
    while pos + 8 <= file_len && steps < 64 {
        steps += 1;
        let hdr_bytes = read_range(pos, 16)?;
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
            if moov_len > 64 * 1024 * 1024 {
                return None;
            }
            let moov_bytes = read_range(pos + hdr, moov_len)?;
            let parsed = parse_mp4_moov(&moov_bytes, file_len, label).ok()?;
            return Some((parsed, file_len));
        }
        pos += sz;
    }
    None
}

pub fn parse_mp4(data: &[u8]) -> Result<ParsedVideo, &'static str> {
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
pub fn split_annex_b_aus(data: &[u8]) -> (Vec<(usize, usize)>, Vec<usize>) {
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

pub fn avcc_sample_to_annex_b_into(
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

pub fn avcc_sample_to_annex_b(sample: &[u8], nal_len_size: usize, extradata: &[u8], include_extradata: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(sample.len() + if include_extradata { extradata.len() } else { 0 } + 32);
    avcc_sample_to_annex_b_into(sample, nal_len_size, extradata, include_extradata, &mut out);
    out
}


pub fn build_wav_from_offset(raw: &[u8], aud: &AudioTrack, byte_offset: usize) -> Option<Vec<u8>> {
    let bytes_per_sample = (aud.bits_per_sample / 8).max(1) as usize;
    let block_align = (aud.channels as usize) * bytes_per_sample;
    let aligned_off = (byte_offset / block_align) * block_align;
    if aligned_off >= aud.total_bytes {
        return None;
    }
    let rem = aud.total_bytes - aligned_off;
    let free = host::free_ram_bytes();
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

pub fn build_mp3_from_offset(raw: &[u8], aud: &AudioTrack, byte_offset: usize) -> Option<Vec<u8>> {
    if byte_offset >= aud.total_bytes {
        return None;
    }
    let rem = aud.total_bytes - byte_offset;
    let free = host::free_ram_bytes();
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

pub(crate) fn aac_f32_to_i16_interleaved(samples: &[f32], src_ch: u16, dst_ch: u16, out: &mut Vec<i16>) {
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

pub fn build_wav_bytes(sr: u32, ch: u16, pcm: &[i16]) -> Vec<u8> {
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

pub fn build_aac_wav_from_chunk_stream(
    stream_src: Option<&StreamBackend>,
    raw: &[u8],
    aud: &AudioTrack,
    start_chunk: usize,
) -> Option<Vec<u8>> {
    if start_chunk >= aud.chunks.len() || aud.aac_config.is_empty() {
        return None;
    }
    let mut dec = rusty_aac::AacDecoder::with_config_bytes(&aud.aac_config).ok()?;
    let free = host::free_ram_bytes();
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

