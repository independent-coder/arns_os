use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{archive, arnsaaz, arnszip, fat32, interrupts, println, ramfs, viewer};

struct Options {
    input: String,
    output: String,
    ss_secs: Option<u32>,
    dur_secs: Option<u32>,
    resize: Option<(usize, usize)>,
    rotate: u16,
    flip_h: bool,
    grayscale: bool,
    invert: bool,
    vn: bool, // no video (extract audio)
    an: bool, // no audio (strip audio)
    ar: Option<u32>,
    ac: Option<u16>,
    vol_pct: u32,
    quality: u8,
}

fn print_usage() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== ArnsMPEG (Universal #![no_std] Media Transcoder & Compressor) ===");
    vga_buffer::clear_color();
    println!("Usage: arnsmpeg -i <input> [options] <output>   (alias: ffmpeg)");
    println!("  Archives : .zip | .rar (extract) | .tar/.tgz/.tzst/.txz/.tbz2 | .zst/.xz/.bz2/.lzma/.br/.lz4/.gz/.az");
    println!("  Images   : 13 formats -> .png | .webp | .gif | .ico | .jpg | .qoi | .iaz | .bmp | .tga | .ppm");
    println!("             [-q 1..100] [-s WxH] [-rot 90|180|270] [-flip] [-gray] [-inv]");
    println!("  Audio    : FLAC/MP3/WAV/QOA/AIFF/AU/AAZ1 -> .flac | .qoa | .aaz | .wav | .aiff | .au");
    println!("             [-ss <sec>] [-t <sec>] [-ar <hz>] [-ac 1|2] [-vol <pct>]");
    println!("  Video    : .avi -> extract audio (-vn out.mp3/.qoa/.wav/.aaz)");
    println!("             .avi -> thumbnail (-ss <sec> thumb.jpg/.qoi/.bmp/.iaz)");
    println!("             .avi -> trim/mute (-ss <sec> -t <sec> [-an] out.avi)");
    println!("  Info     : arnsmpeg codecs   (list all supported codecs & specs)");
}

fn print_codecs() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("=== ArnsMPEG Supported Codecs (D=Decode, E=Encode) ===");
    vga_buffer::clear_color();
    let rows: Vec<Vec<String>> = alloc::vec![
        // Images
        alloc::vec![String::from("JPEG (.jpg/.jpeg)"), String::from("IMG"), String::from("DE"), String::from("Lossy | 4:2:0 YCbCr AAN DCT + Huffman (-q 1..100)")],
        alloc::vec![String::from("QOI (.qoi)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | Ultra-fast RGB (~3-5x smaller than BMP)")],
        alloc::vec![String::from("IAZ1 (.iaz)"),       String::from("IMG"), String::from("DE"), String::from("Lossless | ArnsImageZip RGB888 + LZ77+RLE")],
        alloc::vec![String::from("BMP (.bmp)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | Uncompressed 24/32-bit Windows DIB")],
        alloc::vec![String::from("TGA (.tga)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | Truevision 24/32-bit Raw & RLE")],
        alloc::vec![String::from("PPM/PGM/PBM"),       String::from("IMG"), String::from("DE"), String::from("Lossless | Netpbm P1-P6 RGB/Gray/Mono")],
        alloc::vec![String::from("PNG (.png)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | Adaptive Sub/Up/Paeth + zlib DEFLATE")],
        alloc::vec![String::from("WebP (.webp)"),      String::from("IMG"), String::from("DE"), String::from("Lossy/LL | VP8/VP8L dec + VP8L Lossless Huffman enc")],
        alloc::vec![String::from("GIF (.gif)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | GIF89a 256-col Floyd-Steinberg + LZW")],
        alloc::vec![String::from("ICO (.ico)"),        String::from("IMG"), String::from("DE"), String::from("Lossless | Windows ICO (embedded PNG <=256x256)")],
        // Audio
        alloc::vec![String::from("QOA (.qoa)"),        String::from("AUD"), String::from("DE"), String::from("Lossy ~5:1 | 4-tap LMS predictor (~277 kbps)")],
        alloc::vec![String::from("AAZ1 (.aaz)"),       String::from("AUD"), String::from("DE"), String::from("Lossy ~4:1 | ArnsAudioZip 4-bit IMA-ADPCM")],
        alloc::vec![String::from("WAV (.wav)"),        String::from("AUD"), String::from("DE"), String::from("Lossless | Uncompressed 8/16-bit PCM RIFF")],
        alloc::vec![String::from("AIFF (.aiff/.aif)"), String::from("AUD"), String::from("DE"), String::from("Lossless | Big-Endian 8/16-bit PCM Apple IFF")],
        alloc::vec![String::from("Sun AU (.au)"),      String::from("AUD"), String::from("DE"), String::from("Lossless/uLaw | 8/16-bit BE PCM & 8-bit u-law")],
        alloc::vec![String::from("FLAC (.flac)"),      String::from("AUD"), String::from("DE"), String::from("Lossless | 16/24-bit dec + Mid-Side FIXED+Rice enc")],
        alloc::vec![String::from("AAC (.aac/.m4a)"),   String::from("AUD"), String::from("D-"), String::from("Lossy | rusty_aac LC/Main/LTP/HE-AAC v1+v2 (+MP4)")],
        alloc::vec![String::from("MP3 (.mp3)"),        String::from("AUD"), String::from("D-"), String::from("Lossy | nanomp3 MPEG-1 Layer III (+AVI stream copy)")],
        // Video
        alloc::vec![String::from("H.265/HEVC (.mp4/.h265)"), String::from("VID"), String::from("D-"), String::from("Lossy | rusty_h265 Main/Main10/RExt 8/10/12-bit SIMD")],
        alloc::vec![String::from("H.264/AVC (.mp4/.h264)"), String::from("VID"), String::from("DE"), String::from("Lossy | rusty_h264 Baseline/Main/High dec + Baseline enc")],
        alloc::vec![String::from("MPEG-1 (.avi/.mpg)"),String::from("VID"), String::from("D*"), String::from("Lossy | plmpeg YUV420 (~3ms/720p) + AVI remux/trim")],
        alloc::vec![String::from("MJPEG (.avi/.mjpg)"),String::from("VID"), String::from("D*"), String::from("Lossy | zune-jpeg intra-frame + AVI remux/trim")],
        // Archives & Compression
        alloc::vec![String::from("ZIP (.zip)"),        String::from("ARC"), String::from("DE"), String::from("Lossless | PKZIP Store & Deflate + CRC32 (Windows/7z)")],
        alloc::vec![String::from("RAR4/5 (.rar)"),    String::from("ARC"), String::from("D-"), String::from("Lossless | RAR4 (rar3) & RAR5 LZ77+Huff extractor (compcol)")],
        alloc::vec![String::from("Bzip2 (.bz2/.tbz)"),String::from("ARC"), String::from("DE"), String::from("Lossless | BWT+Huffman .bz2 & .tar.bz2 (compcol)")],
        alloc::vec![String::from("Zstd (.zst/.tzst)"), String::from("ARC"), String::from("DE"), String::from("Lossless | Zstandard modern fast+high-ratio (compcol)")],
        alloc::vec![String::from("XZ (.xz/.txz)"),     String::from("ARC"), String::from("DE"), String::from("Lossless | LZMA2/XZ ultra-high compression (compcol)")],
        alloc::vec![String::from("LZMA (.lzma)"),      String::from("ARC"), String::from("DE"), String::from("Lossless | 7-Zip LZMA range coder (compcol)")],
        alloc::vec![String::from("Brotli (.br)"),      String::from("ARC"), String::from("DE"), String::from("Lossless | Web/text high-ratio RFC 7932 (compcol)")],
        alloc::vec![String::from("LZ4 (.lz4)"),        String::from("ARC"), String::from("DE"), String::from("Lossless | Blazing-fast real-time LZ4 (compcol)")],
        alloc::vec![String::from("Snappy (.sz)"),      String::from("ARC"), String::from("DE"), String::from("Lossless | Ultra-fast Google Snappy (compcol)")],
        alloc::vec![String::from("GZIP (.gz)"),        String::from("ARC"), String::from("DE"), String::from("Lossless | RFC 1952 Deflate + CRC32 single-file")],
        alloc::vec![String::from("TAR (.tar/.tgz)"),   String::from("ARC"), String::from("DE"), String::from("Lossless | POSIX USTAR (+ .tar.gz/.tar.zst/.tar.xz)")],
        alloc::vec![String::from("ArnsZip (.az)"),     String::from("ARC"), String::from("DE"), String::from("Lossless | LZ77 + RLE + CRC32 generic compressor")],
    ];
    crate::shell::print_table(&["Codec", "Type", "DE", "Characteristics"], &rows);
}

fn parse_args(args: &[String]) -> Result<Options, &'static str> {
    let mut opt = Options {
        input: String::new(),
        output: String::new(),
        ss_secs: None,
        dur_secs: None,
        resize: None,
        rotate: 0,
        flip_h: false,
        grayscale: false,
        invert: false,
        vn: false,
        an: false,
        ar: None,
        ac: None,
        vol_pct: 100,
        quality: 80,
    };

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-i" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing filename after -i");
                }
                opt.input = args[i].clone();
            }
            "-ss" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing seconds after -ss");
                }
                opt.ss_secs = Some(args[i].parse::<u32>().map_err(|_| "Invalid -ss seconds")?);
            }
            "-t" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing seconds after -t");
                }
                opt.dur_secs = Some(args[i].parse::<u32>().map_err(|_| "Invalid -t seconds")?);
            }
            "-s" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing WxH after -s");
                }
                let (ws, hs) = args[i]
                    .split_once('x')
                    .or_else(|| args[i].split_once('X'))
                    .ok_or("Invalid -s format (expected WxH, e.g. 640x360)")?;
                let w = ws.parse::<usize>().map_err(|_| "Invalid width in -s")?;
                let h = hs.parse::<usize>().map_err(|_| "Invalid height in -s")?;
                if w == 0 || h == 0 || w > 8192 || h > 8192 {
                    return Err("Resize dimensions out of bounds");
                }
                opt.resize = Some((w, h));
            }
            "-rot" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing angle after -rot");
                }
                let deg = args[i].parse::<u16>().map_err(|_| "Invalid -rot angle")?;
                if deg != 0 && deg != 90 && deg != 180 && deg != 270 {
                    return Err("-rot supports 90, 180, or 270");
                }
                opt.rotate = deg;
            }
            "-flip" => opt.flip_h = true,
            "-gray" | "-grey" => opt.grayscale = true,
            "-inv" | "-invert" => opt.invert = true,
            "-vn" => opt.vn = true,
            "-an" => opt.an = true,
            "-ar" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing sample rate after -ar");
                }
                let hz = args[i].parse::<u32>().map_err(|_| "Invalid -ar rate")?;
                if !(8000..=96000).contains(&hz) {
                    return Err("-ar must be between 8000 and 96000 Hz");
                }
                opt.ar = Some(hz);
            }
            "-ac" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing channels after -ac");
                }
                let ch = args[i].parse::<u16>().map_err(|_| "Invalid -ac channels")?;
                if ch != 1 && ch != 2 {
                    return Err("-ac must be 1 (mono) or 2 (stereo)");
                }
                opt.ac = Some(ch);
            }
            "-vol" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing percentage after -vol");
                }
                opt.vol_pct = args[i].parse::<u32>().map_err(|_| "Invalid -vol value")?.min(400);
            }
            "-q" | "-quality" => {
                i += 1;
                if i >= args.len() {
                    return Err("Missing quality (1..100) after -q");
                }
                opt.quality = args[i].parse::<u8>().map_err(|_| "Invalid -q value")?.clamp(1, 100);
            }
            other if !other.starts_with('-') => {
                if opt.input.is_empty() {
                    opt.input = other.to_string();
                } else if opt.output.is_empty() {
                    opt.output = other.to_string();
                } else {
                    return Err("Too many positional arguments");
                }
            }
            _ => return Err("Unknown option (run 'arnsmpeg' with no args for usage)"),
        }
        i += 1;
    }

    if opt.input.is_empty() || opt.output.is_empty() {
        return Err("Both input (-i <file>) and <output> are required");
    }
    Ok(opt)
}

fn ext_lower(path: &str) -> String {
    path.rsplit('.')
        .next()
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(ext, "png" | "webp" | "gif" | "ico" | "jpg" | "jpeg" | "qoi" | "iaz" | "bmp" | "tga" | "ppm")
}

fn is_audio_ext(ext: &str) -> bool {
    matches!(ext, "flac" | "qoa" | "wav" | "aaz" | "aiff" | "aif" | "au" | "mp3")
}

fn is_avi(data: &[u8]) -> bool {
    data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI "
}

fn is_mp4_or_h264(data: &[u8], ext: &str) -> bool {
    (data.len() >= 12 && &data[4..8] == b"ftyp")
        || matches!(ext, "mp4" | "m4v" | "mov" | "h264" | "264" | "h265" | "hevc" | "265")
}

fn rgb_to_h264_yuv(w: usize, h: usize, rgb: &[u8]) -> rusty_h264::YuvFrame {
    let ew = (w & !1).max(16);
    let eh = (h & !1).max(16);
    let cw = ew / 2;
    let ch = eh / 2;
    let mut y_plane = vec![16u8; ew * eh];
    let mut u_plane = vec![128u8; cw * ch];
    let mut v_plane = vec![128u8; cw * ch];
    let y_ptr = y_plane.as_mut_ptr() as usize;
    let u_ptr = u_plane.as_mut_ptr() as usize;
    let v_ptr = v_plane.as_mut_ptr() as usize;
    crate::smp::parallel_for(ch, |cy0, cy1| {
        let yb = y_ptr as *mut u8;
        let ub = u_ptr as *mut u8;
        let vb = v_ptr as *mut u8;
        for cy in cy0..cy1 {
            for dy in 0..2 {
                let py = cy * 2 + dy;
                let sy = py.min(h - 1);
                let y_row = unsafe { core::slice::from_raw_parts_mut(yb.add(py * ew), ew) };
                for px in 0..ew {
                    let sx = px.min(w - 1);
                    let o = (sy * w + sx) * 3;
                    let r = rgb[o] as i32;
                    let g = rgb[o + 1] as i32;
                    let b = rgb[o + 2] as i32;
                    let yv = ((66 * r + 129 * g + 25 * b + 128) >> 8) + 16;
                    y_row[px] = yv.clamp(0, 255) as u8;
                    if dy == 0 && (px & 1) == 0 {
                        let uv = ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                        let vv = ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                        let ci = cy * cw + (px / 2);
                        unsafe {
                            *ub.add(ci) = uv.clamp(0, 255) as u8;
                            *vb.add(ci) = vv.clamp(0, 255) as u8;
                        }
                    }
                }
            }
        }
    });
    rusty_h264::YuvFrame { width: ew, height: eh, y: y_plane, u: u_plane, v: v_plane }
}

// ============================= IMAGE ENCODERS & FILTERS =============================

fn apply_image_filters(mut w: usize, mut h: usize, mut rgb: Vec<u8>, opt: &Options) -> (usize, usize, Vec<u8>) {
    if let Some((nw, nh)) = opt.resize {
        let mut out = vec![0u8; nw * nh * 3];
        let out_ptr = out.as_mut_ptr() as usize;
        let src = rgb.as_slice();
        crate::smp::parallel_for(nh, |y0, y1| {
            let dst_base = out_ptr as *mut u8;
            for y in y0..y1 {
                let sy = (y * h) / nh;
                let sy1 = (sy + 1).min(h - 1);
                let fy = ((y * h * 256) / nh) & 255;
                let dst_row = unsafe { core::slice::from_raw_parts_mut(dst_base.add(y * nw * 3), nw * 3) };
                for x in 0..nw {
                    let sx = (x * w) / nw;
                    let sx1 = (sx + 1).min(w - 1);
                    let fx = ((x * w * 256) / nw) & 255;
                    let p00 = (sy * w + sx) * 3;
                    let p10 = (sy * w + sx1) * 3;
                    let p01 = (sy1 * w + sx) * 3;
                    let p11 = (sy1 * w + sx1) * 3;
                    let d = x * 3;
                    for c in 0..3 {
                        let top = src[p00 + c] as usize * (256 - fx) + src[p10 + c] as usize * fx;
                        let bot = src[p01 + c] as usize * (256 - fx) + src[p11 + c] as usize * fx;
                        dst_row[d + c] = ((top * (256 - fy) + bot * fy) >> 16) as u8;
                    }
                }
            }
        });
        w = nw;
        h = nh;
        rgb = out;
    }

    if opt.rotate != 0 {
        let (nw, nh) = if opt.rotate == 90 || opt.rotate == 270 { (h, w) } else { (w, h) };
        let mut out = vec![0u8; nw * nh * 3];
        for y in 0..h {
            for x in 0..w {
                let (nx, ny) = match opt.rotate {
                    90 => (h - 1 - y, x),
                    180 => (w - 1 - x, h - 1 - y),
                    _ => (y, w - 1 - x),
                };
                let s = (y * w + x) * 3;
                let d = (ny * nw + nx) * 3;
                out[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
            }
        }
        w = nw;
        h = nh;
        rgb = out;
    }

    if opt.flip_h {
        for y in 0..h {
            for x in 0..(w / 2) {
                let a = (y * w + x) * 3;
                let b = (y * w + (w - 1 - x)) * 3;
                for c in 0..3 {
                    rgb.swap(a + c, b + c);
                }
            }
        }
    }

    if opt.grayscale {
        for px in rgb.chunks_exact_mut(3) {
            let l = ((77 * px[0] as u32 + 150 * px[1] as u32 + 29 * px[2] as u32) >> 8) as u8;
            px[0] = l;
            px[1] = l;
            px[2] = l;
        }
    }

    if opt.invert {
        for b in &mut rgb {
            *b = 255 - *b;
        }
    }

    (w, h, rgb)
}

fn encode_qoi(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + (w * h * 3) / 2);
    out.extend_from_slice(b"qoif");
    out.extend_from_slice(&(w as u32).to_be_bytes());
    out.extend_from_slice(&(h as u32).to_be_bytes());
    out.push(3); // RGB
    out.push(0); // sRGB

    let mut index = [(0u8, 0u8, 0u8, 0u8); 64];
    let mut prev = (0u8, 0u8, 0u8, 255u8);
    let mut run = 0u8;
    let total = w * h;

    for i in 0..total {
        let px = (rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2], 255u8);
        if px == prev {
            run += 1;
            if run == 62 || i + 1 == total {
                out.push(0xC0 | (run - 1));
                run = 0;
            }
        } else {
            if run > 0 {
                out.push(0xC0 | (run - 1));
                run = 0;
            }
            let hash = ((px.0 as usize * 3 + px.1 as usize * 5 + px.2 as usize * 7 + px.3 as usize * 11) & 63) as usize;
            if index[hash] == px {
                out.push(hash as u8);
            } else {
                index[hash] = px;
                let dr = px.0.wrapping_sub(prev.0) as i8;
                let dg = px.1.wrapping_sub(prev.1) as i8;
                let db = px.2.wrapping_sub(prev.2) as i8;
                let dr_dg = dr.wrapping_sub(dg);
                let db_dg = db.wrapping_sub(dg);
                if (-2..=1).contains(&dr) && (-2..=1).contains(&dg) && (-2..=1).contains(&db) {
                    out.push(0x40 | (((dr + 2) as u8) << 4) | (((dg + 2) as u8) << 2) | ((db + 2) as u8));
                } else if (-32..=31).contains(&dg) && (-8..=7).contains(&dr_dg) && (-8..=7).contains(&db_dg) {
                    out.push(0x80 | ((dg + 32) as u8));
                    out.push((((dr_dg + 8) as u8) << 4) | ((db_dg + 8) as u8));
                } else {
                    out.push(0xFE);
                    out.push(px.0);
                    out.push(px.1);
                    out.push(px.2);
                }
            }
        }
        prev = px;
    }
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 1]);
    out
}

fn encode_bmp(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let row_bytes = w * 3;
    let pad = (4 - (row_bytes % 4)) % 4;
    let img_size = ((row_bytes + pad) * h) as u32;
    let file_size = 54 + img_size;
    let mut out = Vec::with_capacity(file_size as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&file_size.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&img_size.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&2835u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for y in (0..h).rev() {
        let row = y * w * 3;
        for x in 0..w {
            let o = row + x * 3;
            out.push(rgb[o + 2]);
            out.push(rgb[o + 1]);
            out.push(rgb[o]);
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    out
}

fn encode_tga(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(18 + w * h * 3);
    out.extend_from_slice(&[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(24);
    out.push(0x20); // top-down
    for px in rgb.chunks_exact(3) {
        out.push(px[2]);
        out.push(px[1]);
        out.push(px[0]);
    }
    out
}

fn encode_ppm(w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    let hdr = format!("P6\n{} {}\n255\n", w, h);
    let mut out = Vec::with_capacity(hdr.len() + rgb.len());
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(rgb);
    out
}

fn encode_iaz(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, &'static str> {
    if w > u16::MAX as usize || h > u16::MAX as usize {
        return Err("IAZ max dimensions are 65535x65535");
    }
    let comp = arnszip::compress(rgb);
    let mut out = Vec::with_capacity(8 + comp.len());
    out.extend_from_slice(b"IAZ1");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.extend_from_slice(&comp);
    Ok(out)
}

// ============================= PURE-RUST BASELINE JPEG ENCODER =============================

const JPEG_ZIGZAG: [usize; 64] = [
     0,  1,  8, 16,  9,  2,  3, 10,
    17, 24, 32, 25, 18, 11,  4,  5,
    12, 19, 26, 33, 40, 48, 41, 34,
    27, 20, 13,  6,  7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36,
    29, 22, 15, 23, 30, 37, 44, 51,
    58, 59, 52, 45, 38, 31, 39, 46,
    53, 60, 61, 54, 47, 55, 62, 63,
];

const STD_LUMINANCE_QT: [u8; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61,
    12, 12, 14, 19, 26, 58, 60, 55,
    14, 13, 16, 24, 40, 57, 69, 56,
    14, 17, 22, 29, 51, 87, 80, 62,
    18, 22, 37, 56, 68,109,103, 77,
    24, 35, 55, 64, 81,104,113, 92,
    49, 64, 78, 87,103,121,120,101,
    72, 92, 95, 98,112,100,103, 99,
];

const STD_CHROMINANCE_QT: [u8; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99,
    18, 21, 26, 66, 99, 99, 99, 99,
    24, 26, 56, 99, 99, 99, 99, 99,
    47, 66, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99,
];

// Standard JPEG Annex K Huffman tables
const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const AC_LUMA_VALS: [u8; 162] = [
    0x01,0x02,0x03,0x00,0x04,0x11,0x05,0x12,0x21,0x31,0x41,0x06,0x13,0x51,0x61,0x07,
    0x22,0x71,0x14,0x32,0x81,0x91,0xa1,0x08,0x23,0x42,0xb1,0xc1,0x15,0x52,0xd1,0xf0,
    0x24,0x33,0x62,0x72,0x82,0x09,0x0a,0x16,0x17,0x18,0x19,0x1a,0x25,0x26,0x27,0x28,
    0x29,0x2a,0x34,0x35,0x36,0x37,0x38,0x39,0x3a,0x43,0x44,0x45,0x46,0x47,0x48,0x49,
    0x4a,0x53,0x54,0x55,0x56,0x57,0x58,0x59,0x5a,0x63,0x64,0x65,0x66,0x67,0x68,0x69,
    0x6a,0x73,0x74,0x75,0x76,0x77,0x78,0x79,0x7a,0x83,0x84,0x85,0x86,0x87,0x88,0x89,
    0x8a,0x92,0x93,0x94,0x95,0x96,0x97,0x98,0x99,0x9a,0xa2,0xa3,0xa4,0xa5,0xa6,0xa7,
    0xa8,0xa9,0xaa,0xb2,0xb3,0xb4,0xb5,0xb6,0xb7,0xb8,0xb9,0xba,0xc2,0xc3,0xc4,0xc5,
    0xc6,0xc7,0xc8,0xc9,0xca,0xd2,0xd3,0xd4,0xd5,0xd6,0xd7,0xd8,0xd9,0xda,0xe1,0xe2,
    0xe3,0xe4,0xe5,0xe6,0xe7,0xe8,0xe9,0xea,0xf1,0xf2,0xf3,0xf4,0xf5,0xf6,0xf7,0xf8,
    0xf9,0xfa,
];

const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const AC_CHROMA_VALS: [u8; 162] = [
    0x00,0x01,0x02,0x03,0x11,0x04,0x05,0x21,0x31,0x06,0x12,0x41,0x51,0x07,0x61,0x71,
    0x13,0x22,0x32,0x81,0x08,0x14,0x42,0x91,0xa1,0xb1,0xc1,0x09,0x23,0x33,0x52,0xf0,
    0x15,0x62,0x72,0xd1,0x0a,0x16,0x24,0x34,0xe1,0x25,0xf1,0x17,0x18,0x19,0x1a,0x26,
    0x27,0x28,0x29,0x2a,0x35,0x36,0x37,0x38,0x39,0x3a,0x43,0x44,0x45,0x46,0x47,0x48,
    0x49,0x4a,0x53,0x54,0x55,0x56,0x57,0x58,0x59,0x5a,0x63,0x64,0x65,0x66,0x67,0x68,
    0x69,0x6a,0x73,0x74,0x75,0x76,0x77,0x78,0x79,0x7a,0x82,0x83,0x84,0x85,0x86,0x87,
    0x88,0x89,0x8a,0x92,0x93,0x94,0x95,0x96,0x97,0x98,0x99,0x9a,0xa2,0xa3,0xa4,0xa5,
    0xa6,0xa7,0xa8,0xa9,0xaa,0xb2,0xb3,0xb4,0xb5,0xb6,0xb7,0xb8,0xb9,0xba,0xc2,0xc3,
    0xc4,0xc5,0xc6,0xc7,0xc8,0xc9,0xca,0xd2,0xd3,0xd4,0xd5,0xd6,0xd7,0xd8,0xd9,0xda,
    0xe2,0xe3,0xe4,0xe5,0xe6,0xe7,0xe8,0xe9,0xea,0xf2,0xf3,0xf4,0xf5,0xf6,0xf7,0xf8,
    0xf9,0xfa,
];

fn build_huff_table(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); 256] {
    let mut tbl = [(0u16, 0u8); 256];
    let mut code = 0u16;
    let mut idx = 0usize;
    for len in 1..=16u8 {
        for _ in 0..bits[(len - 1) as usize] {
            if idx < vals.len() {
                tbl[vals[idx] as usize] = (code, len);
                idx += 1;
            }
            code = code.wrapping_add(1);
        }
        code <<= 1;
    }
    tbl
}

struct JpegBitWriter {
    out: Vec<u8>,
    buf: u32,
    bits: u8,
}

impl JpegBitWriter {
    fn new(cap: usize) -> Self {
        Self { out: Vec::with_capacity(cap), buf: 0, bits: 0 }
    }

    #[inline]
    fn write_bits(&mut self, val: u16, n: u8) {
        self.buf = (self.buf << n) | (val as u32 & ((1u32 << n) - 1));
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            let byte = ((self.buf >> self.bits) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00);
            }
        }
    }

    fn flush(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits(((1u16 << pad) - 1) as u16, pad);
        }
    }
}

/// Fast AAN 2D 8x8 forward DCT (in-place)
fn aan_fdct_8x8(d: &mut [f32; 64]) {
    // Pass 1: rows
    for row in 0..8 {
        let r = row * 8;
        let t0 = d[r] + d[r + 7];
        let t7 = d[r] - d[r + 7];
        let t1 = d[r + 1] + d[r + 6];
        let t6 = d[r + 1] - d[r + 6];
        let t2 = d[r + 2] + d[r + 5];
        let t5 = d[r + 2] - d[r + 5];
        let t3 = d[r + 3] + d[r + 4];
        let t4 = d[r + 3] - d[r + 4];

        let t10 = t0 + t3;
        let t13 = t0 - t3;
        let t11 = t1 + t2;
        let t12 = t1 - t2;

        d[r] = t10 + t11;
        d[r + 4] = t10 - t11;
        let z1 = (t12 + t13) * 0.707106781f32;
        d[r + 2] = t13 + z1;
        d[r + 6] = t13 - z1;

        let t10b = t4 + t5;
        let t11b = t5 + t6;
        let t12b = t6 + t7;
        let z5 = (t10b - t12b) * 0.382683433f32;
        let z2 = 0.541196100f32 * t10b + z5;
        let z4 = 1.306562965f32 * t12b + z5;
        let z3 = t11b * 0.707106781f32;
        let z11 = t7 + z3;
        let z13 = t7 - z3;

        d[r + 5] = z13 + z2;
        d[r + 3] = z13 - z2;
        d[r + 1] = z11 + z4;
        d[r + 7] = z11 - z4;
    }
    // Pass 2: columns
    for c in 0..8 {
        let t0 = d[c] + d[c + 56];
        let t7 = d[c] - d[c + 56];
        let t1 = d[c + 8] + d[c + 48];
        let t6 = d[c + 8] - d[c + 48];
        let t2 = d[c + 16] + d[c + 40];
        let t5 = d[c + 16] - d[c + 40];
        let t3 = d[c + 24] + d[c + 32];
        let t4 = d[c + 24] - d[c + 32];

        let t10 = t0 + t3;
        let t13 = t0 - t3;
        let t11 = t1 + t2;
        let t12 = t1 - t2;

        d[c] = t10 + t11;
        d[c + 32] = t10 - t11;
        let z1 = (t12 + t13) * 0.707106781f32;
        d[c + 16] = t13 + z1;
        d[c + 48] = t13 - z1;

        let t10b = t4 + t5;
        let t11b = t5 + t6;
        let t12b = t6 + t7;
        let z5 = (t10b - t12b) * 0.382683433f32;
        let z2 = 0.541196100f32 * t10b + z5;
        let z4 = 1.306562965f32 * t12b + z5;
        let z3 = t11b * 0.707106781f32;
        let z11 = t7 + z3;
        let z13 = t7 - z3;

        d[c + 40] = z13 + z2;
        d[c + 24] = z13 - z2;
        d[c + 8] = z11 + z4;
        d[c + 56] = z11 - z4;
    }
}

#[inline]
fn jpeg_bit_len(v: i32) -> (u8, u16) {
    if v == 0 {
        return (0, 0);
    }
    let abs = v.unsigned_abs();
    let n = (32 - abs.leading_zeros()) as u8;
    let bits = if v > 0 { v as u16 } else { (v + ((1 << n) - 1)) as u16 };
    (n, bits)
}

fn encode_jpeg_block(
    bw: &mut JpegBitWriter,
    block: &mut [f32; 64],
    fdtbl: &[f32; 64],
    prev_dc: &mut i32,
    dc_huff: &[(u16, u8); 256],
    ac_huff: &[(u16, u8); 256],
) {
    aan_fdct_8x8(block);
    let mut zz = [0i32; 64];
    for i in 0..64 {
        let v = block[JPEG_ZIGZAG[i]] * fdtbl[i];
        zz[i] = if v >= 0.0 { (v + 0.5) as i32 } else { (v - 0.5) as i32 };
    }

    // DC coefficient
    let diff = zz[0] - *prev_dc;
    *prev_dc = zz[0];
    let (dc_len, dc_bits) = jpeg_bit_len(diff);
    let (hc, hl) = dc_huff[dc_len as usize];
    bw.write_bits(hc, hl);
    if dc_len > 0 {
        bw.write_bits(dc_bits, dc_len);
    }

    // AC coefficients
    let mut end_idx = 63usize;
    while end_idx > 0 && zz[end_idx] == 0 {
        end_idx -= 1;
    }
    if end_idx == 0 {
        let (ec, el) = ac_huff[0x00]; // EOB
        bw.write_bits(ec, el);
        return;
    }
    let mut i = 1usize;
    while i <= end_idx {
        let mut zeros = 0u8;
        while i <= end_idx && zz[i] == 0 {
            zeros += 1;
            i += 1;
            if zeros == 16 {
                let (zc, zl) = ac_huff[0xF0]; // ZRL
                bw.write_bits(zc, zl);
                zeros = 0;
            }
        }
        let (al, ab) = jpeg_bit_len(zz[i]);
        let sym = ((zeros << 4) | al) as usize;
        let (hc, hl) = ac_huff[sym];
        bw.write_bits(hc, hl);
        bw.write_bits(ab, al);
        i += 1;
    }
    if end_idx < 63 {
        let (ec, el) = ac_huff[0x00]; // EOB
        bw.write_bits(ec, el);
    }
}

pub fn encode_jpeg(w: usize, h: usize, rgb: &[u8], quality: u8) -> Result<Vec<u8>, &'static str> {
    if w == 0 || h == 0 || w > 65535 || h > 65535 {
        return Err("JPEG dimensions out of range");
    }
    let q = quality.clamp(1, 100) as i32;
    let scale = if q < 50 { 5000 / q } else { 200 - q * 2 };

    let mut y_qt = [0u8; 64];
    let mut uv_qt = [0u8; 64];
    for i in 0..64 {
        let z = JPEG_ZIGZAG[i];
        y_qt[i] = ((STD_LUMINANCE_QT[z] as i32 * scale + 50) / 100).clamp(1, 255) as u8;
        uv_qt[i] = ((STD_CHROMINANCE_QT[z] as i32 * scale + 50) / 100).clamp(1, 255) as u8;
    }

    const AAN_SCALE: [f32; 8] = [
        1.0, 1.387039845, 1.306562965, 1.175875602,
        1.0, 0.785694958, 0.541196100, 0.275899379,
    ];
    let mut y_fd = [0.0f32; 64];
    let mut uv_fd = [0.0f32; 64];
    for i in 0..64 {
        let z = JPEG_ZIGZAG[i];
        let r = z / 8;
        let c = z % 8;
        let denom = 8.0 * AAN_SCALE[r] * AAN_SCALE[c];
        y_fd[i] = 1.0 / (denom * y_qt[i] as f32);
        uv_fd[i] = 1.0 / (denom * uv_qt[i] as f32);
    }

    let dc_y_huff = build_huff_table(&DC_LUMA_BITS, &DC_LUMA_VALS);
    let ac_y_huff = build_huff_table(&AC_LUMA_BITS, &AC_LUMA_VALS);
    let dc_uv_huff = build_huff_table(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    let ac_uv_huff = build_huff_table(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    let mut bw = JpegBitWriter::new((w * h) / 4 + 2048);

    // SOI + APP0 (JFIF 1.01)
    bw.out.extend_from_slice(&[
        0xFF, 0xD8,
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00,
    ]);
    // DQT 0 (Y) & DQT 1 (CbCr)
    bw.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
    bw.out.extend_from_slice(&y_qt);
    bw.out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x01]);
    bw.out.extend_from_slice(&uv_qt);

    // SOF0 (Baseline DCT, 4:2:0 subsampling: Y 2x2, Cb 1x1, Cr 1x1)
    bw.out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08]);
    bw.out.extend_from_slice(&(h as u16).to_be_bytes());
    bw.out.extend_from_slice(&(w as u16).to_be_bytes());
    bw.out.extend_from_slice(&[
        0x03,
        0x01, 0x22, 0x00, // Y: 2x2, QT 0
        0x02, 0x11, 0x01, // Cb: 1x1, QT 1
        0x03, 0x11, 0x01, // Cr: 1x1, QT 1
    ]);

    // DHT tables
    let mut write_dht = |class_id: u8, bits: &[u8; 16], vals: &[u8]| {
        let len = (19 + vals.len()) as u16;
        bw.out.push(0xFF);
        bw.out.push(0xC4);
        bw.out.extend_from_slice(&len.to_be_bytes());
        bw.out.push(class_id);
        bw.out.extend_from_slice(bits);
        bw.out.extend_from_slice(vals);
    };
    write_dht(0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
    write_dht(0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
    write_dht(0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
    write_dht(0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);

    // SOS
    bw.out.extend_from_slice(&[
        0xFF, 0xDA, 0x00, 0x0C, 0x03,
        0x01, 0x00,
        0x02, 0x11,
        0x03, 0x11,
        0x00, 0x3F, 0x00,
    ]);

    let mut dc_y = 0i32;
    let mut dc_cb = 0i32;
    let mut dc_cr = 0i32;
    let mut y_blk = [[0.0f32; 64]; 4];
    let mut cb_blk = [0.0f32; 64];
    let mut cr_blk = [0.0f32; 64];

    let mut my = 0usize;
    while my < h {
        let mut mx = 0usize;
        while mx < w {
            // Fill 4 Y blocks (16x16 MCU) and subsampled 8x8 Cb/Cr blocks
            for by in 0..8 {
                for bx in 0..8 {
                    let mut cb_sum = 0.0f32;
                    let mut cr_sum = 0.0f32;
                    for dy in 0..2 {
                        let py = (my + by * 2 + dy).min(h - 1);
                        let sub_r = (by * 2 + dy) / 8;
                        let ly = (by * 2 + dy) % 8;
                        for dx in 0..2 {
                            let px = (mx + bx * 2 + dx).min(w - 1);
                            let sub_c = (bx * 2 + dx) / 8;
                            let lx = (bx * 2 + dx) % 8;
                            let off = (py * w + px) * 3;
                            let r = rgb[off] as f32;
                            let g = rgb[off + 1] as f32;
                            let b = rgb[off + 2] as f32;
                            let yv = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                            y_blk[sub_r * 2 + sub_c][ly * 8 + lx] = yv;
                            cb_sum += -0.168736 * r - 0.331264 * g + 0.5 * b;
                            cr_sum += 0.5 * r - 0.418688 * g - 0.081312 * b;
                        }
                    }
                    cb_blk[by * 8 + bx] = cb_sum * 0.25;
                    cr_blk[by * 8 + bx] = cr_sum * 0.25;
                }
            }
            for bi in 0..4 {
                encode_jpeg_block(&mut bw, &mut y_blk[bi], &y_fd, &mut dc_y, &dc_y_huff, &ac_y_huff);
            }
            encode_jpeg_block(&mut bw, &mut cb_blk, &uv_fd, &mut dc_cb, &dc_uv_huff, &ac_uv_huff);
            encode_jpeg_block(&mut bw, &mut cr_blk, &uv_fd, &mut dc_cr, &dc_uv_huff, &ac_uv_huff);
            mx += 16;
        }
        my += 16;
    }

    bw.flush();
    bw.out.extend_from_slice(&[0xFF, 0xD9]); // EOI
    Ok(bw.out)
}

// ============================= PURE-RUST PNG, ICO, GIF & WEBP LOSSLESS ENCODERS =============================

fn png_paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i32 + b as i32 - c as i32;
    let pa = (p - a as i32).abs();
    let pb = (p - b as i32).abs();
    let pc = (p - c as i32).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(payload);
    let crc = archive::crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Pure-Rust `#![no_std]` PNG RGB24 encoder with adaptive scanline filtering + zlib DEFLATE.
fn encode_png(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, &'static str> {
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return Err("Invalid RGB buffer for PNG encoding");
    }
    let stride = w * 3;
    let row_out_len = 1 + stride;
    let mut filtered = vec![0u8; h * row_out_len];
    let filt_ptr = filtered.as_mut_ptr() as usize;
    let filter_ids = [0u8, 1u8, 2u8, 4u8]; // None, Sub, Up, Paeth

    crate::smp::parallel_for(h, |y0, y1| {
        let base = filt_ptr as *mut u8;
        let mut cand = [vec![0u8; stride], vec![0u8; stride], vec![0u8; stride], vec![0u8; stride]];
        for y in y0..y1 {
            let row = &rgb[y * stride..(y + 1) * stride];
            let prev = if y > 0 { Some(&rgb[(y - 1) * stride..y * stride]) } else { None };
            let mut best_idx = 0usize;
            let mut best_score = usize::MAX;

            for (fi, &ftype) in filter_ids.iter().enumerate() {
                let mut score = 0usize;
                for i in 0..stride {
                    let x = row[i];
                    let a = if i >= 3 { row[i - 3] } else { 0 };
                    let b = prev.map_or(0, |p| p[i]);
                    let c = if i >= 3 { prev.map_or(0, |p| p[i - 3]) } else { 0 };
                    let f = match ftype {
                        0 => x,
                        1 => x.wrapping_sub(a),
                        2 => x.wrapping_sub(b),
                        _ => x.wrapping_sub(png_paeth(a, b, c)),
                    };
                    cand[fi][i] = f;
                    score += (f as i8).unsigned_abs() as usize;
                }
                if score < best_score {
                    best_score = score;
                    best_idx = fi;
                }
            }
            let dst = unsafe { core::slice::from_raw_parts_mut(base.add(y * row_out_len), row_out_len) };
            dst[0] = filter_ids[best_idx];
            dst[1..].copy_from_slice(&cand[best_idx]);
        }
    });

    let idat = miniz_oxide::deflate::compress_to_vec_zlib(&filtered, 6);
    let mut out = Vec::with_capacity(64 + idat.len());
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(h as u32).to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 2; // Truecolor RGB
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &idat);
    write_png_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// Pure-Rust `#![no_std]` ICO encoder (embeds PNG, auto-fitting to <= 256x256).
fn encode_ico(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, &'static str> {
    let (iw, ih, irgb) = if w > 256 || h > 256 {
        let (nw, nh) = if w >= h {
            (256, ((h * 256) / w).max(1))
        } else {
            (((w * 256) / h).max(1), 256)
        };
        let mut scaled = vec![0u8; nw * nh * 3];
        for y in 0..nh {
            let sy = (y * h) / nh;
            for x in 0..nw {
                let sx = (x * w) / nw;
                let s = (sy * w + sx) * 3;
                let d = (y * nw + x) * 3;
                scaled[d..d + 3].copy_from_slice(&rgb[s..s + 3]);
            }
        }
        (nw, nh, scaled)
    } else {
        (w, h, rgb.to_vec())
    };

    let png = encode_png(iw, ih, &irgb)?;
    let mut out = Vec::with_capacity(22 + png.len());
    // ICONDIR (6 bytes)
    out.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    // ICONDIRENTRY (16 bytes)
    out.push(if iw >= 256 { 0 } else { iw as u8 });
    out.push(if ih >= 256 { 0 } else { ih as u8 });
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&(png.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // offset
    out.extend_from_slice(&png);
    Ok(out)
}

/// Pure-Rust `#![no_std]` GIF89a encoder (6x7x6+gray 256-color palette, Floyd-Steinberg dithering, LZW).
fn encode_gif(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, &'static str> {
    if w == 0 || h == 0 || w > u16::MAX as usize || h > u16::MAX as usize || rgb.len() < w * h * 3 {
        return Err("Invalid dimensions for GIF encoding");
    }

    // Build 256-color palette: 6x7x6 cube (252) + 4 extra grays (4)
    let mut pal = [[0u8; 3]; 256];
    let mut idx = 0usize;
    for r in 0..6u8 {
        for g in 0..7u8 {
            for b in 0..6u8 {
                pal[idx] = [r * 51, ((g as u16 * 255) / 6) as u8, b * 51];
                idx += 1;
            }
        }
    }
    let extra_grays = [32u8, 96, 160, 224];
    for &gr in &extra_grays {
        pal[idx] = [gr, gr, gr];
        idx += 1;
    }

    // Quantize with Floyd-Steinberg error diffusion
    let mut err_cur = vec![[0i32; 3]; w + 2];
    let mut err_nxt = vec![[0i32; 3]; w + 2];
    let mut indices = Vec::with_capacity(w * h);

    for y in 0..h {
        for e in err_nxt.iter_mut() {
            *e = [0, 0, 0];
        }
        for x in 0..w {
            let o = (y * w + x) * 3;
            let r = (rgb[o] as i32 + (err_cur[x + 1][0] >> 4)).clamp(0, 255);
            let g = (rgb[o + 1] as i32 + (err_cur[x + 1][1] >> 4)).clamp(0, 255);
            let b = (rgb[o + 2] as i32 + (err_cur[x + 1][2] >> 4)).clamp(0, 255);

            // Fast nearest in 6x7x6 cube + check 4 grays
            let ri = ((r * 5 + 127) / 255) as usize;
            let gi = ((g * 6 + 127) / 255) as usize;
            let bi = ((b * 5 + 127) / 255) as usize;
            let mut best = (ri * 7 + gi) * 6 + bi;
            let dr = r - pal[best][0] as i32;
            let dg = g - pal[best][1] as i32;
            let db = b - pal[best][2] as i32;
            let mut best_d = dr * dr + dg * dg + db * db;

            for gidx in 252..256 {
                let d0 = r - pal[gidx][0] as i32;
                let d1 = g - pal[gidx][1] as i32;
                let d2 = b - pal[gidx][2] as i32;
                let d = d0 * d0 + d1 * d1 + d2 * d2;
                if d < best_d {
                    best_d = d;
                    best = gidx;
                }
            }

            indices.push(best as u8);
            let er = r - pal[best][0] as i32;
            let eg = g - pal[best][1] as i32;
            let eb = b - pal[best][2] as i32;

            err_cur[x + 2][0] += er * 7;
            err_cur[x + 2][1] += eg * 7;
            err_cur[x + 2][2] += eb * 7;
            err_nxt[x][0] += er * 3;
            err_nxt[x][1] += eg * 3;
            err_nxt[x][2] += eb * 3;
            err_nxt[x + 1][0] += er * 5;
            err_nxt[x + 1][1] += eg * 5;
            err_nxt[x + 1][2] += eb * 5;
            err_nxt[x + 2][0] += er;
            err_nxt[x + 2][1] += eg;
            err_nxt[x + 2][2] += eb;
        }
        core::mem::swap(&mut err_cur, &mut err_nxt);
    }

    // LZW encode (8-bit min code size, LSB-first bit packing)
    const HT_SIZE: usize = 8191;
    let mut ht_keys = vec![0xFFFF_FFFFu32; HT_SIZE];
    let mut ht_vals = vec![0u16; HT_SIZE];

    let mut lzw_bytes = Vec::with_capacity(indices.len() / 2 + 64);
    let mut bit_buf = 0u32;
    let mut bit_cnt = 0u8;
    let mut emit = |code: u16, size: u8| {
        bit_buf |= (code as u32) << bit_cnt;
        bit_cnt += size;
        while bit_cnt >= 8 {
            lzw_bytes.push((bit_buf & 0xFF) as u8);
            bit_buf >>= 8;
            bit_cnt -= 8;
        }
    };

    const CLEAR: u16 = 256;
    const EOI: u16 = 257;
    let mut next_code = 258u16;
    let mut code_size = 9u8;

    emit(CLEAR, code_size);
    let mut prefix = indices[0] as u16;
    for &k in &indices[1..] {
        let key = ((prefix as u32) << 8) | (k as u32);
        let mut h = ((key.wrapping_mul(2654435761)) as usize) % HT_SIZE;
        let mut found = None;
        while ht_keys[h] != 0xFFFF_FFFF {
            if ht_keys[h] == key {
                found = Some(ht_vals[h]);
                break;
            }
            h += 1;
            if h == HT_SIZE {
                h = 0;
            }
        }
        if let Some(code) = found {
            prefix = code;
        } else {
            emit(prefix, code_size);
            if next_code < 4096 {
                ht_keys[h] = key;
                ht_vals[h] = next_code;
                if next_code == (1u16 << code_size) && code_size < 12 {
                    code_size += 1;
                }
                next_code += 1;
            } else {
                emit(CLEAR, code_size);
                ht_keys.fill(0xFFFF_FFFF);
                next_code = 258;
                code_size = 9;
            }
            prefix = k as u16;
        }
    }
    emit(prefix, code_size);
    emit(EOI, code_size);
    if bit_cnt > 0 {
        lzw_bytes.push((bit_buf & 0xFF) as u8);
    }

    let mut out = Vec::with_capacity(13 + 768 + 12 + lzw_bytes.len() + lzw_bytes.len() / 255 + 4);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0xF7); // GCT=1, 8-bit color res, 256 colors
    out.push(0); // bg
    out.push(0); // aspect
    for c in &pal {
        out.extend_from_slice(c);
    }
    out.push(0x2C); // Image descriptor
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0x00); // no local color table
    out.push(8); // LZW min code size
    for chunk in lzw_bytes.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0x00); // block terminator
    out.push(0x3B); // GIF trailer
    Ok(out)
}

// ---- WebP Lossless (VP8L, RFC 9649) ----

struct LsbBitWriter {
    out: Vec<u8>,
    buf: u64,
    bits: u8,
}

impl LsbBitWriter {
    fn new(cap: usize) -> Self {
        Self { out: Vec::with_capacity(cap), buf: 0, bits: 0 }
    }

    #[inline]
    fn write_bits(&mut self, val: u32, n: u8) {
        if n == 0 {
            return;
        }
        self.buf |= ((val as u64) & ((1u64 << n) - 1)) << self.bits;
        self.bits += n;
        while self.bits >= 8 {
            self.out.push((self.buf & 0xFF) as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.out.push((self.buf & 0xFF) as u8);
        }
        self.out
    }
}

fn bit_reverse(mut v: u32, bits: u8) -> u32 {
    let mut r = 0u32;
    for _ in 0..bits {
        r = (r << 1) | (v & 1);
        v >>= 1;
    }
    r
}

/// Build length-limited (<= 15 bits) Huffman code lengths for up to 256 symbols.
fn build_huff_lengths_15(freqs: &[u32; 256]) -> [u8; 256] {
    let mut lens = [0u8; 256];
    let mut syms: Vec<(u32, usize)> = Vec::new();
    for (i, &f) in freqs.iter().enumerate() {
        if f > 0 {
            syms.push((f, i));
        }
    }
    if syms.is_empty() {
        return lens;
    }
    if syms.len() == 1 {
        lens[syms[0].1] = 1;
        return lens;
    }

    // Build Huffman tree via repeated 2-min extraction (N <= 256)
    struct Node {
        freq: u64,
        left: i16,
        right: i16,
    }
    let mut nodes: Vec<Node> = Vec::with_capacity(syms.len() * 2);
    let mut active: Vec<usize> = Vec::with_capacity(syms.len());
    for &(f, s) in &syms {
        let id = nodes.len();
        nodes.push(Node { freq: f as u64, left: -(s as i16) - 1, right: -1 });
        active.push(id);
    }

    while active.len() > 1 {
        // Find two smallest frequencies
        let mut i1 = 0usize;
        for i in 1..active.len() {
            if nodes[active[i]].freq < nodes[active[i1]].freq {
                i1 = i;
            }
        }
        let a = active.swap_remove(i1);
        let mut i2 = 0usize;
        for i in 1..active.len() {
            if nodes[active[i]].freq < nodes[active[i2]].freq {
                i2 = i;
            }
        }
        let b = active.swap_remove(i2);
        let id = nodes.len();
        nodes.push(Node {
            freq: nodes[a].freq + nodes[b].freq,
            left: a as i16,
            right: b as i16,
        });
        active.push(id);
    }

    // Traverse tree to compute depths
    let mut stack = vec![(active[0], 0u8)];
    while let Some((nid, depth)) = stack.pop() {
        let nd = &nodes[nid];
        if nd.left < 0 {
            let sym = (-nd.left - 1) as usize;
            lens[sym] = depth.max(1);
        } else {
            stack.push((nd.left as usize, depth + 1));
            stack.push((nd.right as usize, depth + 1));
        }
    }

    // Clamp to max 15 bits and rebalance Kraft sum to 1 << 15
    const MAX_BITS: u8 = 15;
    let mut overflow = false;
    for l in lens.iter_mut() {
        if *l > MAX_BITS {
            *l = MAX_BITS;
            overflow = true;
        }
    }
    if overflow {
        let target = 1u32 << MAX_BITS;
        loop {
            let kraft: u32 = lens.iter().filter(|&&l| l > 0).map(|&l| 1u32 << (MAX_BITS - l)).sum();
            if kraft == target {
                break;
            }
            if kraft > target {
                // Lengthen a code with len < MAX_BITS (prefer lowest freq)
                let mut pick = None;
                for &(f, s) in &syms {
                    if lens[s] < MAX_BITS {
                        if pick.map_or(true, |(pf, _)| f < pf) {
                            pick = Some((f, s));
                        }
                    }
                }
                if let Some((_, s)) = pick {
                    lens[s] += 1;
                } else {
                    break;
                }
            } else {
                // Shorten a code with len > 1 that doesn't exceed target (prefer highest freq)
                let deficit = target - kraft;
                let mut pick = None;
                for &(f, s) in &syms {
                    if lens[s] > 1 {
                        let add = 1u32 << (MAX_BITS - lens[s]);
                        if add <= deficit && pick.map_or(true, |(pf, _)| f > pf) {
                            pick = Some((f, s));
                        }
                    }
                }
                if let Some((_, s)) = pick {
                    lens[s] -= 1;
                } else {
                    break;
                }
            }
        }
    }
    lens
}

fn write_vp8l_prefix_code(
    bw: &mut LsbBitWriter,
    freqs: &[u32; 256],
    alphabet_size: usize,
) -> [(u32, u8); 256] {
    let mut tbl = [(0u32, 0u8); 256];
    let mut used: Vec<usize> = Vec::new();
    for (i, &f) in freqs.iter().enumerate() {
        if f > 0 {
            used.push(i);
        }
    }
    if used.is_empty() {
        used.push(0);
    }

    // Simple prefix code for 1 or 2 symbols
    if used.len() == 1 {
        let s = used[0] as u32;
        bw.write_bits(1, 1); // is_simple = 1
        bw.write_bits(0, 1); // 1 symbol
        if s < 2 {
            bw.write_bits(0, 1);
            bw.write_bits(s, 1);
        } else {
            bw.write_bits(1, 1);
            bw.write_bits(s, 8);
        }
        tbl[used[0]] = (0, 0);
        return tbl;
    }
    if used.len() == 2 {
        let s0 = used[0] as u32;
        let s1 = used[1] as u32;
        bw.write_bits(1, 1); // is_simple = 1
        bw.write_bits(1, 1); // 2 symbols
        if s0 < 2 {
            bw.write_bits(0, 1);
            bw.write_bits(s0, 1);
        } else {
            bw.write_bits(1, 1);
            bw.write_bits(s0, 8);
        }
        bw.write_bits(s1, 8);
        tbl[used[0]] = (0, 1);
        tbl[used[1]] = (1, 1);
        return tbl;
    }

    // Normal prefix code
    let lens = build_huff_lengths_15(freqs);
    bw.write_bits(0, 1); // is_simple = 0
    // Code-length-of-code-length table: 18 entries (order: 17, 18, 0..15)
    // Assign length 0 to 17 & 18, and length 4 to 0..15 (exact Kraft sum = 16/16 = 1).
    bw.write_bits(18 - 4, 4);
    bw.write_bits(0, 3); // sym 17
    bw.write_bits(0, 3); // sym 18
    for _ in 0..16 {
        bw.write_bits(4, 3); // syms 0..15
    }
    bw.write_bits(0, 1); // use_max_symbol = 0
    for s in 0..alphabet_size {
        let l = if s < 256 { lens[s] } else { 0 };
        bw.write_bits(bit_reverse(l as u32, 4), 4);
    }

    // Canonical Huffman codes (LSB-first reversed for VP8L)
    let mut bl_count = [0u32; 16];
    for &l in &lens {
        if l > 0 {
            bl_count[l as usize] += 1;
        }
    }
    let mut next_code = [0u32; 16];
    let mut code = 0u32;
    for bits in 1..=15 {
        code = (code + bl_count[bits - 1]) << 1;
        next_code[bits] = code;
    }
    for s in 0..256 {
        let l = lens[s];
        if l > 0 {
            let c = next_code[l as usize];
            next_code[l as usize] += 1;
            tbl[s] = (bit_reverse(c, l), l);
        }
    }
    tbl
}

/// Pure-Rust `#![no_std]` WebP Lossless (VP8L) encoder with SubtractGreen + canonical Huffman.
fn encode_webp_lossless(w: usize, h: usize, rgb: &[u8]) -> Result<Vec<u8>, &'static str> {
    if w == 0 || h == 0 || w > 16384 || h > 16384 || rgb.len() < w * h * 3 {
        return Err("Invalid dimensions for WebP Lossless (max 16384x16384)");
    }

    // Pass 1: SubtractGreen transform + frequency histograms
    let mut g_freq = [0u32; 256];
    let mut r_freq = [0u32; 256];
    let mut b_freq = [0u32; 256];
    for px in rgb[..w * h * 3].chunks_exact(3) {
        let g = px[1];
        let r = px[0].wrapping_sub(g);
        let b = px[2].wrapping_sub(g);
        g_freq[g as usize] += 1;
        r_freq[r as usize] += 1;
        b_freq[b as usize] += 1;
    }

    let mut bw = LsbBitWriter::new(w * h * 2 + 1024);
    // VP8L signature + header
    bw.write_bits(0x2F, 8);
    bw.write_bits((w - 1) as u32, 14);
    bw.write_bits((h - 1) as u32, 14);
    bw.write_bits(0, 1); // alpha_is_used = 0
    bw.write_bits(0, 3); // version = 0

    // Transform: SubtractGreen (type 2), then no more transforms
    bw.write_bits(1, 1);
    bw.write_bits(2, 2);
    bw.write_bits(0, 1);

    // No color cache, no meta prefix codes
    bw.write_bits(0, 1);
    bw.write_bits(0, 1);

    // 5 Prefix code groups: Green(280), Red(256), Blue(256), Alpha(256), Distance(40)
    let g_tbl = write_vp8l_prefix_code(&mut bw, &g_freq, 280);
    let r_tbl = write_vp8l_prefix_code(&mut bw, &r_freq, 256);
    let b_tbl = write_vp8l_prefix_code(&mut bw, &b_freq, 256);
    let mut a_freq = [0u32; 256];
    a_freq[255] = 1;
    let _ = write_vp8l_prefix_code(&mut bw, &a_freq, 256);
    let mut d_freq = [0u32; 256];
    d_freq[0] = 1;
    let _ = write_vp8l_prefix_code(&mut bw, &d_freq, 40);

    // Pass 2: emit Huffman-coded pixels
    for px in rgb[..w * h * 3].chunks_exact(3) {
        let g = px[1] as usize;
        let r = px[0].wrapping_sub(px[1]) as usize;
        let b = px[2].wrapping_sub(px[1]) as usize;
        let (gc, gl) = g_tbl[g];
        let (rc, rl) = r_tbl[r];
        let (bc, bl) = b_tbl[b];
        bw.write_bits(gc, gl);
        bw.write_bits(rc, rl);
        bw.write_bits(bc, bl);
    }

    let vp8l = bw.finish();
    let pad = vp8l.len() & 1;
    let riff_size = (4 + 8 + vp8l.len() + pad) as u32;
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8L");
    out.extend_from_slice(&(vp8l.len() as u32).to_le_bytes());
    out.extend_from_slice(&vp8l);
    if pad == 1 {
        out.push(0);
    }
    Ok(out)
}

fn encode_image_by_ext(ext: &str, w: usize, h: usize, rgb: &[u8], quality: u8) -> Result<Vec<u8>, &'static str> {
    match ext {
        "jpg" | "jpeg" => encode_jpeg(w, h, rgb, quality),
        "png" => encode_png(w, h, rgb),
        "webp" => encode_webp_lossless(w, h, rgb),
        "gif" => encode_gif(w, h, rgb),
        "ico" => encode_ico(w, h, rgb),
        "qoi" => Ok(encode_qoi(w, h, rgb)),
        "bmp" => Ok(encode_bmp(w, h, rgb)),
        "tga" => Ok(encode_tga(w, h, rgb)),
        "ppm" => Ok(encode_ppm(w, h, rgb)),
        "iaz" => encode_iaz(w, h, rgb),
        _ => Err("Unsupported image output format (use .png, .webp, .gif, .ico, .jpg, .qoi, .iaz, .bmp, .tga, or .ppm)"),
    }
}

// ============================= AUDIO DECODERS, DSP & ENCODERS =============================

struct DecodedAudio {
    sample_rate: u32,
    channels: u16,
    format: &'static str,
    /// Interleaved 16-bit signed PCM (`channels` samples per frame)
    pcm: Vec<i16>,
}

fn decode_audio_any(data: &[u8]) -> Result<DecodedAudio, &'static str> {
    // 1. WAV
    if data.len() >= 44 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        let mut pos = 12usize;
        let mut ch = 0u16;
        let mut sr = 0u32;
        let mut bits = 0u16;
        let mut raw_pcm: Option<&[u8]> = None;
        while pos + 8 <= data.len() {
            let id = &data[pos..pos + 4];
            let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
            pos += 8;
            let end = (pos + sz).min(data.len());
            if id == b"fmt " && sz >= 16 {
                ch = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
                sr = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
                bits = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
            } else if id == b"data" {
                raw_pcm = Some(&data[pos..end]);
                break;
            }
            pos = end + (sz & 1);
        }
        let raw = raw_pcm.ok_or("WAV missing data chunk")?;
        if sr == 0 || (ch != 1 && ch != 2) || (bits != 8 && bits != 16) {
            return Err("Unsupported WAV format");
        }
        let samples = if bits == 16 {
            let n = raw.len() / 2;
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                v.push(i16::from_le_bytes([raw[i * 2], raw[i * 2 + 1]]));
            }
            v
        } else {
            raw.iter().map(|&b| ((b as i16) - 128) << 8).collect()
        };
        return Ok(DecodedAudio { sample_rate: sr, channels: ch, format: "WAV", pcm: samples });
    }

    // 2. AAZ1
    if data.len() >= 14 && &data[0..4] == b"AAZ1" {
        let (_, _, _, pcm48) = arnsaaz::decode_aaz_to_48k(data)?;
        return Ok(DecodedAudio { sample_rate: 48_000, channels: 2, format: "AAZ1", pcm: pcm48 });
    }

    // 3. FLAC
    if data.len() >= 42 && &data[0..4] == b"fLaC" {
        let (info, chans) = rusty_flac::decode(data).map_err(|_| "Invalid FLAC stream")?;
        let sr = info.sample_rate;
        let ch = (info.channels as usize).clamp(1, 2);
        let bps = info.bits_per_sample;
        if sr == 0 || chans.is_empty() || chans[0].is_empty() {
            return Err("FLAC stream has 0 samples");
        }
        let n = chans[0].len();
        let to_i16 = |v: i32| -> i16 {
            if bps > 16 {
                (v >> (bps - 16)).clamp(-32768, 32767) as i16
            } else if bps < 16 {
                (v << (16 - bps)).clamp(-32768, 32767) as i16
            } else {
                v.clamp(-32768, 32767) as i16
            }
        };
        let mut pcm = Vec::with_capacity(n * ch);
        for i in 0..n {
            pcm.push(to_i16(chans[0][i]));
            if ch == 2 {
                let r = if chans.len() >= 2 && i < chans[1].len() { chans[1][i] } else { chans[0][i] };
                pcm.push(to_i16(r));
            }
        }
        return Ok(DecodedAudio { sample_rate: sr, channels: ch as u16, format: "FLAC", pcm });
    }

    // 4. AIFF
    if data.len() >= 12 && &data[0..4] == b"FORM" && &data[8..12] == b"AIFF" {
        let mut pos = 12usize;
        let mut ch = 0u16;
        let mut bits = 0u16;
        let mut sr = 44100u32;
        let mut ssnd: Option<&[u8]> = None;
        while pos + 8 <= data.len() {
            let id = &data[pos..pos + 4];
            let sz = u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
            pos += 8;
            let end = (pos + sz).min(data.len());
            if id == b"COMM" && sz >= 18 {
                ch = u16::from_be_bytes([data[pos], data[pos + 1]]);
                bits = u16::from_be_bytes([data[pos + 6], data[pos + 7]]);
                let exp = u16::from_be_bytes([data[pos + 8], data[pos + 9]]) & 0x7FFF;
                let mant = u32::from_be_bytes([data[pos + 10], data[pos + 11], data[pos + 12], data[pos + 13]]);
                let shift = 16383 + 31 - (exp as i32);
                if (0..32).contains(&shift) {
                    sr = mant >> shift;
                }
            } else if id == b"SSND" && sz >= 8 {
                let off = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
                let start = (pos + 8 + off).min(end);
                ssnd = Some(&data[start..end]);
            }
            pos = end + (sz & 1);
        }
        let raw = ssnd.ok_or("AIFF missing SSND")?;
        if (ch != 1 && ch != 2) || (bits != 8 && bits != 16) {
            return Err("Unsupported AIFF format");
        }
        let pcm = if bits == 16 {
            let n = raw.len() / 2;
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                v.push(i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]));
            }
            v
        } else {
            raw.iter().map(|&b| (b as i8 as i16) << 8).collect()
        };
        return Ok(DecodedAudio { sample_rate: sr, channels: ch, format: "AIFF", pcm });
    }

    // 5. Sun AU (.snd)
    if data.len() >= 24 && &data[0..4] == b".snd" {
        let off = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
        let enc = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
        let sr = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let ch = u32::from_be_bytes([data[20], data[21], data[22], data[23]]) as u16;
        if off >= data.len() || sr == 0 || (ch != 1 && ch != 2) {
            return Err("Invalid AU header");
        }
        let raw = &data[off..];
        let pcm = match enc {
            3 => {
                let n = raw.len() / 2;
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    v.push(i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]));
                }
                v
            }
            2 => raw.iter().map(|&b| (b as i8 as i16) << 8).collect(),
            1 => raw.iter().map(|&u| {
                let u = !u;
                let sign = u & 0x80;
                let exp = ((u >> 4) & 7) as i32;
                let mant = (u & 15) as i32;
                let val = (((mant << 3) + 0x84) << exp) - 0x84;
                if sign != 0 { -(val as i16) } else { val as i16 }
            }).collect(),
            _ => return Err("Unsupported AU encoding"),
        };
        return Ok(DecodedAudio { sample_rate: sr, channels: ch, format: "AU", pcm });
    }

    // 6. MP3 (ID3 or frame sync 0xFF 0xE0..)
    if data.len() >= 4
        && (&data[0..3] == b"ID3"
            || (data[0] == 0xFF && (data[1] & 0xE0) == 0xE0)
            || data.windows(2).take(4096).any(|w| w[0] == 0xFF && (w[1] & 0xE0) == 0xE0))
    {
        let mut dec = nanomp3::Decoder::new();
        let mut pcm_f32 = [0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
        let mut pos = 0usize;
        let mut sr = 44100u32;
        let mut ch = 2u16;
        let mut out = Vec::new();
        while pos < data.len() {
            let (consumed, info) = dec.decode(&data[pos..], &mut pcm_f32);
            if consumed == 0 {
                break;
            }
            pos += consumed;
            if let Some(fi) = info {
                sr = fi.sample_rate;
                ch = match fi.channels {
                    nanomp3::Channels::Mono => 1,
                    nanomp3::Channels::Stereo => 2,
                };
                let n = fi.samples_produced * (ch as usize);
                for &s in &pcm_f32[..n] {
                    out.push((s.clamp(-1.0, 1.0) * 32767.0) as i16);
                }
            }
        }
        if !out.is_empty() {
            return Ok(DecodedAudio { sample_rate: sr, channels: ch, format: "MP3", pcm: out });
        }
    }

    // 8. AAC (ADTS .aac or MP4/M4A container)
    if rusty_aac::is_adts(data) || (data.len() >= 12 && &data[4..8] == b"ftyp") {
        if let Ok((sr, ch, pcm)) = crate::video::decode_aac_to_pcm(data) {
            return Ok(DecodedAudio { sample_rate: sr, channels: ch, format: "AAC", pcm });
        }
    }

    Err("Unsupported or unrecognized audio input format")
}

fn apply_audio_dsp(mut aud: DecodedAudio, opt: &Options) -> DecodedAudio {
    let ch = aud.channels as usize;
    let total_frames = aud.pcm.len() / ch.max(1);

    // 1. Trim (-ss, -t)
    let start_f = opt.ss_secs.map(|s| (s as usize) * (aud.sample_rate as usize)).unwrap_or(0).min(total_frames);
    let end_f = match opt.dur_secs {
        Some(d) => (start_f + (d as usize) * (aud.sample_rate as usize)).min(total_frames),
        None => total_frames,
    };
    if start_f > 0 || end_f < total_frames {
        aud.pcm = aud.pcm[start_f * ch..end_f * ch].to_vec();
    }

    // 2. Channels (-ac 1|2)
    if let Some(target_ch) = opt.ac {
        if target_ch == 1 && aud.channels == 2 {
            let nf = aud.pcm.len() / 2;
            let mut mono = Vec::with_capacity(nf);
            for i in 0..nf {
                mono.push(((aud.pcm[i * 2] as i32 + aud.pcm[i * 2 + 1] as i32) / 2) as i16);
            }
            aud.pcm = mono;
            aud.channels = 1;
        } else if target_ch == 2 && aud.channels == 1 {
            let mut stereo = Vec::with_capacity(aud.pcm.len() * 2);
            for &s in &aud.pcm {
                stereo.push(s);
                stereo.push(s);
            }
            aud.pcm = stereo;
            aud.channels = 2;
        }
    }

    // 3. Resample (-ar)
    if let Some(target_sr) = opt.ar {
        if target_sr != aud.sample_rate && aud.sample_rate > 0 {
            let c = aud.channels as usize;
            let src_f = aud.pcm.len() / c;
            let dst_f = ((src_f as u64 * target_sr as u64) / aud.sample_rate as u64) as usize;
            let mut out = Vec::with_capacity(dst_f * c);
            for di in 0..dst_f {
                let si = (((di as u64 * aud.sample_rate as u64) / target_sr as u64) as usize).min(src_f.saturating_sub(1));
                for ci in 0..c {
                    out.push(aud.pcm[si * c + ci]);
                }
            }
            aud.pcm = out;
            aud.sample_rate = target_sr;
        }
    }

    // 4. Volume (-vol)
    if opt.vol_pct != 100 {
        let g = opt.vol_pct as i32;
        for s in &mut aud.pcm {
            *s = ((*s as i32 * g) / 100).clamp(-32768, 32767) as i16;
        }
    }

    aud
}

fn encode_wav(sr: u32, ch: u16, pcm: &[i16]) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let byte_rate = sr * (ch as u32) * 2;
    let block_align = ch * 2;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36u32.wrapping_add(data_len)).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn encode_aiff(sr: u32, ch: u16, pcm: &[i16]) -> Vec<u8> {
    let frames = (pcm.len() / ch.max(1) as usize) as u32;
    let ssnd_data = (pcm.len() * 2) as u32;
    let form_size = 4 + 26 + 16 + ssnd_data;
    let mut out = Vec::with_capacity(8 + form_size as usize);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&form_size.to_be_bytes());
    out.extend_from_slice(b"AIFF");
    out.extend_from_slice(b"COMM");
    out.extend_from_slice(&18u32.to_be_bytes());
    out.extend_from_slice(&ch.to_be_bytes());
    out.extend_from_slice(&frames.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    // 80-bit IEEE 754 extended for integer sample rate
    let lz = sr.leading_zeros();
    let exp = (16383 + 31 - lz) as u16;
    let mant = sr << lz;
    out.extend_from_slice(&exp.to_be_bytes());
    out.extend_from_slice(&mant.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(b"SSND");
    out.extend_from_slice(&(8 + ssnd_data).to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&0u32.to_be_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_be_bytes());
    }
    out
}

fn encode_au(sr: u32, ch: u16, pcm: &[i16]) -> Vec<u8> {
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(24 + data_len as usize);
    out.extend_from_slice(b".snd");
    out.extend_from_slice(&24u32.to_be_bytes());
    out.extend_from_slice(&data_len.to_be_bytes());
    out.extend_from_slice(&3u32.to_be_bytes()); // 16-bit linear PCM BE
    out.extend_from_slice(&sr.to_be_bytes());
    out.extend_from_slice(&(ch as u32).to_be_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_be_bytes());
    }
    out
}

/// Pure-Rust `#![no_std]` QOA (Quite OK Audio) encoder (~5:1 lossy, 4-tap LMS predictor).
fn encode_qoa(sr: u32, ch: u16, pcm: &[i16]) -> Result<Vec<u8>, &'static str> {
    if sr == 0 || (ch != 1 && ch != 2) || pcm.is_empty() {
        return Err("Invalid PCM parameters for QOA encoding");
    }
    const QOA_QUANT_TAB: [i32; 17] = [7, 7, 7, 5, 5, 3, 3, 1, 0, 0, 2, 2, 4, 4, 6, 6, 6];
    const QOA_RECIP: [i32; 16] = [
        65536, 9363, 3121, 1457, 781, 475, 311, 216,
        156, 117, 90, 71, 57, 47, 39, 32,
    ];
    const QOA_DEQUANT: [[i32; 8]; 16] = [
        [1, -1, 3, -3, 5, -5, 7, -7],
        [5, -5, 18, -18, 32, -32, 49, -49],
        [16, -16, 53, -53, 95, -95, 147, -147],
        [34, -34, 113, -113, 203, -203, 315, -315],
        [63, -63, 210, -210, 378, -378, 588, -588],
        [104, -104, 345, -345, 621, -621, 966, -966],
        [158, -158, 528, -528, 950, -950, 1477, -1477],
        [228, -228, 760, -760, 1368, -1368, 2128, -2128],
        [316, -316, 1053, -1053, 1895, -1895, 2947, -2947],
        [422, -422, 1405, -1405, 2529, -2529, 3934, -3934],
        [548, -548, 1828, -1828, 3290, -3290, 5117, -5117],
        [696, -696, 2320, -2320, 4176, -4176, 6496, -6496],
        [868, -868, 2893, -2893, 5207, -5207, 8099, -8099],
        [1064, -1064, 3548, -3548, 6386, -6386, 9933, -9933],
        [1286, -1286, 4288, -4288, 7718, -7718, 12005, -12005],
        [1536, -1536, 5120, -5120, 9216, -9216, 14336, -14336],
    ];

    let channels = ch as usize;
    let total_samples = pcm.len() / channels;
    let num_frames = (total_samples + 5119) / 5120;
    let mut out = Vec::with_capacity(8 + num_frames * (8 + channels * 16 + 256 * channels * 8));
    out.extend_from_slice(b"qoaf");
    out.extend_from_slice(&(total_samples as u32).to_be_bytes());

    let mut hist = [[0i32; 4]; 2];
    let mut weights = [[0i32, 0, -8192, 16384]; 2];
    let mut prev_sf = [0usize; 2];

    let mut frame_start = 0usize;
    while frame_start < total_samples {
        let frame_len = (total_samples - frame_start).min(5120);
        let slices = (frame_len + 19) / 20;
        let frame_size = (8 + channels * 16 + slices * channels * 8) as u16;

        // 8-byte QOA frame header
        let hdr = ((channels as u64) << 56)
            | ((sr as u64 & 0xFF_FFFF) << 32)
            | ((frame_len as u64) << 16)
            | (frame_size as u64);
        out.extend_from_slice(&hdr.to_be_bytes());

        // LMS state per channel
        for c in 0..channels {
            for i in 0..4 {
                out.extend_from_slice(&(hist[c][i] as i16).to_be_bytes());
            }
            for i in 0..4 {
                out.extend_from_slice(&(weights[c][i] as i16).to_be_bytes());
            }
        }

        // Encode 20-sample slices
        for sl in 0..slices {
            let s0 = frame_start + sl * 20;
            let s_len = (frame_start + frame_len - s0).min(20);
            for c in 0..channels {
                let mut best_err = u64::MAX;
                let mut best_slice = 0u64;
                let mut best_hist = hist[c];
                let mut best_w = weights[c];
                let mut best_sf = 0usize;

                for sfi in 0..16usize {
                    let sf = (sfi + prev_sf[c]) & 15;
                    let mut h = hist[c];
                    let mut w = weights[c];
                    let mut slice = sf as u64;
                    let mut cur_err = 0u64;
                    let recip = QOA_RECIP[sf];

                    for si in 0..s_len {
                        let sample = pcm[(s0 + si) * channels + c] as i32;
                        let mut pred = 0i32;
                        for k in 0..4 {
                            pred += w[k] * h[k];
                        }
                        pred >>= 13;
                        let residual = sample - pred;
                        let scaled = ((residual as i64 * recip as i64 + (1 << 15)) >> 16) as i32;
                        let scaled = if scaled != 0 {
                            if scaled < 0 { scaled + 1 } else { scaled - 1 }
                        } else {
                            0
                        };
                        let clamped = scaled.clamp(-8, 8);
                        let quantized = QOA_QUANT_TAB[(clamped + 8) as usize];
                        let dequant = QOA_DEQUANT[sf][quantized as usize];
                        let recon = (pred + dequant).clamp(-32768, 32767);

                        let err = (sample - recon) as i64;
                        cur_err = cur_err.saturating_add((err * err) as u64);
                        if cur_err >= best_err {
                            break;
                        }

                        let delta = dequant >> 4;
                        for k in 0..4 {
                            w[k] += if h[k] < 0 { -delta } else { delta };
                        }
                        h[0] = h[1];
                        h[1] = h[2];
                        h[2] = h[3];
                        h[3] = recon;
                        slice = (slice << 3) | (quantized as u64);
                    }

                    if cur_err < best_err {
                        best_err = cur_err;
                        best_slice = slice << ((20 - s_len) * 3);
                        best_hist = h;
                        best_w = w;
                        best_sf = sf;
                    }
                }

                prev_sf[c] = best_sf;
                hist[c] = best_hist;
                weights[c] = best_w;
                out.extend_from_slice(&best_slice.to_be_bytes());
            }
        }
        frame_start += frame_len;
    }

    Ok(out)
}

// ============================= PURE-RUST FLAC LOSSLESS ENCODER =============================

fn flac_crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

fn flac_crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

struct FlacBitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u64,
    bits: u8,
}

impl<'a> FlacBitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, buf: 0, bits: 0 }
    }

    #[inline]
    fn write_bits(&mut self, val: u64, n: u8) {
        if n == 0 {
            return;
        }
        let mask = if n == 64 { u64::MAX } else { (1u64 << n) - 1 };
        self.buf = (self.buf << n) | (val & mask);
        self.bits += n;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push(((self.buf >> self.bits) & 0xFF) as u8);
        }
    }

    #[inline]
    fn write_signed(&mut self, val: i32, n: u8) {
        self.write_bits(val as i64 as u64, n);
    }

    #[inline]
    fn write_unary_zeros_then_one(&mut self, mut zeros: u32) {
        while zeros >= 32 {
            self.write_bits(0, 32);
            zeros -= 32;
        }
        if zeros > 0 {
            self.write_bits(0, zeros as u8);
        }
        self.write_bits(1, 1);
    }

    fn align_byte(&mut self) {
        if self.bits > 0 {
            let pad = 8 - self.bits;
            self.write_bits(0, pad);
        }
    }
}

fn write_flac_utf8_u32(out: &mut Vec<u8>, v: u32) {
    if v < 0x80 {
        out.push(v as u8);
    } else if v < 0x800 {
        out.push(0xC0 | ((v >> 6) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x10000 {
        out.push(0xE0 | ((v >> 12) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x20_0000 {
        out.push(0xF0 | ((v >> 18) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else if v < 0x400_0000 {
        out.push(0xF8 | ((v >> 24) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    } else {
        out.push(0xFC | ((v >> 30) as u8));
        out.push(0x80 | (((v >> 24) & 0x3F) as u8));
        out.push(0x80 | (((v >> 18) & 0x3F) as u8));
        out.push(0x80 | (((v >> 12) & 0x3F) as u8));
        out.push(0x80 | (((v >> 6) & 0x3F) as u8));
        out.push(0x80 | ((v & 0x3F) as u8));
    }
}

fn flac_fixed_residuals(samples: &[i32], order: usize, out_res: &mut Vec<i32>) {
    out_res.clear();
    for i in order..samples.len() {
        let r = match order {
            0 => samples[i],
            1 => samples[i] - samples[i - 1],
            2 => samples[i] - 2 * samples[i - 1] + samples[i - 2],
            3 => samples[i] - 3 * samples[i - 1] + 3 * samples[i - 2] - samples[i - 3],
            _ => samples[i] - 4 * samples[i - 1] + 6 * samples[i - 2] - 4 * samples[i - 3] + samples[i - 4],
        };
        out_res.push(r);
    }
}

fn encode_flac_subframe(bw: &mut FlacBitWriter<'_>, samples: &[i32], bps: u8) {
    let n = samples.len();
    // Check CONSTANT subframe
    if n > 0 && samples.iter().all(|&s| s == samples[0]) {
        bw.write_bits(0, 1); // pad
        bw.write_bits(0, 6); // CONSTANT
        bw.write_bits(0, 1); // no wasted bits
        bw.write_signed(samples[0], bps);
        return;
    }

    // Pick best FIXED predictor order (0..=4) by minimum sum of |residual|
    let max_ord = 4.min(n.saturating_sub(1));
    let mut best_ord = 0usize;
    let mut best_sum = u64::MAX;
    let mut tmp = Vec::with_capacity(n);
    let mut best_res = Vec::with_capacity(n);

    for ord in 0..=max_ord {
        flac_fixed_residuals(samples, ord, &mut tmp);
        let sum: u64 = tmp.iter().map(|&r| r.unsigned_abs() as u64).sum();
        if sum < best_sum {
            best_sum = sum;
            best_ord = ord;
            best_res.clear();
            best_res.extend_from_slice(&tmp);
        }
    }

    // Subframe header: 0 + (8 + best_ord) + 0
    bw.write_bits(0, 1);
    bw.write_bits((8 + best_ord) as u64, 6);
    bw.write_bits(0, 1);

    // Warmup samples
    for i in 0..best_ord {
        bw.write_signed(samples[i], bps);
    }

    // Partition order: 8 partitions for full 4096-sample blocks, else 1 partition
    let po: u8 = if n == 4096 { 3 } else { 0 };
    let num_parts = 1usize << po;
    let part_size = n / num_parts;

    // Precompute optimal Rice parameter per partition
    let mut ks = [0u8; 8];
    let mut use_rice2 = false;
    let mut res_pos = 0usize;
    for p in 0..num_parts {
        let count = if p == 0 { part_size - best_ord } else { part_size };
        let slice = &best_res[res_pos..res_pos + count];
        res_pos += count;

        let mut sum_u = 0u64;
        let mut max_u = 0u32;
        for &r in slice {
            let u = if r >= 0 {
                (r as u32) << 1
            } else {
                ((-r as u32) << 1) - 1
            };
            sum_u += u as u64;
            if u > max_u {
                max_u = u;
            }
        }
        let mean = (sum_u / count.max(1) as u64).max(1);
        let mut k = (63 - mean.leading_zeros()) as u8;
        // Ensure unary quotient never explodes
        while k < 30 && (max_u >> k) > 255 {
            k += 1;
        }
        if k > 14 {
            use_rice2 = true;
        }
        ks[p] = k.min(30);
    }

    // Residual coding method: 00 = RICE (4-bit param), 01 = RICE2 (5-bit param)
    let param_bits = if use_rice2 {
        bw.write_bits(1, 2);
        5u8
    } else {
        bw.write_bits(0, 2);
        4u8
    };
    bw.write_bits(po as u64, 4);

    res_pos = 0;
    for p in 0..num_parts {
        let count = if p == 0 { part_size - best_ord } else { part_size };
        let slice = &best_res[res_pos..res_pos + count];
        res_pos += count;
        let k = ks[p];
        bw.write_bits(k as u64, param_bits);
        let mask = if k == 0 { 0u32 } else { (1u32 << k) - 1 };
        for &r in slice {
            let u = if r >= 0 {
                (r as u32) << 1
            } else {
                ((-r as u32) << 1) - 1
            };
            bw.write_unary_zeros_then_one(u >> k);
            if k > 0 {
                bw.write_bits((u & mask) as u64, k);
            }
        }
    }
}

/// Pure-Rust `#![no_std]` FLAC lossless audio encoder (16-bit mono/stereo, Mid-Side, FIXED 0..4 + Rice).
fn encode_flac(sr: u32, ch: u16, pcm: &[i16]) -> Result<Vec<u8>, &'static str> {
    if sr == 0 || sr > 655350 || (ch != 1 && ch != 2) || pcm.is_empty() {
        return Err("Invalid PCM parameters for FLAC encoding");
    }
    let channels = ch as usize;
    let total_samples = pcm.len() / channels;
    const BLOCK_SIZE: usize = 4096;

    let mut out = Vec::with_capacity(64 + pcm.len());
    out.extend_from_slice(b"fLaC");

    // STREAMINFO metadata block (last = 1, type = 0, len = 34)
    out.extend_from_slice(&[0x80, 0x00, 0x00, 0x22]);
    let min_bs = (BLOCK_SIZE.min(total_samples.max(16))) as u16;
    out.extend_from_slice(&min_bs.to_be_bytes());
    out.extend_from_slice(&(BLOCK_SIZE as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0]); // min frame size (unknown)
    out.extend_from_slice(&[0, 0, 0]); // max frame size (unknown)
    // Packed 64-bit: sr(20) | (ch-1)(3) | (bps-1=15)(5) | total_samples(36)
    let packed: u64 = ((sr as u64 & 0xF_FFFF) << 44)
        | (((ch as u64 - 1) & 0x7) << 41)
        | (15u64 << 36)
        | (total_samples as u64 & 0xF_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    out.extend_from_slice(&[0u8; 16]); // MD5 = 0 (unset, valid per FLAC spec)

    let sr_code: u8 = match sr {
        8000 => 4,
        16000 => 5,
        22050 => 6,
        24000 => 7,
        32000 => 8,
        44100 => 9,
        48000 => 10,
        96000 => 11,
        _ if sr <= 65535 => 13,
        _ => return Err("Unsupported FLAC sample rate"),
    };

    let mut ch0 = Vec::with_capacity(BLOCK_SIZE);
    let mut ch1 = Vec::with_capacity(BLOCK_SIZE);
    let mut mid = Vec::with_capacity(BLOCK_SIZE);
    let mut side = Vec::with_capacity(BLOCK_SIZE);

    let mut frame_idx = 0u32;
    let mut pos = 0usize;
    while pos < total_samples {
        let bs = (total_samples - pos).min(BLOCK_SIZE);
        ch0.clear();
        ch1.clear();
        for i in 0..bs {
            let base = (pos + i) * channels;
            ch0.push(pcm[base] as i32);
            if channels == 2 {
                ch1.push(pcm[base + 1] as i32);
            }
        }

        // Choose Mid-Side vs Independent stereo for 2-channel frames
        let mut use_ms = false;
        if channels == 2 {
            mid.clear();
            side.clear();
            let mut ind_energy = 0u64;
            let mut ms_energy = 0u64;
            for i in 0..bs {
                let l = ch0[i];
                let r = ch1[i];
                let m = (l + r) >> 1;
                let s = l - r;
                mid.push(m);
                side.push(s);
                if i > 0 {
                    ind_energy += (l - ch0[i - 1]).unsigned_abs() as u64 + (r - ch1[i - 1]).unsigned_abs() as u64;
                    ms_energy += (m - mid[i - 1]).unsigned_abs() as u64 + (s - side[i - 1]).unsigned_abs() as u64;
                }
            }
            use_ms = ms_energy < ind_energy;
        }

        let frame_start = out.len();
        // Frame header
        out.push(0xFF);
        out.push(0xF8); // sync + fixed blocksize
        let bs_code: u8 = if bs == 4096 { 12 } else { 7 };
        out.push((bs_code << 4) | sr_code);
        let ch_assign: u8 = if channels == 1 {
            0x0
        } else if use_ms {
            0xA // Mid-Side stereo
        } else {
            0x1 // Independent L/R
        };
        out.push((ch_assign << 4) | (0x4 << 1)); // 16-bit PCM, reserved=0
        write_flac_utf8_u32(&mut out, frame_idx);
        if bs_code == 7 {
            out.extend_from_slice(&((bs - 1) as u16).to_be_bytes());
        }
        if sr_code == 13 {
            out.extend_from_slice(&(sr as u16).to_be_bytes());
        }
        let crc8 = flac_crc8(&out[frame_start..]);
        out.push(crc8);

        // Subframes
        {
            let mut bw = FlacBitWriter::new(&mut out);
            if channels == 1 {
                encode_flac_subframe(&mut bw, &ch0, 16);
            } else if use_ms {
                encode_flac_subframe(&mut bw, &mid, 16);
                encode_flac_subframe(&mut bw, &side, 17);
            } else {
                encode_flac_subframe(&mut bw, &ch0, 16);
                encode_flac_subframe(&mut bw, &ch1, 16);
            }
            bw.align_byte();
        }

        let crc16 = flac_crc16(&out[frame_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());

        pos += bs;
        frame_idx += 1;
    }

    Ok(out)
}

fn encode_audio_by_ext(ext: &str, aud: &DecodedAudio) -> Result<Vec<u8>, &'static str> {
    match ext {
        "flac" => encode_flac(aud.sample_rate, aud.channels, &aud.pcm),
        "qoa" => encode_qoa(aud.sample_rate, aud.channels, &aud.pcm),
        "wav" => Ok(encode_wav(aud.sample_rate, aud.channels, &aud.pcm)),
        "aaz" => arnsaaz::encode_pcm_to_aaz(aud.sample_rate, aud.channels, &aud.pcm),
        "aiff" | "aif" => Ok(encode_aiff(aud.sample_rate, aud.channels, &aud.pcm)),
        "au" => Ok(encode_au(aud.sample_rate, aud.channels, &aud.pcm)),
        _ => Err("Unsupported audio output format (use .flac, .qoa, .aaz, .wav, .aiff, or .au)"),
    }
}

// ============================= AVI VIDEO TOOLS =============================

struct AviDemux {
    width: u32,
    height: u32,
    us_per_frame: u32,
    vid_chunks: Vec<(usize, usize)>,
    aud_chunks: Vec<(usize, usize)>,
    aud_is_mp3: bool,
    aud_ch: u16,
    aud_sr: u32,
    aud_bits: u16,
    vid_fourcc: [u8; 4],
}

fn scan_avi(data: &[u8], start: usize, end: usize, d: &mut AviDemux, in_aud: &mut bool) {
    let mut pos = start;
    while pos + 8 <= end {
        let fourcc = &data[pos..pos + 4];
        let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        let ps = pos + 8;
        let pe = ps.saturating_add(sz).min(end);
        if fourcc == b"LIST" && ps + 4 <= pe {
            let lt = &data[ps..ps + 4];
            if lt == b"hdrl" || lt == b"strl" || lt == b"movi" || lt == b"rec " {
                let mut child = if lt == b"strl" { false } else { *in_aud };
                scan_avi(data, ps + 4, pe, d, &mut child);
            }
        } else if fourcc == b"avih" && sz >= 40 {
            let us = u32::from_le_bytes([data[ps], data[ps + 1], data[ps + 2], data[ps + 3]]);
            if us > 0 { d.us_per_frame = us; }
            d.width = u32::from_le_bytes([data[ps + 32], data[ps + 33], data[ps + 34], data[ps + 35]]);
            d.height = u32::from_le_bytes([data[ps + 36], data[ps + 37], data[ps + 38], data[ps + 39]]);
        } else if fourcc == b"strh" && sz >= 8 {
            *in_aud = &data[ps..ps + 4] == b"auds";
            if &data[ps..ps + 4] == b"vids" {
                d.vid_fourcc.copy_from_slice(&data[ps + 4..ps + 8]);
            }
        } else if fourcc == b"strf" && *in_aud && sz >= 16 {
            let tag = u16::from_le_bytes([data[ps], data[ps + 1]]);
            if tag == 1 || tag == 0xFFFE || tag == 0x0055 {
                d.aud_is_mp3 = tag == 0x0055;
                d.aud_ch = u16::from_le_bytes([data[ps + 2], data[ps + 3]]);
                d.aud_sr = u32::from_le_bytes([data[ps + 4], data[ps + 5], data[ps + 6], data[ps + 7]]);
                d.aud_bits = if d.aud_is_mp3 { 16 } else { u16::from_le_bytes([data[ps + 14], data[ps + 15]]) };
            }
        } else if (&fourcc[2..4] == b"dc" || &fourcc[2..4] == b"db") && pe > ps {
            d.vid_chunks.push((ps, pe - ps));
        } else if &fourcc[2..4] == b"wb" && pe > ps {
            d.aud_chunks.push((ps, pe - ps));
        }
        let step = 8usize.saturating_add(sz).saturating_add(sz & 1);
        if step == 0 { break; }
        pos = pos.saturating_add(step);
    }
}

fn demux_avi(data: &[u8]) -> AviDemux {
    let mut d = AviDemux {
        width: 0,
        height: 0,
        us_per_frame: 41_667,
        vid_chunks: Vec::new(),
        aud_chunks: Vec::new(),
        aud_is_mp3: false,
        aud_ch: 2,
        aud_sr: 48_000,
        aud_bits: 16,
        vid_fourcc: *b"MPG1",
    };
    let mut in_aud = false;
    scan_avi(data, 12, data.len(), &mut d, &mut in_aud);
    d
}

fn extract_avi_frame_rgb(data: &[u8], avi: &AviDemux, target_frame: usize) -> Result<(usize, usize, Vec<u8>), &'static str> {
    if avi.vid_chunks.is_empty() {
        return Err("AVI contains no video frames");
    }
    let idx = target_frame.min(avi.vid_chunks.len() - 1);
    let (o0, l0) = avi.vid_chunks[0];
    // MJPEG?
    if l0 >= 2 && data[o0] == 0xFF && data[o0 + 1] == 0xD8 {
        let (o, l) = avi.vid_chunks[idx];
        let (w, h, _, rgb) = viewer::decode_to_rgb(&data[o..o + l])?;
        return Ok((w, h, rgb));
    }
    // MPEG-1 via plmpeg
    let mut dec = plmpeg::Decoder::new();
    let mut decoded = 0usize;
    for &(o, l) in &avi.vid_chunks {
        let _ = dec.push(&data[o..o + l]);
        loop {
            match dec.decode() {
                Ok(plmpeg::DecodeStatus::FrameReady) => {
                    if decoded >= idx {
                        if let Some(fr) = dec.frame() {
                            let w = fr.width;
                            let h = fr.height;
                            let mut rgb = vec![0u8; w * h * 3];
                            for y in 0..h {
                                let y_row = y * fr.y.width;
                                let c_row = (y >> 1) * fr.cb.width;
                                for x in 0..w {
                                    let yv = fr.y.data[y_row + x] as i32 - 16;
                                    let cx = x >> 1;
                                    let cb = fr.cb.data[c_row + cx] as i32 - 128;
                                    let cr = fr.cr.data[c_row + cx] as i32 - 128;
                                    let c298 = 298 * yv + 128;
                                    let p = (y * w + x) * 3;
                                    rgb[p] = ((c298 + 409 * cr) >> 8).clamp(0, 255) as u8;
                                    rgb[p + 1] = ((c298 - 100 * cb - 208 * cr) >> 8).clamp(0, 255) as u8;
                                    rgb[p + 2] = ((c298 + 516 * cb) >> 8).clamp(0, 255) as u8;
                                }
                            }
                            return Ok((w, h, rgb));
                        }
                    }
                    decoded += 1;
                }
                _ => break,
            }
        }
    }
    Err("Failed to decode target video frame")
}

fn remux_avi(data: &[u8], avi: &AviDemux, opt: &Options) -> Result<Vec<u8>, &'static str> {
    if avi.vid_chunks.is_empty() {
        return Err("AVI has no video frames");
    }
    let fps = ((1_000_000u64 + avi.us_per_frame as u64 / 2) / avi.us_per_frame.max(1) as u64).clamp(1, 60) as usize;
    let total_v = avi.vid_chunks.len();
    let v0 = opt.ss_secs.map(|s| s as usize * fps).unwrap_or(0).min(total_v);
    let v1 = match opt.dur_secs {
        Some(d) => (v0 + d as usize * fps).min(total_v),
        None => total_v,
    };
    if v1 <= v0 {
        return Err("Trim range produces 0 video frames");
    }

    let keep_aud = !opt.an && !avi.aud_chunks.is_empty();
    let total_a = avi.aud_chunks.len();
    let a0 = if keep_aud { (v0 * total_a) / total_v } else { 0 };
    let a1 = if keep_aud { (v1 * total_a) / total_v } else { 0 };

    // Build movi payload
    let mut movi = Vec::new();
    movi.extend_from_slice(b"movi");
    let mut ai = a0;
    for vi in v0..v1 {
        let (o, l) = avi.vid_chunks[vi];
        movi.extend_from_slice(b"00dc");
        movi.extend_from_slice(&(l as u32).to_le_bytes());
        movi.extend_from_slice(&data[o..o + l]);
        if (l & 1) != 0 { movi.push(0); }
        if keep_aud {
            let target_a = a0 + ((vi - v0 + 1) * (a1 - a0)) / (v1 - v0);
            while ai < target_a && ai < a1 {
                let (ao, al) = avi.aud_chunks[ai];
                movi.extend_from_slice(b"01wb");
                movi.extend_from_slice(&(al as u32).to_le_bytes());
                movi.extend_from_slice(&data[ao..ao + al]);
                if (al & 1) != 0 { movi.push(0); }
                ai += 1;
            }
        }
    }

    // Build minimal valid hdrl (avih + video strl + optional audio strl)
    let mut hdrl = Vec::new();
    hdrl.extend_from_slice(b"hdrl");
    // avih (56 bytes)
    let mut avih = [0u8; 56];
    avih[0..4].copy_from_slice(&avi.us_per_frame.to_le_bytes());
    avih[16..20].copy_from_slice(&((v1 - v0) as u32).to_le_bytes());
    avih[24..28].copy_from_slice(&(if keep_aud { 2u32 } else { 1u32 }).to_le_bytes());
    avih[32..36].copy_from_slice(&avi.width.to_le_bytes());
    avih[36..40].copy_from_slice(&avi.height.to_le_bytes());
    hdrl.extend_from_slice(b"avih");
    hdrl.extend_from_slice(&56u32.to_le_bytes());
    hdrl.extend_from_slice(&avih);

    // Video strl
    let mut vstrl = Vec::new();
    vstrl.extend_from_slice(b"strl");
    let mut vstrh = [0u8; 56];
    vstrh[0..4].copy_from_slice(b"vids");
    vstrh[4..8].copy_from_slice(&avi.vid_fourcc);
    vstrh[20..24].copy_from_slice(&1u32.to_le_bytes());
    vstrh[24..28].copy_from_slice(&(fps as u32).to_le_bytes());
    vstrh[32..36].copy_from_slice(&((v1 - v0) as u32).to_le_bytes());
    vstrl.extend_from_slice(b"strh");
    vstrl.extend_from_slice(&56u32.to_le_bytes());
    vstrl.extend_from_slice(&vstrh);
    let mut bih = [0u8; 40];
    bih[0..4].copy_from_slice(&40u32.to_le_bytes());
    bih[4..8].copy_from_slice(&avi.width.to_le_bytes());
    bih[8..12].copy_from_slice(&avi.height.to_le_bytes());
    bih[12..14].copy_from_slice(&1u16.to_le_bytes());
    bih[14..16].copy_from_slice(&24u16.to_le_bytes());
    bih[16..20].copy_from_slice(&avi.vid_fourcc);
    vstrl.extend_from_slice(b"strf");
    vstrl.extend_from_slice(&40u32.to_le_bytes());
    vstrl.extend_from_slice(&bih);
    hdrl.extend_from_slice(b"LIST");
    hdrl.extend_from_slice(&(vstrl.len() as u32).to_le_bytes());
    hdrl.extend_from_slice(&vstrl);

    if keep_aud {
        let mut astrl = Vec::new();
        astrl.extend_from_slice(b"strl");
        let mut astrh = [0u8; 56];
        astrh[0..4].copy_from_slice(b"auds");
        astrh[20..24].copy_from_slice(&1u32.to_le_bytes());
        astrh[24..28].copy_from_slice(&avi.aud_sr.to_le_bytes());
        astrl.extend_from_slice(b"strh");
        astrl.extend_from_slice(&56u32.to_le_bytes());
        astrl.extend_from_slice(&astrh);
        let mut wf = [0u8; 18];
        let tag: u16 = if avi.aud_is_mp3 { 0x0055 } else { 1 };
        wf[0..2].copy_from_slice(&tag.to_le_bytes());
        wf[2..4].copy_from_slice(&avi.aud_ch.to_le_bytes());
        wf[4..8].copy_from_slice(&avi.aud_sr.to_le_bytes());
        let ba = avi.aud_ch * (avi.aud_bits / 8).max(1);
        wf[12..14].copy_from_slice(&ba.to_le_bytes());
        wf[14..16].copy_from_slice(&avi.aud_bits.to_le_bytes());
        astrl.extend_from_slice(b"strf");
        astrl.extend_from_slice(&18u32.to_le_bytes());
        astrl.extend_from_slice(&wf);
        hdrl.extend_from_slice(b"LIST");
        hdrl.extend_from_slice(&(astrl.len() as u32).to_le_bytes());
        hdrl.extend_from_slice(&astrl);
    }

    let riff_size = (4 + 8 + hdrl.len() + 8 + movi.len()) as u32;
    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"AVI ");
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&(hdrl.len() as u32).to_le_bytes());
    out.extend_from_slice(&hdrl);
    out.extend_from_slice(b"LIST");
    out.extend_from_slice(&(movi.len() as u32).to_le_bytes());
    out.extend_from_slice(&movi);
    Ok(out)
}

// ============================= ENTRYPOINT =============================

pub fn run(args: &[String], in_fat: bool, cwd: &str) {
    if args.is_empty() {
        print_usage();
        return;
    }
    if matches!(args[0].as_str(), "codecs" | "-codecs" | "--codecs") {
        print_codecs();
        return;
    }
    let opt = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("arnsmpeg error: {}", e);
            vga_buffer::clear_color();
            print_usage();
            return;
        }
    };

    let resolve_in = |p: &str| -> String {
        if in_fat {
            if p.starts_with('/') { p.to_string() } else if cwd.is_empty() || cwd == "/" { format!("/{}", p) } else { format!("{}/{}", cwd.trim_end_matches('/'), p) }
        } else {
            ramfs::normalize_path(cwd, p)
        }
    };

    let in_path = resolve_in(&opt.input);
    let out_path = resolve_in(&opt.output);
    let in_ext = ext_lower(&opt.input);
    let out_ext = ext_lower(&opt.output);
    let in_low = opt.input.to_ascii_lowercase();
    let out_low = opt.output.to_ascii_lowercase();
    let in_is_tgz = in_low.ends_with(".tar.gz") || in_ext == "tgz";
    let out_is_tgz = out_low.ends_with(".tar.gz") || out_ext == "tgz";
    let in_is_tzst = in_low.ends_with(".tar.zst") || in_ext == "tzst";
    let out_is_tzst = out_low.ends_with(".tar.zst") || out_ext == "tzst";
    let in_is_txz = in_low.ends_with(".tar.xz") || in_ext == "txz";
    let out_is_txz = out_low.ends_with(".tar.xz") || out_ext == "txz";
    let in_is_tbz = in_low.ends_with(".tar.bz2") || in_ext == "tbz2" || in_ext == "tbz";
    let out_is_tbz = out_low.ends_with(".tar.bz2") || out_ext == "tbz2" || out_ext == "tbz";

    let t0 = interrupts::ticks();

    // Multi-file archive PACKING (.zip, .tar, .tar.gz, .tar.zst, .tar.xz, .tar.bz2)
    if out_ext == "zip" || out_ext == "tar" || out_is_tgz || out_is_tzst || out_is_txz || out_is_tbz {
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        let mut total_in = 0usize;
        if !in_fat && ramfs::is_dir(&in_path) {
            let prefix = if in_path.is_empty() { String::new() } else { format!("{}/", in_path) };
            for (k, _) in ramfs::list() {
                if prefix.is_empty() || k.starts_with(&prefix) {
                    if let Some(bytes) = ramfs::read(&k) {
                        total_in += bytes.len();
                        let rel = k.strip_prefix(&prefix).unwrap_or(&k).to_string();
                        entries.push((rel, bytes));
                    }
                }
            }
        } else {
            let bytes = if in_fat {
                match fat32::read_file(&in_path) {
                    Ok(d) => d,
                    Err(e) => { println!("arnsmpeg: cannot read FAT32 '{}': {}", in_path, e); return; }
                }
            } else {
                match ramfs::read(&in_path) {
                    Some(d) => d,
                    None => { println!("arnsmpeg: file not found: '{}'", in_path); return; }
                }
            };
            total_in = bytes.len();
            let base = opt.input.rsplit('/').next().unwrap_or(&opt.input).to_string();
            entries.push((base, bytes));
        }
        if entries.is_empty() {
            println!("arnsmpeg error: no files to archive in '{}'", opt.input);
            return;
        }
        let n_files = entries.len();
        let (out_bytes, desc) = if out_ext == "zip" {
            (archive::zip_pack(&entries), format!("ZIP pack ({} file(s))", n_files))
        } else if out_is_tgz {
            let tar = archive::tar_pack(&entries);
            (archive::gzip_compress(&tar), format!("TAR.GZ pack ({} file(s))", n_files))
        } else if out_is_tzst {
            let tar = archive::tar_pack(&entries);
            match archive::compcol_compress("zstd", &tar) {
                Ok(b) => (b, format!("TAR.ZST pack ({} file(s))", n_files)),
                Err(e) => { println!("arnsmpeg error: {}", e); return; }
            }
        } else if out_is_txz {
            let tar = archive::tar_pack(&entries);
            match archive::compcol_compress("xz", &tar) {
                Ok(b) => (b, format!("TAR.XZ pack ({} file(s))", n_files)),
                Err(e) => { println!("arnsmpeg error: {}", e); return; }
            }
        } else if out_is_tbz {
            let tar = archive::tar_pack(&entries);
            match archive::compcol_compress("bzip2", &tar) {
                Ok(b) => (b, format!("TAR.BZ2 pack ({} file(s))", n_files)),
                Err(e) => { println!("arnsmpeg error: {}", e); return; }
            }
        } else {
            (archive::tar_pack(&entries), format!("TAR pack ({} file(s))", n_files))
        };
        let out_len = out_bytes.len();
        if in_fat {
            if let Err(e) = fat32::write_file(&out_path, &out_bytes) {
                println!("arnsmpeg write error: {}", e);
                return;
            }
        } else {
            ramfs::write_nosync(&out_path, out_bytes);
        }
        let ms = (interrupts::ticks().wrapping_sub(t0) * 1000) / interrupts::TIMER_HZ;
        let pct = if total_in > 0 { (out_len * 100) / total_in } else { 100 };
        vga_buffer::set_color(Color::LightGreen, Color::Black);
        println!(
            "[ArnsMPEG] {} | {} -> {} ({} -> {}, {}%) in {} ms",
            desc,
            opt.input,
            opt.output,
            crate::shell::fmt_size(total_in as u64),
            crate::shell::fmt_size(out_len as u64),
            pct,
            ms
        );
        vga_buffer::clear_color();
        return;
    }

    let data = if in_fat {
        match fat32::read_file(&in_path) {
            Ok(d) => d,
            Err(e) => {
                println!("arnsmpeg: cannot read FAT32 '{}': {}", in_path, e);
                return;
            }
        }
    } else {
        match ramfs::read(&in_path) {
            Some(d) => d,
            None => {
                println!("arnsmpeg: file not found: '{}'", in_path);
                return;
            }
        }
    };
    let in_len = data.len();

    // Multi-file archive EXTRACTION (.zip, .rar, .tar, .tar.gz, .tar.zst, .tar.xz, .tar.bz2) -> directory <output>
    if in_ext == "zip" || in_ext == "rar" || in_ext == "tar" || in_is_tgz || in_is_tzst || in_is_txz || in_is_tbz {
        let extracted = if in_ext == "zip" {
            archive::zip_unpack(&data)
        } else if in_ext == "rar" {
            archive::rar_unpack(&data)
        } else if in_is_tgz {
            archive::gzip_decompress(&data).and_then(|tar| archive::tar_unpack(&tar))
        } else if in_is_tzst {
            archive::compcol_decompress("zstd", &data).and_then(|tar| archive::tar_unpack(&tar))
        } else if in_is_txz {
            archive::compcol_decompress("xz", &data).and_then(|tar| archive::tar_unpack(&tar))
        } else if in_is_tbz {
            archive::compcol_decompress("bzip2", &data).and_then(|tar| archive::tar_unpack(&tar))
        } else {
            archive::tar_unpack(&data)
        };
        match extracted {
            Ok(entries) => {
                let mut total_out = 0usize;
                let n = entries.len();
                let dest_dir = if opt.output == "." {
                    if in_fat { cwd.to_string() } else { cwd.to_string() }
                } else {
                    out_path.clone()
                };
                for (rel, bytes) in entries {
                    total_out += bytes.len();
                    let full = if dest_dir.is_empty() || dest_dir == "/" {
                        if in_fat { format!("/{}", rel) } else { rel }
                    } else {
                        format!("{}/{}", dest_dir.trim_end_matches('/'), rel)
                    };
                    if in_fat {
                        let _ = fat32::write_file(&full, &bytes);
                    } else {
                        ramfs::write_nosync(&full, bytes);
                    }
                }
                let ms = (interrupts::ticks().wrapping_sub(t0) * 1000) / interrupts::TIMER_HZ;
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!(
                    "[ArnsMPEG] Extracted {} file(s) from {} -> {}/ ({} -> {}) in {} ms",
                    n,
                    opt.input,
                    opt.output,
                    crate::shell::fmt_size(in_len as u64),
                    crate::shell::fmt_size(total_out as u64),
                    ms
                );
                vga_buffer::clear_color();
            }
            Err(e) => {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("arnsmpeg error: {}", e);
                vga_buffer::clear_color();
            }
        }
        return;
    }

    let compcol_algo = |ext: &str| -> Option<&'static str> {
        match ext {
            "bz2" | "bzip2" => Some("bzip2"),
            "zst" | "zstd" => Some("zstd"),
            "xz" => Some("xz"),
            "lzma" => Some("lzma"),
            "br" => Some("brotli"),
            "lz4" => Some("lz4"),
            "sz" | "snappy" => Some("snappy"),
            _ => None,
        }
    };

    let result: Result<(Vec<u8>, String), &'static str> = (|| {
        if let Some(algo) = compcol_algo(&out_ext) {
            let comp = archive::compcol_compress(algo, &data)?;
            Ok((comp, format!("{} compress (compcol)", algo.to_ascii_uppercase())))
        } else if let Some(algo) = compcol_algo(&in_ext) {
            let dec = archive::compcol_decompress(algo, &data)?;
            Ok((dec, format!("{} decompress (compcol)", algo.to_ascii_uppercase())))
        } else if out_ext == "gz" {
            Ok((archive::gzip_compress(&data), String::from("GZIP Deflate compress")))
        } else if in_ext == "gz" {
            let dec = archive::gzip_decompress(&data)?;
            Ok((dec, String::from("GZIP Deflate decompress")))
        } else if out_ext == "az" {
            let comp = arnszip::compress(&data);
            Ok((comp, String::from("ArnsZip LZ77+CRC32 compress")))
        } else if in_ext == "az" {
            let dec = arnszip::decompress(&data)?;
            Ok((dec, String::from("ArnsZip LZ77+CRC32 decompress")))
        } else if is_avi(&data) {
            let avi = demux_avi(&data);
            if opt.vn || is_audio_ext(&out_ext) {
                if avi.aud_chunks.is_empty() {
                    Err("AVI has no audio track")
                } else {
                    let mut raw_aud = Vec::new();
                    for &(o, l) in &avi.aud_chunks {
                        raw_aud.extend_from_slice(&data[o..o + l]);
                    }
                    if out_ext == "mp3" && avi.aud_is_mp3 && opt.ss_secs.is_none() && opt.dur_secs.is_none() && opt.vol_pct == 100 {
                        Ok((raw_aud, format!("AVI -> MP3 stream copy ({} chunks)", avi.aud_chunks.len())))
                    } else {
                        let dec = if avi.aud_is_mp3 {
                            decode_audio_any(&raw_aud)?
                        } else {
                            let wav = encode_wav(
                                avi.aud_sr,
                                avi.aud_ch,
                                &raw_aud
                                    .chunks_exact(2)
                                    .map(|c| i16::from_le_bytes([c[0], c[1]]))
                                    .collect::<Vec<i16>>(),
                            );
                            decode_audio_any(&wav)?
                        };
                        let dsp = apply_audio_dsp(dec, &opt);
                        let enc = encode_audio_by_ext(&out_ext, &dsp)?;
                        Ok((enc, format!("AVI audio -> {} ({} Hz, {}ch)", out_ext.to_ascii_uppercase(), dsp.sample_rate, dsp.channels)))
                    }
                }
            } else if is_image_ext(&out_ext) {
                let fps = ((1_000_000u64 + avi.us_per_frame as u64 / 2) / avi.us_per_frame.max(1) as u64).clamp(1, 60) as usize;
                let frame_idx = opt.ss_secs.unwrap_or(0) as usize * fps;
                let (w, h, rgb) = extract_avi_frame_rgb(&data, &avi, frame_idx)?;
                let (fw, fh, frgb) = apply_image_filters(w, h, rgb, &opt);
                let enc = encode_image_by_ext(&out_ext, fw, fh, &frgb, opt.quality)?;
                Ok((enc, format!("AVI frame #{} -> {} ({}x{})", frame_idx, out_ext.to_ascii_uppercase(), fw, fh)))
            } else if out_ext == "h264" || out_ext == "264" {
                let fps = ((1_000_000u64 + avi.us_per_frame as u64 / 2) / avi.us_per_frame.max(1) as u64).clamp(1, 60) as usize;
                let start_f = opt.ss_secs.unwrap_or(0) as usize * fps;
                let max_f = opt.dur_secs.map(|d| d as usize * fps).unwrap_or(120).min(avi.vid_chunks.len().saturating_sub(start_f));
                if max_f == 0 {
                    return Err("No frames to encode to H.264");
                }
                let (w0, h0, rgb0) = extract_avi_frame_rgb(&data, &avi, start_f)?;
                let (fw, fh, frgb0) = apply_image_filters(w0, h0, rgb0, &opt);
                let yuv0 = rgb_to_h264_yuv(fw, fh, &frgb0);
                let mut enc = rusty_h264::Encoder::new(rusty_h264::EncoderConfig::new(yuv0.width, yuv0.height))
                    .map_err(|_| "rusty_h264 encoder init failed")?;
                let mut stream = Vec::new();
                stream.extend_from_slice(&enc.encode(&yuv0));
                for fi in 1..max_f {
                    if let Ok((w, h, rgb)) = extract_avi_frame_rgb(&data, &avi, start_f + fi) {
                        let (rw, rh, frgb) = apply_image_filters(w, h, rgb, &opt);
                        let yuv = rgb_to_h264_yuv(rw, rh, &frgb);
                        if yuv.width == yuv0.width && yuv.height == yuv0.height {
                            stream.extend_from_slice(&enc.encode(&yuv));
                        }
                    }
                }
                stream.extend_from_slice(&enc.flush());
                Ok((stream, format!("AVI -> H.264 ({}x{}, {} frames)", yuv0.width, yuv0.height, max_f)))
            } else if out_ext == "avi" {
                let out_avi = remux_avi(&data, &avi, &opt)?;
                Ok((out_avi, format!("AVI remux ({}x{}{})", avi.width, avi.height, if opt.an { ", muted" } else { "" })))
            } else {
                Err("For AVI input, output must be .h264, .avi, image (.png/.webp/.jpg/.gif/.qoi/.bmp), or audio (.flac/.mp3/.qoa/.wav/.aaz)")
            }
        } else if is_mp4_or_h264(&data, &in_ext) && is_image_ext(&out_ext) {
            let frame_idx = opt.ss_secs.unwrap_or(0) as usize * 24;
            let (w, h, rgb) = crate::video::decode_video_frame_rgb(&data, frame_idx)?;
            let (fw, fh, frgb) = apply_image_filters(w, h, rgb, &opt);
            let enc = encode_image_by_ext(&out_ext, fw, fh, &frgb, opt.quality)?;
            Ok((enc, format!("MP4/H.264/HEVC frame #{} -> {} ({}x{})", frame_idx, out_ext.to_ascii_uppercase(), fw, fh)))
        } else if out_ext == "h264" || out_ext == "264" {
            let (w, h, src_fmt, rgb) = viewer::decode_to_rgb(&data)?;
            let (fw, fh, frgb) = apply_image_filters(w, h, rgb, &opt);
            let yuv = rgb_to_h264_yuv(fw, fh, &frgb);
            let mut enc = rusty_h264::Encoder::new(rusty_h264::EncoderConfig::new(yuv.width, yuv.height))
                .map_err(|_| "rusty_h264 encoder init failed")?;
            let mut stream = enc.encode(&yuv);
            stream.extend_from_slice(&enc.flush());
            Ok((stream, format!("{} -> H.264 ({}x{})", src_fmt, yuv.width, yuv.height)))
        } else if is_image_ext(&out_ext) {
            let (w, h, src_fmt, rgb) = viewer::decode_to_rgb(&data)?;
            let (fw, fh, frgb) = apply_image_filters(w, h, rgb, &opt);
            let enc = encode_image_by_ext(&out_ext, fw, fh, &frgb, opt.quality)?;
            Ok((enc, format!("{} -> {} ({}x{})", src_fmt, out_ext.to_ascii_uppercase(), fw, fh)))
        } else if is_audio_ext(&out_ext) {
            let dec = decode_audio_any(&data)?;
            let src_fmt = dec.format;
            let dsp = apply_audio_dsp(dec, &opt);
            let enc = encode_audio_by_ext(&out_ext, &dsp)?;
            Ok((enc, format!("{} -> {} ({} Hz, {}ch)", src_fmt, out_ext.to_ascii_uppercase(), dsp.sample_rate, dsp.channels)))
        } else {
            Err("Unsupported output extension (run 'arnsmpeg' for supported formats)")
        }
    })();

    match result {
        Ok((out_bytes, desc)) => {
            let out_len = out_bytes.len();
            if in_fat {
                if let Err(e) = fat32::write_file(&out_path, &out_bytes) {
                    println!("arnsmpeg write error: {}", e);
                    return;
                }
            } else {
                ramfs::write_nosync(&out_path, out_bytes);
            }
            let ms = (interrupts::ticks().wrapping_sub(t0) * 1000) / interrupts::TIMER_HZ;
            let pct = if in_len > 0 { (out_len * 100) / in_len } else { 100 };
            vga_buffer::set_color(Color::LightGreen, Color::Black);
            println!(
                "[ArnsMPEG] {} | {} -> {} ({} -> {}, {}%) in {} ms",
                desc,
                opt.input,
                opt.output,
                crate::shell::fmt_size(in_len as u64),
                crate::shell::fmt_size(out_len as u64),
                pct,
                ms
            );
            vga_buffer::clear_color();
        }
        Err(e) => {
            vga_buffer::set_color(Color::LightRed, Color::Black);
            println!("arnsmpeg error: {}", e);
            vga_buffer::clear_color();
        }
    }
}
