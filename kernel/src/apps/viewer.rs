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
    img: DecodedImage,
    fit_mode: bool,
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

fn decode_iaz(data: &[u8]) -> Result<DecodedImage, &'static str> {
    if data.len() < 8 || &data[0..4] != b"IAZ1" {
        return Err("Invalid IAZ header");
    }
    let w = u16::from_le_bytes([data[4], data[5]]) as usize;
    let h = u16::from_le_bytes([data[6], data[7]]) as usize;
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err("Invalid IAZ dimensions");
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

fn decode_bmp(data: &[u8]) -> Result<DecodedImage, &'static str> {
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
    if w > 4096 || h > 4096 {
        return Err("BMP too large");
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

fn decode_ppm(data: &[u8]) -> Result<DecodedImage, &'static str> {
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
    if w == 0 || h == 0 || w > 4096 || h > 4096 || maxval != 255 {
        return Err("Unsupported PPM dimensions/maxval");
    }
    let needed = w * h * 3;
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

fn decode_png(data: &[u8]) -> Result<DecodedImage, &'static str> {
    let hdr = minipng::decode_png_header(data).map_err(|_| "Invalid PNG header")?;
    let w = hdr.width() as usize;
    let h = hdr.height() as usize;
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err("PNG dimensions too large");
    }
    let req = hdr.required_bytes_rgba8bpc();
    let (_, free, _) = crate::allocator::stats();
    if req + w * h * 3 + 1024 * 1024 > free {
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

fn decode_jpeg(data: &[u8]) -> Result<DecodedImage, &'static str> {
    let mut decoder = zune_jpeg::JpegDecoder::new(data);
    decoder.decode_headers().map_err(|_| "Invalid JPEG header")?;
    let info = decoder.info().ok_or("Missing JPEG info")?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err("JPEG dimensions too large");
    }
    let needed = w * h * 3;
    let (_, free, _) = crate::allocator::stats();
    if needed + 2 * 1024 * 1024 > free {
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

fn decode_auto(data: &[u8]) -> Result<DecodedImage, &'static str> {
    if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png(data)
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg(data)
    } else if data.len() >= 4 && &data[0..4] == b"IAZ1" {
        decode_iaz(data)
    } else if data.len() >= 2 && &data[0..2] == b"BM" {
        decode_bmp(data)
    } else if data.len() >= 2 && &data[0..2] == b"P6" {
        decode_ppm(data)
    } else {
        Err("Unsupported image format (supports PNG, JPEG, BMP, IAZ, PPM)")
    }
}

pub fn start(filename: &str) {
    let Some(data) = ramfs::read(filename) else {
        crate::println!("File not found: '{}'", filename);
        return;
    };

    let img = match decode_auto(&data) {
        Ok(i) => i,
        Err(e) => {
            crate::println!("ArnsView error: {}", e);
            return;
        }
    };

    *STATE.lock() = Some(ViewerState {
        filename: filename.to_string(),
        img,
        fit_mode: true,
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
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
    if !st.dirty {
        return;
    }
    st.dirty = false;

    fb::with_fb(|f| render(f, st, fb_w, fb_h));
}

fn render(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, fb_h: usize) {
    // Background
    f.clear(18, 20, 26);

    // Top HUD bar
    f.fill_rect(0, 0, fb_w, HUD_H, 28, 34, 46);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 60, 140, 210);

    let mode_str = if st.fit_mode { "FIT" } else { "1:1" };
    let title = format!(
        "ArnsView | {} [{} {}x{}] [{}]   F: Fit/1:1 | Esc/Q: Quit",
        st.filename, st.img.format, st.img.width, st.img.height, mode_str
    );
    f.draw_str_8x8(10, 10, &title, 235, 240, 250, 1);

    let view_w = fb_w;
    let view_h = fb_h - HUD_H;
    let iw = st.img.width;
    let ih = st.img.height;

    let (dst_w, dst_h) = if st.fit_mode {
        // Aspect-ratio preserving fit into (view_w, view_h)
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
        (iw.min(view_w), ih.min(view_h))
    };

    let ox = (view_w - dst_w) / 2;
    let oy = HUD_H + (view_h - dst_h) / 2;
    let downscale = st.fit_mode && (iw > dst_w || ih > dst_h);

    if downscale {
        // Area-averaging box filter for smooth, anti-aliased photo downscaling
        let rgb = &st.img.rgb;
        for dy in 0..dst_h {
            let sy0 = (dy * ih) / dst_h;
            let sy1 = (((dy + 1) * ih) / dst_h).max(sy0 + 1).min(ih);
            for dx in 0..dst_w {
                let sx0 = (dx * iw) / dst_w;
                let sx1 = (((dx + 1) * iw) / dst_w).max(sx0 + 1).min(iw);
                let mut r_sum = 0u32;
                let mut g_sum = 0u32;
                let mut b_sum = 0u32;
                let count = ((sy1 - sy0) * (sx1 - sx0)) as u32;
                for sy in sy0..sy1 {
                    let row_off = sy * iw * 3;
                    for sx in sx0..sx1 {
                        let p = row_off + sx * 3;
                        r_sum += rgb[p] as u32;
                        g_sum += rgb[p + 1] as u32;
                        b_sum += rgb[p + 2] as u32;
                    }
                }
                f.put_pixel(
                    ox + dx,
                    oy + dy,
                    (r_sum / count) as u8,
                    (g_sum / count) as u8,
                    (b_sum / count) as u8,
                );
            }
        }
    } else {
        // Crisp nearest-neighbor for 1:1 mode and pixel-art upscaling
        for dy in 0..dst_h {
            let sy = if st.fit_mode { (dy * ih) / dst_h } else { dy };
            let row_off = sy * iw * 3;
            for dx in 0..dst_w {
                let sx = if st.fit_mode { (dx * iw) / dst_w } else { dx };
                let p = row_off + sx * 3;
                f.put_pixel(
                    ox + dx,
                    oy + dy,
                    st.img.rgb[p],
                    st.img.rgb[p + 1],
                    st.img.rgb[p + 2],
                );
            }
        }
    }

    f.present();
}
