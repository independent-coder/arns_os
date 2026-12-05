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
    fat_dir: Option<String>,
    no_limit: bool,
    img: DecodedImage,
    fit_mode: bool,
    zoom_pct: usize,
    pan_x: isize,
    pan_y: isize,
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
    let headroom = if no_limit { 4 * 1024 * 1024 } else { 16 * 1024 * 1024 };
    if needed.saturating_add(headroom) > free {
        crate::println!(
            "  ({}x{} needs {} MiB decoded RGB, only {} MiB kernel heap free)",
            w, h, needed / (1024 * 1024), free / (1024 * 1024)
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

fn decode_auto(data: &[u8], no_limit: bool) -> Result<DecodedImage, &'static str> {
    if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        decode_png(data, no_limit)
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        decode_jpeg(data, no_limit)
    } else if data.len() >= 4 && &data[0..4] == b"IAZ1" {
        decode_iaz(data, no_limit)
    } else if data.len() >= 2 && &data[0..2] == b"BM" {
        decode_bmp(data, no_limit)
    } else if data.len() >= 2 && &data[0..2] == b"P6" {
        decode_ppm(data, no_limit)
    } else {
        Err("Unsupported image format (supports PNG, JPEG, BMP, IAZ, PPM)")
    }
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

    *STATE.lock() = Some(ViewerState {
        filename: label.to_string(),
        fat_dir,
        no_limit,
        img,
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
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

    *STATE.lock() = Some(ViewerState {
        filename: filename.to_string(),
        fat_dir: None,
        no_limit,
        img,
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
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
        || lower.ends_with(".bmp")
        || lower.ends_with(".iaz")
        || lower.ends_with(".ppm")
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
        ramfs::list()
            .into_iter()
            .map(|(n, _)| n)
            .filter(|n| is_image_file(n))
            .collect()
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
        DecodedKey::Unicode('0') | DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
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
    if !st.dirty {
        return;
    }
    st.dirty = false;

    fb::with_fb(|f| render(f, st, fb_w, fb_h));
}

fn render(f: &mut Framebuffer, st: &mut ViewerState, fb_w: usize, fb_h: usize) {
    // Background
    f.clear(18, 20, 26);

    // Top HUD bar
    f.fill_rect(0, 0, fb_w, HUD_H, 28, 34, 46);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 60, 140, 210);

    let mode_str = if st.fit_mode { "FIT" } else { "1:1" };
    let title = format!(
        "ArnsView | {} [{} {}x{}] [{} {}%]  <-/->:Prev/Next  +/-:Zoom  WASD:Pan  F:Fit/1:1  Esc:Quit",
        st.filename, st.img.format, st.img.width, st.img.height, mode_str, st.zoom_pct
    );
    f.draw_str_8x8(10, 10, &title, 235, 240, 250, 1);

    let view_w = fb_w;
    let view_h = fb_h - HUD_H;
    let iw = st.img.width;
    let ih = st.img.height;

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
    let oy = HUD_H + (view_h - draw_h) / 2;

    // Top-left offset inside the virtual zoomed canvas (0..virt_w, 0..virt_h)
    let vx0 = ((virt_w as isize - draw_w as isize) / 2 + st.pan_x).max(0) as usize;
    let vy0 = ((virt_h as isize - draw_h as isize) / 2 + st.pan_y).max(0) as usize;

    let downscale = iw > virt_w || ih > virt_h;
    let rgb = &st.img.rgb;

    if downscale {
        // Area-averaging box filter for smooth, anti-aliased photo downscaling at any zoom level
        for dy in 0..draw_h {
            let vy = vy0 + dy;
            let sy0 = ((vy * ih) / virt_h).min(ih - 1);
            let sy1 = (((vy + 1) * ih) / virt_h).max(sy0 + 1).min(ih);
            for dx in 0..draw_w {
                let vx = vx0 + dx;
                let sx0 = ((vx * iw) / virt_w).min(iw - 1);
                let sx1 = (((vx + 1) * iw) / virt_w).max(sx0 + 1).min(iw);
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
        // Nearest-neighbor when zoomed in past 1:1 native pixel resolution
        for dy in 0..draw_h {
            let vy = vy0 + dy;
            let sy = ((vy * ih) / virt_h).min(ih - 1);
            let row_off = sy * iw * 3;
            for dx in 0..draw_w {
                let vx = vx0 + dx;
                let sx = ((vx * iw) / virt_w).min(iw - 1);
                let p = row_off + sx * 3;
                f.put_pixel(ox + dx, oy + dy, rgb[p], rgb[p + 1], rgb[p + 2]);
            }
        }
    }

    f.present();
}
