use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vga_buffer::{self, Color};
use crate::{println, ramfs};

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, b: &[u8], off: usize) -> Option<u16> {
        if off + 2 > b.len() {
            return None;
        }
        Some(match self {
            Endian::Little => u16::from_le_bytes([b[off], b[off + 1]]),
            Endian::Big => u16::from_be_bytes([b[off], b[off + 1]]),
        })
    }

    fn i16(self, b: &[u8], off: usize) -> Option<i16> {
        self.u16(b, off).map(|v| v as i16)
    }

    fn u32(self, b: &[u8], off: usize) -> Option<u32> {
        if off + 4 > b.len() {
            return None;
        }
        Some(match self {
            Endian::Little => u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]),
            Endian::Big => u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]),
        })
    }

    fn i32(self, b: &[u8], off: usize) -> Option<i32> {
        self.u32(b, off).map(|v| v as i32)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a.max(1)
}

fn fmt_fixed_2(num: i64, den: i64) -> String {
    if den == 0 {
        return "0".to_string();
    }
    let neg = (num < 0) ^ (den < 0);
    let n = num.unsigned_abs();
    let d = den.unsigned_abs();
    let scaled = (n * 100 + d / 2) / d;
    let int_p = scaled / 100;
    let frac = scaled % 100;
    let sign = if neg && (int_p > 0 || frac > 0) { "-" } else { "" };
    if frac == 0 {
        format!("{}{}", sign, int_p)
    } else if frac % 10 == 0 {
        format!("{}{}.{}", sign, int_p, frac / 10)
    } else {
        format!("{}{}.{:02}", sign, int_p, frac)
    }
}

fn tag_name(ifd_kind: &str, tag: u16) -> Option<&'static str> {
    if ifd_kind == "GPS" {
        return match tag {
            0x0000 => Some("GPSVersionID"),
            0x0001 => Some("GPSLatitudeRef"),
            0x0002 => Some("GPSLatitude"),
            0x0003 => Some("GPSLongitudeRef"),
            0x0004 => Some("GPSLongitude"),
            0x0005 => Some("GPSAltitudeRef"),
            0x0006 => Some("GPSAltitude"),
            0x0007 => Some("GPSTimeStamp"),
            0x0008 => Some("GPSSatellites"),
            0x0009 => Some("GPSStatus"),
            0x000A => Some("GPSMeasureMode"),
            0x000B => Some("GPSDOP"),
            0x000C => Some("GPSSpeedRef"),
            0x000D => Some("GPSSpeed"),
            0x0010 => Some("GPSImgDirectionRef"),
            0x0011 => Some("GPSImgDirection"),
            0x0012 => Some("GPSMapDatum"),
            0x001D => Some("GPSDateStamp"),
            _ => None,
        };
    }

    match tag {
        0x0100 => Some("ImageWidth"),
        0x0101 => Some("ImageLength"),
        0x0102 => Some("BitsPerSample"),
        0x0103 => Some("Compression"),
        0x0106 => Some("PhotometricInterpretation"),
        0x010E => Some("ImageDescription"),
        0x010F => Some("Make"),
        0x0110 => Some("Model"),
        0x0112 => Some("Orientation"),
        0x0115 => Some("SamplesPerPixel"),
        0x011A => Some("XResolution"),
        0x011B => Some("YResolution"),
        0x011C => Some("PlanarConfiguration"),
        0x0128 => Some("ResolutionUnit"),
        0x0131 => Some("Software"),
        0x0132 => Some("DateTime"),
        0x013B => Some("Artist"),
        0x013E => Some("WhitePoint"),
        0x013F => Some("PrimaryChromaticities"),
        0x0201 => Some("JPEGInterchangeFormat"),
        0x0202 => Some("JPEGInterchangeFormatLength"),
        0x0213 => Some("YCbCrPositioning"),
        0x8298 => Some("Copyright"),
        0x829A => Some("ExposureTime"),
        0x829D => Some("FNumber"),
        0x8769 => Some("ExifIFDPointer"),
        0x8822 => Some("ExposureProgram"),
        0x8825 => Some("GPSInfoIFDPointer"),
        0x8827 => Some("ISOSpeedRatings"),
        0x8830 => Some("SensitivityType"),
        0x8832 => Some("RecommendedExposureIndex"),
        0x9000 => Some("ExifVersion"),
        0x9003 => Some("DateTimeOriginal"),
        0x9004 => Some("DateTimeDigitized"),
        0x9010 => Some("OffsetTime"),
        0x9011 => Some("OffsetTimeOriginal"),
        0x9012 => Some("OffsetTimeDigitized"),
        0x9101 => Some("ComponentsConfiguration"),
        0x9102 => Some("CompressedBitsPerPixel"),
        0x9201 => Some("ShutterSpeedValue"),
        0x9202 => Some("ApertureValue"),
        0x9203 => Some("BrightnessValue"),
        0x9204 => Some("ExposureBiasValue"),
        0x9205 => Some("MaxApertureValue"),
        0x9206 => Some("SubjectDistance"),
        0x9207 => Some("MeteringMode"),
        0x9208 => Some("LightSource"),
        0x9209 => Some("Flash"),
        0x920A => Some("FocalLength"),
        0x927C => Some("MakerNote"),
        0x9286 => Some("UserComment"),
        0x9290 => Some("SubSecTime"),
        0x9291 => Some("SubSecTimeOriginal"),
        0x9292 => Some("SubSecTimeDigitized"),
        0xA000 => Some("FlashpixVersion"),
        0xA001 => Some("ColorSpace"),
        0xA002 => Some("PixelXDimension"),
        0xA003 => Some("PixelYDimension"),
        0xA005 => Some("InteroperabilityIFDPointer"),
        0xA20E => Some("FocalPlaneXResolution"),
        0xA20F => Some("FocalPlaneYResolution"),
        0xA210 => Some("FocalPlaneResolutionUnit"),
        0xA217 => Some("SensingMethod"),
        0xA300 => Some("FileSource"),
        0xA301 => Some("SceneType"),
        0xA401 => Some("CustomRendered"),
        0xA402 => Some("ExposureMode"),
        0xA403 => Some("WhiteBalance"),
        0xA404 => Some("DigitalZoomRatio"),
        0xA405 => Some("FocalLengthIn35mmFilm"),
        0xA406 => Some("SceneCaptureType"),
        0xA407 => Some("GainControl"),
        0xA408 => Some("Contrast"),
        0xA409 => Some("Saturation"),
        0xA40A => Some("Sharpness"),
        0xA40C => Some("SubjectDistanceRange"),
        0xA420 => Some("ImageUniqueID"),
        0xA430 => Some("CameraOwnerName"),
        0xA431 => Some("BodySerialNumber"),
        0xA432 => Some("LensSpecification"),
        0xA433 => Some("LensMake"),
        0xA434 => Some("LensModel"),
        0xA435 => Some("LensSerialNumber"),
        _ => None,
    }
}

fn explain_enum(tag: u16, val: u32) -> Option<&'static str> {
    match tag {
        0x0112 => Some(match val {
            1 => "Horizontal (normal)",
            2 => "Mirror horizontal",
            3 => "Rotate 180",
            4 => "Mirror vertical",
            5 => "Mirror horizontal & rotate 270 CW",
            6 => "Rotate 90 CW",
            7 => "Mirror horizontal & rotate 90 CW",
            8 => "Rotate 270 CW",
            _ => "Unknown",
        }),
        0x0128 | 0xA210 => Some(match val {
            2 => "inches",
            3 => "cm",
            _ => "none",
        }),
        0x8822 => Some(match val {
            0 => "Not Defined",
            1 => "Manual",
            2 => "Program AE (Normal)",
            3 => "Aperture-priority AE",
            4 => "Shutter speed priority AE",
            5 => "Creative (Slow speed)",
            6 => "Action (High speed)",
            7 => "Portrait",
            8 => "Landscape",
            _ => "Other",
        }),
        0x9207 => Some(match val {
            1 => "Average",
            2 => "Center-weighted average",
            3 => "Spot",
            4 => "Multi-spot",
            5 => "Multi-segment (Matrix/Pattern)",
            6 => "Partial",
            _ => "Unknown",
        }),
        0x9209 => Some(if (val & 1) != 0 {
            "Flash Fired"
        } else {
            "Flash Did Not Fire"
        }),
        0xA001 => Some(match val {
            1 => "sRGB",
            2 => "Adobe RGB",
            0xFFFF => "Uncalibrated",
            _ => "Other",
        }),
        0xA402 => Some(match val {
            0 => "Auto exposure",
            1 => "Manual exposure",
            2 => "Auto bracket",
            _ => "Other",
        }),
        0xA403 => Some(match val {
            0 => "Auto white balance",
            1 => "Manual white balance",
            _ => "Other",
        }),
        0xA406 => Some(match val {
            0 => "Standard",
            1 => "Landscape",
            2 => "Portrait",
            3 => "Night scene",
            _ => "Other",
        }),
        _ => None,
    }
}

fn format_tiff_value(
    tiff: &[u8],
    endian: Endian,
    ifd_kind: &str,
    tag: u16,
    dtype: u16,
    count: u32,
    val_off_field: usize,
) -> String {
    let unit_bytes: usize = match dtype {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 => 8,
        12 => 8,
        _ => return format!("<type={} count={}>", dtype, count),
    };
    let total_bytes = (count as usize).saturating_mul(unit_bytes);
    let data_pos = if total_bytes <= 4 {
        val_off_field
    } else {
        match endian.u32(tiff, val_off_field) {
            Some(off) => off as usize,
            None => return "<bad offset>".to_string(),
        }
    };
    if data_pos + total_bytes > tiff.len() {
        return "<out of bounds>".to_string();
    }
    let slice = &tiff[data_pos..data_pos + total_bytes];

    match dtype {
        // ASCII
        2 => {
            let s = core::str::from_utf8(slice).unwrap_or("");
            let clean = s.trim_matches('\0').trim();
            format!("\"{}\"", clean)
        }
        // BYTE / UNDEFINED
        1 | 7 => {
            if (tag == 0x9000 || tag == 0xA000) && slice.len() == 4 {
                if let Ok(s) = core::str::from_utf8(slice) {
                    return format!("\"{}\"", s);
                }
            }
            if tag == 0x9286 && slice.len() > 8 {
                let text = core::str::from_utf8(&slice[8..]).unwrap_or("").trim_matches('\0').trim();
                if !text.is_empty() {
                    return format!("\"{}\"", text);
                }
            }
            if slice.len() <= 16 {
                let mut out = String::new();
                for (i, &b) in slice.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(&format!("{:02x}", b));
                }
                out
            } else {
                format!("<{} bytes binary>", slice.len())
            }
        }
        // SHORT (u16)
        3 => {
            let mut vals = Vec::new();
            for i in 0..(count.min(8) as usize) {
                if let Some(v) = endian.u16(slice, i * 2) {
                    vals.push(v as u32);
                }
            }
            if vals.len() == 1 {
                let v = vals[0];
                if let Some(desc) = explain_enum(tag, v) {
                    format!("{} ({})", v, desc)
                } else {
                    format!("{}", v)
                }
            } else {
                let mut s = String::new();
                for (i, v) in vals.iter().enumerate() {
                    if i > 0 {
                        s.push_str(", ");
                    }
                    s.push_str(&format!("{}", v));
                }
                s
            }
        }
        // LONG (u32)
        4 => {
            if let Some(v) = endian.u32(slice, 0) {
                if let Some(desc) = explain_enum(tag, v) {
                    format!("{} ({})", v, desc)
                } else {
                    format!("{}", v)
                }
            } else {
                String::new()
            }
        }
        // RATIONAL (u32 / u32)
        5 => {
            if ifd_kind == "GPS" && (tag == 0x0002 || tag == 0x0004) && count == 3 {
                let d_n = endian.u32(slice, 0).unwrap_or(0) as i64;
                let d_d = endian.u32(slice, 4).unwrap_or(1) as i64;
                let m_n = endian.u32(slice, 8).unwrap_or(0) as i64;
                let m_d = endian.u32(slice, 12).unwrap_or(1) as i64;
                let s_n = endian.u32(slice, 16).unwrap_or(0) as i64;
                let s_d = endian.u32(slice, 20).unwrap_or(1) as i64;
                return format!(
                    "{} deg {}' {}\"",
                    fmt_fixed_2(d_n, d_d),
                    fmt_fixed_2(m_n, m_d),
                    fmt_fixed_2(s_n, s_d)
                );
            }
            let mut parts = Vec::new();
            for i in 0..(count.min(4) as usize) {
                let num = endian.u32(slice, i * 8).unwrap_or(0);
                let den = endian.u32(slice, i * 8 + 4).unwrap_or(1);
                if den == 0 {
                    parts.push("0".to_string());
                    continue;
                }
                let g = gcd(num, den);
                let rn = num / g;
                let rd = den / g;
                let dec = fmt_fixed_2(num as i64, den as i64);
                let formatted = match tag {
                    0x829A => {
                        if rn == 1 && rd > 1 {
                            format!("1/{} s ({} s)", rd, dec)
                        } else {
                            format!("{} s", dec)
                        }
                    }
                    0x829D => format!("f/{}", dec),
                    0x920A => format!("{} mm", dec),
                    _ => {
                        if rd == 1 {
                            format!("{}", rn)
                        } else {
                            format!("{} ({}/{})", dec, rn, rd)
                        }
                    }
                };
                parts.push(formatted);
            }
            parts.join(", ")
        }
        // SSHORT (i16)
        8 => endian
            .i16(slice, 0)
            .map(|v| format!("{}", v))
            .unwrap_or_default(),
        // SLONG (i32)
        9 => endian
            .i32(slice, 0)
            .map(|v| format!("{}", v))
            .unwrap_or_default(),
        // SRATIONAL (i32 / i32)
        10 => {
            let num = endian.i32(slice, 0).unwrap_or(0) as i64;
            let den = endian.i32(slice, 4).unwrap_or(1) as i64;
            let dec = fmt_fixed_2(num, den);
            if tag == 0x9204 {
                format!("{} EV ({}/{})", dec, num, den)
            } else {
                format!("{} ({}/{})", dec, num, den)
            }
        }
        _ => format!("<type={} len={}>", dtype, total_bytes),
    }
}

fn parse_ifd(
    tiff: &[u8],
    endian: Endian,
    ifd_off: usize,
    ifd_label: &str,
    sub_ifds: &mut Vec<(&'static str, usize)>,
) {
    let Some(num_entries) = endian.u16(tiff, ifd_off) else {
        return;
    };
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("  [{} ({} entries)]", ifd_label, num_entries);
    vga_buffer::clear_color();

    for i in 0..(num_entries as usize) {
        let entry_off = ifd_off + 2 + i * 12;
        if entry_off + 12 > tiff.len() {
            break;
        }
        let tag = endian.u16(tiff, entry_off).unwrap_or(0);
        let dtype = endian.u16(tiff, entry_off + 2).unwrap_or(0);
        let count = endian.u32(tiff, entry_off + 4).unwrap_or(0);
        let val_off_field = entry_off + 8;

        if tag == 0x8769 {
            if let Some(ptr) = endian.u32(tiff, val_off_field) {
                sub_ifds.push(("Exif SubIFD", ptr as usize));
            }
        } else if tag == 0x8825 {
            if let Some(ptr) = endian.u32(tiff, val_off_field) {
                sub_ifds.push(("GPS", ptr as usize));
            }
        } else if tag == 0xA005 {
            if let Some(ptr) = endian.u32(tiff, val_off_field) {
                sub_ifds.push(("Interop IFD", ptr as usize));
            }
        }

        let name = tag_name(ifd_label, tag);
        let val_str = format_tiff_value(tiff, endian, ifd_label, tag, dtype, count, val_off_field);
        match name {
            Some(n) => println!("    0x{:04X} {:<26} : {}", tag, n, val_str),
            None => println!("    0x{:04X} {:<26} : {}", tag, "Vendor/Custom Tag", val_str),
        }
    }
}

fn parse_tiff_exif(tiff: &[u8]) {
    if tiff.len() < 8 {
        return;
    }
    let endian = match &tiff[0..2] {
        b"II" => Endian::Little,
        b"MM" => Endian::Big,
        _ => {
            println!("  Invalid TIFF byte-order header.");
            return;
        }
    };
    let magic = endian.u16(tiff, 2).unwrap_or(0);
    let ifd0_off = endian.u32(tiff, 4).unwrap_or(0) as usize;
    println!(
        "  TIFF Header : {} ({}-Endian, Magic 0x{:04X}, IFD0 @ +{})",
        if matches!(endian, Endian::Little) { "II" } else { "MM" },
        if matches!(endian, Endian::Little) { "Little" } else { "Big" },
        magic,
        ifd0_off
    );

    let mut sub_ifds = Vec::new();
    if ifd0_off < tiff.len() {
        parse_ifd(tiff, endian, ifd0_off, "IFD0 (Main Image)", &mut sub_ifds);
        // Check for IFD1 (Thumbnail IFD) pointer right after IFD0 entries
        if let Some(n0) = endian.u16(tiff, ifd0_off) {
            let next_ifd_ptr_off = ifd0_off + 2 + (n0 as usize) * 12;
            if let Some(ifd1_off) = endian.u32(tiff, next_ifd_ptr_off) {
                if ifd1_off > 0 && (ifd1_off as usize) < tiff.len() {
                    sub_ifds.push(("IFD1 (Thumbnail)", ifd1_off as usize));
                }
            }
        }
    }

    let mut visited = Vec::new();
    while let Some((label, off)) = sub_ifds.pop() {
        if off == 0 || off >= tiff.len() || visited.contains(&off) {
            continue;
        }
        visited.push(off);
        parse_ifd(tiff, endian, off, label, &mut sub_ifds);
    }
}

fn inspect_jpeg(data: &[u8]) {
    let mut pos = 2usize;
    let mut dqt_tables = 0usize;
    let mut dht_tables = 0usize;
    let mut found_exif = false;

    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;

        // Standalone markers without length
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        // Start of Scan (SOS) -> compressed entropy bitstream follows until EOI
        if marker == 0xDA {
            break;
        }
        if pos + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            break;
        }
        let payload = &data[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            // SOF0 / SOF1 / SOF2
            0xC0 | 0xC1 | 0xC2 if payload.len() >= 6 => {
                let mode = match marker {
                    0xC0 => "Baseline DCT (SOF0)",
                    0xC1 => "Extended Sequential DCT (SOF1)",
                    _ => "Progressive DCT (SOF2)",
                };
                let bits = payload[0];
                let h = u16::from_be_bytes([payload[1], payload[2]]) as usize;
                let w = u16::from_be_bytes([payload[3], payload[4]]) as usize;
                let comps = payload[5];
                let mp_x100 = (w * h) / 10_000;
                let g = gcd(w as u32, h as u32) as usize;

                let subsampling = if comps == 3 && payload.len() >= 9 {
                    let y_samp = payload[7];
                    match y_samp {
                        0x22 => "YCbCr 4:2:0 (2x2)",
                        0x21 => "YCbCr 4:2:2 (2x1)",
                        0x11 => "YCbCr 4:4:4 (1x1 no subsampling)",
                        _ => "YCbCr Custom",
                    }
                } else if comps == 1 {
                    "Grayscale (1 component)"
                } else {
                    "Multi-component"
                };

                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("  [JPEG Frame Header]");
                vga_buffer::clear_color();
                println!("    Encoding                   : {}", mode);
                println!(
                    "    Dimensions                 : {} x {} ({}.{:02} MP, ratio {}:{})",
                    w,
                    h,
                    mp_x100 / 100,
                    mp_x100 % 100,
                    w / g,
                    h / g
                );
                println!(
                    "    Color / Subsampling        : {}-bit/channel, {} components ({})",
                    bits, comps, subsampling
                );
            }
            // APP0 (JFIF)
            0xE0 if payload.len() >= 14 && &payload[0..5] == b"JFIF\0" => {
                let v_maj = payload[5];
                let v_min = payload[6];
                let units = match payload[7] {
                    1 => "DPI (dots/inch)",
                    2 => "DPCM (dots/cm)",
                    _ => "Aspect ratio",
                };
                let x_den = u16::from_be_bytes([payload[8], payload[9]]);
                let y_den = u16::from_be_bytes([payload[10], payload[11]]);
                let tw = payload[12];
                let th = payload[13];
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("  [APP0 JFIF Header]");
                vga_buffer::clear_color();
                println!(
                    "    JFIF Version               : {}.{:02} | Density: {}x{} ({}) | Thumb: {}x{}",
                    v_maj, v_min, x_den, y_den, units, tw, th
                );
            }
            // APP1 (Exif or XMP)
            0xE1 => {
                if payload.len() >= 6 && &payload[0..6] == b"Exif\0\0" {
                    found_exif = true;
                    parse_tiff_exif(&payload[6..]);
                } else if payload.starts_with(b"http://ns.adobe.com/xap/1.0/\0") {
                    let xmp_len = payload.len().saturating_sub(29);
                    println!("  [APP1 Adobe XMP Packet]      : {} bytes XML metadata", xmp_len);
                }
            }
            // APP2 (ICC Profile)
            0xE2 if payload.starts_with(b"ICC_PROFILE\0") => {
                println!(
                    "  [APP2 ICC Color Profile]     : {} bytes (chunk {}/{})",
                    payload.len(),
                    payload.get(12).copied().unwrap_or(1),
                    payload.get(13).copied().unwrap_or(1)
                );
            }
            // DQT
            0xDB => dqt_tables += 1,
            // DHT
            0xC4 => dht_tables += 1,
            // COM (Comment)
            0xFE => {
                let c = core::str::from_utf8(payload).unwrap_or("").trim();
                println!("  [JPEG Comment (COM)]         : \"{}\"", c);
            }
            _ => {}
        }
    }

    println!(
        "  Tables     : {} Quantization (DQT) segments, {} Huffman (DHT) segments",
        dqt_tables, dht_tables
    );
    if !found_exif {
        println!("  Note       : No APP1 Exif IFD block present (stripped or JFIF-only).");
    }
}

fn inspect_png(data: &[u8]) {
    let mut pos = 8usize;
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("  [PNG Chunks]");
    vga_buffer::clear_color();

    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let ctype = &data[pos + 4..pos + 8];
        if pos + 12 + len > data.len() {
            break;
        }
        let payload = &data[pos + 8..pos + 8 + len];
        let name = core::str::from_utf8(ctype).unwrap_or("????");

        match ctype {
            b"IHDR" if payload.len() >= 13 => {
                let w = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let h = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                let bd = payload[8];
                let ct = match payload[9] {
                    0 => "Grayscale",
                    2 => "Truecolor RGB",
                    3 => "Indexed-color",
                    4 => "Grayscale + Alpha",
                    6 => "Truecolor RGBA",
                    _ => "Unknown",
                };
                let interlace = if payload[12] == 1 { "Adam7 Interlaced" } else { "Non-interlaced" };
                println!(
                    "    IHDR : {} x {} | {}-bit {} | {}",
                    w, h, bd, ct, interlace
                );
            }
            b"pHYs" if payload.len() >= 9 => {
                let px = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
                let py = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]);
                println!("    pHYs : {} x {} pixels/unit (unit={})", px, py, payload[8]);
            }
            b"tEXt" => {
                if let Some(sep) = payload.iter().position(|&b| b == 0) {
                    let k = core::str::from_utf8(&payload[..sep]).unwrap_or("");
                    let v = core::str::from_utf8(&payload[sep + 1..]).unwrap_or("");
                    println!("    tEXt : {} = \"{}\"", k, v);
                }
            }
            b"eXIf" => {
                println!("    eXIf : Embedded EXIF TIFF payload ({} B)", len);
                parse_tiff_exif(payload);
            }
            b"IEND" => {
                println!("    IEND : End of PNG stream");
                break;
            }
            _ => {
                println!("    {} : {} bytes", name, len);
            }
        }
        pos += 12 + len;
    }
}

/// Inspect extensive EXIF, TIFF IFD, JFIF, SOF, PNG, BMP, or IAZ metadata for `filename`.
fn is_mp4_header(data: &[u8]) -> bool {
    data.len() >= 12 && &data[4..8] == b"ftyp"
}

fn is_adts_aac(data: &[u8]) -> bool {
    if data.len() < 7 {
        return false;
    }
    // ADTS syncword 0xFFF, layer == 00 (distinguishes from MP3 where layer != 00)
    data[0] == 0xFF && (data[1] & 0xF6) == 0xF0 && ((data[2] >> 2) & 0xF) < 13
}

fn is_h264_annexb(data: &[u8]) -> bool {
    if data.len() < 5 {
        return false;
    }
    let nal = if data[0] == 0 && data[1] == 0 && data[2] == 0 && data[3] == 1 {
        data[4] & 0x1F
    } else if data[0] == 0 && data[1] == 0 && data[2] == 1 {
        data[3] & 0x1F
    } else {
        return false;
    };
    matches!(nal, 1 | 5 | 6 | 7 | 8 | 9)
}

fn inspect_mp4_moov(moov: &[u8], file_size: u64) {
    let mut pos = 0usize;
    let mut movie_duration_s: f64 = 0.0;
    let mut track_idx = 0usize;

    while pos + 8 <= moov.len() {
        let mut sz = u32::from_be_bytes([moov[pos], moov[pos + 1], moov[pos + 2], moov[pos + 3]]) as usize;
        let btype = &moov[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= moov.len() {
            sz = u64::from_be_bytes([
                moov[pos + 8], moov[pos + 9], moov[pos + 10], moov[pos + 11],
                moov[pos + 12], moov[pos + 13], moov[pos + 14], moov[pos + 15],
            ]) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = moov.len() - pos;
        }
        if sz < hdr || pos + sz > moov.len() {
            break;
        }
        let body = &moov[pos + hdr..pos + sz];
        if btype == b"mvhd" && body.len() >= 20 {
            let ver = body[0];
            let (ts, dur) = if ver == 1 && body.len() >= 32 {
                let ts = u32::from_be_bytes([body[20], body[21], body[22], body[23]]);
                let dur = u64::from_be_bytes([
                    body[24], body[25], body[26], body[27],
                    body[28], body[29], body[30], body[31],
                ]);
                (ts, dur)
            } else {
                let ts = u32::from_be_bytes([body[12], body[13], body[14], body[15]]);
                let dur = u32::from_be_bytes([body[16], body[17], body[18], body[19]]) as u64;
                (ts, dur)
            };
            if ts > 0 {
                movie_duration_s = dur as f64 / ts as f64;
                let secs = dur / ts as u64;
                let kbps = if secs > 0 { (file_size * 8) / (secs * 1000) } else { 0 };
                println!(
                    "  Duration   : {}:{:02} ({} s, timescale {}) | Avg Bitrate: {} kbps",
                    secs / 60,
                    secs % 60,
                    secs,
                    ts,
                    kbps
                );
            }
        } else if btype == b"trak" {
            track_idx += 1;
            inspect_mp4_trak(body, track_idx, movie_duration_s);
        }
        pos += sz;
    }
}

fn find_mp4_box<'a>(data: &'a [u8], target: &[u8; 4]) -> Option<&'a [u8]> {
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let mut sz = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let btype = &data[pos + 4..pos + 8];
        let mut hdr = 8usize;
        if sz == 1 && pos + 16 <= data.len() {
            sz = u64::from_be_bytes([
                data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11],
                data[pos + 12], data[pos + 13], data[pos + 14], data[pos + 15],
            ]) as usize;
            hdr = 16;
        } else if sz == 0 {
            sz = data.len() - pos;
        }
        if sz < hdr || pos + sz > data.len() {
            break;
        }
        if btype == target {
            return Some(&data[pos + hdr..pos + sz]);
        }
        pos += sz;
    }
    None
}

fn inspect_mp4_trak(trak: &[u8], idx: usize, movie_dur_s: f64) {
    let Some(mdia) = find_mp4_box(trak, b"mdia") else { return };
    let mut handler = [0u8; 4];
    if let Some(hdlr) = find_mp4_box(mdia, b"hdlr") {
        if hdlr.len() >= 12 {
            handler.copy_from_slice(&hdlr[8..12]);
        }
    }
    let Some(minf) = find_mp4_box(mdia, b"minf") else { return };
    let Some(stbl) = find_mp4_box(minf, b"stbl") else { return };
    let sample_count = find_mp4_box(stbl, b"stsz")
        .filter(|b| b.len() >= 12)
        .map(|b| u32::from_be_bytes([b[8], b[9], b[10], b[11]]))
        .unwrap_or(0);

    if let Some(stsd) = find_mp4_box(stbl, b"stsd") {
        if stsd.len() >= 16 {
            let entry = &stsd[8..];
            if entry.len() >= 8 {
                let codec = core::str::from_utf8(&entry[4..8]).unwrap_or("????");
                if &handler == b"vide" && entry.len() >= 36 {
                    let w = u16::from_be_bytes([entry[32], entry[33]]);
                    let h = u16::from_be_bytes([entry[34], entry[35]]);
                    let fps = if movie_dur_s > 0.05 && sample_count > 0 {
                        ((sample_count as f64 / movie_dur_s) * 100.0 + 0.5) as u64
                    } else {
                        0
                    };
                    let codec_desc = match codec {
                        "avc1" | "avc3" => "H.264 / AVC",
                        "hvc1" | "hev1" => "H.265 / HEVC",
                        "vp09" => "VP9",
                        "av01" => "AV1",
                        "mp4v" => "MPEG-4 Part 2",
                        _ => codec,
                    };
                    println!(
                        "  Track #{:<2}  : Video | {} ({}) | {}x{} | {}.{:02} fps ({} frames)",
                        idx,
                        codec_desc,
                        codec,
                        w,
                        h,
                        fps / 100,
                        fps % 100,
                        sample_count
                    );
                } else if &handler == b"soun" && entry.len() >= 36 {
                    let ch = u16::from_be_bytes([entry[24], entry[25]]);
                    let bps = u16::from_be_bytes([entry[26], entry[27]]);
                    let sr = u16::from_be_bytes([entry[32], entry[33]]);
                    let codec_desc = match codec {
                        "mp4a" => "AAC (MPEG-4 Audio)",
                        "Opus" => "Opus",
                        "fLaC" => "FLAC",
                        "alac" => "ALAC",
                        "ac-3" => "Dolby Digital (AC-3)",
                        "ec-3" => "Dolby Digital Plus (E-AC-3)",
                        _ => codec,
                    };
                    println!(
                        "  Track #{:<2}  : Audio | {} ({}) | {} Hz | {} ch | {}-bit ({} packets)",
                        idx, codec_desc, codec, sr, ch, bps, sample_count
                    );
                } else {
                    let hstr = core::str::from_utf8(&handler).unwrap_or("????");
                    println!("  Track #{:<2}  : {} ({}) | {} samples", idx, hstr, codec, sample_count);
                }
            }
        }
    }
}

fn inspect_mp4_streaming(filename: &str, file_size: u64, head: &[u8]) {
    if head.len() >= 16 {
        let major = core::str::from_utf8(&head[8..12]).unwrap_or("????");
        let minor = u32::from_be_bytes([head[12], head[13], head[14], head[15]]);
        let ftyp_sz = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let mut brands = String::new();
        let end = ftyp_sz.min(head.len());
        let mut p = 16usize;
        while p + 4 <= end {
            if let Ok(b) = core::str::from_utf8(&head[p..p + 4]) {
                if !brands.is_empty() {
                    brands.push_str(", ");
                }
                brands.push_str(b.trim());
            }
            p += 4;
        }
        println!("  ISO Brand  : '{}' (minor {}) | Compat: [{}]", major.trim(), minor, brands);
    }

    // Walk top-level boxes via ramfs::read_slice (0 MiB RAM even on 1.8 GiB 4K MP4!)
    let mut off = 0u64;
    let mut boxes = 0usize;
    while off + 8 <= file_size && boxes < 64 {
        boxes += 1;
        let Some(hdr_bytes) = ramfs::read_slice(filename, off as usize, 16) else { break };
        if hdr_bytes.len() < 8 {
            break;
        }
        let sz32 = u32::from_be_bytes([hdr_bytes[0], hdr_bytes[1], hdr_bytes[2], hdr_bytes[3]]) as u64;
        let btype = [hdr_bytes[4], hdr_bytes[5], hdr_bytes[6], hdr_bytes[7]];
        let (sz, hdr_len) = if sz32 == 1 && hdr_bytes.len() >= 16 {
            let sz64 = u64::from_be_bytes([
                hdr_bytes[8], hdr_bytes[9], hdr_bytes[10], hdr_bytes[11],
                hdr_bytes[12], hdr_bytes[13], hdr_bytes[14], hdr_bytes[15],
            ]);
            (sz64, 16u64)
        } else if sz32 == 0 {
            (file_size - off, 8u64)
        } else {
            (sz32, 8u64)
        };
        if sz < hdr_len || off + sz > file_size {
            break;
        }
        if &btype == b"moov" {
            let payload_len = (sz - hdr_len) as usize;
            if payload_len <= 32 * 1024 * 1024 {
                if let Some(moov) = ramfs::read_slice(filename, (off + hdr_len) as usize, payload_len) {
                    inspect_mp4_moov(&moov, file_size);
                }
            } else {
                println!("  MOOV Box   : {} (too large to parse)", crate::shell::fmt_size(sz));
            }
            break;
        }
        off += sz;
    }
}

fn inspect_h264_raw(data: &[u8]) {
    let mut nals = 0usize;
    let mut idrs = 0usize;
    let mut sps_info: Option<(u8, u8)> = None;
    let mut i = 0usize;
    while i + 4 < data.len() {
        let sc = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            4
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else {
            0
        };
        if sc > 0 && i + sc < data.len() {
            let nt = data[i + sc] & 0x1F;
            nals += 1;
            if nt == 5 {
                idrs += 1;
            } else if nt == 7 && sps_info.is_none() && i + sc + 3 < data.len() {
                sps_info = Some((data[i + sc + 1], data[i + sc + 3]));
            }
            i += sc + 1;
        } else {
            i += 1;
        }
    }
    if let Some((prof, lvl)) = sps_info {
        let pname = match prof {
            66 => "Baseline",
            77 => "Main",
            88 => "Extended",
            100 => "High",
            110 => "High 10",
            _ => "Profile",
        };
        println!(
            "  H.264 SPS  : {} ({}) | Level {}.{}",
            pname,
            prof,
            lvl / 10,
            lvl % 10
        );
    }
    println!("  NAL Units  : {} scanned ({} IDR keyframe(s))", nals, idrs);
}

fn inspect_aac_adts(data: &[u8]) {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let mpeg_ver = if (data[1] & 0x08) == 0 { "MPEG-4" } else { "MPEG-2" };
    let prof = match (data[2] >> 6) & 3 {
        0 => "AAC-Main",
        1 => "AAC-LC",
        2 => "AAC-SSR",
        _ => "AAC-LTP",
    };
    let sr_idx = ((data[2] >> 2) & 0xF) as usize;
    let sr = RATES.get(sr_idx).copied().unwrap_or(0);
    let ch = ((data[2] & 1) << 2) | ((data[3] >> 6) & 3);
    println!("  ADTS AAC   : {} {} | {} Hz | {} ch", mpeg_ver, prof, sr, ch);
}

pub fn run(filename: &str) {
    // Support remote HTTP/HTTPS URLs (including bare host:port/path like 10.0.2.2:8000/1) via 256 KiB Range probe
    let looks_http = filename.starts_with("http://")
        || filename.starts_with("https://")
        || (filename.contains(':') && filename.contains('/') && !filename.starts_with('/'));
    if looks_http {
        let url = if filename.starts_with("http://") || filename.starts_with("https://") {
            String::from(filename)
        } else {
            format!("http://{}", filename)
        };
        match crate::http::fetch_range_with_total(&url, 0, 256 * 1024) {
            Ok((head, total_opt)) if !head.is_empty() => {
                let total = total_opt.unwrap_or(head.len());
                run_inner(&url, total, true, &head);
                return;
            }
            Ok(_) => {
                println!("Empty HTTP response for '{}'", url);
                return;
            }
            Err(e) => {
                println!("HTTP probe failed for '{}': {}", url, e);
                return;
            }
        }
    }

    let Some(file_size) = ramfs::file_size(filename) else {
        println!("File not found: '{}'", filename);
        return;
    };

    // Avoid OOM on huge multi-GB files (e.g. 4K MP4/MKV): only load full buffer if <= 16 MiB
    const MAX_FULL_READ: usize = 16 * 1024 * 1024;
    let streaming = file_size > MAX_FULL_READ;
    let data = if streaming {
        match ramfs::read_slice(filename, 0, 256 * 1024) {
            Some(v) => v,
            None => {
                println!("Failed to read header of '{}'", filename);
                return;
            }
        }
    } else {
        match ramfs::read(filename) {
            Some(v) => v,
            None => {
                println!("File not found: '{}'", filename);
                return;
            }
        }
    };
    run_inner(filename, file_size, streaming, &data);
}

pub fn run_bytes(filename: &str, data: &[u8]) {
    run_inner(filename, data.len(), false, data);
}

fn run_inner(filename: &str, file_size: usize, streaming: bool, data: &[u8]) {

    let fmt = if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        "PNG (Portable Network Graphics)"
    } else if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        "JPEG / Exif / JFIF"
    } else if is_mp4_header(&data) {
        "MP4 / MOV / M4A (ISO-BMFF)"
    } else if data.len() >= 4 && data[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        "Matroska / WebM (EBML / MKV)"
    } else if data.len() >= 6 && data[0] == 0x0B && data[1] == 0x77 {
        if ((data[5] >> 3) & 0x1F) > 10 {
            "Dolby Digital Plus (E-AC-3)"
        } else {
            "Dolby Digital (AC-3)"
        }
    } else if data.len() >= 4 && &data[0..4] == b"IAZ1" {
        "IAZ (Image ArnsZip)"
    } else if data.len() >= 14 && &data[0..4] == b"AAZ1" {
        "AAZ (ArnsAudioZip 4-bit ADPCM)"
    } else if data.len() >= 4 && (&data[0..4] == b"AZ01" || &data[0..4] == b"AZ02") {
        "ArnsZip Archive (.az)"
    } else if data.len() >= 4 && &data[0..4] == b"PK\x03\x04" {
        "ZIP Archive (PKZIP)"
    } else if data.len() >= 8 && &data[0..8] == b"Rar!\x1A\x07\x01\x00" {
        "RAR5 Archive"
    } else if data.len() >= 7 && &data[0..7] == b"Rar!\x1A\x07\x00" {
        "RAR4 Archive"
    } else if data.len() >= 4 && &data[0..4] == [0x28, 0xB5, 0x2F, 0xFD] {
        "Zstandard Compressed (.zst)"
    } else if data.len() >= 3 && &data[0..3] == b"BZh" {
        "Bzip2 Compressed (.bz2)"
    } else if data.len() >= 6 && &data[0..6] == [0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00] {
        "XZ Compressed (.xz)"
    } else if data.len() >= 2 && data[0] == 0x1F && data[1] == 0x8B {
        "GZIP Compressed (.gz)"
    } else if data.len() >= 4 && &data[0..4] == [0x04, 0x22, 0x4D, 0x18] {
        "LZ4 Frame Compressed (.lz4)"
    } else if data.len() >= 10 && &data[0..10] == b"\xFF\x06\x00\x00sNaPpY" {
        "Snappy Framed (.sz)"
    } else if data.len() >= 263 && &data[257..262] == b"ustar" {
        "TAR Archive (POSIX ustar)"
    } else if data.len() >= 2 && &data[0..2] == b"BM" {
        "BMP (Windows Bitmap)"
    } else if data.len() >= 2 && (&data[0..2] == b"P6" || &data[0..2] == b"P5" || &data[0..2] == b"P4") {
        "Netpbm (PPM / PGM / PBM)"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "WebP (VP8 / VP8L)"
    } else if data.len() >= 13 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        "GIF (Graphics Interchange Format)"
    } else if data.len() >= 14 && &data[0..4] == b"qoif" {
        "QOI (Quite OK Image)"
    } else if data.len() >= 22 && data[0] == 0 && data[1] == 0 && data[2] == 1 && data[3] == 0 {
        "ICO (Windows Icon)"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI " {
        "AVI (RIFF Audio Video Interleave)"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        "WAV (RIFF WAVE Audio)"
    } else if data.len() >= 4 && &data[0..4] == b"fLaC" {
        "FLAC (Free Lossless Audio Codec)"
    } else if data.len() >= 4 && &data[0..4] == b"OggS" {
        "Ogg / Opus Audio"
    } else if data.len() >= 16 && &data[0..4] == b"qoaf" {
        "QOA (Quite OK Audio)"
    } else if data.len() >= 12 && &data[0..4] == b"FORM" && &data[8..12] == b"AIFF" {
        "AIFF (Audio Interchange File Format)"
    } else if data.len() >= 24 && &data[0..4] == b".snd" {
        "AU (Sun/NeXT Audio)"
    } else if is_h264_annexb(&data) {
        "H.264 / AVC Elementary Stream (Annex-B)"
    } else if is_adts_aac(&data) {
        "AAC Audio (ADTS)"
    } else if (data.len() >= 3 && &data[0..3] == b"ID3")
        || (data.len() >= 2 && data[0] == 0xFF && (data[1] & 0xE0) == 0xE0)
    {
        "MP3 (MPEG Audio Layer III)"
    } else {
        "Raw / Unknown Binary"
    };

    vga_buffer::set_color(Color::Yellow, Color::Black);
    println!("=== ArnsExif Inspector: '{}' ===", filename);
    vga_buffer::clear_color();
    if streaming {
        println!(
            "  File Size  : {} ({} B) | CRC32: (skipped >16 MiB)",
            crate::shell::fmt_size(file_size as u64),
            file_size
        );
    } else {
        let crc = crate::arnszip::crc32(&data);
        println!(
            "  File Size  : {} ({} B) | CRC32: 0x{:08X}",
            crate::shell::fmt_size(file_size as u64),
            file_size,
            crc
        );
    }
    println!("  Container  : {}", fmt);

    if is_mp4_header(&data) {
        inspect_mp4_streaming(filename, file_size as u64, &data);
        return;
    } else if data.len() >= 4 && data[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        inspect_mkv(&data, file_size as u64);
        return;
    } else if data.len() >= 6 && data[0] == 0x0B && data[1] == 0x77 {
        inspect_ac3(&data, file_size as u64);
        return;
    } else if data.len() >= 4 && &data[0..4] == b"PK\x03\x04" {
        let nlen = u16::from_le_bytes([data[26], data[27]]) as usize;
        let first = if 30 + nlen <= data.len() {
            core::str::from_utf8(&data[30..30 + nlen]).unwrap_or("?")
        } else {
            "?"
        };
        let method = u16::from_le_bytes([data[8], data[9]]);
        let mname = match method { 0 => "Store", 8 => "Deflate", _ => "Other" };
        println!("  ZIP Info   : Method {} ({}) | First entry: '{}'", method, mname, first);
        return;
    } else if data.len() >= 4 && &data[0..3] == b"BZh" {
        println!("  Bzip2 Info : Block size level {} ({}00 KiB)", data[3] as char, data[3] as char);
        return;
    } else if data.len() >= 10 && data[0] == 0x1F && data[1] == 0x8B {
        let flg = data[3];
        if (flg & 0x08) != 0 {
            if let Some(z) = data[10..].iter().position(|&b| b == 0) {
                if let Ok(orig) = core::str::from_utf8(&data[10..10 + z]) {
                    println!("  GZIP Name  : '{}'", orig);
                }
            }
        }
        return;
    } else if is_h264_annexb(&data) {
        inspect_h264_raw(&data);
        return;
    } else if is_adts_aac(&data) {
        inspect_aac_adts(&data);
        return;
    }

    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        inspect_jpeg(&data);
    } else if data.len() >= 8 && &data[0..8] == b"\x89PNG\r\n\x1a\n" {
        inspect_png(&data);
    } else if data.len() >= 8 && &data[0..4] == b"IAZ1" {
        let w = u16::from_le_bytes([data[4], data[5]]) as usize;
        let h = u16::from_le_bytes([data[6], data[7]]) as usize;
        let raw_size = w * h * 3;
        println!(
            "  IAZ Header : {} x {} RGB888 (Uncompressed: {} -> Compressed: {})",
            w,
            h,
            crate::shell::fmt_size(raw_size as u64),
            crate::shell::fmt_size((data.len() - 8) as u64)
        );
    } else if data.len() >= 14 && &data[0..4] == b"AAZ1" {
        let sr = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        let ch = u16::from_le_bytes([data[8], data[9]]);
        let frames = u32::from_le_bytes([data[10], data[11], data[12], data[13]]);
        let raw_pcm = (frames as u64) * (ch as u64) * 2;
        let dur_ms = if sr > 0 { (frames as u64 * 1000) / sr as u64 } else { 0 };
        let pct = if raw_pcm > 0 { (data.len() as u64 * 100) / raw_pcm } else { 0 };
        println!("  AAZ1 Codec : 4-bit IMA-ADPCM ({} Hz | {} ch)", sr, ch);
        println!(
            "  Duration   : {}:{:02}.{} ({} frames)",
            dur_ms / 60_000,
            (dur_ms / 1000) % 60,
            (dur_ms % 1000) / 100,
            frames
        );
        println!(
            "  Ratio      : {} KiB PCM -> {} KiB AAZ ({}% of original, ~4:1)",
            raw_pcm / 1024,
            data.len() / 1024,
            pct
        );
    } else if data.len() >= 54 && &data[0..2] == b"BM" {
        let w = i32::from_le_bytes([data[18], data[19], data[20], data[21]]);
        let h = i32::from_le_bytes([data[22], data[23], data[24], data[25]]);
        let bpp = u16::from_le_bytes([data[28], data[29]]);
        let off = u32::from_le_bytes([data[10], data[11], data[12], data[13]]);
        println!(
            "  BMP Header : {} x {} | {}-bpp | Pixel offset: +{} B",
            w,
            h.abs(),
            bpp,
            off
        );
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        if let Ok(dec) = ai_image_webp::WebPDecoder::new(no_std_io::io::Cursor::new(&data)) {
            let (w, h) = dec.dimensions();
            println!(
                "  WebP Header: {} x {} | Alpha: {} | Animated: {}",
                w,
                h,
                if dec.has_alpha() { "Yes" } else { "No" },
                if dec.is_animated() { "Yes" } else { "No" }
            );
        }
    } else if data.len() >= 13 && (&data[0..6] == b"GIF87a" || &data[0..6] == b"GIF89a") {
        let w = u16::from_le_bytes([data[6], data[7]]);
        let h = u16::from_le_bytes([data[8], data[9]]);
        let ver = core::str::from_utf8(&data[0..6]).unwrap_or("GIF");
        let colors = 1usize << ((data[10] & 7) + 1);
        println!("  GIF Header : {} | {} x {} | Palette: {} colors", ver, w, h, colors);
    } else if data.len() >= 14 && &data[0..4] == b"qoif" {
        let w = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let h = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
        let ch = data[12];
        let cs = if data[13] == 0 { "sRGB" } else { "Linear" };
        println!("  QOI Header : {} x {} | {} ch | {}", w, h, ch, cs);
    } else if data.len() >= 22 && data[0] == 0 && data[1] == 0 && data[2] == 1 && data[3] == 0 {
        let cnt = u16::from_le_bytes([data[4], data[5]]);
        println!("  ICO Header : {} icon image(s)", cnt);
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WAVE" {
        inspect_wav(&data);
    } else if data.len() >= 42 && &data[0..4] == b"fLaC" {
        // Parse FLAC STREAMINFO block (34 bytes starting at offset 8)
        let s = &data[8..42];
        let sr = ((s[10] as u32) << 12) | ((s[11] as u32) << 4) | ((s[12] as u32) >> 4);
        let ch = ((s[12] >> 1) & 7) + 1;
        let bps = (((s[12] & 1) << 4) | (s[13] >> 4)) + 1;
        let total = (((s[13] & 0xF) as u64) << 32)
            | ((s[14] as u64) << 24)
            | ((s[15] as u64) << 16)
            | ((s[16] as u64) << 8)
            | (s[17] as u64);
        let dur_s = if sr > 0 { total / sr as u64 } else { 0 };
        println!("  FLAC Info  : {} Hz | {} ch | {}-bit | {}:{:02} ({} samples)", sr, ch, bps, dur_s / 60, dur_s % 60, total);
    } else if data.len() >= 4 && &data[0..4] == b"OggS" {
        if let Some(pos) = data[..data.len().min(256)].windows(8).position(|w| w == b"OpusHead") {
            if pos + 19 <= data.len() {
                let ch = data[pos + 9];
                let pre = u16::from_le_bytes([data[pos + 10], data[pos + 11]]);
                let sr = u32::from_le_bytes([data[pos + 12], data[pos + 13], data[pos + 14], data[pos + 15]]);
                println!("  Opus Head  : {} ch | Input {} Hz | Pre-skip: {}", ch, sr, pre);
            }
        }
    } else if data.len() >= 16 && &data[0..4] == b"qoaf" {
        let total = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ch = data[8];
        let sr = ((data[9] as u32) << 16) | ((data[10] as u32) << 8) | (data[11] as u32);
        let dur_s = if sr > 0 { total / sr } else { 0 };
        println!("  QOA Header : {} Hz | {} ch | {}:{:02} ({} samples)", sr, ch, dur_s / 60, dur_s % 60, total);
    } else if data.len() >= 24 && &data[0..4] == b".snd" {
        let enc = u32::from_be_bytes([data[12], data[13], data[14], data[15]]);
        let sr = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let ch = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        println!("  AU Header  : {} Hz | {} ch | Encoding #{}", sr, ch, enc);
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"AVI " {
        inspect_avi(&data);
    } else if data.len() >= 12
        && ((data[0] == 0x00 && data[1] == 0x00 && data[2] == 0x01 && data[3] == 0xBA)
            || data[..data.len().min(64)]
                .windows(4)
                .any(|w| w == [0x00, 0x00, 0x01, 0xB3]))
    {
        inspect_mpeg(&data);
    } else if (data.len() >= 3 && &data[0..3] == b"ID3")
        || (data.len() >= 2 && data[0] == 0xFF && (data[1] & 0xE0) == 0xE0)
    {
        inspect_mp3(&data);
    }
}

fn inspect_avi(data: &[u8]) {
    let mut width = 0u32;
    let mut height = 0u32;
    let mut us_per_frame = 0u32;
    let mut total_frames = 0u32;
    let mut vcodec = String::from("Unknown");
    let mut acodec = String::from("None");
    let mut software = String::new();

    fn walk(
        data: &[u8],
        start: usize,
        end: usize,
        width: &mut u32,
        height: &mut u32,
        us_per_frame: &mut u32,
        total_frames: &mut u32,
        vcodec: &mut String,
        acodec: &mut String,
        software: &mut String,
        in_aud: &mut bool,
    ) {
        let mut pos = start;
        while pos + 8 <= end {
            let id = &data[pos..pos + 4];
            let sz = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
            let ps = pos + 8;
            let pe = ps.saturating_add(sz).min(end);
            if id == b"LIST" && ps + 4 <= pe {
                let lt = &data[ps..ps + 4];
                if lt == b"hdrl" || lt == b"strl" || lt == b"INFO" {
                    let mut child_aud = *in_aud;
                    if lt == b"strl" {
                        child_aud = false;
                    }
                    walk(data, ps + 4, pe, width, height, us_per_frame, total_frames, vcodec, acodec, software, &mut child_aud);
                }
            } else if id == b"avih" && sz >= 40 {
                *us_per_frame = u32::from_le_bytes([data[ps], data[ps + 1], data[ps + 2], data[ps + 3]]);
                *total_frames = u32::from_le_bytes([data[ps + 16], data[ps + 17], data[ps + 18], data[ps + 19]]);
                *width = u32::from_le_bytes([data[ps + 32], data[ps + 33], data[ps + 34], data[ps + 35]]);
                *height = u32::from_le_bytes([data[ps + 36], data[ps + 37], data[ps + 38], data[ps + 39]]);
            } else if id == b"strh" && sz >= 8 {
                *in_aud = &data[ps..ps + 4] == b"auds";
                if &data[ps..ps + 4] == b"vids" {
                    let h = core::str::from_utf8(&data[ps + 4..ps + 8]).unwrap_or("????");
                    *vcodec = h.to_string();
                }
            } else if id == b"strf" && *in_aud && sz >= 16 {
                let tag = u16::from_le_bytes([data[ps], data[ps + 1]]);
                let ch = u16::from_le_bytes([data[ps + 2], data[ps + 3]]);
                let sr = u32::from_le_bytes([data[ps + 4], data[ps + 5], data[ps + 6], data[ps + 7]]);
                let bps = u32::from_le_bytes([data[ps + 8], data[ps + 9], data[ps + 10], data[ps + 11]]);
                let bits = u16::from_le_bytes([data[ps + 14], data[ps + 15]]);
                let name = match tag {
                    1 => "PCM",
                    0x0055 => "MP3",
                    _ => "Other",
                };
                *acodec = format!("{} (0x{:04X}) | {} Hz | {} ch | {}b | {} kbps", name, tag, sr, ch, bits, (bps * 8) / 1000);
            } else if id == b"ISFT" && pe > ps {
                if let Ok(s) = core::str::from_utf8(&data[ps..pe]) {
                    *software = s.trim_end_matches('\0').trim().to_string();
                }
            }
            let step = 8usize.saturating_add(sz).saturating_add(sz & 1);
            if step == 0 {
                break;
            }
            pos = pos.saturating_add(step);
        }
    }

    let mut in_aud = false;
    walk(data, 12, data.len(), &mut width, &mut height, &mut us_per_frame, &mut total_frames, &mut vcodec, &mut acodec, &mut software, &mut in_aud);
    let fps = if us_per_frame > 0 { (1_000_000 + us_per_frame / 2) / us_per_frame } else { 0 };
    let dur_s = if fps > 0 { total_frames as u64 / fps as u64 } else { 0 };
    let total_kbps = if dur_s > 0 { (data.len() as u64 * 8) / (dur_s * 1000) } else { 0 };
    println!("  Container  : RIFF AVI ({} MiB | {} kbps total)", data.len() / (1024 * 1024), total_kbps);
    println!("  Video      : {} | {} x {} @ {} fps ({} frames)", vcodec, width, height, fps, total_frames);
    println!("  Duration   : {}:{:02}", dur_s / 60, dur_s % 60);
    println!("  Audio      : {}", acodec);
    if !software.is_empty() {
        println!("  Software   : {}", software);
    }
}

fn inspect_mpeg(data: &[u8]) {
    let kind = if data.len() >= 4 && data[0..4] == [0x00, 0x00, 0x01, 0xBA] {
        "MPEG-PS Program Stream"
    } else {
        "Raw MPEG-1 Elementary Stream"
    };
    println!("  Container  : {} ({} MiB)", kind, data.len() / (1024 * 1024));
    if let Some(pos) = data[..data.len().min(65536)].windows(4).position(|w| w == [0x00, 0x00, 0x01, 0xB3]) {
        if pos + 8 <= data.len() {
            let b0 = data[pos + 4] as u32;
            let b1 = data[pos + 5] as u32;
            let b2 = data[pos + 6] as u32;
            let b3 = data[pos + 7] as u32;
            let w = (b0 << 4) | (b1 >> 4);
            let h = ((b1 & 0x0F) << 8) | b2;
            let fps_s = match b3 & 0x0F {
                1 => "23.976",
                2 => "24",
                3 => "25",
                4 => "29.97",
                5 => "30",
                6 => "50",
                7 => "59.94",
                8 => "60",
                _ => "?",
            };
            println!("  MPEG-1 Seq : {} x {} @ {} fps", w, h, fps_s);
        }
    }
}

fn inspect_wav(data: &[u8]) {
    let mut pos = 12usize;
    let mut audio_fmt = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut byte_rate = 0u32;
    let mut bits = 0u16;
    let mut data_bytes = 0usize;

    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize;
        pos += 8;
        let end = (pos + size).min(data.len());

        if id == b"fmt " && size >= 16 {
            audio_fmt = u16::from_le_bytes([data[pos], data[pos + 1]]);
            channels = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
            sample_rate = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]);
            byte_rate = u32::from_le_bytes([data[pos + 8], data[pos + 9], data[pos + 10], data[pos + 11]]);
            bits = u16::from_le_bytes([data[pos + 14], data[pos + 15]]);
        } else if id == b"data" {
            data_bytes = end - pos;
        } else if id == b"LIST" && end >= pos + 4 && &data[pos..pos + 4] == b"INFO" {
            let mut ip = pos + 4;
            while ip + 8 <= end {
                let tid = &data[ip..ip + 4];
                let tlen = u32::from_le_bytes([data[ip + 4], data[ip + 5], data[ip + 6], data[ip + 7]]) as usize;
                ip += 8;
                let tend = (ip + tlen).min(end);
                let label = match tid {
                    b"INAM" => Some("Title"),
                    b"IART" => Some("Artist"),
                    b"IPRD" => Some("Album"),
                    b"ICRD" => Some("Year"),
                    b"IGNR" => Some("Genre"),
                    b"ISFT" => Some("Software"),
                    b"ICMT" => Some("Comment"),
                    _ => None,
                };
                if let Some(lbl) = label {
                    let s = core::str::from_utf8(&data[ip..tend])
                        .unwrap_or("")
                        .trim_end_matches('\0')
                        .trim();
                    if !s.is_empty() {
                        println!("  WAV {:<7}: {}", lbl, s);
                    }
                }
                ip = tend + (tlen & 1);
            }
        }
        pos = end + (size & 1);
    }

    let fmt_name = match audio_fmt {
        1 => "PCM (Uncompressed)",
        3 => "IEEE Float",
        6 => "A-Law",
        7 => "mu-Law",
        _ => "Other",
    };
    let dur_ms = if byte_rate > 0 {
        (data_bytes as u64 * 1000) / (byte_rate as u64)
    } else {
        0
    };
    let kbps = (byte_rate * 8) / 1000;
    println!("  Format     : {} (tag {})", fmt_name, audio_fmt);
    println!(
        "  Audio      : {} Hz | {}-bit | {} ch | {} kbps",
        sample_rate, channels, bits, kbps
    );
    println!(
        "  Duration   : {}:{:02}.{} ({} B PCM data)",
        dur_ms / 60_000,
        (dur_ms / 1000) % 60,
        (dur_ms % 1000) / 100,
        data_bytes
    );
}

fn inspect_mp3(data: &[u8]) {
    // 1. Parse ID3v2 header if present
    if data.len() >= 10 && &data[0..3] == b"ID3" {
        let ver_maj = data[3];
        let ver_min = data[4];
        let tag_size = (((data[6] & 0x7F) as usize) << 21)
            | (((data[7] & 0x7F) as usize) << 14)
            | (((data[8] & 0x7F) as usize) << 7)
            | ((data[9] & 0x7F) as usize);
        println!("  ID3 Tag    : ID3v2.{}.{} ({} B)", ver_maj, ver_min, tag_size);

        let end = (10 + tag_size).min(data.len());
        let mut pos = 10usize;
        while ver_maj >= 3 && pos + 10 <= end {
            let fid = &data[pos..pos + 4];
            if fid[0] == 0 {
                break;
            }
            let fsize = if ver_maj == 4 {
                (((data[pos + 4] & 0x7F) as usize) << 21)
                    | (((data[pos + 5] & 0x7F) as usize) << 14)
                    | (((data[pos + 6] & 0x7F) as usize) << 7)
                    | ((data[pos + 7] & 0x7F) as usize)
            } else {
                u32::from_be_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]]) as usize
            };
            pos += 10;
            if fsize == 0 || pos + fsize > end {
                break;
            }
            let label = match fid {
                b"TIT2" => Some("Title"),
                b"TPE1" => Some("Artist"),
                b"TALB" => Some("Album"),
                b"TYER" | b"TDRC" => Some("Year"),
                b"TCON" => Some("Genre"),
                b"TRCK" => Some("Track"),
                _ => None,
            };
            if let Some(lbl) = label {
                let payload = &data[pos..pos + fsize];
                if !payload.is_empty() && (payload[0] == 0 || payload[0] == 3) {
                    let s = core::str::from_utf8(&payload[1..])
                        .unwrap_or("")
                        .trim_end_matches('\0')
                        .trim();
                    if !s.is_empty() {
                        println!("  ID3 {:<7}: {}", lbl, s);
                    }
                }
            }
            pos += fsize;
        }
    } else if data.len() >= 128 && &data[data.len() - 128..data.len() - 125] == b"TAG" {
        let t = &data[data.len() - 128..];
        let title = core::str::from_utf8(&t[3..33]).unwrap_or("").trim_end_matches('\0').trim();
        let artist = core::str::from_utf8(&t[33..63]).unwrap_or("").trim_end_matches('\0').trim();
        let album = core::str::from_utf8(&t[63..93]).unwrap_or("").trim_end_matches('\0').trim();
        let year = core::str::from_utf8(&t[93..97]).unwrap_or("").trim_end_matches('\0').trim();
        if !title.is_empty() { println!("  ID3v1 Title: {}", title); }
        if !artist.is_empty() { println!("  ID3v1 Art. : {}", artist); }
        if !album.is_empty() { println!("  ID3v1 Album: {}", album); }
        if !year.is_empty() { println!("  ID3v1 Year : {}", year); }
    }

    // 2. Probe first MPEG audio frame via nanomp3
    let mut dec = nanomp3::Decoder::new();
    let mut pcm = [0.0f32; nanomp3::MAX_SAMPLES_PER_FRAME];
    let mut pos = 0usize;
    while pos < data.len() {
        let (consumed, info) = dec.decode(&data[pos..], &mut pcm);
        if consumed == 0 {
            break;
        }
        pos += consumed;
        if let Some(info) = info {
            let ch = match info.channels {
                nanomp3::Channels::Mono => "Mono",
                nanomp3::Channels::Stereo => "Stereo",
            };
            println!(
                "  MPEG Audio : {} Hz | {} | {} kbps",
                info.sample_rate, ch, info.bitrate
            );
            if info.bitrate > 0 {
                let dur_s = (data.len() as u64 * 8) / (info.bitrate as u64 * 1000);
                println!("  Est. Dur.  : {}:{:02}", dur_s / 60, dur_s % 60);
            }
            break;
        }
    }
}

// ============================= MATROSKA / MKV (EBML) & DOLBY AC-3 INSPECTOR =============================

fn ebml_read_id(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let len = b0.leading_zeros() as usize + 1;
    if len > 4 || pos + len > data.len() {
        return None;
    }
    let mut id = 0u32;
    for i in 0..len {
        id = (id << 8) | (data[pos + i] as u32);
    }
    Some((id, len))
}

fn ebml_read_size(data: &[u8], pos: usize) -> Option<(Option<usize>, usize)> {
    let b0 = *data.get(pos)?;
    if b0 == 0 {
        return None;
    }
    let len = b0.leading_zeros() as usize + 1;
    if len > 8 || pos + len > data.len() {
        return None;
    }
    let mask = 0xFFu8 >> len;
    let mut val = (b0 & mask) as u64;
    let mut all_ones = (b0 & mask) == mask;
    for i in 1..len {
        let b = data[pos + i];
        val = (val << 8) | (b as u64);
        if b != 0xFF {
            all_ones = false;
        }
    }
    if all_ones {
        Some((None, len))
    } else {
        Some((Some(val as usize), len))
    }
}

fn ebml_read_uint(bytes: &[u8]) -> u64 {
    let mut v = 0u64;
    for &b in bytes.iter().take(8) {
        v = (v << 8) | (b as u64);
    }
    v
}

fn ebml_read_float(bytes: &[u8]) -> f64 {
    if bytes.len() == 4 {
        f32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64
    } else if bytes.len() == 8 {
        f64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
    } else {
        0.0
    }
}

fn mkv_codec_label(codec_id: &str) -> &'static str {
    match codec_id {
        "V_MPEGH/ISO/HEVC" => "H.265 / HEVC",
        "V_MPEG4/ISO/AVC" => "H.264 / AVC",
        "V_VP9" => "VP9",
        "V_VP8" => "VP8",
        "V_AV1" => "AV1",
        "V_MPEG2" => "MPEG-2",
        "A_AC3" => "Dolby Digital (AC-3)",
        "A_EAC3" => "Dolby Digital Plus (E-AC-3)",
        "A_TRUEHD" => "Dolby TrueHD / Atmos",
        "A_DTS" => "DTS / DTS-HD",
        "A_AAC" | "A_AAC/MPEG4/LC" | "A_AAC/MPEG2/LC" => "AAC",
        "A_FLAC" => "FLAC Lossless",
        "A_OPUS" => "Opus",
        "A_VORBIS" => "Vorbis",
        "A_MPEG/L3" => "MP3",
        "A_PCM/INT/LIT" | "A_PCM/INT/BIG" => "PCM",
        "S_HDMV/PGS" => "Blu-ray PGS Subtitles",
        "S_TEXT/UTF8" => "SRT Subtitles",
        "S_TEXT/ASS" | "S_TEXT/SSA" => "ASS/SSA Subtitles",
        _ => "",
    }
}

fn inspect_mkv(data: &[u8], file_size: u64) {
    let mut pos = 0usize;
    let total = data.len();

    // 1. Parse EBML Header (0x1A45DFA3) for DocType
    let Some((ebml_id, id_len)) = ebml_read_id(data, pos) else { return };
    if ebml_id != 0x1A45DFA3 {
        return;
    }
    pos += id_len;
    let Some((ebml_sz, sz_len)) = ebml_read_size(data, pos) else { return };
    pos += sz_len;
    let ebml_end = pos.saturating_add(ebml_sz.unwrap_or(0)).min(total);
    let mut doctype = String::new();
    let mut ep = pos;
    while ep < ebml_end {
        let Some((id, il)) = ebml_read_id(data, ep) else { break };
        ep += il;
        let Some((sz, sl)) = ebml_read_size(data, ep) else { break };
        ep += sl;
        let end = ep.saturating_add(sz.unwrap_or(0)).min(ebml_end);
        if id == 0x4282 {
            doctype = core::str::from_utf8(&data[ep..end]).unwrap_or("").trim_end_matches('\0').to_string();
        }
        ep = end;
    }
    if !doctype.is_empty() {
        println!("  DocType    : {}", doctype);
    }
    pos = ebml_end;

    // 2. Locate Segment (0x18538067)
    let mut seg_pos = None;
    let mut seg_end = total;
    for _ in 0..8 {
        if pos >= total {
            break;
        }
        let Some((id, il)) = ebml_read_id(data, pos) else { break };
        pos += il;
        let Some((sz, sl)) = ebml_read_size(data, pos) else { break };
        pos += sl;
        let end = sz.map(|s| pos.saturating_add(s).min(total)).unwrap_or(total);
        if id == 0x18538067 {
            seg_pos = Some(pos);
            seg_end = end;
            break;
        }
        if end <= pos {
            break;
        }
        pos = end;
    }
    let Some(mut cur) = seg_pos else { return };

    let mut scale_ns: u64 = 1_000_000;
    let mut duration_ticks: f64 = 0.0;
    let mut title = String::new();
    let mut muxing_app = String::new();
    let mut writing_app = String::new();

    // 3. Walk Segment children until first Cluster (0x1F43B675)
    while cur < seg_end {
        let Some((id, il)) = ebml_read_id(data, cur) else { break };
        cur += il;
        let Some((sz, sl)) = ebml_read_size(data, cur) else { break };
        cur += sl;
        let end = sz.map(|s| cur.saturating_add(s).min(seg_end)).unwrap_or(seg_end);

        match id {
            0x1F43B675 => break, // First Cluster
            0x1549A966 => {
                // Info
                let mut ip = cur;
                while ip < end {
                    let Some((iid, iil)) = ebml_read_id(data, ip) else { break };
                    ip += iil;
                    let Some((isz, isl)) = ebml_read_size(data, ip) else { break };
                    ip += isl;
                    let iend = ip.saturating_add(isz.unwrap_or(0)).min(end);
                    match iid {
                        0x2AD7B1 => {
                            let s = ebml_read_uint(&data[ip..iend]);
                            if s > 0 { scale_ns = s; }
                        }
                        0x4489 => duration_ticks = ebml_read_float(&data[ip..iend]),
                        0x7BA9 => title = core::str::from_utf8(&data[ip..iend]).unwrap_or("").trim_end_matches('\0').to_string(),
                        0x4D80 => muxing_app = core::str::from_utf8(&data[ip..iend]).unwrap_or("").trim_end_matches('\0').to_string(),
                        0x5741 => writing_app = core::str::from_utf8(&data[ip..iend]).unwrap_or("").trim_end_matches('\0').to_string(),
                        _ => {}
                    }
                    ip = iend;
                }
                if !title.is_empty() {
                    println!("  Title      : {}", title);
                }
                if !muxing_app.is_empty() {
                    println!("  MuxingApp  : {}", muxing_app);
                }
                if !writing_app.is_empty() {
                    println!("  WritingApp : {}", writing_app);
                }
                if duration_ticks > 0.0 {
                    let dur_secs = ((duration_ticks * (scale_ns as f64)) / 1_000_000_000.0) as u64;
                    let kbps = if dur_secs > 0 { (file_size * 8) / (dur_secs * 1000) } else { 0 };
                    if dur_secs >= 3600 {
                        println!(
                            "  Duration   : {:02}:{:02}:{:02} | Avg Bitrate: {} kbps",
                            dur_secs / 3600,
                            (dur_secs % 3600) / 60,
                            dur_secs % 60,
                            kbps
                        );
                    } else {
                        println!(
                            "  Duration   : {:02}:{:02} | Avg Bitrate: {} kbps",
                            dur_secs / 60,
                            dur_secs % 60,
                            kbps
                        );
                    }
                }
            }
            0x1654AE6B => {
                // Tracks
                let mut tp = cur;
                while tp < end {
                    let Some((tid, til)) = ebml_read_id(data, tp) else { break };
                    tp += til;
                    let Some((tsz, tsl)) = ebml_read_size(data, tp) else { break };
                    tp += tsl;
                    let tend = tp.saturating_add(tsz.unwrap_or(0)).min(end);
                    if tid == 0xAE {
                        // TrackEntry
                        let mut p = tp;
                        let mut tnum = 0u64;
                        let mut ttype = 0u64;
                        let mut codec_id = String::new();
                        let mut lang = String::new();
                        let mut def_dur_ns = 0u64;
                        let mut w = 0usize;
                        let mut h = 0usize;
                        let mut sr = 0u32;
                        let mut ch = 0u16;
                        let mut bd = 0u16;
                        while p < tend {
                            let Some((fid, fil)) = ebml_read_id(data, p) else { break };
                            p += fil;
                            let Some((fsz, fsl)) = ebml_read_size(data, p) else { break };
                            p += fsl;
                            let fend = p.saturating_add(fsz.unwrap_or(0)).min(tend);
                            match fid {
                                0xD7 => tnum = ebml_read_uint(&data[p..fend]),
                                0x83 => ttype = ebml_read_uint(&data[p..fend]),
                                0x86 => codec_id = core::str::from_utf8(&data[p..fend]).unwrap_or("").trim_end_matches('\0').to_string(),
                                0x22B59C => lang = core::str::from_utf8(&data[p..fend]).unwrap_or("").trim_end_matches('\0').to_string(),
                                0x23E383 => def_dur_ns = ebml_read_uint(&data[p..fend]),
                                0xE0 => {
                                    // Video settings
                                    let mut vp = p;
                                    while vp < fend {
                                        let Some((vid, vil)) = ebml_read_id(data, vp) else { break };
                                        vp += vil;
                                        let Some((vsz, vsl)) = ebml_read_size(data, vp) else { break };
                                        vp += vsl;
                                        let vend = vp.saturating_add(vsz.unwrap_or(0)).min(fend);
                                        match vid {
                                            0xB0 => w = ebml_read_uint(&data[vp..vend]) as usize,
                                            0xBA => h = ebml_read_uint(&data[vp..vend]) as usize,
                                            _ => {}
                                        }
                                        vp = vend;
                                    }
                                }
                                0xE1 => {
                                    // Audio settings
                                    let mut ap = p;
                                    while ap < fend {
                                        let Some((aid, ail)) = ebml_read_id(data, ap) else { break };
                                        ap += ail;
                                        let Some((asz, asl)) = ebml_read_size(data, ap) else { break };
                                        ap += asl;
                                        let aend = ap.saturating_add(asz.unwrap_or(0)).min(fend);
                                        match aid {
                                            0xB5 => sr = ebml_read_float(&data[ap..aend]) as u32,
                                            0x9F => ch = ebml_read_uint(&data[ap..aend]) as u16,
                                            0x6264 => bd = ebml_read_uint(&data[ap..aend]) as u16,
                                            _ => {}
                                        }
                                        ap = aend;
                                    }
                                }
                                _ => {}
                            }
                            p = fend;
                        }
                        let nice = mkv_codec_label(&codec_id);
                        let cname = if nice.is_empty() { codec_id.as_str() } else { nice };
                        let lang_tag = if lang.is_empty() { String::new() } else { format!(" [{}]", lang) };
                        match ttype {
                            1 => {
                                let fps_x100 = if def_dur_ns >= 4_000_000 && def_dur_ns <= 200_000_000 {
                                    (100_000_000_000u64 + def_dur_ns / 2) / def_dur_ns
                                } else {
                                    0
                                };
                                println!(
                                    "  Track #{:<2}  : Video | {} ({}) | {}x{} | {}.{:02} fps{}",
                                    tnum, cname, codec_id, w, h, fps_x100 / 100, fps_x100 % 100, lang_tag
                                );
                            }
                            2 => {
                                if bd > 0 {
                                    println!(
                                        "  Track #{:<2}  : Audio | {} ({}) | {} Hz | {} ch | {}-bit{}",
                                        tnum, cname, codec_id, sr, ch, bd, lang_tag
                                    );
                                } else {
                                    println!(
                                        "  Track #{:<2}  : Audio | {} ({}) | {} Hz | {} ch{}",
                                        tnum, cname, codec_id, sr, ch, lang_tag
                                    );
                                }
                            }
                            17 => {
                                println!(
                                    "  Track #{:<2}  : Sub   | {} ({}){}",
                                    tnum, cname, codec_id, lang_tag
                                );
                            }
                            _ => {
                                println!("  Track #{:<2}  : Type {} | {}{}", tnum, ttype, cname, lang_tag);
                            }
                        }
                    }
                    tp = tend;
                }
            }
            _ => {}
        }
        if end <= cur {
            break;
        }
        cur = end;
    }
}

fn inspect_ac3(data: &[u8], file_size: u64) {
    if data.len() < 7 || data[0] != 0x0B || data[1] != 0x77 {
        return;
    }
    let bsid = (data[5] >> 3) & 0x1F;
    if bsid > 10 {
        let fscod = (data[4] >> 6) & 0x03;
        let sr = match fscod {
            0 => 48000,
            1 => 44100,
            2 => 32000,
            _ => match (data[4] >> 4) & 0x03 {
                0 => 24000,
                1 => 22050,
                2 => 16000,
                _ => 0,
            },
        };
        let acmod = (data[4] >> 1) & 0x07;
        let lfe = (data[4] & 1) != 0;
        let ch_str = match (acmod, lfe) {
            (7, true) => "5.1 (6ch)",
            (7, false) => "5.0 (5ch)",
            (2, false) => "2.0 Stereo",
            (2, true) => "2.1 (3ch)",
            (1, false) => "1.0 Mono",
            _ => "Multi-channel",
        };
        println!("  Stream     : Dolby Digital Plus (E-AC-3, bsid={})", bsid);
        println!("  Audio      : {} Hz | {}", sr, ch_str);
    } else {
        const AC3_BITRATES: [u32; 19] = [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
        ];
        let fscod = (data[4] >> 6) & 0x03;
        let frmsizecod = (data[4] & 0x3F) as usize;
        let sr = match fscod { 0 => 48000, 1 => 44100, 2 => 32000, _ => 0 };
        let kbps = AC3_BITRATES.get(frmsizecod / 2).copied().unwrap_or(0);
        let acmod = (data[6] >> 5) & 0x07;
        let ch_str = match acmod {
            0 => "1+1 Dual Mono",
            1 => "1.0 Mono",
            2 => "2.0 Stereo",
            3 => "3.0 (L,C,R)",
            4 => "2.1/3.0 (L,R,S)",
            5 => "4.0 (L,C,R,S)",
            6 => "4.0 (L,R,Ls,Rs)",
            7 => "5.0 / 5.1",
            _ => "Unknown",
        };
        println!("  Stream     : Dolby Digital (AC-3, bsid={})", bsid);
        println!("  Audio      : {} Hz | {} | {} kbps", sr, ch_str, kbps);
        if kbps > 0 {
            let dur_s = (file_size * 8) / (kbps as u64 * 1000);
            println!("  Est. Dur.  : {:02}:{:02}", dur_s / 60, dur_s % 60);
        }
    }
}
