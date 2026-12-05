use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{ac97, fat32, fb, interrupts, ramfs};

static ACTIVE: AtomicBool = AtomicBool::new(false);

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
    raw: Vec<u8>,
    frames: Vec<(usize, usize)>, // (offset, len) in `raw`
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
    dirty: bool,
    // Stats
    frames_rendered: u64,
    frames_dropped: u64,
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
            if fmt_tag == 1 || fmt_tag == 0x0055 {
                // 1 = PCM, 0x0055 = MP3 (MPEG-1 Layer 3)
                *aud_is_mp3 = fmt_tag == 0x0055;
                *aud_ch = rd_u16_le(data, payload_start + 2);
                *aud_sr = rd_u32_le(data, payload_start + 4);
                *aud_bits = if *aud_is_mp3 { 16 } else { rd_u16_le(data, payload_start + 14) };
            }
        } else if fourcc.len() == 4 && (&fourcc[2..4] == b"dc" || &fourcc[2..4] == b"db") {
            if size >= 2 && data[payload_start] == 0xFF && data[payload_start + 1] == 0xD8 {
                out_frames.push((payload_start, size));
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
            return Err("AVI contains no MJPEG video frames (encode with -c:v mjpeg)");
        }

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
            frames,
            width,
            height,
            fps_num,
            fps_den: 1,
            audio,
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
    // Guard against OOM: ensure free heap can fit this WAV buffer + 32 MiB safety headroom
    let (_, free, _) = crate::allocator::stats();
    if rem.saturating_add(32 * 1024 * 1024) > free {
        return None;
    }
    let data_len = rem as u32;
    let byte_rate = aud.sample_rate * (block_align as u32);

    let mut wav = Vec::with_capacity(44 + rem);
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
    for &(off, len) in &aud.chunks {
        let end = cursor + len;
        if end > aligned_off {
            let skip = aligned_off.saturating_sub(cursor);
            let slice_start = off + skip;
            let slice_end = (off + len).min(raw.len());
            if slice_start < slice_end {
                wav.extend_from_slice(&raw[slice_start..slice_end]);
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
    if rem.saturating_add(16 * 1024 * 1024) > free {
        return None;
    }
    let mut mp3 = Vec::with_capacity(rem);
    let mut cursor = 0usize;
    for &(off, len) in &aud.chunks {
        let end = cursor + len;
        if end > byte_offset {
            let skip = byte_offset.saturating_sub(cursor);
            let slice_start = off + skip;
            let slice_end = (off + len).min(raw.len());
            if slice_start < slice_end {
                mp3.extend_from_slice(&raw[slice_start..slice_end]);
            }
        }
        cursor = end;
    }
    // Align to first MP3 frame sync (0xFF 0xE0..0xFF) if we sought into the middle of a frame
    if byte_offset > 0 {
        if let Some(pos) = mp3.windows(2).position(|w| w[0] == 0xFF && (w[1] & 0xE0) == 0xE0) {
            if pos > 0 {
                mp3.drain(..pos);
            }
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
            let _ = ac97::start_mp3_bg(&st.filename, mp3);
        }
    } else {
        let bytes_per_sec = (aud.sample_rate as u64)
            * (aud.channels as u64)
            * ((aud.bits_per_sample / 8).max(1) as u64);
        let byte_off = ((frame_idx as u64) * bytes_per_sec * st.fps_den) / st.fps_num.max(1);
        if let Some(wav) = build_wav_from_offset(&st.raw, aud, byte_off as usize) {
            let _ = ac97::start_wav_bg(&st.filename, &wav);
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

    let mut st = VideoState {
        filename: display_name.to_string(),
        raw,
        frames: parsed.frames,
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
        dirty: true,
        frames_rendered: 0,
        frames_dropped: 0,
    };

    // Decode first frame immediately so dimensions are known
    if let Some(&(off, len)) = st.frames.first() {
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

pub fn handle_key(key: DecodedKey) {
    let mut seek_delta: Option<isize> = None;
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
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_hud = !st.show_hud;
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
            st.cur_frame = next;
            st.play_start_frame = next;
            st.play_start_tick = interrupts::ticks();
            st.last_decoded = None;
            sync_audio_to_frame(st, next);
            st.dirty = true;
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

        if st.last_decoded != Some(st.cur_frame) {
            if let Some(&(off, len)) = st.frames.get(st.cur_frame) {
                if let Some((w, h, rgb)) = decode_jpeg_frame(&st.raw[off..off + len]) {
                    st.last_w = w;
                    st.last_h = h;
                    st.last_rgb = rgb;
                    st.last_decoded = Some(st.cur_frame);
                    st.frames_rendered += 1;
                    should_render = true;
                }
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
            let left_hdr = format!(
                "ArnsVideo | {} | {}x{} @ {}fps | {}",
                st.filename, st.width, st.height, st.fps_num, aud_lbl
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

            let hints = "Space:Play/Pause  <-/->:Seek +/-5s  Up/Dn:Vol  L:Loop  H:HUD  Q/Esc:Quit";
            f.draw_str_8x8(10, by + 23, hints, 155, 168, 205, 1);
        }

        f.present();
    });
}
