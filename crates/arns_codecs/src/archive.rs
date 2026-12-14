use alloc::string::{String, ToString};
use alloc::vec::Vec;

use miniz_oxide::deflate::compress_to_vec;
use miniz_oxide::inflate::decompress_to_vec;

/// Standard IEEE 802.3 CRC-32 (used by ZIP and GZIP).
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

// ============================= GZIP (RFC 1952) =============================

pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    let deflated = compress_to_vec(data, 6);
    let mut out = Vec::with_capacity(10 + deflated.len() + 8);
    // 10-byte GZIP header: magic, method=8 (deflate), flags=0, mtime=0, xfl=0, os=255
    out.extend_from_slice(&[0x1F, 0x8B, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0xFF]);
    out.extend_from_slice(&deflated);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

pub fn gzip_decompress(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.len() < 18 || data[0] != 0x1F || data[1] != 0x8B || data[2] != 8 {
        return Err("Invalid GZIP header");
    }
    let flg = data[3];
    let mut pos = 10usize;
    if (flg & 0x04) != 0 {
        // FEXTRA
        if pos + 2 > data.len() { return Err("Truncated GZIP FEXTRA"); }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    if (flg & 0x08) != 0 {
        // FNAME (null-terminated)
        while pos < data.len() && data[pos] != 0 { pos += 1; }
        pos += 1;
    }
    if (flg & 0x10) != 0 {
        // FCOMMENT
        while pos < data.len() && data[pos] != 0 { pos += 1; }
        pos += 1;
    }
    if (flg & 0x02) != 0 {
        // FHCRC
        pos += 2;
    }
    if pos + 8 > data.len() {
        return Err("Truncated GZIP stream");
    }
    let payload = &data[pos..data.len() - 8];
    let out = decompress_to_vec(payload).map_err(|_| "GZIP deflate decompression failed")?;
    let expected_crc = u32::from_le_bytes([
        data[data.len() - 8],
        data[data.len() - 7],
        data[data.len() - 6],
        data[data.len() - 5],
    ]);
    if crc32(&out) != expected_crc {
        return Err("GZIP CRC32 mismatch");
    }
    Ok(out)
}

// ============================= PKZIP (.zip) =============================

pub fn zip_pack(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();

    for (name, raw) in entries {
        let nb = name.as_bytes();
        let nlen = nb.len().min(u16::MAX as usize);
        let crc = crc32(raw);
        let uncomp_len = raw.len() as u32;

        // Try Deflate; fall back to Store (0) if Deflate doesn't shrink it
        let deflated = compress_to_vec(raw, 6);
        let (method, payload): (u16, &[u8]) = if deflated.len() < raw.len() {
            (8, &deflated)
        } else {
            (0, raw)
        };
        let comp_len = payload.len() as u32;
        let local_off = out.len() as u32;

        // Local File Header (30 bytes + filename)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed 2.0
        out.extend_from_slice(&0u16.to_le_bytes());  // flags
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());  // mod time
        out.extend_from_slice(&0u16.to_le_bytes());  // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&uncomp_len.to_le_bytes());
        out.extend_from_slice(&(nlen as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());  // extra len
        out.extend_from_slice(&nb[..nlen]);
        out.extend_from_slice(payload);

        // Central Directory Header (46 bytes + filename)
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central.extend_from_slice(&0u16.to_le_bytes());  // flags
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&comp_len.to_le_bytes());
        central.extend_from_slice(&uncomp_len.to_le_bytes());
        central.extend_from_slice(&(nlen as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());  // extra
        central.extend_from_slice(&0u16.to_le_bytes());  // comment
        central.extend_from_slice(&0u16.to_le_bytes());  // disk start
        central.extend_from_slice(&0u16.to_le_bytes());  // internal attr
        central.extend_from_slice(&0u32.to_le_bytes());  // external attr
        central.extend_from_slice(&local_off.to_le_bytes());
        central.extend_from_slice(&nb[..nlen]);
    }

    let cd_off = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);

    // End of Central Directory (22 bytes)
    let count = entries.len().min(u16::MAX as usize) as u16;
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

pub fn zip_unpack(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if data.len() < 22 {
        return Err("ZIP file too small");
    }
    // Locate EOCD signature (0x06054B50) scanning backwards from end
    let min_pos = data.len().saturating_sub(65557);
    let mut eocd = None;
    let mut i = data.len() - 22;
    loop {
        if &data[i..i + 4] == b"PK\x05\x06" {
            eocd = Some(i);
            break;
        }
        if i <= min_pos {
            break;
        }
        i -= 1;
    }
    let eocd_pos = eocd.ok_or("Invalid ZIP: missing End of Central Directory")?;
    let total_entries = u16::from_le_bytes([data[eocd_pos + 10], data[eocd_pos + 11]]) as usize;
    let cd_off = u32::from_le_bytes([
        data[eocd_pos + 16],
        data[eocd_pos + 17],
        data[eocd_pos + 18],
        data[eocd_pos + 19],
    ]) as usize;

    let mut out = Vec::with_capacity(total_entries);
    let mut pos = cd_off;
    for _ in 0..total_entries {
        if pos + 46 > data.len() || &data[pos..pos + 4] != b"PK\x01\x02" {
            break;
        }
        let method = u16::from_le_bytes([data[pos + 10], data[pos + 11]]);
        let expected_crc = u32::from_le_bytes([data[pos + 16], data[pos + 17], data[pos + 18], data[pos + 19]]);
        let comp_size = u32::from_le_bytes([data[pos + 20], data[pos + 21], data[pos + 22], data[pos + 23]]) as usize;
        let name_len = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[pos + 30], data[pos + 31]]) as usize;
        let comm_len = u16::from_le_bytes([data[pos + 32], data[pos + 33]]) as usize;
        let local_off = u32::from_le_bytes([data[pos + 42], data[pos + 43], data[pos + 44], data[pos + 45]]) as usize;

        if pos + 46 + name_len > data.len() {
            break;
        }
        let name = core::str::from_utf8(&data[pos + 46..pos + 46 + name_len])
            .unwrap_or("")
            .trim_start_matches('/')
            .to_string();
        pos += 46 + name_len + extra_len + comm_len;

        if name.is_empty() || name.ends_with('/') {
            continue; // Directory entry
        }
        if local_off + 30 > data.len() || &data[local_off..local_off + 4] != b"PK\x03\x04" {
            return Err("ZIP corrupted local file header");
        }
        let l_nlen = u16::from_le_bytes([data[local_off + 26], data[local_off + 27]]) as usize;
        let l_elen = u16::from_le_bytes([data[local_off + 28], data[local_off + 29]]) as usize;
        let data_start = local_off + 30 + l_nlen + l_elen;
        if data_start + comp_size > data.len() {
            return Err("ZIP truncated entry payload");
        }
        let payload = &data[data_start..data_start + comp_size];
        let decoded = match method {
            0 => payload.to_vec(),
            8 => decompress_to_vec(payload).map_err(|_| "ZIP Deflate decompression failed")?,
            _ => return Err("Unsupported ZIP compression method (supports Store & Deflate)"),
        };
        if crc32(&decoded) != expected_crc {
            return Err("ZIP entry CRC32 mismatch");
        }
        out.push((name, decoded));
    }
    Ok(out)
}

// ============================= POSIX USTAR (.tar / .tar.gz) =============================

fn write_octal(dst: &mut [u8], val: u64) {
    let n = dst.len();
    for b in dst.iter_mut() {
        *b = b'0';
    }
    if n >= 2 {
        dst[n - 1] = 0;
        let mut v = val;
        let mut i = n - 2;
        loop {
            dst[i] = b'0' + (v & 7) as u8;
            v >>= 3;
            if i == 0 || v == 0 {
                break;
            }
            i -= 1;
        }
    }
}

fn parse_octal(src: &[u8]) -> usize {
    let mut val = 0usize;
    for &b in src {
        if b == 0 || b == b' ' {
            if val > 0 { break; }
            continue;
        }
        if (b'0'..=b'7').contains(&b) {
            val = (val << 3) | ((b - b'0') as usize);
        }
    }
    val
}

pub fn tar_pack(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        let nlen = nb.len().min(100);
        hdr[..nlen].copy_from_slice(&nb[..nlen]);
        write_octal(&mut hdr[100..108], 0o644);
        write_octal(&mut hdr[108..116], 0);
        write_octal(&mut hdr[116..124], 0);
        write_octal(&mut hdr[124..136], data.len() as u64);
        write_octal(&mut hdr[136..148], 0);
        for b in &mut hdr[148..156] {
            *b = b' ';
        }
        hdr[156] = b'0'; // regular file
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");

        let csum: u64 = hdr.iter().map(|&b| b as u64).sum();
        write_octal(&mut hdr[148..155], csum);
        hdr[155] = b' ';

        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        if pad > 0 {
            out.resize(out.len() + pad, 0);
        }
    }
    // Two 512-byte zero blocks terminate a TAR archive
    out.resize(out.len() + 1024, 0);
    out
}

pub fn tar_unpack(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 512 <= data.len() {
        let hdr = &data[pos..pos + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let raw_name = core::str::from_utf8(&hdr[..name_end]).unwrap_or("").trim_start_matches('/');
        let prefix_end = hdr[345..500].iter().position(|&b| b == 0).unwrap_or(155);
        let prefix = core::str::from_utf8(&hdr[345..345 + prefix_end]).unwrap_or("").trim_matches('/');
        let full_name = if prefix.is_empty() {
            raw_name.to_string()
        } else {
            alloc::format!("{}/{}", prefix, raw_name)
        };
        let size = parse_octal(&hdr[124..136]);
        let typeflag = hdr[156];
        pos += 512;
        if pos + size > data.len() {
            return Err("Truncated TAR entry");
        }
        if (typeflag == 0 || typeflag == b'0') && !full_name.is_empty() {
            out.push((full_name, data[pos..pos + size].to_vec()));
        }
        let blocks = (size + 511) / 512;
        pos += blocks * 512;
    }
    Ok(out)
}

// ============================= COMPCOL 0.8 STREAMING CODECS =============================
// Supports: bzip2 (.bz2), zstd (.zst), xz (.xz), lzma (.lzma), brotli (.br), lz4 (.lz4), snappy (.sz)

pub fn compcol_compress(algo: &str, data: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut enc = compcol::factory::encoder_by_name(algo).ok_or("Unsupported compcol encoder")?;
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    let mut scratch = [0u8; 8192];
    let mut pos = 0usize;
    while pos < data.len() {
        let (p, _st) = enc.encode(&data[pos..], &mut scratch).map_err(|_| "compcol encode failed")?;
        if p.written > 0 {
            out.extend_from_slice(&scratch[..p.written]);
        }
        pos += p.consumed;
        if p.consumed == 0 && p.written == 0 {
            return Err("compcol encoder stalled");
        }
    }
    loop {
        let (p, st) = enc.finish(&mut scratch).map_err(|_| "compcol finish failed")?;
        if p.written > 0 {
            out.extend_from_slice(&scratch[..p.written]);
        }
        if st == compcol::Status::StreamEnd {
            break;
        }
        if p.written == 0 {
            return Err("compcol encoder finish stalled");
        }
    }
    Ok(out)
}

pub fn compcol_decompress(algo: &str, data: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut dec = compcol::factory::decoder_by_name(algo).ok_or("Unsupported compcol decoder")?;
    run_compcol_decoder(dec.as_mut(), data, None)
}

fn run_compcol_decoder(
    dec: &mut dyn compcol::Decoder,
    data: &[u8],
    expected_len: Option<usize>,
) -> Result<Vec<u8>, &'static str> {
    let cap = expected_len.unwrap_or_else(|| data.len().saturating_mul(2).min(32 * 1024 * 1024));
    let mut out = Vec::with_capacity(cap);
    let mut scratch = [0u8; 8192];
    let mut pos = 0usize;
    while pos < data.len() {
        let (p, st) = dec.decode(&data[pos..], &mut scratch).map_err(|_| "compcol decode failed")?;
        if p.written > 0 {
            out.extend_from_slice(&scratch[..p.written]);
        }
        pos += p.consumed;
        if st == compcol::Status::StreamEnd || (p.consumed == 0 && p.written == 0) {
            break;
        }
    }
    loop {
        let (p, st) = dec.finish(&mut scratch).map_err(|_| "compcol finish failed")?;
        if p.written > 0 {
            out.extend_from_slice(&scratch[..p.written]);
        }
        if st == compcol::Status::StreamEnd || p.written == 0 {
            break;
        }
    }
    if let Some(n) = expected_len {
        out.truncate(n);
    }
    Ok(out)
}

// ============================= RAR4 & RAR5 EXTRACTOR (compcol rar3/rar5) =============================

fn read_vint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < data.len() && shift < 64 {
        let b = data[*pos];
        *pos += 1;
        val |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

pub fn rar_unpack(data: &[u8]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    // RAR5 signature: "Rar!\x1A\x07\x01\x00"
    if data.len() >= 8 && &data[0..8] == b"Rar!\x1A\x07\x01\x00" {
        let mut out = Vec::new();
        let mut pos = 8usize;
        while pos + 7 <= data.len() {
            pos += 4; // header CRC32
            let hdr_size = read_vint(data, &mut pos).ok_or("Truncated RAR5 header")? as usize;
            let hdr_start = pos;
            let hdr_end = hdr_start.saturating_add(hdr_size).min(data.len());
            let hdr_type = read_vint(data, &mut pos).ok_or("Truncated RAR5 type")?;
            let hdr_flags = read_vint(data, &mut pos).ok_or("Truncated RAR5 flags")?;
            let _extra_size = if (hdr_flags & 0x0001) != 0 {
                read_vint(data, &mut pos).unwrap_or(0) as usize
            } else {
                0
            };
            let data_size = if (hdr_flags & 0x0002) != 0 {
                read_vint(data, &mut pos).unwrap_or(0) as usize
            } else {
                0
            };

            if hdr_type == 5 {
                break; // End of archive
            }

            let data_start = hdr_end;
            let data_end = data_start.saturating_add(data_size).min(data.len());

            if hdr_type == 2 && pos < hdr_end {
                // File Header
                let file_flags = read_vint(data, &mut pos).unwrap_or(0);
                let unpacked_size = read_vint(data, &mut pos).unwrap_or(0) as usize;
                let _attrs = read_vint(data, &mut pos).unwrap_or(0);
                if (file_flags & 0x0002) != 0 {
                    pos = pos.saturating_add(4); // mtime
                }
                if (file_flags & 0x0004) != 0 {
                    pos = pos.saturating_add(4); // CRC32
                }
                let comp_info = read_vint(data, &mut pos).unwrap_or(0);
                let _host_os = read_vint(data, &mut pos).unwrap_or(0);
                let name_len = read_vint(data, &mut pos).unwrap_or(0) as usize;
                let is_dir = (file_flags & 0x0001) != 0;

                if !is_dir && pos + name_len <= hdr_end {
                    let name = core::str::from_utf8(&data[pos..pos + name_len])
                        .unwrap_or("")
                        .trim_start_matches('/')
                        .to_string();
                    if !name.is_empty() {
                        let method = (comp_info >> 7) & 7;
                        let dict_bits = ((comp_info >> 10) & 0x0F) as u32;
                        let payload = &data[data_start..data_end];
                        let decoded = if method == 0 {
                            payload.to_vec()
                        } else {
                            let win = (131_072usize << dict_bits.min(10)).min(64 * 1024 * 1024);
                            let mut dec = compcol::rar5::Decoder::with_unpack_size_and_window(
                                unpacked_size as u64,
                                win,
                            );
                            run_compcol_decoder(&mut dec, payload, Some(unpacked_size))?
                        };
                        out.push((name, decoded));
                    }
                }
            }
            pos = data_end;
        }
        return Ok(out);
    }

    // RAR4 signature: "Rar!\x1A\x07\x00"
    if data.len() >= 7 && &data[0..7] == b"Rar!\x1A\x07\x00" {
        let mut out = Vec::new();
        let mut pos = 7usize;
        while pos + 7 <= data.len() {
            let htype = data[pos + 2];
            let flags = u16::from_le_bytes([data[pos + 3], data[pos + 4]]);
            let hsize = u16::from_le_bytes([data[pos + 5], data[pos + 6]]) as usize;
            if hsize < 7 || pos + hsize > data.len() {
                break;
            }
            if htype == 0x7B {
                break; // ENDARC
            }
            let add_size = if (flags & 0x8000) != 0 && pos + 11 <= data.len() {
                u32::from_le_bytes([data[pos + 7], data[pos + 8], data[pos + 9], data[pos + 10]]) as usize
            } else {
                0
            };
            if htype == 0x74 && hsize >= 32 {
                // FILE_HEAD
                let pack_size = add_size;
                let unp_size = u32::from_le_bytes([data[pos + 11], data[pos + 12], data[pos + 13], data[pos + 14]]) as usize;
                let method = data[pos + 25];
                let name_len = u16::from_le_bytes([data[pos + 26], data[pos + 27]]) as usize;
                let name_off = if (flags & 0x0100) != 0 { pos + 40 } else { pos + 32 };
                let is_dir = (flags & 0x00E0) == 0x00E0;
                if !is_dir && name_off + name_len <= pos + hsize {
                    let name = core::str::from_utf8(&data[name_off..name_off + name_len])
                        .unwrap_or("")
                        .replace('\\', "/")
                        .trim_start_matches('/')
                        .to_string();
                    let data_start = pos + hsize;
                    let data_end = data_start.saturating_add(pack_size).min(data.len());
                    if !name.is_empty() {
                        let payload = &data[data_start..data_end];
                        let decoded = if method == 0x30 {
                            payload.to_vec()
                        } else {
                            let mut dec = compcol::rar3::Decoder::new();
                            run_compcol_decoder(&mut dec, payload, Some(unp_size))?
                        };
                        out.push((name, decoded));
                    }
                }
            }
            pos = pos.saturating_add(hsize).saturating_add(add_size);
        }
        return Ok(out);
    }

    Err("Not a valid RAR4 or RAR5 archive")
}
