use alloc::vec::Vec;

const MAGIC: &[u8; 4] = b"ARNZ";
const MAX_WINDOW: usize = 4096;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 130; // (0x7F) + 3

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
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

/// Compress bytes into ArnsZip (`.az`) format:
/// Header: "ARNZ" (4B) + orig_len (u32 LE) + crc32 (u32 LE)
/// Tokens:
///   0x00..=0x7F => literal run of (tag + 1) bytes
///   0x80..=0xFF => LZ77 match of length ((tag & 0x7F) + 3), followed by u16 LE distance (1..=4096)
pub fn compress(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + input.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(input.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32(input).to_le_bytes());

    let mut pos = 0usize;
    let mut lit_start = 0usize;

    let flush_literals = |out: &mut Vec<u8>, input: &[u8], mut start: usize, end: usize| {
        while start < end {
            let chunk = (end - start).min(128);
            out.push((chunk - 1) as u8);
            out.extend_from_slice(&input[start..start + chunk]);
            start += chunk;
        }
    };

    while pos < input.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if pos + MIN_MATCH <= input.len() {
            let win_start = pos.saturating_sub(MAX_WINDOW);
            let max_len = (input.len() - pos).min(MAX_MATCH);
            let b0 = input[pos];
            let b1 = input[pos + 1];
            let b2 = input[pos + 2];

            // Search backward for longest match (favors RLE / nearby matches)
            let mut cand = pos;
            while cand > win_start {
                cand -= 1;
                if input[cand] == b0 && input[cand + 1] == b1 && input[cand + 2] == b2 {
                    let mut mlen = 3usize;
                    while mlen < max_len && input[cand + mlen] == input[pos + mlen] {
                        mlen += 1;
                    }
                    if mlen > best_len {
                        best_len = mlen;
                        best_dist = pos - cand;
                        if best_len == max_len {
                            break;
                        }
                    }
                }
            }
        }

        if best_len >= MIN_MATCH {
            flush_literals(&mut out, input, lit_start, pos);
            out.push(0x80 | ((best_len - MIN_MATCH) as u8));
            out.extend_from_slice(&(best_dist as u16).to_le_bytes());
            pos += best_len;
            lit_start = pos;
        } else {
            pos += 1;
        }
    }

    flush_literals(&mut out, input, lit_start, input.len());
    out
}

/// Decompress ArnsZip (`.az`) data and verify CRC32 integrity.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    if data.len() < 12 || &data[0..4] != MAGIC {
        return Err("Not a valid ArnsZip (.az) file");
    }
    let orig_len = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let expected_crc = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);

    let mut out = Vec::with_capacity(orig_len);
    let mut pos = 12usize;

    while pos < data.len() {
        let tag = data[pos];
        pos += 1;
        if (tag & 0x80) == 0 {
            let lit_len = (tag as usize) + 1;
            if pos + lit_len > data.len() {
                return Err("Truncated literal in .az stream");
            }
            out.extend_from_slice(&data[pos..pos + lit_len]);
            pos += lit_len;
        } else {
            let match_len = ((tag & 0x7F) as usize) + MIN_MATCH;
            if pos + 2 > data.len() {
                return Err("Truncated match in .az stream");
            }
            let dist = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
            pos += 2;
            if dist == 0 || dist > out.len() {
                return Err("Invalid back-reference distance");
            }
            for _ in 0..match_len {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }
    }

    if out.len() != orig_len {
        return Err("Decompressed size mismatch");
    }
    if crc32(&out) != expected_crc {
        return Err("CRC32 checksum mismatch (corrupted .az)");
    }
    Ok(out)
}
