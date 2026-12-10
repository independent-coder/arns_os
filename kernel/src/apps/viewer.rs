use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{arnszip, ramfs};

const HUD_H: usize = 36;
const BOT_H: usize = 24;

static ACTIVE: AtomicBool = AtomicBool::new(false);

struct DecodedImage {
    width: usize,
    height: usize,
    format: &'static str,
    /// Packed RGB888 (width * height * 3)
    rgb: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq)]
enum StorageSource {
    ArnsFs(String), // parent dir ("" for root)
    Fat32(String),  // dir path
    Ntfs(String),   // dir path
    Memory,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilterPreset {
    Normal = 0,
    Mono = 1,
    Sepia = 2,
    Invert = 3,
    Warm = 4,
    Cool = 5,
    Vintage = 6,
}

impl FilterPreset {
    fn name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Mono => "B&W",
            Self::Sepia => "Sepia",
            Self::Invert => "Invert",
            Self::Warm => "Warm",
            Self::Cool => "Cool",
            Self::Vintage => "Vintage",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::Normal => Self::Mono,
            Self::Mono => Self::Sepia,
            Self::Sepia => Self::Invert,
            Self::Invert => Self::Warm,
            Self::Warm => Self::Cool,
            Self::Cool => Self::Vintage,
            Self::Vintage => Self::Normal,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::Normal => Self::Vintage,
            Self::Mono => Self::Normal,
            Self::Sepia => Self::Mono,
            Self::Invert => Self::Sepia,
            Self::Warm => Self::Invert,
            Self::Cool => Self::Warm,
            Self::Vintage => Self::Cool,
        }
    }
}

struct Histogram64 {
    r: [u32; 64],
    g: [u32; 64],
    b: [u32; 64],
    luma: [u32; 64],
    peak: u32,
}

struct ExifMini {
    camera: Option<String>,
    datetime: Option<String>,
}

struct GalleryThumb {
    name: String,
    loaded: bool,
    failed: bool,
    orig_w: usize,
    orig_h: usize,
    tw: usize,
    th: usize,
    format: &'static str,
    rgb: Vec<u8>,
}

struct ErrorPopup {
    filename: String,
    reason: String,
    can_force_nolimit: bool,
}

struct ViewerState {
    filename: String,
    source: StorageSource,
    no_limit: bool,
    file_bytes: usize,
    gallery_pos: usize,
    gallery_total: usize,
    img: DecodedImage,
    hist: Histogram64,
    exif: ExifMini,
    // View transform
    fit_mode: bool,
    zoom_pct: usize,
    pan_x: isize,
    pan_y: isize,
    rotation: u8,
    flip_h: bool,
    flip_v: bool,
    // Live Color / Filter Studio
    brightness: i16, // -100..=100
    contrast: i16,   // -100..=100
    saturation: i16, // -100..=100
    filter: FilterPreset,
    // UI Panels & Modes
    show_hud: bool,
    show_info: bool,
    show_edit: bool,
    grid_mode: bool,
    grid_items: Vec<GalleryThumb>,
    grid_selected: usize,
    grid_scroll: usize,
    // Slideshow
    slideshow: bool,
    slideshow_interval_ticks: u64,
    slideshow_last_tick: u64,
    // Toast & Modal Error Pop-up
    toast_msg: Option<String>,
    toast_until_tick: u64,
    popup: Option<ErrorPopup>,
    // Pointer / Interaction
    dragging: bool,
    prev_left: bool,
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
        if !is_active() {
            crate::println!(
                "  ({}x{} needs {} MiB decoded, only {} MiB kernel heap free)",
                w, h, needed / (1024 * 1024), free / (1024 * 1024)
            );
        }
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
        if !is_active() {
            crate::println!(
                "  ({}x{} {} needs ~{} MiB peak RAM, only {} MiB kernel heap free)",
                w,
                h,
                if is_progressive { "Progressive JPEG" } else { "JPEG" },
                peak_needed / (1024 * 1024),
                free / (1024 * 1024)
            );
        }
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

// ============================= HISTOGRAM, EXIF, COLOR PIPELINE & SAVE =============================

fn compute_histogram(img: &DecodedImage) -> Histogram64 {
    let mut r = [0u32; 64];
    let mut g = [0u32; 64];
    let mut b = [0u32; 64];
    let mut luma = [0u32; 64];
    let total = img.width * img.height;
    let step = (total / 150_000).max(1);
    let mut i = 0usize;
    while i < total {
        let p = i * 3;
        let rv = img.rgb[p];
        let gv = img.rgb[p + 1];
        let bv = img.rgb[p + 2];
        let lv = ((rv as u32 * 77 + gv as u32 * 150 + bv as u32 * 29) >> 8) as usize;
        r[(rv >> 2) as usize] += 1;
        g[(gv >> 2) as usize] += 1;
        b[(bv >> 2) as usize] += 1;
        luma[(lv >> 2).min(63)] += 1;
        i += step;
    }
    let mut peak = 1u32;
    for k in 0..64 {
        peak = peak.max(r[k]).max(g[k]).max(b[k]).max(luma[k]);
    }
    Histogram64 { r, g, b, luma, peak }
}

fn parse_exif_mini(data: &[u8]) -> ExifMini {
    let mut camera = None;
    let mut datetime = None;
    if data.len() < 32 || data[0] != 0xFF || data[1] != 0xD8 {
        return ExifMini { camera, datetime };
    }
    let mut pos = 2usize;
    while pos + 4 < data.len() {
        if data[pos] != 0xFF {
            break;
        }
        let marker = data[pos + 1];
        pos += 2;
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            break;
        }
        if marker == 0xE1 && seg_len > 16 && &data[pos + 2..pos + 8] == b"Exif\0\0" {
            let tiff = &data[pos + 8..pos + seg_len];
            if tiff.len() >= 14 {
                let le = &tiff[0..2] == b"II";
                let r16 = |o: usize| -> u16 {
                    if o + 2 > tiff.len() { return 0; }
                    if le { u16::from_le_bytes([tiff[o], tiff[o + 1]]) } else { u16::from_be_bytes([tiff[o], tiff[o + 1]]) }
                };
                let r32 = |o: usize| -> u32 {
                    if o + 4 > tiff.len() { return 0; }
                    if le { u32::from_le_bytes([tiff[o], tiff[o + 1], tiff[o + 2], tiff[o + 3]]) }
                    else { u32::from_be_bytes([tiff[o], tiff[o + 1], tiff[o + 2], tiff[o + 3]]) }
                };
                let ifd0 = r32(4) as usize;
                if ifd0 + 2 <= tiff.len() {
                    let count = r16(ifd0) as usize;
                    let mut make = String::new();
                    let mut model = String::new();
                    for idx in 0..count.min(64) {
                        let e = ifd0 + 2 + idx * 12;
                        if e + 12 > tiff.len() { break; }
                        let tag = r16(e);
                        let typ = r16(e + 2);
                        let cnt = r32(e + 4) as usize;
                        if typ == 2 && cnt > 0 && cnt < 96 {
                            let val_off = if cnt <= 4 { e + 8 } else { r32(e + 8) as usize };
                            if val_off + cnt <= tiff.len() {
                                let raw = &tiff[val_off..val_off + cnt];
                                let s = core::str::from_utf8(raw).unwrap_or("").trim_end_matches('\0').trim();
                                match tag {
                                    0x010F => make = s.to_string(),
                                    0x0110 => model = s.to_string(),
                                    0x0132 => datetime = Some(s.to_string()),
                                    _ => {}
                                }
                            }
                        }
                    }
                    if !model.is_empty() {
                        if !make.is_empty() && !model.to_ascii_lowercase().starts_with(&make.to_ascii_lowercase()) {
                            camera = Some(format!("{} {}", make, model));
                        } else {
                            camera = Some(model);
                        }
                    } else if !make.is_empty() {
                        camera = Some(make);
                    }
                }
            }
            break;
        }
        pos += seg_len;
    }
    ExifMini { camera, datetime }
}

#[inline(always)]
fn apply_color_pipeline(
    r: u8,
    g: u8,
    b: u8,
    brightness: i16,
    contrast: i16,
    saturation: i16,
    filter: FilterPreset,
) -> (u8, u8, u8) {
    let mut rf = r as i32;
    let mut gf = g as i32;
    let mut bf = b as i32;

    if brightness != 0 {
        let br = (brightness as i32 * 255) / 100;
        rf += br;
        gf += br;
        bf += br;
    }

    if contrast != 0 {
        // Fixed-point 8-bit contrast factor (0..512, 256 = 1.0x)
        let cf = 256 + (contrast as i32 * 256) / 100;
        rf = (((rf - 128) * cf) >> 8) + 128;
        gf = (((gf - 128) * cf) >> 8) + 128;
        bf = (((bf - 128) * cf) >> 8) + 128;
    }

    if saturation != 0 {
        let luma = (rf * 77 + gf * 150 + bf * 29) >> 8;
        let sf = 256 + (saturation as i32 * 256) / 100;
        rf = luma + (((rf - luma) * sf) >> 8);
        gf = luma + (((gf - luma) * sf) >> 8);
        bf = luma + (((bf - luma) * sf) >> 8);
    }

    rf = rf.clamp(0, 255);
    gf = gf.clamp(0, 255);
    bf = bf.clamp(0, 255);

    match filter {
        FilterPreset::Normal => (rf as u8, gf as u8, bf as u8),
        FilterPreset::Mono => {
            let y = ((rf * 77 + gf * 150 + bf * 29) >> 8).clamp(0, 255) as u8;
            (y, y, y)
        }
        FilterPreset::Sepia => {
            let sr = ((rf * 101 + gf * 197 + bf * 48) >> 8).clamp(0, 255) as u8;
            let sg = ((rf * 89 + gf * 176 + bf * 43) >> 8).clamp(0, 255) as u8;
            let sb = ((rf * 70 + gf * 137 + bf * 34) >> 8).clamp(0, 255) as u8;
            (sr, sg, sb)
        }
        FilterPreset::Invert => ((255 - rf) as u8, (255 - gf) as u8, (255 - bf) as u8),
        FilterPreset::Warm => ((rf + 22).min(255) as u8, (gf + 8).min(255) as u8, (bf - 18).max(0) as u8),
        FilterPreset::Cool => ((rf - 16).max(0) as u8, (gf + 6).min(255) as u8, (bf + 24).min(255) as u8),
        FilterPreset::Vintage => {
            let luma = (rf * 77 + gf * 150 + bf * 29) >> 8;
            let vr = ((rf * 180 + luma * 76) >> 8) + 18;
            let vg = ((gf * 180 + luma * 76) >> 8) + 10;
            let vb = ((bf * 160 + luma * 96) >> 8) - 8;
            (vr.clamp(0, 255) as u8, vg.clamp(0, 255) as u8, vb.clamp(0, 255) as u8)
        }
    }
}

fn save_edited_bmp(st: &ViewerState) -> Result<String, &'static str> {
    let raw_w = st.img.width;
    let raw_h = st.img.height;
    let rot = st.rotation & 3;
    let (ow, oh) = if (rot & 1) == 1 { (raw_h, raw_w) } else { (raw_w, raw_h) };
    let stride = (ow * 3 + 3) & !3;
    let pixel_bytes = stride * oh;
    let file_size = 54 + pixel_bytes;

    let (_, free, _) = crate::allocator::stats();
    if file_size + 2 * 1024 * 1024 > free {
        return Err("Not enough free heap to encode BMP");
    }

    let mut out = vec![0u8; file_size];
    out[0] = b'B';
    out[1] = b'M';
    out[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    out[10..14].copy_from_slice(&54u32.to_le_bytes());
    out[14..18].copy_from_slice(&40u32.to_le_bytes());
    out[18..22].copy_from_slice(&(ow as i32).to_le_bytes());
    out[22..26].copy_from_slice(&(-(oh as i32)).to_le_bytes()); // Top-down BMP
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&24u16.to_le_bytes());
    out[34..38].copy_from_slice(&(pixel_bytes as u32).to_le_bytes());

    let has_fx = st.brightness != 0 || st.contrast != 0 || st.saturation != 0 || st.filter != FilterPreset::Normal;
    for y in 0..oh {
        let dst_row = 54 + y * stride;
        for x in 0..ow {
            let (rx, ry) = map_rot_flip(x, y, ow, oh, rot, st.flip_h, st.flip_v);
            let p = (ry * raw_w + rx) * 3;
            let (r, g, b) = if has_fx {
                apply_color_pipeline(
                    st.img.rgb[p],
                    st.img.rgb[p + 1],
                    st.img.rgb[p + 2],
                    st.brightness,
                    st.contrast,
                    st.saturation,
                    st.filter,
                )
            } else {
                (st.img.rgb[p], st.img.rgb[p + 1], st.img.rgb[p + 2])
            };
            let d = dst_row + x * 3;
            out[d] = b;
            out[d + 1] = g;
            out[d + 2] = r;
        }
    }

    let base = st.filename.rsplit('/').next().unwrap_or("image");
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
    let save_name = format!("edited_{}.bmp", stem);
    ramfs::write(&save_name, &out);
    Ok(save_name)
}

// ============================= STORAGE & ENTRY POINTS =============================

fn list_source_images(source: &StorageSource) -> Vec<String> {
    match source {
        StorageSource::ArnsFs(parent) => ramfs::list_dir(parent)
            .into_iter()
            .filter(|(n, _, is_dir)| !*is_dir && is_image_file(n))
            .map(|(n, _, _)| {
                if parent.is_empty() {
                    n
                } else {
                    format!("{}/{}", parent, n)
                }
            })
            .collect(),
        StorageSource::Fat32(dir) => crate::fat32::list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.is_dir && is_image_file(&e.name))
            .map(|e| e.name)
            .collect(),
        StorageSource::Ntfs(dir) => crate::ntfs::list_dir(dir)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| !e.is_dir && is_image_file(&e.name))
            .map(|e| e.name)
            .collect(),
        StorageSource::Memory => Vec::new(),
    }
}

fn read_source_bytes(source: &StorageSource, name: &str) -> Option<Vec<u8>> {
    match source {
        StorageSource::ArnsFs(_) => ramfs::read(name),
        StorageSource::Fat32(dir) => {
            let full = if dir == "/" || dir.is_empty() {
                format!("/{}", name)
            } else {
                format!("{}/{}", dir.trim_end_matches('/'), name)
            };
            crate::fat32::read_file(&full).ok()
        }
        StorageSource::Ntfs(dir) => {
            let full = if dir == "/" || dir.is_empty() {
                format!("/{}", name)
            } else {
                format!("{}/{}", dir.trim_end_matches('/'), name)
            };
            crate::ntfs::read_file(&full).ok()
        }
        StorageSource::Memory => None,
    }
}

fn gallery_position(cur_name: &str, source: &StorageSource) -> (usize, usize) {
    let imgs = list_source_images(source);
    let total = imgs.len();
    let pos = imgs
        .iter()
        .position(|n| n.eq_ignore_ascii_case(cur_name))
        .map(|i| i + 1)
        .unwrap_or(1);
    (pos, total.max(1))
}

fn build_grid_items(source: &StorageSource) -> Vec<GalleryThumb> {
    list_source_images(source)
        .into_iter()
        .map(|name| GalleryThumb {
            name,
            loaded: false,
            failed: false,
            orig_w: 0,
            orig_h: 0,
            tw: 0,
            th: 0,
            format: "",
            rgb: Vec::new(),
        })
        .collect()
}

pub fn start_from_bytes(label: &str, data: &[u8]) {
    start_from_bytes_source(label, data, StorageSource::Memory, false);
}

pub fn start_from_fat32(dir: &str, name: &str) {
    start_from_fat32_with_opts(dir, name, false);
}

pub fn start_from_fat32_with_opts(dir: &str, name: &str, no_limit: bool) {
    let src = StorageSource::Fat32(dir.to_string());
    match read_source_bytes(&src, name) {
        Some(data) => start_from_bytes_source(name, &data, src, no_limit),
        None => crate::println!("ArnsView FAT32 error: could not read '{}'", name),
    }
}

pub fn start_from_ntfs_with_opts(dir: &str, name: &str, no_limit: bool) {
    let src = StorageSource::Ntfs(dir.to_string());
    match read_source_bytes(&src, name) {
        Some(data) => start_from_bytes_source(name, &data, src, no_limit),
        None => crate::println!("ArnsView NTFS error: could not read '{}'", name),
    }
}

pub fn start_gallery_arns(dir: &str) {
    start_gallery_source(StorageSource::ArnsFs(dir.to_string()));
}

pub fn start_gallery_fat32(dir: &str) {
    start_gallery_source(StorageSource::Fat32(dir.to_string()));
}

pub fn start_gallery_ntfs(dir: &str) {
    start_gallery_source(StorageSource::Ntfs(dir.to_string()));
}

fn start_gallery_source(source: StorageSource) {
    let items = build_grid_items(&source);
    if items.is_empty() {
        crate::println!("ArnsView: No images found in this directory.");
        return;
    }
    let dummy = DecodedImage {
        width: 1,
        height: 1,
        format: "GRID",
        rgb: vec![20, 22, 28],
    };
    let hist = compute_histogram(&dummy);
    let total = items.len();
    *STATE.lock() = Some(ViewerState {
        filename: String::from("Gallery"),
        source,
        no_limit: false,
        file_bytes: 0,
        gallery_pos: 1,
        gallery_total: total,
        img: dummy,
        hist,
        exif: ExifMini { camera: None, datetime: None },
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
        rotation: 0,
        flip_h: false,
        flip_v: false,
        brightness: 0,
        contrast: 0,
        saturation: 0,
        filter: FilterPreset::Normal,
        show_hud: true,
        show_info: false,
        show_edit: false,
        grid_mode: true,
        grid_items: items,
        grid_selected: 0,
        grid_scroll: 0,
        slideshow: false,
        slideshow_interval_ticks: crate::interrupts::TIMER_HZ * 4,
        slideshow_last_tick: crate::interrupts::ticks(),
        toast_msg: None,
        toast_until_tick: 0,
        popup: None,
        dragging: false,
        prev_left: false,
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

fn start_from_bytes_source(label: &str, data: &[u8], source: StorageSource, no_limit: bool) {
    *STATE.lock() = None;
    let (gallery_pos, gallery_total) = gallery_position(label, &source);
    let (img, hist, exif, popup) = match decode_auto(data, no_limit) {
        Ok(i) => {
            let h = compute_histogram(&i);
            let ex = parse_exif_mini(data);
            (i, h, ex, None)
        }
        Err(e) => {
            let dummy = DecodedImage {
                width: 1,
                height: 1,
                format: "ERR",
                rgb: vec![14, 16, 22],
            };
            let h = compute_histogram(&dummy);
            let can_force = !no_limit
                && (e.contains("no_limit")
                    || e.contains("dimensions too large")
                    || e.contains("BMP too large")
                    || e.contains("Invalid IAZ dimensions")
                    || e.contains("Unsupported PPM dimensions"));
            let pop = ErrorPopup {
                filename: label.to_string(),
                reason: e.to_string(),
                can_force_nolimit: can_force,
            };
            (dummy, h, ExifMini { camera: None, datetime: None }, Some(pop))
        }
    };
    *STATE.lock() = Some(ViewerState {
        filename: label.to_string(),
        source,
        no_limit,
        file_bytes: data.len(),
        gallery_pos,
        gallery_total,
        img,
        hist,
        exif,
        fit_mode: true,
        zoom_pct: 100,
        pan_x: 0,
        pan_y: 0,
        rotation: 0,
        flip_h: false,
        flip_v: false,
        brightness: 0,
        contrast: 0,
        saturation: 0,
        filter: FilterPreset::Normal,
        show_hud: true,
        show_info: false,
        show_edit: false,
        grid_mode: false,
        grid_items: Vec::new(),
        grid_selected: gallery_pos.saturating_sub(1),
        grid_scroll: 0,
        slideshow: false,
        slideshow_interval_ticks: crate::interrupts::TIMER_HZ * 4,
        slideshow_last_tick: crate::interrupts::ticks(),
        toast_msg: None,
        toast_until_tick: 0,
        popup,
        dragging: false,
        prev_left: false,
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

fn retry_popup_nolimit() {
    let (source, fname) = {
        let guard = STATE.lock();
        let Some(st) = guard.as_ref() else { return; };
        let Some(pop) = st.popup.as_ref() else { return; };
        (st.source.clone(), pop.filename.clone())
    };
    if let Some(data) = read_source_bytes(&source, &fname) {
        start_from_bytes_source(&fname, &data, source, true);
    }
}

pub fn start(filename: &str) {
    start_with_opts(filename, false);
}

pub fn start_with_opts(filename: &str, no_limit: bool) {
    if filename.starts_with("http://") || filename.starts_with("https://") {
        if let Some(bytes) = crate::http::fetch_body(filename) {
            let short = filename.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or("RAM");
            start_from_bytes_source(short, &bytes, StorageSource::Memory, no_limit);
        } else {
            crate::println!("ArnsView: Failed to download '{}'", filename);
        }
        return;
    }
    if let Some(sub) = filename.strip_prefix("/ntfs/") {
        let (dir, name) = match sub.rsplit_once('/') {
            Some((d, f)) => (format!("/{}", d), f),
            None => (String::from("/"), sub),
        };
        start_from_ntfs_with_opts(&dir, name, no_limit);
        return;
    }
    if let Some(sub) = filename.strip_prefix("/fat/") {
        let (dir, name) = match sub.rsplit_once('/') {
            Some((d, f)) => (format!("/{}", d), f),
            None => (String::from("/"), sub),
        };
        start_from_fat32_with_opts(&dir, name, no_limit);
        return;
    }
    let Some(data) = ramfs::read(filename) else {
        crate::println!("File not found: '{}'", filename);
        return;
    };
    let parent = match filename.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    };
    start_from_bytes_source(filename, &data, StorageSource::ArnsFs(parent), no_limit);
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

fn open_gallery_index(idx: usize) {
    let (source, no_limit, next_name) = {
        let guard = STATE.lock();
        let Some(st) = guard.as_ref() else { return; };
        let Some(item) = st.grid_items.get(idx) else { return; };
        (st.source.clone(), st.no_limit, item.name.clone())
    };
    *STATE.lock() = None;
    if let Some(data) = read_source_bytes(&source, &next_name) {
        start_from_bytes_source(&next_name, &data, source, no_limit);
    }
}

fn cycle_image(step: isize) {
    let (cur_name, source, no_limit, was_slideshow) = match STATE.lock().as_ref() {
        Some(st) => (st.filename.clone(), st.source.clone(), st.no_limit, st.slideshow),
        None => return,
    };
    let imgs = list_source_images(&source);
    if imgs.len() <= 1 {
        return;
    }
    let idx = imgs
        .iter()
        .position(|n| n.eq_ignore_ascii_case(&cur_name))
        .unwrap_or(0) as isize;
    let next_idx = (idx + step).rem_euclid(imgs.len() as isize) as usize;
    let next_name = imgs[next_idx].clone();
    *STATE.lock() = None;
    if let Some(data) = read_source_bytes(&source, &next_name) {
        start_from_bytes_source(&next_name, &data, source, no_limit);
        if was_slideshow {
            if let Some(st) = STATE.lock().as_mut() {
                st.slideshow = true;
                st.slideshow_last_tick = crate::interrupts::ticks();
                st.dirty = true;
            }
        }
    }
}

// ============================= INTERACTIVE TOOLBAR & LAYOUT HELPERS =============================

#[derive(Clone, Copy)]
struct ToolbarBtn {
    x: usize,
    w: usize,
    label: &'static str,
    action: u8,
    active: bool,
}

const ACT_PREV: u8 = 1;
const ACT_NEXT: u8 = 2;
const ACT_GRID: u8 = 3;
const ACT_ZOUT: u8 = 4;
const ACT_Z100: u8 = 5;
const ACT_ZIN: u8 = 6;
const ACT_FIT: u8 = 7;
const ACT_ROT: u8 = 8;
const ACT_FLIPH: u8 = 9;
const ACT_FLIPV: u8 = 10;
const ACT_EDIT: u8 = 11;
const ACT_PLAY: u8 = 12;
const ACT_INFO: u8 = 13;
const ACT_QUIT: u8 = 14;

fn toolbar_buttons(st: &ViewerState, fb_w: usize) -> Vec<ToolbarBtn> {
    let mut btns = Vec::new();
    let specs: &[(&str, u8, bool)] = &[
        ("<", ACT_PREV, false),
        (">", ACT_NEXT, false),
        ("GRID", ACT_GRID, st.grid_mode),
        ("-", ACT_ZOUT, false),
        ("1:1", ACT_Z100, !st.fit_mode && st.zoom_pct == 100),
        ("+", ACT_ZIN, false),
        ("FIT", ACT_FIT, st.fit_mode),
        ("ROT", ACT_ROT, st.rotation != 0),
        ("FH", ACT_FLIPH, st.flip_h),
        ("FV", ACT_FLIPV, st.flip_v),
        ("EDIT", ACT_EDIT, st.show_edit),
        (if st.slideshow { "STOP" } else { "PLAY" }, ACT_PLAY, st.slideshow),
        ("INFO", ACT_INFO, st.show_info),
        ("X", ACT_QUIT, false),
    ];
    let mut total_w = 0usize;
    for &(lbl, _, _) in specs {
        total_w += lbl.len() * 8 + 14 + 4;
    }
    let mut x = fb_w.saturating_sub(total_w + 8);
    for &(lbl, act, active) in specs {
        let w = lbl.len() * 8 + 14;
        btns.push(ToolbarBtn { x, w, label: lbl, action: act, active });
        x += w + 4;
    }
    btns
}

fn show_toast(st: &mut ViewerState, msg: String) {
    st.toast_msg = Some(msg);
    st.toast_until_tick = crate::interrupts::ticks() + crate::interrupts::TIMER_HZ * 3;
    st.dirty = true;
}

fn trigger_save_bmp() {
    let res = {
        let guard = STATE.lock();
        guard.as_ref().map(save_edited_bmp)
    };
    if let Some(r) = res {
        if let Some(st) = STATE.lock().as_mut() {
            match r {
                Ok(name) => show_toast(st, format!("Saved '{}' to ArnsFS!", name)),
                Err(e) => show_toast(st, format!("Save failed: {}", e)),
            }
        }
    }
}

fn toggle_grid_mode() {
    if let Some(st) = STATE.lock().as_mut() {
        st.grid_mode = !st.grid_mode;
        st.slideshow = false;
        if st.grid_mode {
            if st.grid_items.is_empty() {
                st.grid_items = build_grid_items(&st.source);
            }
            st.grid_selected = st.gallery_pos.saturating_sub(1).min(st.grid_items.len().saturating_sub(1));
        }
        st.dirty = true;
    }
}

fn handle_toolbar_action(act: u8) {
    match act {
        ACT_PREV => cycle_image(-1),
        ACT_NEXT => cycle_image(1),
        ACT_GRID => toggle_grid_mode(),
        ACT_ZOUT => {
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
        ACT_Z100 => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = false;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        ACT_ZIN => {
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
        ACT_FIT => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = !st.fit_mode;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        ACT_ROT => {
            if let Some(st) = STATE.lock().as_mut() {
                st.rotation = (st.rotation + 1) & 3;
                st.pan_x = 0;
                st.pan_y = 0;
                st.dirty = true;
            }
        }
        ACT_FLIPH => {
            if let Some(st) = STATE.lock().as_mut() {
                st.flip_h = !st.flip_h;
                st.dirty = true;
            }
        }
        ACT_FLIPV => {
            if let Some(st) = STATE.lock().as_mut() {
                st.flip_v = !st.flip_v;
                st.dirty = true;
            }
        }
        ACT_EDIT => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_edit = !st.show_edit;
                st.dirty = true;
            }
        }
        ACT_PLAY => {
            if let Some(st) = STATE.lock().as_mut() {
                st.slideshow = !st.slideshow;
                st.slideshow_last_tick = crate::interrupts::ticks();
                let msg = if st.slideshow { "Slideshow ON (4s)" } else { "Slideshow OFF" };
                show_toast(st, msg.to_string());
            }
        }
        ACT_INFO => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_info = !st.show_info;
                st.dirty = true;
            }
        }
        ACT_QUIT => {
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        _ => {}
    }
}

pub fn handle_key(key: DecodedKey) {
    // Handle modal Error / Large-Image Pop-up keys first
    let popup_info = STATE.lock().as_ref().and_then(|s| {
        s.popup.as_ref().map(|p| (p.can_force_nolimit, s.gallery_total))
    });
    if let Some((can_force, total)) = popup_info {
        match key {
            DecodedKey::Unicode('\n') | DecodedKey::Unicode('l' | 'L') if can_force => {
                retry_popup_nolimit();
            }
            DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('n' | 'N') => {
                cycle_image(1);
            }
            DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('p' | 'P') => {
                cycle_image(-1);
            }
            DecodedKey::Unicode('g' | 'G') => {
                if let Some(st) = STATE.lock().as_mut() {
                    st.popup = None;
                }
                toggle_grid_mode();
            }
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q' | 'Q') => {
                if total > 1 {
                    if let Some(st) = STATE.lock().as_mut() {
                        st.popup = None;
                    }
                    toggle_grid_mode();
                } else {
                    ACTIVE.store(false, Ordering::Relaxed);
                    *STATE.lock() = None;
                }
            }
            _ => {}
        }
        return;
    }

    let ctrl = crate::interrupts::ctrl_held();
    if ctrl {
        if let DecodedKey::Unicode('s' | 'S') = key {
            trigger_save_bmp();
            return;
        }
    }

    // Handle Gallery Grid navigation when grid_mode is active
    let in_grid = STATE.lock().as_ref().map(|s| s.grid_mode).unwrap_or(false);
    if in_grid {
        match key {
            DecodedKey::RawKey(KeyCode::Escape) | DecodedKey::Unicode('\x1b') | DecodedKey::Unicode('q' | 'Q') => {
                ACTIVE.store(false, Ordering::Relaxed);
                *STATE.lock() = None;
            }
            DecodedKey::Unicode('g' | 'G') => toggle_grid_mode(),
            DecodedKey::RawKey(KeyCode::ArrowLeft) => {
                if let Some(st) = STATE.lock().as_mut() {
                    if st.grid_selected > 0 { st.grid_selected -= 1; st.dirty = true; }
                }
            }
            DecodedKey::RawKey(KeyCode::ArrowRight) => {
                if let Some(st) = STATE.lock().as_mut() {
                    if st.grid_selected + 1 < st.grid_items.len() { st.grid_selected += 1; st.dirty = true; }
                }
            }
            DecodedKey::RawKey(KeyCode::ArrowUp) => {
                if let Some(st) = STATE.lock().as_mut() {
                    st.grid_selected = st.grid_selected.saturating_sub(4);
                    st.dirty = true;
                }
            }
            DecodedKey::RawKey(KeyCode::ArrowDown) => {
                if let Some(st) = STATE.lock().as_mut() {
                    st.grid_selected = (st.grid_selected + 4).min(st.grid_items.len().saturating_sub(1));
                    st.dirty = true;
                }
            }
            DecodedKey::Unicode('\n') | DecodedKey::Unicode(' ') => {
                let idx = STATE.lock().as_ref().map(|s| s.grid_selected).unwrap_or(0);
                open_gallery_index(idx);
            }
            _ => {}
        }
        return;
    }

    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        DecodedKey::Unicode('g') | DecodedKey::Unicode('G') => toggle_grid_mode(),
        DecodedKey::Unicode('e') | DecodedKey::Unicode('E') => handle_toolbar_action(ACT_EDIT),
        DecodedKey::Unicode('c') | DecodedKey::Unicode('C') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.filter = st.filter.next();
                let name = st.filter.name();
                show_toast(st, format!("Filter: {}", name));
            }
        }
        DecodedKey::Unicode('f') | DecodedKey::Unicode('F') => handle_toolbar_action(ACT_FIT),
        DecodedKey::Unicode('+') | DecodedKey::Unicode('=') => handle_toolbar_action(ACT_ZIN),
        DecodedKey::Unicode('-') | DecodedKey::Unicode('_') => handle_toolbar_action(ACT_ZOUT),
        DecodedKey::Unicode('0') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.fit_mode = true;
                st.zoom_pct = 100;
                st.pan_x = 0;
                st.pan_y = 0;
                st.rotation = 0;
                st.flip_h = false;
                st.flip_v = false;
                st.brightness = 0;
                st.contrast = 0;
                st.saturation = 0;
                st.filter = FilterPreset::Normal;
                show_toast(st, String::from("Reset view & color"));
            }
        }
        DecodedKey::Unicode(' ') => handle_toolbar_action(ACT_PLAY),
        DecodedKey::Unicode('1') => handle_toolbar_action(ACT_Z100),
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => handle_toolbar_action(ACT_ROT),
        DecodedKey::Unicode('m') | DecodedKey::Unicode('M') => handle_toolbar_action(ACT_FLIPH),
        DecodedKey::Unicode('v') | DecodedKey::Unicode('V') => handle_toolbar_action(ACT_FLIPV),
        DecodedKey::Unicode('h') | DecodedKey::Unicode('H') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.show_hud = !st.show_hud;
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('i') | DecodedKey::Unicode('I') => handle_toolbar_action(ACT_INFO),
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
        DecodedKey::Unicode('p') | DecodedKey::Unicode('P') => cycle_image(-1),
        DecodedKey::Unicode('n') | DecodedKey::Unicode('N') => cycle_image(1),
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
    if fb_w == 0 || fb_h <= HUD_H + BOT_H {
        return;
    }

    let now = crate::interrupts::ticks();

    // Slideshow auto-advance check (outside lock so cycle_image can swap STATE)
    let advance_slide = {
        let guard = STATE.lock();
        if let Some(st) = guard.as_ref() {
            st.slideshow
                && !st.grid_mode
                && st.popup.is_none()
                && st.gallery_total > 1
                && now.wrapping_sub(st.slideshow_last_tick) >= st.slideshow_interval_ticks
        } else {
            false
        }
    };
    if advance_slide {
        cycle_image(1);
        return;
    }

    // Lazy thumbnail decoding in Gallery Grid Mode (1 thumbnail per frame so UI stays responsive!)
    let next_thumb_load: Option<(usize, StorageSource, String)> = {
        let guard = STATE.lock();
        guard.as_ref().and_then(|st| {
            if !st.grid_mode {
                return None;
            }
            let start = st.grid_scroll * 4;
            let end = (start + 16).min(st.grid_items.len());
            for i in start..end {
                if !st.grid_items[i].loaded && !st.grid_items[i].failed {
                    return Some((i, st.source.clone(), st.grid_items[i].name.clone()));
                }
            }
            None
        })
    };
    if let Some((idx, src, name)) = next_thumb_load {
        let decoded = read_source_bytes(&src, &name).and_then(|b| decode_thumbnail(&b, 160));
        if let Some(st) = STATE.lock().as_mut() {
            if let Some(item) = st.grid_items.get_mut(idx) {
                if let Some((ow, oh, tw, th, fmt, rgb)) = decoded {
                    item.orig_w = ow;
                    item.orig_h = oh;
                    item.tw = tw;
                    item.th = th;
                    item.format = fmt;
                    item.rgb = rgb;
                    item.loaded = true;
                } else {
                    item.failed = true;
                }
                st.dirty = true;
            }
        }
    }

    let (mx, my, buttons) = crate::mouse::state_hd();
    let left = (buttons & 1) != 0;
    let scroll = crate::mouse::take_scroll();

    // Check single-click UI interactions (toolbar, popup, edit studio, gallery cards)
    let mut deferred_toolbar_act: Option<u8> = None;
    let mut deferred_open_grid: Option<usize> = None;
    let mut deferred_save = false;
    let mut deferred_retry_nolimit = false;
    let mut deferred_popup_skip = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        // Expire toast notification cleanly
        if st.toast_msg.is_some() && now >= st.toast_until_tick {
            st.toast_msg = None;
            st.dirty = true;
        }
        // Slideshow progress bar ticks smoothly every 6 ticks (~10 fps)
        if st.slideshow && !st.grid_mode && (now % 6 == 0) {
            st.dirty = true;
        }

        let just_clicked = left && !st.prev_left;
        st.prev_left = left;

        // Scroll wheel
        if scroll != 0 {
            if st.grid_mode {
                let total_rows = (st.grid_items.len() + 3) / 4;
                if scroll > 0 && st.grid_scroll + 1 < total_rows {
                    st.grid_scroll += 1;
                    st.dirty = true;
                } else if scroll < 0 && st.grid_scroll > 0 {
                    st.grid_scroll -= 1;
                    st.dirty = true;
                }
            } else {
                // Zoom-to-cursor!
                let old_zoom = st.zoom_pct;
                let next = if scroll < 0 {
                    (old_zoom * 5 / 4).max(old_zoom + 25).min(1600)
                } else {
                    (old_zoom * 4 / 5).min(old_zoom.saturating_sub(20)).max(25)
                };
                if next != old_zoom {
                    let top_h = if st.show_hud { HUD_H } else { 0 };
                    let bot_h = if st.show_hud { BOT_H } else { 0 };
                    let view_h = fb_h.saturating_sub(top_h + bot_h).max(1);
                    let cx_off = mx as isize - (fb_w as isize / 2);
                    let cy_off = (my as isize - top_h as isize) - (view_h as isize / 2);
                    st.pan_x = ((st.pan_x + cx_off) * next as isize) / (old_zoom as isize) - cx_off;
                    st.pan_y = ((st.pan_y + cy_off) * next as isize) / (old_zoom as isize) - cy_off;
                    st.zoom_pct = next;
                    st.dirty = true;
                }
            }
        }

        let mut ui_handled = false;

        // 0. Modal Error / Large-Image Pop-up clicks
        if let Some(ref pop) = st.popup {
            if just_clicked {
                let pw = 480usize.min(fb_w.saturating_sub(32));
                let ph = 180usize;
                let px = (fb_w.saturating_sub(pw)) / 2;
                let py = (fb_h.saturating_sub(ph)) / 2;
                let ux = mx.max(0) as usize;
                let uy = my.max(0) as usize;
                if ux >= px && ux < px + pw && uy >= py && uy < py + ph {
                    let rx = ux - px;
                    let ry = uy - py;
                    if ry >= ph - 48 && ry < ph - 14 {
                        if pop.can_force_nolimit && rx >= 18 && rx < 252 {
                            deferred_retry_nolimit = true;
                        } else if rx >= pw.saturating_sub(156) && rx < pw.saturating_sub(18) {
                            deferred_popup_skip = true;
                        }
                    }
                    ui_handled = true;
                }
            } else {
                ui_handled = true;
            }
        }

        // 1. Top HUD toolbar clicks
        if just_clicked && st.show_hud && my >= 0 && (my as usize) < HUD_H {
            let btns = toolbar_buttons(st, fb_w);
            let ux = mx.max(0) as usize;
            for b in btns {
                if ux >= b.x && ux < b.x + b.w {
                    deferred_toolbar_act = Some(b.action);
                    ui_handled = true;
                    break;
                }
            }
        }

        // 2. Edit Studio floating panel clicks (right side below HUD)
        if !ui_handled && just_clicked && st.show_edit && !st.grid_mode {
            let pw = 248usize;
            let px = fb_w.saturating_sub(pw + 14);
            let py = (if st.show_hud { HUD_H } else { 0 }) + 14;
            let ux = mx.max(0) as usize;
            let uy = my.max(0) as usize;
            if ux >= px && ux < px + pw && uy >= py && uy < py + 216 {
                ui_handled = true;
                let rx = ux - px;
                let ry = uy - py;
                // Row 0: Brightness (ry 32..56), Row 1: Contrast (64..88), Row 2: Saturation (96..120), Row 3: Filter (128..152), Row 4: Reset/Save (172..200)
                if ry >= 32 && ry < 56 {
                    if rx >= 140 && rx < 168 { st.brightness = (st.brightness - 10).max(-100); st.dirty = true; }
                    else if rx >= 210 && rx < 238 { st.brightness = (st.brightness + 10).min(100); st.dirty = true; }
                } else if ry >= 64 && ry < 88 {
                    if rx >= 140 && rx < 168 { st.contrast = (st.contrast - 10).max(-100); st.dirty = true; }
                    else if rx >= 210 && rx < 238 { st.contrast = (st.contrast + 10).min(100); st.dirty = true; }
                } else if ry >= 96 && ry < 120 {
                    if rx >= 140 && rx < 168 { st.saturation = (st.saturation - 10).max(-100); st.dirty = true; }
                    else if rx >= 210 && rx < 238 { st.saturation = (st.saturation + 10).min(100); st.dirty = true; }
                } else if ry >= 128 && ry < 152 {
                    if rx >= 120 && rx < 148 { st.filter = st.filter.prev(); st.dirty = true; }
                    else if rx >= 210 && rx < 238 { st.filter = st.filter.next(); st.dirty = true; }
                } else if ry >= 170 && ry < 200 {
                    if rx >= 12 && rx < 116 {
                        st.brightness = 0;
                        st.contrast = 0;
                        st.saturation = 0;
                        st.filter = FilterPreset::Normal;
                        show_toast(st, String::from("Color edits reset"));
                    } else if rx >= 128 && rx < 236 {
                        deferred_save = true;
                    }
                }
            }
        }

        // 3. Gallery Grid clicks
        if !ui_handled && just_clicked && st.grid_mode {
            let top_h = if st.show_hud { HUD_H } else { 0 };
            let bot_h = if st.show_hud { BOT_H } else { 0 };
            let ux = mx.max(0) as usize;
            let uy = my.max(0) as usize;
            if uy >= top_h && uy < fb_h.saturating_sub(bot_h) {
                let cols = 4usize;
                let pad = 16usize;
                let card_w = (fb_w.saturating_sub(pad * (cols + 1)) / cols).max(80);
                let card_h = 148usize;
                let rel_y = uy.saturating_sub(top_h + pad);
                let row = rel_y / (card_h + pad);
                let col = ux.saturating_sub(pad) / (card_w + pad);
                if col < cols {
                    let idx = (st.grid_scroll + row) * cols + col;
                    if idx < st.grid_items.len() {
                        deferred_open_grid = Some(idx);
                        ui_handled = true;
                    }
                }
            }
        }

        // 4. Image click-and-drag panning (when not clicking UI)
        if !ui_handled && !st.grid_mode {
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
                } else if !just_clicked || (my as usize >= if st.show_hud { HUD_H } else { 0 }) {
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
                st.dirty = true;
            }
        }
    }

    if deferred_retry_nolimit {
        retry_popup_nolimit();
        return;
    }
    if deferred_popup_skip {
        let total = STATE.lock().as_ref().map(|s| s.gallery_total).unwrap_or(1);
        if total > 1 {
            cycle_image(1);
        } else {
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        return;
    }
    if let Some(act) = deferred_toolbar_act {
        handle_toolbar_action(act);
        if !is_active() {
            return;
        }
    }
    if deferred_save {
        trigger_save_bmp();
    }
    if let Some(idx) = deferred_open_grid {
        open_gallery_index(idx);
        return;
    }

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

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
    flip_v: bool,
) -> (usize, usize) {
    let fx = if flip_h { ow - 1 - x } else { x };
    let fy = if flip_v { oh - 1 - y } else { y };
    match rot & 3 {
        1 => (fy, ow - 1 - fx),         // 90° CW
        2 => (ow - 1 - fx, oh - 1 - fy), // 180°
        3 => (oh - 1 - fy, fx),          // 270° CW
        _ => (fx, fy),
    }
}

fn render_top_and_bottom_hud(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, fb_h: usize) {
    if !st.show_hud {
        return;
    }
    // Top HD Tokyo Night toolbar
    f.fill_rect(0, 0, fb_w, HUD_H, 16, 19, 30);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 68, 86, 138);

    // Slideshow progress bar right along bottom of top HUD
    if st.slideshow && !st.grid_mode && st.gallery_total > 1 {
        let elapsed = crate::interrupts::ticks().wrapping_sub(st.slideshow_last_tick);
        let prog_w = ((elapsed.min(st.slideshow_interval_ticks) as usize) * fb_w)
            / (st.slideshow_interval_ticks.max(1) as usize);
        f.fill_rect(0, HUD_H - 3, prog_w, 3, 125, 207, 255);
    }

    let btns = toolbar_buttons(st, fb_w);
    let left_limit = btns.first().map(|b| b.x.saturating_sub(12)).unwrap_or(fb_w);

    let short_name = st.filename.rsplit('/').next().unwrap_or(&st.filename);
    let title_left = if st.grid_mode {
        format!("ArnsView 3.0 | Gallery ({} images)", st.grid_items.len())
    } else {
        format!(
            "ArnsView 3.0 | {} [{}/{}] | {} {}x{} | {}%",
            short_name, st.gallery_pos, st.gallery_total, st.img.format, st.img.width, st.img.height, st.zoom_pct
        )
    };
    let max_chars = left_limit.saturating_sub(12) / 8;
    let trimmed = if title_left.len() > max_chars { &title_left[..max_chars] } else { title_left.as_str() };
    f.draw_str_8x8(10, 14, trimmed, 225, 232, 250, 1);

    for b in &btns {
        let (bg_r, bg_g, bg_b, br_r, br_g, br_b, fg_r, fg_g, fg_b) = if b.action == ACT_QUIT {
            (72, 26, 36, 247, 118, 142, 255, 210, 220)
        } else if b.active {
            (46, 86, 168, 125, 207, 255, 255, 255, 255)
        } else {
            (28, 34, 52, 62, 74, 110, 200, 212, 240)
        };
        f.fill_rect(b.x, 6, b.w, 24, bg_r, bg_g, bg_b);
        f.draw_rect_outline(b.x, 6, b.w, 24, br_r, br_g, br_b);
        f.draw_str_8x8(b.x + 7, 14, b.label, fg_r, fg_g, fg_b, 1);
    }

    // Bottom status & hint bar
    let by = fb_h - BOT_H;
    f.fill_rect(0, by, fb_w, BOT_H, 20, 24, 38);
    f.fill_rect(0, by, fb_w, 1, 56, 66, 98);
    let hints = if st.grid_mode {
        "Click / Arrows+Enter: Open   Wheel: Scroll   G: Back to Photo   Esc/Q: Quit"
    } else {
        "<-/->:Prev/Next  Wheel:Zoom@Cursor  G:Grid  E:Edit  C:Filter  Space:Slideshow  Ctrl+S:Save BMP  I:Info+Hist  H:HUD  0:Reset"
    };
    let max_h = fb_w.saturating_sub(20) / 8;
    let h_trim = if hints.len() > max_h { &hints[..max_h] } else { hints };
    f.draw_str_8x8(10, by + 8, h_trim, 160, 174, 210, 1);
}

fn render_gallery_grid(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, fb_h: usize) {
    let top_h = if st.show_hud { HUD_H } else { 0 };
    let bot_h = if st.show_hud { BOT_H } else { 0 };
    let view_h = fb_h.saturating_sub(top_h + bot_h);

    let cols = 4usize;
    let pad = 16usize;
    let card_w = (fb_w.saturating_sub(pad * (cols + 1)) / cols).max(80);
    let card_h = 148usize;
    let visible_rows = (view_h / (card_h + pad)).max(1) + 1;

    for r in 0..visible_rows {
        let cy = top_h + pad + r * (card_h + pad);
        if cy + 32 >= fb_h.saturating_sub(bot_h) {
            break;
        }
        for c in 0..cols {
            let idx = (st.grid_scroll + r) * cols + c;
            if idx >= st.grid_items.len() {
                break;
            }
            let cx = pad + c * (card_w + pad);
            let item = &st.grid_items[idx];
            let selected = idx == st.grid_selected;

            // Card background & border
            let draw_h = card_h.min(fb_h.saturating_sub(bot_h + cy));
            f.fill_rect(cx, cy, card_w, draw_h, 22, 26, 40);
            if selected {
                f.draw_rect_outline(cx, cy, card_w, draw_h, 125, 207, 255);
                if card_w > 2 && draw_h > 2 {
                    f.draw_rect_outline(cx + 1, cy + 1, card_w - 2, draw_h - 2, 122, 162, 247);
                }
            } else {
                f.draw_rect_outline(cx, cy, card_w, draw_h, 48, 56, 84);
            }

            // Thumbnail box (108px tall)
            let box_w = card_w.saturating_sub(12);
            let box_h = 104usize.min(draw_h.saturating_sub(36));
            let bx = cx + 6;
            let by = cy + 6;
            f.fill_rect(bx, by, box_w, box_h, 12, 14, 20);

            if item.loaded && item.tw > 0 && item.th > 0 {
                let (dw, dh) = if item.tw * box_h >= item.th * box_w {
                    (box_w, (item.th * box_w / item.tw).max(1).min(box_h))
                } else {
                    ((item.tw * box_h / item.th).max(1).min(box_w), box_h)
                };
                let tx = bx + (box_w - dw) / 2;
                let ty = by + (box_h - dh) / 2;
                for dy in 0..dh {
                    let sy = (dy * item.th) / dh;
                    for dx in 0..dw {
                        let sx = (dx * item.tw) / dw;
                        let p = (sy * item.tw + sx) * 3;
                        if p + 2 < item.rgb.len() {
                            f.put_pixel(tx + dx, ty + dy, item.rgb[p], item.rgb[p + 1], item.rgb[p + 2]);
                        }
                    }
                }
            } else if item.failed {
                f.draw_str_8x8(bx + 12, by + box_h / 2, "[Decode err]", 247, 118, 142, 1);
            } else {
                f.draw_str_8x8(bx + 12, by + box_h / 2, "Loading...", 120, 134, 170, 1);
            }

            // Filename & resolution footer
            if draw_h >= 134 {
                let short = item.name.rsplit('/').next().unwrap_or(&item.name);
                let mc = card_w.saturating_sub(14) / 8;
                let label = if short.len() > mc { &short[..mc] } else { short };
                f.draw_str_8x8(cx + 8, cy + 116, label, 228, 234, 250, 1);
                if item.loaded {
                    let sub = format!("{} {}x{}", item.format, item.orig_w, item.orig_h);
                    let st_trim = if sub.len() > mc { &sub[..mc] } else { sub.as_str() };
                    f.draw_str_8x8(cx + 8, cy + 130, st_trim, 125, 175, 235, 1);
                }
            }
        }
    }
}

fn render_edit_panel(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, top_h: usize) {
    if !st.show_edit {
        return;
    }
    let pw = 248usize;
    let ph = 216usize;
    let px = fb_w.saturating_sub(pw + 14);
    let py = top_h + 14;

    f.fill_rect(px, py, pw, ph, 18, 22, 34);
    f.draw_rect_outline(px, py, pw, ph, 122, 162, 247);
    f.fill_rect(px + 1, py + 1, pw - 2, 22, 28, 36, 58);
    f.draw_str_8x8(px + 10, py + 8, "Color & Filter Studio (E)", 125, 207, 255, 1);

    let rows: [(&str, i16, usize); 3] = [
        ("Brightness", st.brightness, 32),
        ("Contrast", st.contrast, 64),
        ("Saturation", st.saturation, 96),
    ];
    for (lbl, val, ry) in rows {
        f.draw_str_8x8(px + 12, py + ry + 8, lbl, 210, 218, 245, 1);
        // [-] button
        f.fill_rect(px + 140, py + ry, 28, 24, 32, 40, 62);
        f.draw_rect_outline(px + 140, py + ry, 28, 24, 72, 86, 128);
        f.draw_str_8x8(px + 150, py + ry + 8, "-", 235, 240, 255, 1);
        // Value
        let v_str = format!("{:+}", val);
        f.draw_str_8x8(px + 174, py + ry + 8, &v_str, 158, 206, 106, 1);
        // [+] button
        f.fill_rect(px + 210, py + ry, 28, 24, 32, 40, 62);
        f.draw_rect_outline(px + 210, py + ry, 28, 24, 72, 86, 128);
        f.draw_str_8x8(px + 220, py + ry + 8, "+", 235, 240, 255, 1);
    }

    // Filter row
    let fy = 128;
    f.draw_str_8x8(px + 12, py + fy + 8, "Filter", 210, 218, 245, 1);
    f.fill_rect(px + 120, py + fy, 28, 24, 32, 40, 62);
    f.draw_rect_outline(px + 120, py + fy, 28, 24, 72, 86, 128);
    f.draw_str_8x8(px + 130, py + fy + 8, "<", 235, 240, 255, 1);
    f.draw_str_8x8(px + 154, py + fy + 8, st.filter.name(), 224, 175, 104, 1);
    f.fill_rect(px + 210, py + fy, 28, 24, 32, 40, 62);
    f.draw_rect_outline(px + 210, py + fy, 28, 24, 72, 86, 128);
    f.draw_str_8x8(px + 220, py + fy + 8, ">", 235, 240, 255, 1);

    // Reset & Save BMP buttons
    f.fill_rect(px + 12, py + 170, 104, 30, 44, 36, 54);
    f.draw_rect_outline(px + 12, py + 170, 104, 30, 187, 154, 247);
    f.draw_str_8x8(px + 42, py + 181, "Reset", 235, 225, 255, 1);

    f.fill_rect(px + 128, py + 170, 108, 30, 26, 68, 52);
    f.draw_rect_outline(px + 128, py + 170, 108, 30, 158, 206, 106);
    f.draw_str_8x8(px + 148, py + 181, "Save BMP", 210, 255, 220, 1);
}

fn render_info_panel(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, top_h: usize) {
    if !st.show_info {
        return;
    }
    let cw = 340usize.min(fb_w.saturating_sub(24));
    let has_exif = st.exif.camera.is_some() || st.exif.datetime.is_some();
    let ch = if has_exif { 276usize } else { 244usize };
    let cx = 14usize;
    let cy = top_h + 14;
    f.fill_rect(cx, cy, cw, ch, 18, 22, 34);
    f.draw_rect_outline(cx, cy, cw, ch, 122, 162, 247);
    f.fill_rect(cx + 1, cy + 1, cw - 2, 20, 28, 34, 54);
    f.draw_str_8x8(cx + 10, cy + 7, "Image Info & RGB Histogram (I)", 125, 207, 255, 1);

    let raw_w = st.img.width;
    let raw_h = st.img.height;
    let mp_tenths = ((raw_w as u64 * raw_h as u64) + 50_000) / 100_000;
    let storage = match &st.source {
        StorageSource::ArnsFs(_) => "ArnsFS",
        StorageSource::Fat32(_) => "FAT32 / USB",
        StorageSource::Ntfs(_) => "NTFS (RO)",
        StorageSource::Memory => "RAM / HTTP",
    };
    let ram_kib = st.img.rgb.len() / 1024;
    let mut lines: Vec<String> = vec![
        format!("File    : {}", st.filename),
        format!("Storage : {} ({}/{})", storage, st.gallery_pos, st.gallery_total),
        format!("Format  : {} ({} KiB)", st.img.format, st.file_bytes / 1024),
        format!("Size    : {}x{} ({}.{} MP)", raw_w, raw_h, mp_tenths / 10, mp_tenths % 10),
        format!("RAM RGB : {} KiB ({} MiB)", ram_kib, ram_kib / 1024),
        format!("Color   : {} | B:{:+} C:{:+} S:{:+}", st.filter.name(), st.brightness, st.contrast, st.saturation),
    ];
    if let Some(ref cam) = st.exif.camera {
        lines.push(format!("Camera  : {}", cam));
    }
    if let Some(ref dt) = st.exif.datetime {
        lines.push(format!("Taken   : {}", dt));
    }

    let max_chars = cw.saturating_sub(20) / 8;
    for (i, line) in lines.iter().enumerate() {
        let trimmed = if line.len() > max_chars { &line[..max_chars] } else { line.as_str() };
        f.draw_str_8x8(cx + 10, cy + 28 + i * 16, trimmed, 212, 220, 248, 1);
    }

    // 64-bin RGB + Luma Histogram
    let hx = cx + 14;
    let hy = cy + ch - 82;
    let hw = (cw.saturating_sub(28)).min(256);
    let hh = 68usize;
    f.fill_rect(hx, hy, hw, hh, 10, 12, 18);
    f.draw_rect_outline(hx, hy, hw, hh, 56, 68, 102);

    let peak = st.hist.peak.max(1);
    let bar_w = (hw / 64).max(1);
    for bin in 0..64 {
        let bx = hx + 2 + bin * bar_w;
        if bx + bar_w > hx + hw - 1 {
            break;
        }
        let hr = ((st.hist.r[bin] as usize) * (hh - 4) / (peak as usize)).min(hh - 4);
        let hg = ((st.hist.g[bin] as usize) * (hh - 4) / (peak as usize)).min(hh - 4);
        let hb = ((st.hist.b[bin] as usize) * (hh - 4) / (peak as usize)).min(hh - 4);
        let hl = ((st.hist.luma[bin] as usize) * (hh - 4) / (peak as usize)).min(hh - 4);
        if hl > 0 {
            f.fill_rect(bx, hy + hh - 2 - hl, bar_w, hl, 62, 68, 86);
        }
        if hr > 0 {
            f.fill_rect(bx, hy + hh - 2 - hr, bar_w.min(2), 2, 247, 118, 142);
        }
        if hg > 0 {
            f.fill_rect(bx, hy + hh - 2 - hg, bar_w.min(2), 2, 158, 206, 106);
        }
        if hb > 0 {
            f.fill_rect(bx, hy + hh - 2 - hb, bar_w.min(2), 2, 122, 162, 247);
        }
    }
}

fn render_minimap(
    f: &mut Framebuffer,
    st: &ViewerState,
    fb_w: usize,
    fb_h: usize,
    bot_h: usize,
    virt_w: usize,
    virt_h: usize,
    vx0: usize,
    vy0: usize,
    draw_w: usize,
    draw_h: usize,
) {
    if virt_w <= draw_w && virt_h <= draw_h {
        return;
    }
    let max_m = 136usize;
    let raw_w = st.img.width;
    let raw_h = st.img.height;
    let rot = st.rotation & 3;
    let (iw, ih) = if (rot & 1) == 1 { (raw_h, raw_w) } else { (raw_w, raw_h) };
    let (mw, mh) = if iw >= ih {
        (max_m, (ih * max_m / iw).max(20))
    } else {
        ((iw * max_m / ih).max(20), max_m)
    };
    let mx = fb_w.saturating_sub(mw + 16);
    let my = fb_h.saturating_sub(bot_h + mh + 16);
    f.fill_rect(mx.saturating_sub(3), my.saturating_sub(3), mw + 6, mh + 6, 16, 20, 32);
    f.draw_rect_outline(mx.saturating_sub(3), my.saturating_sub(3), mw + 6, mh + 6, 122, 162, 247);

    for dy in 0..mh {
        let sy = (dy * ih) / mh;
        for dx in 0..mw {
            let sx = (dx * iw) / mw;
            let (rx, ry) = map_rot_flip(sx, sy, iw, ih, rot, st.flip_h, st.flip_v);
            let p = (ry * raw_w + rx) * 3;
            f.put_pixel(mx + dx, my + dy, st.img.rgb[p], st.img.rgb[p + 1], st.img.rgb[p + 2]);
        }
    }

    // Viewport highlight box
    let rx0 = (vx0 * mw) / virt_w;
    let ry0 = (vy0 * mh) / virt_h;
    let rw = ((draw_w * mw) / virt_w).max(6).min(mw.saturating_sub(rx0));
    let rh = ((draw_h * mh) / virt_h).max(6).min(mh.saturating_sub(ry0));
    f.draw_rect_outline(mx + rx0, my + ry0, rw, rh, 125, 207, 255);
}

fn render_popup(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, fb_h: usize) {
    let Some(ref pop) = st.popup else {
        return;
    };
    let pw = 480usize.min(fb_w.saturating_sub(32));
    let ph = 180usize;
    let px = (fb_w.saturating_sub(pw)) / 2;
    let py = (fb_h.saturating_sub(ph)) / 2;

    // Subtle drop shadow
    f.fill_rect(px + 6, py + 6, pw, ph, 6, 8, 12);
    // Card body + amber/red Tokyo Night border
    f.fill_rect(px, py, pw, ph, 20, 24, 38);
    let (ar, ag, ab) = if pop.can_force_nolimit { (224, 175, 104) } else { (247, 118, 142) };
    f.draw_rect_outline(px, py, pw, ph, ar, ag, ab);
    f.draw_rect_outline(px + 1, py + 1, pw.saturating_sub(2), ph.saturating_sub(2), ar, ag, ab);

    // Header bar
    f.fill_rect(px + 2, py + 2, pw.saturating_sub(4), 30, 32, 36, 56);
    let title = if pop.can_force_nolimit {
        "ArnsView | Image Exceeds Safe Limit"
    } else {
        "ArnsView | Unable to Open Image"
    };
    f.draw_str_8x8(px + 16, py + 13, title, ar, ag, ab, 1);

    // Body text
    let max_c = pw.saturating_sub(32) / 8;
    let short = pop.filename.rsplit('/').next().unwrap_or(&pop.filename);
    let line1 = format!("File   : {}", short);
    let line2 = format!("Reason : {}", pop.reason);
    let l1 = if line1.len() > max_c { &line1[..max_c] } else { line1.as_str() };
    let l2 = if line2.len() > max_c { &line2[..max_c] } else { line2.as_str() };
    f.draw_str_8x8(px + 16, py + 50, l1, 228, 234, 250, 1);
    f.draw_str_8x8(px + 16, py + 72, l2, 247, 155, 165, 1);
    let hint = if pop.can_force_nolimit {
        "Press Enter/L to force load, or <-/-> to skip."
    } else {
        "Press <-/-> to skip, G for Gallery, or Esc to close."
    };
    let lh = if hint.len() > max_c { &hint[..max_c] } else { hint };
    f.draw_str_8x8(px + 16, py + 98, lh, 150, 164, 200, 1);

    // Buttons
    let by = py + ph - 48;
    if pop.can_force_nolimit {
        f.fill_rect(px + 18, by, 234, 34, 28, 72, 56);
        f.draw_rect_outline(px + 18, by, 234, 34, 158, 206, 106);
        f.draw_str_8x8(px + 34, by + 13, "Load Anyway (-no_limit)", 220, 255, 225, 1);
    }
    let sx = px + pw.saturating_sub(156);
    let skip_lbl = if st.gallery_total > 1 { "Skip / Next" } else { "Close" };
    f.fill_rect(sx, by, 138, 34, 48, 34, 46);
    f.draw_rect_outline(sx, by, 138, 34, 247, 118, 142);
    f.draw_str_8x8(sx + 24, by + 13, skip_lbl, 255, 218, 226, 1);
}

fn render_toast(f: &mut Framebuffer, st: &ViewerState, fb_w: usize, fb_h: usize, bot_h: usize) {
    if let Some(ref msg) = st.toast_msg {
        let tw = (msg.len() * 8 + 24).min(fb_w.saturating_sub(24));
        let tx = (fb_w.saturating_sub(tw)) / 2;
        let ty = fb_h.saturating_sub(bot_h + 42);
        f.fill_rect(tx, ty, tw, 26, 24, 32, 52);
        f.draw_rect_outline(tx, ty, tw, 26, 125, 207, 255);
        f.draw_str_8x8(tx + 12, ty + 9, msg, 235, 242, 255, 1);
    }
}

fn render(f: &mut Framebuffer, st: &mut ViewerState, fb_w: usize, fb_h: usize) {
    // Deep dark Tokyo Night canvas
    f.clear(14, 16, 22);

    let top_h = if st.show_hud { HUD_H } else { 0 };
    let bot_h = if st.show_hud { BOT_H } else { 0 };

    if st.grid_mode {
        render_gallery_grid(f, st, fb_w, fb_h);
        render_top_and_bottom_hud(f, st, fb_w, fb_h);
        render_toast(f, st, fb_w, fb_h, bot_h);
        return;
    }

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
    let flip_h = st.flip_h;
    let flip_v = st.flip_v;
    let fast_identity = rot == 0 && !flip_h && !flip_v;
    let bright = st.brightness;
    let contr = st.contrast;
    let sat = st.saturation;
    let filt = st.filter;
    let has_fx = bright != 0 || contr != 0 || sat != 0 || filt != FilterPreset::Normal;

    let mut x_lut = Vec::with_capacity(draw_w);
    for dx in 0..draw_w {
        let vx = vx0 + dx;
        let sx0 = ((vx * iw) / virt_w).min(iw - 1);
        let sx1 = (((vx + 1) * iw) / virt_w).max(sx0 + 1).min(iw);
        x_lut.push((sx0, sx1));
    }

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
                                        map_rot_flip(sx, sy, iw, ih, rot, flip_h, flip_v)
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
                            let (r8, g8, b8) = if has_fx {
                                apply_color_pipeline(
                                    (r_sum / count) as u8,
                                    (g_sum / count) as u8,
                                    (b_sum / count) as u8,
                                    bright, contr, sat, filt,
                                )
                            } else {
                                ((r_sum / count) as u8, (g_sum / count) as u8, (b_sum / count) as u8)
                            };
                            let (r, g, b) = (r8 as u32, g8 as u32, b8 as u32);
                            dst[dx] = if is_rgb_order { r | (g << 8) | (b << 16) } else { b | (g << 8) | (r << 16) };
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
                                map_rot_flip(sx, sy, iw, ih, rot, flip_h, flip_v)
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
                    let (r, g, b) = if has_fx {
                        apply_color_pipeline((r_sum / count) as u8, (g_sum / count) as u8, (b_sum / count) as u8, bright, contr, sat, filt)
                    } else {
                        ((r_sum / count) as u8, (g_sum / count) as u8, (b_sum / count) as u8)
                    };
                    f.put_pixel(ox + dx, py, r, g, b);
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
                    for dx in 0..draw_w {
                        let (rx, ry) = if fast_identity {
                            (x_lut[dx].0, sy)
                        } else {
                            map_rot_flip(x_lut[dx].0, sy, iw, ih, rot, flip_h, flip_v)
                        };
                        let p = (ry * raw_w + rx) * 3;
                        let (r8, g8, b8) = if has_fx {
                            apply_color_pipeline(rgb[p], rgb[p + 1], rgb[p + 2], bright, contr, sat, filt)
                        } else {
                            (rgb[p], rgb[p + 1], rgb[p + 2])
                        };
                        let (r, g, b) = (r8 as u32, g8 as u32, b8 as u32);
                        dst[dx] = if is_rgb_order { r | (g << 8) | (b << 16) } else { b | (g << 8) | (r << 16) };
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
                let (rx, ry) = if fast_identity {
                    (x_lut[dx].0, sy)
                } else {
                    map_rot_flip(x_lut[dx].0, sy, iw, ih, rot, flip_h, flip_v)
                };
                let p = (ry * raw_w + rx) * 3;
                let (r, g, b) = if has_fx {
                    apply_color_pipeline(rgb[p], rgb[p + 1], rgb[p + 2], bright, contr, sat, filt)
                } else {
                    (rgb[p], rgb[p + 1], rgb[p + 2])
                };
                f.put_pixel(ox + dx, py, r, g, b);
            }
        }
    }

    if draw_w + 2 <= view_w && draw_h + 2 <= view_h && ox > 0 && oy > top_h {
        f.draw_rect_outline(ox - 1, oy - 1, draw_w + 2, draw_h + 2, 48, 56, 78);
    }

    render_top_and_bottom_hud(f, st, fb_w, fb_h);
    render_info_panel(f, st, fb_w, top_h);
    render_edit_panel(f, st, fb_w, top_h);
    render_minimap(f, st, fb_w, fb_h, bot_h, virt_w, virt_h, vx0, vy0, draw_w, draw_h);
    render_popup(f, st, fb_w, fb_h);
    render_toast(f, st, fb_w, fb_h, bot_h);
}
