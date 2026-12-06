use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{arnszip, ramfs};

const HUD_H: usize = 28;
const BOT_H: usize = 22;

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct DecodedImage {
    width: usize,
    height: usize,
    format: &'static str,
    /// Packed RGB888 (width * height * 3)
    rgb: Vec<u8>,
}

struct ViewerState {
    filename: String,
    fat_dir: Option<String>,
    no_limit: bool,
    file_bytes: usize,
    gallery_pos: usize,
    gallery_total: usize,
    img: DecodedImage,
    fit_mode: bool,
    zoom_pct: usize,
    pan_x: isize,
    pan_y: isize,
    rotation: u8,
    flip_h: bool,
    show_hud: bool,
    show_info: bool,
    dragging: bool,
    drag_x: i32,
    drag_y: i32,
    mouse_x: i32,
    mouse_y: i32,
    cursor_saved: bool,
    saved_x: usize,
    saved_y: usize,
    saved_patch: [u8; 26 * 26 * 4],
    dirty: bool,
}

static STATE: Mutex<Option<ViewerState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::Relaxed);
    *STATE.lock() = None;
}

fn decode_iaz(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 8 || &data[0..4] != b"IAZ1" {
        return Err("Invalid IAZ header");
    }
    let w = u16::from_le_bytes([data[4], data[5]]) as usize;
    let h = u16::from_le_bytes([data[6], data[7]]) as usize;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("Invalid IAZ dimensions (try: view -no_limit <file>)");
    }
    let raw = arnszip::decompress(&data[8..]).map_err(|_| "IAZ ArnsZip decompression failed")?;
    if raw.len() < w * h * 3 {
        return Err("IAZ truncated pixel data");
    }
    Ok(DecodedImage {
        width: w,
        height: h,
        format: "IAZ",
        rgb: raw[..w * h * 3].to_vec(),
    })
}

fn decode_bmp(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 54 || &data[0..2] != b"BM" {
        return Err("Invalid BMP header");
    }
    let pixel_off = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
    let w_i32 = i32::from_le_bytes([data[18], data[19], data[20], data[21]]);
    let h_i32 = i32::from_le_bytes([data[22], data[23], data[24], data[25]]);
    let bpp = u16::from_le_bytes([data[28], data[29]]);
    let comp = u32::from_le_bytes([data[30], data[31], data[32], data[33]]);

    if comp != 0 || (bpp != 24 && bpp != 32) {
        return Err("Only uncompressed 24/32-bit BMP supported");
    }
    if w_i32 <= 0 || h_i32 == 0 {
        return Err("Invalid BMP dimensions");
    }
    let w = w_i32 as usize;
    let h = h_i32.unsigned_abs() as usize;
    let top_down = h_i32 < 0;
    if !no_limit && (w > 4096 || h > 4096) {
        return Err("BMP too large (try: view -no_limit <file>)");
    }

    let bytes_pp = (bpp / 8) as usize;
    let row_raw = w * bytes_pp;
    let stride = (row_raw + 3) & !3;
    if pixel_off + stride * h > data.len() {
        return Err("BMP pixel data truncated");
    }

    let mut rgb = vec![0u8; w * h * 3];
    for y in 0..h {
        let src_y = if top_down { y } else { h - 1 - y };
        let src_row = pixel_off + src_y * stride;
        let dst_row = y * w * 3;
        for x in 0..w {
            let s = src_row + x * bytes_pp;
            let d = dst_row + x * 3;
            rgb[d] = data[s + 2];     // R
            rgb[d + 1] = data[s + 1]; // G
            rgb[d + 2] = data[s];     // B
        }
    }

    Ok(DecodedImage {
        width: w,
        height: h,
        format: "BMP",
        rgb,
    })
}

fn decode_ppm(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 11 || &data[0..2] != b"P6" {
        return Err("Invalid PPM P6 header");
    }
    let mut pos = 2usize;
    let mut nums = [0usize; 3];
    let mut n_idx = 0;

    while n_idx < 3 && pos < data.len() {
        // Skip whitespace & comments
        while pos < data.len() {
            if data[pos] == b'#' {
                while pos < data.len() && data[pos] != b'\n' {
                    pos += 1;
                }
            } else if data[pos].is_ascii_whitespace() {
                pos += 1;
            } else {
                break;
            }
        }
        let start = pos;
        while pos < data.len() && data[pos].is_ascii_digit() {
            pos += 1;
        }
        if start == pos {
            return Err("Malformed PPM header");
        }
        let s = core::str::from_utf8(&data[start..pos]).map_err(|_| "Bad PPM UTF-8")?;
        nums[n_idx] = s.parse::<usize>().map_err(|_| "Bad PPM number")?;
        n_idx += 1;
    }

    // Single whitespace byte after maxval
    if pos < data.len() && data[pos].is_ascii_whitespace() {
        pos += 1;
    }

    let (w, h, maxval) = (nums[0], nums[1], nums[2]);
    if w == 0 || h == 0 || (!no_limit && (w > 4096 || h > 4096)) || maxval != 255 {
        return Err("Unsupported PPM dimensions/maxval (try: view -no_limit <file>)");
    }
    let needed = w.saturating_mul(h).saturating_mul(3);
    if pos + needed > data.len() {
        return Err("PPM pixel data truncated");
    }
    Ok(DecodedImage {
        width: w,
        height: h,
        format: "PPM",
        rgb: data[pos..pos + needed].to_vec(),
    })
}

fn decode_png(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    let hdr = minipng::decode_png_header(data).map_err(|_| "Invalid PNG header")?;
    let w = hdr.width() as usize;
    let h = hdr.height() as usize;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("PNG dimensions too large (try: view -no_limit <file>)");
    }
    let req = hdr.required_bytes_rgba8bpc();
    let (_, free, _) = crate::allocator::stats();
    let needed = req.saturating_add(w.saturating_mul(h).saturating_mul(3));
    if needed.saturating_add(1024 * 1024) > free {
        crate::println!(
            "  ({}x{} needs {} MiB decoded, only {} MiB kernel heap free)",
            w, h, needed / (1024 * 1024), free / (1024 * 1024)
        );
        return Err("PNG too large for free kernel heap");
    }
    let mut buf = vec![0u8; req];
    let mut img = minipng::decode_png(data, &mut buf).map_err(|_| "PNG decode failed")?;
    img.convert_to_rgba8bpc().map_err(|_| "PNG RGBA conversion failed")?;
    let px = img.pixels();
    let mut rgb = vec![0u8; w * h * 3];
    for i in 0..(w * h) {
        let s = i * 4;
        let d = i * 3;
        let a = px[s + 3] as u16;
        // Alpha-blend over dark slate (20, 22, 28)
        rgb[d] = ((px[s] as u16 * a + 20 * (255 - a)) / 255) as u8;
        rgb[d + 1] = ((px[s + 1] as u16 * a + 22 * (255 - a)) / 255) as u8;
        rgb[d + 2] = ((px[s + 2] as u16 * a + 28 * (255 - a)) / 255) as u8;
    }
    Ok(DecodedImage {
        width: w,
        height: h,
        format: "PNG",
        rgb,
    })
}

fn decode_jpeg(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    let mut decoder = if no_limit {
        let opts = zune_jpeg::zune_core::options::DecoderOptions::default()
            .set_max_width(65535)
            .set_max_height(65535);
        zune_jpeg::JpegDecoder::new_with_options(data, opts)
    } else {
        zune_jpeg::JpegDecoder::new(data)
    };
    decoder.decode_headers().map_err(|_| "Invalid JPEG header")?;
    let info = decoder.info().ok_or("Missing JPEG info")?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("JPEG dimensions too large (try: view -no_limit <file>)");
    }
    let needed = w.saturating_mul(h).saturating_mul(3);
    let (_, free, _) = crate::allocator::stats();
    let is_progressive = data.windows(2).any(|w2| w2 == [0xFF, 0xC2]);
    let peak_needed = if is_progressive {
        needed.saturating_mul(2).saturating_add(32 * 1024 * 1024)
    } else {
        needed.saturating_add(if no_limit { 8 * 1024 * 1024 } else { 16 * 1024 * 1024 })
    };
    if peak_needed > free {
        crate::println!(
            "  ({}x{} {} needs ~{} MiB peak RAM, only {} MiB kernel heap free)",
            w,
            h,
            if is_progressive { "Progressive JPEG" } else { "JPEG" },
            peak_needed / (1024 * 1024),
            free / (1024 * 1024)
        );
        return Err("JPEG too large for free kernel heap");
    }
    let mut pixels = decoder.decode().map_err(|_| "JPEG decode failed")?;
    let rgb = if pixels.len() >= needed {
        pixels.truncate(needed);
        pixels
    } else if pixels.len() >= w * h {
        // Grayscale JPEG
        let mut out = vec![0u8; needed];
        for i in 0..(w * h) {
            let g = pixels[i];
            out[i * 3] = g;
            out[i * 3 + 1] = g;
            out[i * 3 + 2] = g;
        }
        out
    } else {
        return Err("JPEG unexpected output size");
    };
    Ok(DecodedImage {
        width: w,
        height: h,
        format: "JPEG",
        rgb,
    })
}

fn decode_webp(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    let mut dec = ai_image_webp::WebPDecoder::new(no_std_io::io::Cursor::new(data))
        .map_err(|_| "Invalid WebP header")?;
    let (w_u32, h_u32) = dec.dimensions();
    let w = w_u32 as usize;
    let h = h_u32 as usize;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("WebP dimensions too large (try: -no_limit)");
    }
    let has_alpha = dec.has_alpha();
    let buf_sz = dec.output_buffer_size().ok_or("WebP buffer size overflow")?;
    let (_, free, _) = crate::allocator::stats();
    if buf_sz.saturating_add(16 * 1024 * 1024) > free {
        return Err("WebP too large for free kernel heap");
    }
    let mut out = vec![0u8; buf_sz];
    dec.read_image(&mut out).map_err(|_| "WebP decode failed")?;
    if has_alpha {
        let mut rgb = vec![0u8; w * h * 3];
        for i in 0..(w * h) {
            let s = i * 4;
            let d = i * 3;
            let a = out[s + 3] as u16;
            rgb[d] = ((out[s] as u16 * a + 20 * (255 - a)) / 255) as u8;
            rgb[d + 1] = ((out[s + 1] as u16 * a + 22 * (255 - a)) / 255) as u8;
            rgb[d + 2] = ((out[s + 2] as u16 * a + 28 * (255 - a)) / 255) as u8;
        }
        Ok(DecodedImage { width: w, height: h, format: "WebP", rgb })
    } else {
        Ok(DecodedImage { width: w, height: h, format: "WebP", rgb: out })
    }
}

fn decode_qoi(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 14 + 8 || &data[0..4] != b"qoif" {
        return Err("Invalid QOI header");
    }
    let w = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let h = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;
    let channels = data[12];
    if w == 0 || h == 0 || (channels != 3 && channels != 4) || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("Invalid QOI dimensions");
    }
    let total_px = w.saturating_mul(h);
    let (_, free, _) = crate::allocator::stats();
    if total_px.saturating_mul(3).saturating_add(8 * 1024 * 1024) > free {
        return Err("QOI too large for free kernel heap");
    }
    let mut rgb = vec![0u8; total_px * 3];
    let mut index = [[0u8; 4]; 64];
    let mut px = [0u8, 0u8, 0u8, 255u8];
    let mut pos = 14usize;
    let end = data.len().saturating_sub(8);
    let mut run = 0usize;

    for i in 0..total_px {
        if run > 0 {
            run -= 1;
        } else if pos < end {
            let b1 = data[pos];
            pos += 1;
            if b1 == 0xFE && pos + 3 <= end {
                px[0] = data[pos];
                px[1] = data[pos + 1];
                px[2] = data[pos + 2];
                pos += 3;
            } else if b1 == 0xFF && pos + 4 <= end {
                px[0] = data[pos];
                px[1] = data[pos + 1];
                px[2] = data[pos + 2];
                px[3] = data[pos + 3];
                pos += 4;
            } else if (b1 & 0xC0) == 0x00 {
                px = index[(b1 & 0x3F) as usize];
            } else if (b1 & 0xC0) == 0x40 {
                px[0] = px[0].wrapping_add(((b1 >> 4) & 3).wrapping_sub(2));
                px[1] = px[1].wrapping_add(((b1 >> 2) & 3).wrapping_sub(2));
                px[2] = px[2].wrapping_add((b1 & 3).wrapping_sub(2));
            } else if (b1 & 0xC0) == 0x80 && pos < end {
                let b2 = data[pos];
                pos += 1;
                let vg = (b1 & 0x3F).wrapping_sub(32);
                px[0] = px[0].wrapping_add(vg.wrapping_sub(8).wrapping_add((b2 >> 4) & 0x0F));
                px[1] = px[1].wrapping_add(vg);
                px[2] = px[2].wrapping_add(vg.wrapping_sub(8).wrapping_add(b2 & 0x0F));
            } else if (b1 & 0xC0) == 0xC0 {
                run = (b1 & 0x3F) as usize;
            }
            let hash = ((px[0] as usize * 3) + (px[1] as usize * 5) + (px[2] as usize * 7) + (px[3] as usize * 11)) & 63;
            index[hash] = px;
        }
        let d = i * 3;
        if px[3] == 255 {
            rgb[d] = px[0];
            rgb[d + 1] = px[1];
            rgb[d + 2] = px[2];
        } else {
            let a = px[3] as u16;
            rgb[d] = ((px[0] as u16 * a + 20 * (255 - a)) / 255) as u8;
            rgb[d + 1] = ((px[1] as u16 * a + 22 * (255 - a)) / 255) as u8;
            rgb[d + 2] = ((px[2] as u16 * a + 28 * (255 - a)) / 255) as u8;
        }
    }
    Ok(DecodedImage { width: w, height: h, format: "QOI", rgb })
}

fn decode_gif(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 13 || (&data[0..6] != b"GIF87a" && &data[0..6] != b"GIF89a") {
        return Err("Invalid GIF header");
    }
    let w = u16::from_le_bytes([data[6], data[7]]) as usize;
    let h = u16::from_le_bytes([data[8], data[9]]) as usize;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("Invalid GIF dimensions");
    }
    let packed = data[10];
    let mut pos = 13usize;
    let gct = if (packed & 0x80) != 0 {
        let sz = 3 * (1usize << ((packed & 7) + 1));
        if pos + sz > data.len() {
            return Err("Truncated GIF global palette");
        }
        let s = &data[pos..pos + sz];
        pos += sz;
        Some(s)
    } else {
        None
    };

    let mut transp_idx: Option<u8> = None;
    while pos < data.len() {
        match data[pos] {
            0x21 => {
                // Extension block
                if pos + 2 >= data.len() {
                    break;
                }
                let label = data[pos + 1];
                pos += 2;
                if label == 0xF9 && pos + 5 < data.len() && data[pos] == 4 {
                    if (data[pos + 1] & 1) != 0 {
                        transp_idx = Some(data[pos + 4]);
                    }
                }
                while pos < data.len() {
                    let blk = data[pos] as usize;
                    pos += 1;
                    if blk == 0 {
                        break;
                    }
                    pos = pos.saturating_add(blk).min(data.len());
                }
            }
            0x2C => {
                // Image descriptor
                if pos + 10 > data.len() {
                    return Err("Truncated GIF image descriptor");
                }
                let ix = u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as usize;
                let iy = u16::from_le_bytes([data[pos + 3], data[pos + 4]]) as usize;
                let iw = u16::from_le_bytes([data[pos + 5], data[pos + 6]]) as usize;
                let ih = u16::from_le_bytes([data[pos + 7], data[pos + 8]]) as usize;
                let ipack = data[pos + 9];
                pos += 10;
                let interlaced = (ipack & 0x40) != 0;
                let palette = if (ipack & 0x80) != 0 {
                    let sz = 3 * (1usize << ((ipack & 7) + 1));
                    if pos + sz > data.len() {
                        return Err("Truncated GIF local palette");
                    }
                    let s = &data[pos..pos + sz];
                    pos += sz;
                    s
                } else {
                    gct.ok_or("GIF missing color table")?
                };
                if pos >= data.len() {
                    return Err("Truncated GIF LZW data");
                }
                let min_code_size = data[pos] as usize;
                pos += 1;
                if min_code_size < 2 || min_code_size > 11 {
                    return Err("Invalid GIF LZW code size");
                }
                let mut lzw_bytes = Vec::new();
                while pos < data.len() {
                    let blk = data[pos] as usize;
                    pos += 1;
                    if blk == 0 {
                        break;
                    }
                    let end = (pos + blk).min(data.len());
                    lzw_bytes.extend_from_slice(&data[pos..end]);
                    pos = end;
                }

                // Pure-Rust LZW Decompressor
                let clear_code = 1usize << min_code_size;
                let eoi_code = clear_code + 1;
                let mut code_size = min_code_size + 1;
                let mut next_code = eoi_code + 1;
                let mut prefix = [0u16; 4096];
                let mut suffix = [0u8; 4096];
                for c in 0..clear_code {
                    suffix[c] = c as u8;
                }
                let mut stack = [0u8; 4096];
                let mut indices = Vec::with_capacity(iw.saturating_mul(ih));
                let mut bit_buf = 0u32;
                let mut bit_cnt = 0usize;
                let mut bpos = 0usize;
                let mut prev_code: Option<usize> = None;
                let mut first_char = 0u8;

                while indices.len() < iw.saturating_mul(ih) {
                    while bit_cnt < code_size && bpos < lzw_bytes.len() {
                        bit_buf |= (lzw_bytes[bpos] as u32) << bit_cnt;
                        bit_cnt += 8;
                        bpos += 1;
                    }
                    if bit_cnt < code_size {
                        break;
                    }
                    let code = (bit_buf & ((1u32 << code_size) - 1)) as usize;
                    bit_buf >>= code_size;
                    bit_cnt -= code_size;

                    if code == clear_code {
                        code_size = min_code_size + 1;
                        next_code = eoi_code + 1;
                        prev_code = None;
                        continue;
                    }
                    if code == eoi_code {
                        break;
                    }
                    let mut sp = 0usize;
                    let mut cur = code;
                    if cur >= next_code {
                        if let Some(pc) = prev_code {
                            stack[sp] = first_char;
                            sp += 1;
                            cur = pc;
                        } else {
                            break;
                        }
                    }
                    while cur >= clear_code && sp < 4095 {
                        stack[sp] = suffix[cur];
                        sp += 1;
                        cur = prefix[cur] as usize;
                    }
                    first_char = suffix[cur];
                    stack[sp] = first_char;
                    sp += 1;
                    while sp > 0 && indices.len() < iw * ih {
                        sp -= 1;
                        indices.push(stack[sp]);
                    }
                    if let Some(pc) = prev_code {
                        if next_code < 4096 {
                            prefix[next_code] = pc as u16;
                            suffix[next_code] = first_char;
                            next_code += 1;
                            if next_code == (1 << code_size) && code_size < 12 {
                                code_size += 1;
                            }
                        }
                    }
                    prev_code = Some(code);
                }

                let mut rgb = vec![0u8; w * h * 3];
                for i in 0..(w * h) {
                    rgb[i * 3] = 20;
                    rgb[i * 3 + 1] = 22;
                    rgb[i * 3 + 2] = 28;
                }
                let mut src_row = 0usize;
                let passes: &[(usize, usize)] = if interlaced {
                    &[(0, 8), (4, 8), (2, 4), (1, 2)]
                } else {
                    &[(0, 1)]
                };
                for &(start_y, step_y) in passes {
                    let mut ry = start_y;
                    while ry < ih && src_row < ih {
                        let dy = iy + ry;
                        if dy < h {
                            for rx in 0..iw {
                                let dx = ix + rx;
                                let si = src_row * iw + rx;
                                if dx < w && si < indices.len() {
                                    let ci = indices[si];
                                    if transp_idx == Some(ci) {
                                        continue;
                                    }
                                    let po = (ci as usize) * 3;
                                    if po + 2 < palette.len() {
                                        let dst = (dy * w + dx) * 3;
                                        rgb[dst] = palette[po];
                                        rgb[dst + 1] = palette[po + 1];
                                        rgb[dst + 2] = palette[po + 2];
                                    }
                                }
                            }
                        }
                        src_row += 1;
                        ry += step_y;
                    }
                }
                return Ok(DecodedImage { width: w, height: h, format: "GIF", rgb });
            }
            0x3B => break,
            _ => pos += 1,
        }
    }
    Err("GIF contains no image frame")
}

fn decode_tga(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 18 {
        return Err("Invalid TGA header");
    }
    let id_len = data[0] as usize;
    let cmap_type = data[1];
    let img_type = data[2];
    let w = u16::from_le_bytes([data[12], data[13]]) as usize;
    let h = u16::from_le_bytes([data[14], data[15]]) as usize;
    let bpp = data[16];
    let desc = data[17];
    let top_origin = (desc & 0x20) != 0;
    if cmap_type != 0 || (img_type != 2 && img_type != 3 && img_type != 10 && img_type != 11) {
        return Err("Unsupported TGA image type");
    }
    if w == 0 || h == 0 || (bpp != 8 && bpp != 24 && bpp != 32) || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("Invalid TGA dimensions or bit depth");
    }
    let bytes_pp = (bpp / 8) as usize;
    let mut pos = 18 + id_len;
    if pos >= data.len() {
        return Err("Truncated TGA data");
    }
    let total = w.saturating_mul(h);
    let mut rgb = vec![0u8; total * 3];
    let is_rle = img_type == 10 || img_type == 11;

    let mut write_px = |idx: usize, slice: &[u8]| {
        let x = idx % w;
        let y_raw = idx / w;
        let y = if top_origin { y_raw } else { h - 1 - y_raw };
        let dst = (y * w + x) * 3;
        if bytes_pp == 1 {
            let g = slice[0];
            rgb[dst] = g;
            rgb[dst + 1] = g;
            rgb[dst + 2] = g;
        } else if bytes_pp == 3 {
            rgb[dst] = slice[2];
            rgb[dst + 1] = slice[1];
            rgb[dst + 2] = slice[0];
        } else {
            let a = slice[3] as u16;
            rgb[dst] = ((slice[2] as u16 * a + 20 * (255 - a)) / 255) as u8;
            rgb[dst + 1] = ((slice[1] as u16 * a + 22 * (255 - a)) / 255) as u8;
            rgb[dst + 2] = ((slice[0] as u16 * a + 28 * (255 - a)) / 255) as u8;
        }
    };

    if !is_rle {
        for i in 0..total {
            if pos + bytes_pp > data.len() {
                break;
            }
            write_px(i, &data[pos..pos + bytes_pp]);
            pos += bytes_pp;
        }
    } else {
        let mut i = 0usize;
        while i < total && pos < data.len() {
            let hdr = data[pos];
            pos += 1;
            let count = ((hdr & 0x7F) as usize) + 1;
            if (hdr & 0x80) != 0 {
                if pos + bytes_pp > data.len() {
                    break;
                }
                let px = &data[pos..pos + bytes_pp];
                pos += bytes_pp;
                for _ in 0..count {
                    if i >= total {
                        break;
                    }
                    write_px(i, px);
                    i += 1;
                }
            } else {
                for _ in 0..count {
                    if i >= total || pos + bytes_pp > data.len() {
                        break;
                    }
                    write_px(i, &data[pos..pos + bytes_pp]);
                    pos += bytes_pp;
                    i += 1;
                }
            }
        }
    }
    Ok(DecodedImage { width: w, height: h, format: "TGA", rgb })
}

fn decode_ico(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() < 22 || data[0] != 0 || data[1] != 0 || data[2] != 1 || data[3] != 0 {
        return Err("Invalid ICO header");
    }
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    if count == 0 || 6 + count * 16 > data.len() {
        return Err("Invalid ICO directory");
    }
    // Pick largest icon entry
    let mut best = None;
    let mut best_area = 0usize;
    for i in 0..count {
        let e = 6 + i * 16;
        let ew = if data[e] == 0 { 256 } else { data[e] as usize };
        let eh = if data[e + 1] == 0 { 256 } else { data[e + 1] as usize };
        let sz = u32::from_le_bytes([data[e + 8], data[e + 9], data[e + 10], data[e + 11]]) as usize;
        let off = u32::from_le_bytes([data[e + 12], data[e + 13], data[e + 14], data[e + 15]]) as usize;
        if off + sz <= data.len() && ew * eh >= best_area {
            best_area = ew * eh;
            best = Some((ew, eh, off, sz));
        }
    }
    let (ew, eh, off, sz) = best.ok_or("No valid ICO image entry")?;
    let payload = &data[off..off + sz];
    if payload.len() >= 8 && &payload[0..8] == b"\x89PNG\r\n\x1a\n" {
        let mut img = decode_png(payload, no_limit)?;
        img.format = "ICO";
        return Ok(img);
    }
    // Embedded 32-bit/24-bit DIB BMP
    if payload.len() >= 40 {
        let hdr_sz = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
        let bpp = u16::from_le_bytes([payload[14], payload[15]]);
        if (bpp == 24 || bpp == 32) && hdr_sz <= payload.len() {
            let bpp_b = (bpp / 8) as usize;
            let stride = ((ew * bpp_b + 3) / 4) * 4;
            let mut rgb = vec![0u8; ew * eh * 3];
            for y in 0..eh {
                let sy = eh - 1 - y;
                let row = hdr_sz + sy * stride;
                for x in 0..ew {
                    let s = row + x * bpp_b;
                    if s + bpp_b <= payload.len() {
                        let d = (y * ew + x) * 3;
                        if bpp == 32 {
                            let a = payload[s + 3] as u16;
                            rgb[d] = ((payload[s + 2] as u16 * a + 20 * (255 - a)) / 255) as u8;
                            rgb[d + 1] = ((payload[s + 1] as u16 * a + 22 * (255 - a)) / 255) as u8;
                            rgb[d + 2] = ((payload[s] as u16 * a + 28 * (255 - a)) / 255) as u8;
                        } else {
                            rgb[d] = payload[s + 2];
                            rgb[d + 1] = payload[s + 1];
                            rgb[d + 2] = payload[s];
                        }
                    }
                }
            }
            return Ok(DecodedImage { width: ew, height: eh, format: "ICO", rgb });
        }
    }
    Err("Unsupported ICO entry format")
}

fn decode_pgm_pbm(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    let magic = &data[0..2];
    let mut pos = 2usize;
    let next_num = |p: &mut usize| -> Option<usize> {
        while *p < data.len() {
            if data[*p] == b'#' {
                while *p < data.len() && data[*p] != b'\n' {
                    *p += 1;
                }
            } else if data[*p].is_ascii_whitespace() {
                *p += 1;
            } else {
                break;
            }
        }
        let start = *p;
        while *p < data.len() && data[*p].is_ascii_digit() {
            *p += 1;
        }
        core::str::from_utf8(&data[start..*p]).ok()?.parse().ok()
    };
    let w = next_num(&mut pos).ok_or("Invalid PNM width")?;
    let h = next_num(&mut pos).ok_or("Invalid PNM height")?;
    if w == 0 || h == 0 || (!no_limit && (w > 8192 || h > 8192)) {
        return Err("Invalid PNM dimensions");
    }
    let mut rgb = vec![0u8; w * h * 3];
    if magic == b"P5" {
        let maxv = next_num(&mut pos).unwrap_or(255).max(1);
        if pos < data.len() && data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        for i in 0..(w * h) {
            let g = if pos + i < data.len() {
                ((data[pos + i] as usize * 255) / maxv).min(255) as u8
            } else {
                0
            };
            rgb[i * 3] = g;
            rgb[i * 3 + 1] = g;
            rgb[i * 3 + 2] = g;
        }
        Ok(DecodedImage { width: w, height: h, format: "PGM", rgb })
    } else if magic == b"P4" {
        if pos < data.len() && data[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let row_bytes = (w + 7) / 8;
        for y in 0..h {
            for x in 0..w {
                let bi = pos + y * row_bytes + (x / 8);
                let bit = if bi < data.len() { (data[bi] >> (7 - (x & 7))) & 1 } else { 0 };
                let g = if bit != 0 { 0u8 } else { 255u8 };
                let d = (y * w + x) * 3;
                rgb[d] = g;
                rgb[d + 1] = g;
                rgb[d + 2] = g;
            }
        }
        Ok(DecodedImage { width: w, height: h, format: "PBM", rgb })
    } else if magic == b"P3" {
        let maxv = next_num(&mut pos).unwrap_or(255).max(1);
        for i in 0..(w * h) {
            let r = ((next_num(&mut pos).unwrap_or(0) * 255) / maxv).min(255) as u8;
            let g = ((next_num(&mut pos).unwrap_or(0) * 255) / maxv).min(255) as u8;
            let b = ((next_num(&mut pos).unwrap_or(0) * 255) / maxv).min(255) as u8;
            rgb[i * 3] = r;
            rgb[i * 3 + 1] = g;
            rgb[i * 3 + 2] = b;
        }
        Ok(DecodedImage { width: w, height: h, format: "PPM", rgb })
    } else {
        let maxv = next_num(&mut pos).unwrap_or(255).max(1);
        for i in 0..(w * h) {
            let g = ((next_num(&mut pos).unwrap_or(0) * 255) / maxv).min(255) as u8;
            rgb[i * 3] = g;
            rgb[i * 3 + 1] = g;
            rgb[i * 3 + 2] = g;
        }
        Ok(DecodedImage { width: w, height: h, format: "PGM", rgb })
    }
}

pub fn decode_to_rgb(data: &[u8]) -> Result<(usize, usize, &'static str, Vec<u8>), &'static str> {
    let img = decode_auto(data, true)?;
    Ok((img.width, img.height, img.format, img.rgb))
}

fn decode_auto(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png(data, no_limit)
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg(data, no_limit)
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        decode_webp(data, no_limit)
    } else if data.len() >= 6 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        decode_gif(data, no_limit)
    } else if data.len() >= 14 && &data[0..4] == b"qoif" {
        decode_qoi(data, no_limit)
    } else if data.len() >= 4 && &data[0..4] == b"IAZ1" {
        decode_iaz(data, no_limit)
    } else if data.len() >= 2 && &data[0..2] == b"BM" {
        decode_bmp(data, no_limit)
    } else if data.len() >= 22 && data[0] == 0 && data[1] == 0 && data[2] == 1 && data[3] == 0 {
        decode_ico(data, no_limit)
    } else if data.len() >= 2 && &data[0..2] == b"P6" {
        decode_ppm(data, no_limit)
    } else if data.len() >= 2 && (&data[0..2] == b"P5" || &data[0..2] == b"P4" || &data[0..2] == b"P3" || &data[0..2] == b"P2") {
        decode_pgm_pbm(data, no_limit)
    } else if data.len() >= 18 && data[1] == 0 && matches!(data[2], 2 | 3 | 10 | 11) && matches!(data[16], 8 | 24 | 32) {
        decode_tga(data, no_limit)
    } else {
        Err("Unsupported image format (PNG, JPEG, WebP, GIF, QOI, BMP, TGA, ICO, IAZ, PPM/PGM/PBM)")
    }
}

/// Decode an image at its full native resolution `(width, height, format_name, rgb888)`.
pub fn decode_full(
    data: &[u8],
    no_limit: bool,
) -> Result<(usize, usize, &'static str, Vec<u8>), &'static str> {
    let img = decode_auto(data, no_limit)?;
    Ok((img.width, img.height, img.format, img.rgb))
}

/// Decode an image into a compact anti-aliased thumbnail `(orig_w, orig_h, thumb_w, thumb_h, format_name, rgb888)`
/// so ArnsWM 2.0's preview window uses < 600 KiB instead of keeping 70 MiB full-res buffers on the heap.
pub fn decode_thumbnail(
    data: &[u8],
    max_dim: usize,
) -> Option<(usize, usize, usize, usize, &'static str, Vec<u8>)> {
    let img = decode_auto(data, false).ok()?;
    let iw = img.width;
    let ih = img.height;
    if iw <= max_dim && ih <= max_dim {
        return Some((iw, ih, iw, ih, img.format, img.rgb));
    }
    let (tw, th) = if iw >= ih {
        (max_dim, (ih * max_dim / iw).max(1))
    } else {
        ((iw * max_dim / ih).max(1), max_dim)
    };
    let mut thumb = vec![0u8; tw * th * 3];
    for dy in 0..th {
        let sy0 = (dy * ih) / th;
        let sy1 = (((dy + 1) * ih) / th).max(sy0 + 1).min(ih);
        for dx in 0..tw {
            let sx0 = (dx * iw) / tw;
            let sx1 = (((dx + 1) * iw) / tw).max(sx0 + 1).min(iw);
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let count = ((sy1 - sy0) * (sx1 - sx0)) as u32;
            for sy in sy0..sy1 {
                let row_off = sy * iw * 3;
                for sx in sx0..sx1 {
                    let p = row_off + sx * 3;
                    r_sum += img.rgb[p] as u32;
                    g_sum += img.rgb[p + 1] as u32;
                    b_sum += img.rgb[p + 2] as u32;
                }
            }
            let d = (dy * tw + dx) * 3;
            thumb[d] = (r_sum / count) as u8;
            thumb[d + 1] = (g_sum / count) as u8;
            thumb[d + 2] = (b_sum / count) as u8;
        }
    }
    Some((iw, ih, tw, th, img.format, thumb))
}

pub fn start_from_bytes(label: &str, data: &[u8]) {
    start_from_bytes_in(label, data, None, false);
}

pub fn start_from_fat32(dir: &str, name: &str) {
    start_from_fat32_with_opts(dir, name, false);
}

pub fn start_from_fat32_with_opts(dir: &str, name: &str, no_limit: bool) {
    let full = if dir == "/" || dir.is_empty() {
        format!("/{}", name)
    } else {
        format!("{}/{}", dir.trim_end_matches('/'), name)
    };
    match crate::fat32::read_file(&full) {
        Ok(data) => start_from_bytes_in(name, &data, Some(dir.to_string()), no_limit),
        Err(e) => crate::println!("ArnsView FAT32 error: {}", e),
    }
}

fn start_from_bytes_in(label: &str, data: &[u8], fat_dir: Option<String>, no_limit: bool) {
    // Free any previously open image buffer BEFORE allocating the new decoded image
    *STATE.lock() = None;
    let img = match decode_auto(data, no_limit) {
        Ok(i) => i,
        Err(e) => {
            crate::println!("ArnsView error: {}", e);
            return;
        }
    };

    let (gallery_pos, gallery_total) = gallery_position(label, fat_dir.as_deref());
    *STATE.lock() = Some(ViewerState {
        filename: label.to_string(),
        fat_dir,
        no_limit,
        file_bytes: data.len(),
        gallery_pos,
        gallery_total,
        img,
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
        rotation: 0,
        flip_h: false,
        show_hud: true,
        show_info: false,
        dragging: false,
        drag_x: 0,
        drag_y: 0,
        mouse_x: 400,
        mouse_y: 300,
        cursor_saved: false,
        saved_x: 0,
        saved_y: 0,
        saved_patch: [0; 26 * 26 * 4],
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

fn arns_gallery_list(cur_name: &str) -> Vec<String> {
    let parent = match cur_name.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    };
    ramfs::list_dir(parent)
        .into_iter()
        .filter(|(n, _, is_dir)| !*is_dir && is_image_file(n))
        .map(|(n, _, _)| {
            if parent.is_empty() {
                n
            } else {
                format!("{}/{}", parent, n)
            }
        })
        .collect()
}

fn gallery_position(cur_name: &str, fat_dir: Option<&str>) -> (usize, usize) {
    let imgs: Vec<String> = if let Some(dir) = fat_dir {
        crate::fat32::list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.is_dir && is_image_file(&e.name))
            .map(|e| e.name)
            .collect()
    } else {
        arns_gallery_list(cur_name)
    };
    let total = imgs.len();
    let pos = imgs
        .iter()
        .position(|n| n.eq_ignore_ascii_case(cur_name))
        .map(|i| i + 1)
        .unwrap_or(1);
    (pos, total.max(1))
}

pub fn start(filename: &str) {
    start_with_opts(filename, false);
}

pub fn start_with_opts(filename: &str, no_limit: bool) {
    if filename.starts_with("http://") || filename.starts_with("https://") {
        if let Some(bytes) = crate::http::fetch_body(filename) {
            let short = filename.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("RAM");
            start_from_bytes_in(short, &bytes, None, no_limit);
        } else {
            crate::println!("ArnsView: Failed to download '{}'", filename);
        }
        return;
    }
    let Some(data) = ramfs::read(filename) else {
        crate::println!("File not found: '{}'", filename);
        return;
    };

    let img = match decode_auto(&data, no_limit) {
        Ok(i) => i,
        Err(e) => {
            crate::println!("ArnsView error: {}", e);
            return;
        }
    };

    let (gallery_pos, gallery_total) = gallery_position(filename, None);
    *STATE.lock() = Some(ViewerState {
        filename: filename.to_string(),
        fat_dir: None,
        no_limit,
        file_bytes: data.len(),
        gallery_pos,
        gallery_total,
        img,
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
        rotation: 0,
        flip_h: false,
        show_hud: true,
        show_info: false,
        dragging: false,
        drag_x: 0,
        drag_y: 0,
        mouse_x: 400,
        mouse_y: 300,
        cursor_saved: false,
        saved_x: 0,
        saved_y: 0,
        saved_patch: [0; 26 * 26 * 4],
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

fn is_image_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || lower.ends_with(".png")
        || lower.ends_with(".webp")
        || lower.ends_with(".gif")
        || lower.ends_with(".qoi")
        || lower.ends_with(".bmp")
        || lower.ends_with(".tga")
        || lower.ends_with(".ico")
        || lower.ends_with(".iaz")
        || lower.ends_with(".ppm")
        || lower.ends_with(".pgm")
        || lower.ends_with(".pbm")
}

fn cycle_image(step: isize) {
    let (cur_name, fat_dir, no_limit) = match STATE.lock().as_ref() {
        Some(st) => (st.filename.clone(), st.fat_dir.clone(), st.no_limit),
        None => return,
    };
    let imgs: Vec<String> = if let Some(ref dir) = fat_dir {
        crate::fat32::list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.is_dir && is_image_file(&e.name))
            .map(|e| e.name)
            .collect()
    } else {
        arns_gallery_list(&cur_name)
    };
    if imgs.len() <= 1 {
        return;
    }
    let idx = imgs
        .iter()
        .position(|n| n.eq_ignore_ascii_case(&cur_name))
        .unwrap_or(0) as isize;
    let next_idx = (idx + step).rem_euclid(imgs.len() as isize) as usize;
    let next_name = imgs[next_idx].clone();
    // Free current full-res image BEFORE reading & decoding the next one
    *STATE.lock() = None;
    if let Some(dir) = fat_dir {
        start_from_fat32_with_opts(&dir, &next_name, no_limit);
    } else if let Some(data) = ramfs::read(&next_name) {
        start_from_bytes_in(&next_name, &data, None, no_limit);
    }
}

pub fn handle_key(key: DecodedKey) {
    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        DecodedKey::Unicode('f') | DecodedKey::Unicode('F') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = !st.fit_mode;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => {
            if let Some(st) = STATE.lock().as_mut() {
                let next = (st.zoom_pct * 5 / 4).max(st.zoom_pct + 25).min(1600);
                if next != st.zoom_pct {
                    st.pan_x = (st.pan_x * next as isize) / (st.zoom_pct as isize);
                    st.pan_y = (st.pan_y * next as isize) / (st.zoom_pct as isize);
                    st.zoom_pct = next;
                    st.dirty = true;
                }
            }
        }
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => {
            if let Some(st) = STATE.lock().as_mut() {
                let next = (st.zoom_pct * 4 / 5).min(st.zoom_pct.saturating_sub(20)).max(25);
                if next != st.zoom_pct {
                    st.pan_x = (st.pan_x * next as isize) / (st.zoom_pct as isize);
                    st.pan_y = (st.pan_y * next as isize) / (st.zoom_pct as isize);
                    st.zoom_pct = next;
                    st.dirty = true;
                }
            }
        }
        DecodedKey::Unicode('0') | DecodedKey::Unicode(' ') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = true;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.rotation = 0;
                st.flip_h = false;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('1') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = false;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.rotation = (st.rotation + 1) & 3;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('m') | DecodedKey::Unicode('M') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.flip_h = !st.flip_h;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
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
        DecodedKey::RawKey(KeyCode::ArrowLeft) => {
            let should_cycle = STATE
                .lock()
                .as_ref()
                .map(|st| st.fit_mode && st.zoom_pct <= 100)
                .unwrap_or(false);
            if should_cycle {
                cycle_image(-1);
            } else if let Some(st) = STATE.lock().as_mut() {
                st.pan_x -= 64;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('a') | DecodedKey::Unicode('A') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.pan_x -= 64;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) => {
            let should_cycle = STATE
                .lock()
                .as_ref()
                .map(|st| st.fit_mode && st.zoom_pct <= 100)
                .unwrap_or(false);
            if should_cycle {
                cycle_image(1);
            } else if let Some(st) = STATE.lock().as_mut() {
                st.pan_x += 64;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.pan_x += 64;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('p') | DecodedKey::Unicode('P') => {
            cycle_image(-1);
        }
        DecodedKey::Unicode('n') | DecodedKey::Unicode('N') => {
            cycle_image(1);
        }
        DecodedKey::RawKey(KeyCode::ArrowUp)
        | DecodedKey::Unicode('w')
        | DecodedKey::Unicode('W') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.pan_y -= 64;
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown)
        | DecodedKey::Unicode('s')
        | DecodedKey::Unicode('S') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.pan_y += 64;
                st.dirty = true;
            }
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h <= HUD_H {
        return;
    }

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };
    let scroll = crate::mouse::take_scroll();
    if scroll != 0 {
        let next = if scroll < 0 {
            (st.zoom_pct * 5 / 4).max(st.zoom_pct + 25).min(1600)
        } else {
            (st.zoom_pct * 4 / 5).min(st.zoom_pct.saturating_sub(20)).max(25)
        };
        if next != st.zoom_pct {
            st.pan_x = (st.pan_x * next as isize) / (st.zoom_pct as isize);
            st.pan_y = (st.pan_y * next as isize) / (st.zoom_pct as isize);
            st.zoom_pct = next;
            st.dirty = true;
        }
    }

    // Smooth mouse click-and-drag panning (full native HD coordinates)
    let (mx, my, buttons) = crate::mouse::state_hd();
    let left = (buttons & 1) != 0;
    if left {
        if st.dragging {
            let dx = (mx - st.drag_x) as isize;
            let dy = (my - st.drag_y) as isize;
            if dx != 0 || dy != 0 {
                st.pan_x -= dx;
                st.pan_y -= dy;
                st.drag_x = mx;
                st.drag_y = my;
                st.mouse_x = mx;
                st.mouse_y = my;
                st.dirty = true;
            }
        } else {
            st.dragging = true;
            st.drag_x = mx;
            st.drag_y = my;
            st.mouse_x = mx;
            st.mouse_y = my;
            st.dirty = true;
        }
    } else if st.dragging {
        st.dragging = false;
        st.mouse_x = mx;
        st.mouse_y = my;
        st.dirty = true; // Re-render crisp anti-aliased frame on mouse release
    }

    if st.dirty {
        st.dirty = false;
        st.mouse_x = mx;
        st.mouse_y = my;
        fb::with_fb(|f| {
            render(f, st, fb_w, fb_h);
            let px = (st.mouse_x.max(0) as usize).saturating_sub(9).min(fb_w.saturating_sub(1));
            let py = (st.mouse_y.max(0) as usize).saturating_sub(9).min(fb_h.saturating_sub(1));
            f.save_rect_bytes(px, py, 26, 26, &mut st.saved_patch);
            st.saved_x = px;
            st.saved_y = py;
            st.cursor_saved = true;
            draw_viewer_cursor(f, st.mouse_x, st.mouse_y, st.dragging);
        });
    } else if mx != st.mouse_x || my != st.mouse_y {
        // Ultra-fast 20x20 cursor patch update on hover (0.01ms, never redraws the photo!)
        st.mouse_x = mx;
        st.mouse_y = my;
        fb::with_fb_no_present(|f| {
            if st.cursor_saved {
                f.restore_rect_bytes(st.saved_x, st.saved_y, 26, 26, &st.saved_patch);
                f.present_rect(st.saved_x, st.saved_y, 26, 26);
            }
            let px = (mx.max(0) as usize).saturating_sub(9).min(fb_w.saturating_sub(1));
            let py = (my.max(0) as usize).saturating_sub(9).min(fb_h.saturating_sub(1));
            f.save_rect_bytes(px, py, 26, 26, &mut st.saved_patch);
            st.saved_x = px;
            st.saved_y = py;
            st.cursor_saved = true;
            draw_viewer_cursor(f, mx, my, false);
            f.present_rect(px, py, 26, 26);
        });
    }
}

fn draw_viewer_cursor(f: &mut Framebuffer, mx: i32, my: i32, dragging: bool) {
    if dragging {
        let ix = mx.max(0) as isize;
        let iy = my.max(0) as isize;
        let put = |fb: &mut Framebuffer, x: isize, y: isize, r: u8, g: u8, b: u8| {
            if x >= 0 && y >= 0 {
                fb.put_pixel(x as usize, y as usize, r, g, b);
            }
        };
        for d in -8isize..=8 {
            put(f, ix + d, iy - 1, 0, 0, 0);
            put(f, ix + d, iy + 1, 0, 0, 0);
            put(f, ix - 1, iy + d, 0, 0, 0);
            put(f, ix + 1, iy + d, 0, 0, 0);
        }
        for d in -8isize..=8 {
            put(f, ix + d, iy, 255, 255, 255);
            put(f, ix, iy + d, 255, 255, 255);
        }
        for k in 1isize..=3 {
            put(f, ix - k, iy - 8 + k, 125, 207, 255);
            put(f, ix + k, iy - 8 + k, 125, 207, 255);
            put(f, ix - k, iy + 8 - k, 125, 207, 255);
            put(f, ix + k, iy + 8 - k, 125, 207, 255);
            put(f, ix - 8 + k, iy - k, 125, 207, 255);
            put(f, ix - 8 + k, iy + k, 125, 207, 255);
            put(f, ix + 8 - k, iy - k, 125, 207, 255);
            put(f, ix + 8 - k, iy + k, 125, 207, 255);
        }
    } else {
        const SHAPE: [&[u8]; 14] = [
            b"X",
            b"XX",
            b"X.X",
            b"X..X",
            b"X...X",
            b"X....X",
            b"X.....X",
            b"X......X",
            b"X.......X",
            b"X.....XXXX",
            b"X..X..X",
            b"X.X X..X",
            b"XX   X..X",
            b"X     XX",
        ];
        let bx = mx.max(0) as usize;
        let by = my.max(0) as usize;
        for (dy, row) in SHAPE.iter().enumerate() {
            for (dx, &c) in row.iter().enumerate() {
                match c {
                    b'X' => f.put_pixel(bx + dx, by + dy, 0, 0, 0),
                    b'.' => f.put_pixel(bx + dx, by + dy, 255, 255, 255),
                    _ => {}
                }
            }
        }
    }
}

#[inline]
fn map_rot_flip(
    x: usize,
    y: usize,
    ow: usize,
    oh: usize,
    rot: u8,
    flip_h: bool,
) -> (usize, usize) {
    let fx = if flip_h { ow - 1 - x } else { x };
    match rot & 3 {
        1 => (y, ow - 1 - fx),         // 90° CW
        2 => (ow - 1 - fx, oh - 1 - y), // 180°
        3 => (oh - 1 - y, fx),          // 270° CW
        _ => (fx, y),
    }
}

fn render(f: &mut Framebuffer, st: &mut ViewerState, fb_w: usize, fb_h: usize) {
    // Deep dark Tokyo Night canvas
    f.clear(14, 16, 22);

    let top_h = if st.show_hud { HUD_H } else { 0 };
    let bot_h = if st.show_hud { BOT_H } else { 0 };
    let view_w = fb_w;
    let view_h = fb_h.saturating_sub(top_h + bot_h).max(1);

    let raw_w = st.img.width;
    let raw_h = st.img.height;
    let (iw, ih) = if (st.rotation & 1) == 1 {
        (raw_h, raw_w)
    } else {
        (raw_w, raw_h)
    };

    let (base_w, base_h) = if st.fit_mode {
        if iw * view_h >= ih * view_w {
            let dw = view_w;
            let dh = (ih * view_w / iw).max(1).min(view_h);
            (dw, dh)
        } else {
            let dh = view_h;
            let dw = (iw * view_h / ih).max(1).min(view_w);
            (dw, dh)
        }
    } else {
        (iw, ih)
    };

    let virt_w = ((base_w * st.zoom_pct) / 100).max(1);
    let virt_h = ((base_h * st.zoom_pct) / 100).max(1);

    // Clamp pan so image never scrolls off-screen
    let max_pan_x = (virt_w as isize - view_w as isize).max(0) / 2;
    let max_pan_y = (virt_h as isize - view_h as isize).max(0) / 2;
    st.pan_x = st.pan_x.clamp(-max_pan_x, max_pan_x);
    st.pan_y = st.pan_y.clamp(-max_pan_y, max_pan_y);

    let draw_w = virt_w.min(view_w);
    let draw_h = virt_h.min(view_h);
    let ox = (view_w - draw_w) / 2;
    let oy = top_h + (view_h - draw_h) / 2;

    let vx0 = ((virt_w as isize - draw_w as isize) / 2 + st.pan_x).max(0) as usize;
    let vy0 = ((virt_h as isize - draw_h as isize) / 2 + st.pan_y).max(0) as usize;

    let downscale = iw > virt_w || ih > virt_h;
    let rgb = &st.img.rgb;
    let rot = st.rotation & 3;
    let flip = st.flip_h;
    let fast_identity = rot == 0 && !flip;

    // Precompute X coordinate mapping once per frame (eliminates draw_w * draw_h divisions!)
    let mut x_lut = Vec::with_capacity(draw_w);
    for dx in 0..draw_w {
        let vx = vx0 + dx;
        let sx0 = ((vx * iw) / virt_w).min(iw - 1);
        let sx1 = (((vx + 1) * iw) / virt_w).max(sx0 + 1).min(iw);
        x_lut.push((sx0, sx1));
    }

    // While actively dragging, use 1-sample nearest-neighbor for instant 60 FPS panning (zero hang!).
    // On mouse release, render crisp 2x2 anti-aliased downscaling.
    let use_aa = downscale && !st.dragging;
    let is_u32 = f.is_u32_fb();
    let stride = f.stride();
    let is_rgb_order = f.pack_rgb(1, 0, 0) == 1;

    if use_aa {
        if is_u32 {
            if let Some(buf) = f.backbuffer_u32_mut() {
                let buf_ptr = buf.as_mut_ptr() as usize;
                crate::smp::parallel_for(draw_h, |y0, y1| {
                    let base_ptr = buf_ptr as *mut u32;
                    for dy in y0..y1 {
                        let vy = vy0 + dy;
                        let sy0 = ((vy * ih) / virt_h).min(ih - 1);
                        let sy1 = (((vy + 1) * ih) / virt_h).max(sy0 + 1).min(ih);
                        let y_step = ((sy1 - sy0) / 2).max(1);
                        let row_dst = (oy + dy) * stride + ox;
                        let dst = unsafe { core::slice::from_raw_parts_mut(base_ptr.add(row_dst), draw_w) };
                        for dx in 0..draw_w {
                            let (sx0, sx1) = x_lut[dx];
                            let x_step = ((sx1 - sx0) / 2).max(1);
                            let mut r_sum = 0u32;
                            let mut g_sum = 0u32;
                            let mut b_sum = 0u32;
                            let mut count = 0u32;
                            let mut sy = sy0;
                            while sy < sy1 {
                                let mut sx = sx0;
                                while sx < sx1 {
                                    let (rx, ry) = if fast_identity {
                                        (sx, sy)
                                    } else {
                                        map_rot_flip(sx, sy, iw, ih, rot, flip)
                                    };
                                    let p = (ry * raw_w + rx) * 3;
                                    r_sum += rgb[p] as u32;
                                    g_sum += rgb[p + 1] as u32;
                                    b_sum += rgb[p + 2] as u32;
                                    count += 1;
                                    sx += x_step;
                                }
                                sy += y_step;
                            }
                            let r = r_sum / count;
                            let g = g_sum / count;
                            let b = b_sum / count;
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
                let vy = vy0 + dy;
                let sy0 = ((vy * ih) / virt_h).min(ih - 1);
                let sy1 = (((vy + 1) * ih) / virt_h).max(sy0 + 1).min(ih);
                let y_step = ((sy1 - sy0) / 2).max(1);
                let py = oy + dy;
                for dx in 0..draw_w {
                    let (sx0, sx1) = x_lut[dx];
                    let x_step = ((sx1 - sx0) / 2).max(1);
                    let mut r_sum = 0u32;
                    let mut g_sum = 0u32;
                    let mut b_sum = 0u32;
                    let mut count = 0u32;
                    let mut sy = sy0;
                    while sy < sy1 {
                        let mut sx = sx0;
                        while sx < sx1 {
                            let (rx, ry) = if fast_identity {
                                (sx, sy)
                            } else {
                                map_rot_flip(sx, sy, iw, ih, rot, flip)
                            };
                            let p = (ry * raw_w + rx) * 3;
                            r_sum += rgb[p] as u32;
                            g_sum += rgb[p + 1] as u32;
                            b_sum += rgb[p + 2] as u32;
                            count += 1;
                            sx += x_step;
                        }
                        sy += y_step;
                    }
                    f.put_pixel(
                        ox + dx,
                        py,
                        (r_sum / count) as u8,
                        (g_sum / count) as u8,
                        (b_sum / count) as u8,
                    );
                }
            }
        }
    } else if is_u32 {
        if let Some(buf) = f.backbuffer_u32_mut() {
            let buf_ptr = buf.as_mut_ptr() as usize;
            crate::smp::parallel_for(draw_h, |y0, y1| {
                let base_ptr = buf_ptr as *mut u32;
                for dy in y0..y1 {
                    let vy = vy0 + dy;
                    let sy = ((vy * ih) / virt_h).min(ih - 1);
                    let row_dst = (oy + dy) * stride + ox;
                    let dst = unsafe { core::slice::from_raw_parts_mut(base_ptr.add(row_dst), draw_w) };
                    if fast_identity {
                        let row_off = sy * raw_w * 3;
                        for dx in 0..draw_w {
                            let p = row_off + x_lut[dx].0 * 3;
                            let r = rgb[p] as u32;
                            let g = rgb[p + 1] as u32;
                            let b = rgb[p + 2] as u32;
                            dst[dx] = if is_rgb_order {
                                r | (g << 8) | (b << 16)
                            } else {
                                b | (g << 8) | (r << 16)
                            };
                        }
                    } else {
                        for dx in 0..draw_w {
                            let (rx, ry) = map_rot_flip(x_lut[dx].0, sy, iw, ih, rot, flip);
                            let p = (ry * raw_w + rx) * 3;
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
            });
        }
    } else {
        for dy in 0..draw_h {
            let vy = vy0 + dy;
            let sy = ((vy * ih) / virt_h).min(ih - 1);
            let py = oy + dy;
            for dx in 0..draw_w {
                let sx = x_lut[dx].0;
                let (rx, ry) = if fast_identity {
                    (sx, sy)
                } else {
                    map_rot_flip(sx, sy, iw, ih, rot, flip)
                };
                let p = (ry * raw_w + rx) * 3;
                f.put_pixel(ox + dx, py, rgb[p], rgb[p + 1], rgb[p + 2]);
            }
        }
    }

    // Subtle 1px frame around image when smaller than viewport
    if draw_w + 2 <= view_w && draw_h + 2 <= view_h && ox > 0 && oy > top_h {
        f.draw_rect_outline(ox - 1, oy - 1, draw_w + 2, draw_h + 2, 48, 56, 78);
    }

    // Top & Bottom Tokyo Night HUD bars (toggleable with H)
    if st.show_hud {
        f.fill_rect(0, 0, fb_w, HUD_H, 16, 18, 28);
        f.fill_rect(0, HUD_H - 1, fb_w, 1, 122, 162, 247);

        let mode_str = if st.fit_mode { "FIT" } else { "1:1" };
        let rot_str = match rot {
            1 => " 90deg",
            2 => " 180deg",
            3 => " 270deg",
            _ => "",
        };
        let flip_str = if flip { " FLIP" } else { "" };
        let title_left = format!(
            "ArnsView 2.0 | {} [{}/{}] | {} {}x{}",
            st.filename, st.gallery_pos, st.gallery_total, st.img.format, raw_w, raw_h
        );
        f.draw_str_8x8(10, 10, &title_left, 225, 232, 250, 1);

        let title_right = format!("[{} {}%]{}{}", mode_str, st.zoom_pct, rot_str, flip_str);
        let rx = fb_w.saturating_sub(title_right.len() * 8 + 10);
        f.draw_str_8x8(rx, 10, &title_right, 125, 207, 255, 1);

        let by = fb_h - BOT_H;
        f.fill_rect(0, by, fb_w, BOT_H, 22, 26, 40);
        f.fill_rect(0, by, fb_w, 1, 56, 66, 98);
        let hints = "<-/->:Prev/Next  Drag/WASD:Pan  Wheel/+/-:Zoom  R:Rot  M:Flip  I:Info  H:HUD  F:Fit  0:Reset  Esc:Quit";
        f.draw_str_8x8(10, by + 7, hints, 160, 170, 205, 1);
    }

    // Floating EXIF / Image Info overlay card (toggleable with I)
    if st.show_info {
        let cw = 330usize.min(fb_w.saturating_sub(24));
        let ch = 152usize;
        let cx = 14usize;
        let cy = top_h + 14;
        f.fill_rect(cx, cy, cw, ch, 18, 22, 34);
        f.draw_rect_outline(cx, cy, cw, ch, 122, 162, 247);
        f.fill_rect(cx + 1, cy + 1, cw - 2, 20, 28, 34, 54);
        f.draw_str_8x8(cx + 10, cy + 7, "Image Information (I to hide)", 125, 207, 255, 1);

        let mp_tenths = ((raw_w as u64 * raw_h as u64) + 50_000) / 100_000;
        let storage = if st.fat_dir.is_some() { "FAT32 / USB" } else { "ArnsFS" };
        let ram_kib = st.img.rgb.len() / 1024;
        let info_lines = [
            format!("File    : {}", st.filename),
            format!("Storage : {} ({}/{})", storage, st.gallery_pos, st.gallery_total),
            format!("Format  : {} ({} KiB)", st.img.format, st.file_bytes / 1024),
            format!("Size    : {} x {} ({}.{} MP)", raw_w, raw_h, mp_tenths / 10, mp_tenths % 10),
            format!("RAM RGB : {} KiB ({} MiB)", ram_kib, ram_kib / 1024),
            format!("View    : {}% | Rot {}deg | Flip: {}", st.zoom_pct, rot as usize * 90, if flip { "On" } else { "Off" }),
        ];
        for (i, line) in info_lines.iter().enumerate() {
            let max_chars = (cw.saturating_sub(20)) / 8;
            let trimmed = if line.len() > max_chars { &line[..max_chars] } else { line.as_str() };
            f.draw_str_8x8(cx + 10, cy + 30 + i * 18, trimmed, 212, 220, 248, 1);
        }
    }
}
