//! ArnsHasher — Pure-Rust `#![no_std]` Multi-Algorithm File Hasher & Comparator Studio
//!
//! Computes 8 standard hashes in pure Rust:
//!   CRC-32 (IEEE), Adler-32, FNV-1a 64, MD5, SHA-1, SHA-256, SHA-512, BLAKE2s-256
//! Features:
//! - ArnsFS file browser sidebar with resizable `arns_ui::Splitter`
//! - Dual-Slot File Comparator (Slot A vs Slot B: instant IDENTICAL / MISMATCH verdict)
//! - Clipboard Hash Verifier (`Ctrl+V` or `[Paste Verify]` — auto-detects algorithm!)
//! - Per-algorithm `[Copy]` button to copy any digest to the OS clipboard
//! - Live Text Hashing mode (`T` or `[Text Mode]`) that updates all 8 hashes per keystroke
//! - Streaming throughput meter (`MB/s`) and elapsed time (`ms`)

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::ui::{self, Button, Canvas, Rgb, SplitAxis, Splitter};
use crate::{interrupts, mouse, ramfs};

const TOP_H: usize = 36;
const BOT_H: usize = 24;

static ACTIVE: AtomicBool = AtomicBool::new(false);

// ============================================================================
// 8 Pure-Rust Standard Hash Algorithms
// ============================================================================

const ALGO_NAMES: [&str; 8] = [
    "CRC-32",
    "Adler-32",
    "FNV-1a 64",
    "MD5",
    "SHA-1",
    "SHA-256",
    "SHA-512",
    "BLAKE2s-256",
];

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

// 1. CRC-32 (IEEE 802.3)
fn hash_crc32(data: &[u8]) -> String {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    format!("{:08x}", !crc)
}

// 2. Adler-32
fn hash_adler32(data: &[u8]) -> String {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    format!("{:08x}", (b << 16) | a)
}

// 3. FNV-1a 64-bit
fn hash_fnv1a64(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}", h)
}

// 4. MD5 (RFC 1321)
fn hash_md5(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut pad = Vec::with_capacity(data.len() + 72);
    pad.extend_from_slice(data);
    pad.push(0x80);
    while (pad.len() % 64) != 56 {
        pad.push(0);
    }
    pad.extend_from_slice(&bit_len.to_le_bytes());

    for chunk in pad.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    to_hex(&out)
}

// 5. SHA-1 (FIPS 180-4)
fn hash_sha1(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut pad = Vec::with_capacity(data.len() + 72);
    pad.extend_from_slice(data);
    pad.push(0x80);
    while (pad.len() % 64) != 56 {
        pad.push(0);
    }
    pad.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in pad.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for i in 0..80 {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(w[i]);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for i in 0..5 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    to_hex(&out)
}

// 6. SHA-256 (FIPS 180-4)
fn hash_sha256(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut pad = Vec::with_capacity(data.len() + 72);
    pad.extend_from_slice(data);
    pad.push(0x80);
    while (pad.len() % 64) != 56 {
        pad.push(0);
    }
    pad.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in pad.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
    to_hex(&out)
}

// 7. SHA-512 (FIPS 180-4)
fn hash_sha512(data: &[u8]) -> String {
    const K: [u64; 80] = [
        0x428a2f98d728ae22, 0x7137449123ef65cd, 0xb5c0fbcfec4d3b2f, 0xe9b5dba58189dbbc,
        0x3956c25bf348b538, 0x59f111f1b605d019, 0x923f82a4af194f9b, 0xab1c5ed5da6d8118,
        0xd807aa98a3030242, 0x12835b0145706fbe, 0x243185be4ee4b28c, 0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f, 0x80deb1fe3b1696b1, 0x9bdc06a725c71235, 0xc19bf174cf692694,
        0xe49b69c19ef14ad2, 0xefbe4786384f25e3, 0x0fc19dc68b8cd5b5, 0x240ca1cc77ac9c65,
        0x2de92c6f592b0275, 0x4a7484aa6ea6e483, 0x5cb0a9dcbd41fbd4, 0x76f988da831153b5,
        0x983e5152ee66dfab, 0xa831c66d2db43210, 0xb00327c898fb213f, 0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2, 0xd5a79147930aa725, 0x06ca6351e003826f, 0x142929670a0e6e70,
        0x27b70a8546d22ffc, 0x2e1b21385c26c926, 0x4d2c6dfc5ac42aed, 0x53380d139d95b3df,
        0x650a73548baf63de, 0x766a0abb3c77b2a8, 0x81c2c92e47edaee6, 0x92722c851482353b,
        0xa2bfe8a14cf10364, 0xa81a664bbc423001, 0xc24b8b70d0f89791, 0xc76c51a30654be30,
        0xd192e819d6ef5218, 0xd69906245565a910, 0xf40e35855771202a, 0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8, 0x1e376c085141ab53, 0x2748774cdf8eeb99, 0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63, 0x4ed8aa4ae3418acb, 0x5b9cca4f7763e373, 0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc, 0x78a5636f43172f60, 0x84c87814a1f0ab72, 0x8cc702081a6439ec,
        0x90befffa23631e28, 0xa4506cebde82bde9, 0xbef9a3f7b2c67915, 0xc67178f2e372532b,
        0xca273eceea26619c, 0xd186b8c721c0c207, 0xeada7dd6cde0eb1e, 0xf57d4f7fee6ed178,
        0x06f067aa72176fba, 0x0a637dc5a2c898a6, 0x113f9804bef90dae, 0x1b710b35131c471b,
        0x28db77f523047d84, 0x32caab7b40c72493, 0x3c9ebe0a15c9bebc, 0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6, 0x597f299cfc657e2a, 0x5fcb6fab3ad6faec, 0x6c44198c4a475817,
    ];
    let mut h: [u64; 8] = [
        0x6a09e667f3bcc908, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
        0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
    ];
    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut pad = Vec::with_capacity(data.len() + 144);
    pad.extend_from_slice(data);
    pad.push(0x80);
    while (pad.len() % 128) != 112 {
        pad.push(0);
    }
    pad.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in pad.chunks_exact(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            let o = i * 8;
            w[i] = u64::from_be_bytes([
                chunk[o], chunk[o + 1], chunk[o + 2], chunk[o + 3],
                chunk[o + 4], chunk[o + 5], chunk[o + 6], chunk[o + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g; g = f; f = e; e = d.wrapping_add(t1);
            d = c; c = b; b = a; a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a); h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c); h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e); h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g); h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 64];
    for i in 0..8 {
        out[i * 8..i * 8 + 8].copy_from_slice(&h[i].to_be_bytes());
    }
    to_hex(&out)
}

// 8. BLAKE2s-256 (RFC 7693)
fn hash_blake2s256(data: &[u8]) -> String {
    const IV: [u32; 8] = [
        0x6A09E667, 0xBB67AE85, 0x3C6EF372, 0xA54FF53A,
        0x510E527F, 0x9B05688C, 0x1F83D9AB, 0x5BE0CD19,
    ];
    const SIGMA: [[usize; 16]; 10] = [
        [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
        [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
        [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
        [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
        [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
        [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
        [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
        [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
        [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
    ];

    let mut h = IV;
    h[0] ^= 0x01010020; // fanout=1, depth=1, digest_len=32

    let compress = |h: &mut [u32; 8], block: &[u8; 64], t: u64, last: bool| {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([block[i * 4], block[i * 4 + 1], block[i * 4 + 2], block[i * 4 + 3]]);
        }
        let mut v = [0u32; 16];
        v[..8].copy_from_slice(h);
        v[8..16].copy_from_slice(&IV);
        v[12] ^= t as u32;
        v[13] ^= (t >> 32) as u32;
        if last {
            v[14] = !v[14];
        }
        let g = |v: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, x: u32, y: u32| {
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
            v[d] = (v[d] ^ v[a]).rotate_right(16);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(12);
            v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
            v[d] = (v[d] ^ v[a]).rotate_right(8);
            v[c] = v[c].wrapping_add(v[d]);
            v[b] = (v[b] ^ v[c]).rotate_right(7);
        };
        for r in 0..10 {
            let s = &SIGMA[r];
            g(&mut v, 0, 4, 8, 12, m[s[0]], m[s[1]]);
            g(&mut v, 1, 5, 9, 13, m[s[2]], m[s[3]]);
            g(&mut v, 2, 6, 10, 14, m[s[4]], m[s[5]]);
            g(&mut v, 3, 7, 11, 15, m[s[6]], m[s[7]]);
            g(&mut v, 0, 5, 10, 15, m[s[8]], m[s[9]]);
            g(&mut v, 1, 6, 11, 12, m[s[10]], m[s[11]]);
            g(&mut v, 2, 7, 8, 13, m[s[12]], m[s[13]]);
            g(&mut v, 3, 4, 9, 14, m[s[14]], m[s[15]]);
        }
        for i in 0..8 {
            h[i] ^= v[i] ^ v[i + 8];
        }
    };

    if data.is_empty() {
        compress(&mut h, &[0u8; 64], 0, true);
    } else {
        let mut offset = 0usize;
        while offset + 64 < data.len() {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[offset..offset + 64]);
            offset += 64;
            compress(&mut h, &blk, offset as u64, false);
        }
        let mut last_blk = [0u8; 64];
        let rem = data.len() - offset;
        last_blk[..rem].copy_from_slice(&data[offset..]);
        compress(&mut h, &last_blk, data.len() as u64, true);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_le_bytes());
    }
    to_hex(&out)
}

#[derive(Clone)]
struct HashSet {
    name: String,
    size_bytes: usize,
    elapsed_ms: u64,
    digests: [String; 8],
}

impl HashSet {
    fn compute(name: String, data: &[u8]) -> Self {
        let t0 = interrupts::ticks();
        let digests = [
            hash_crc32(data),
            hash_adler32(data),
            hash_fnv1a64(data),
            hash_md5(data),
            hash_sha1(data),
            hash_sha256(data),
            hash_sha512(data),
            hash_blake2s256(data),
        ];
        let dt = interrupts::ticks().saturating_sub(t0);
        let elapsed_ms = (dt * 1000) / interrupts::TIMER_HZ.max(1);
        Self {
            name,
            size_bytes: data.len(),
            elapsed_ms,
            digests,
        }
    }
}

// ============================================================================
// Application State
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActiveSlot {
    SlotA,
    SlotB,
}

struct HasherState {
    files: Vec<(String, usize)>,
    file_scroll: usize,
    active_slot: ActiveSlot,
    slot_a: Option<HashSet>,
    slot_b: Option<HashSet>,

    text_mode: bool,
    live_text: String,

    verify_input: String,
    verify_result: Option<(bool, String)>,

    left_split: Splitter,
    last_mouse_l: bool,
    last_mouse_r: bool,

    // Hitboxes
    file_list_rect: Button,
    copy_btns: [Button; 8],
    btn_slot_a: Button,
    btn_slot_b: Button,
    btn_clear_b: Button,
    btn_text_mode: Button,
    btn_paste_verify: Button,
    btn_quit: Button,

    toast: String,
    toast_until: u64,
}

static STATE: Mutex<Option<HasherState>> = Mutex::new(None);

fn show_toast(st: &mut HasherState, msg: String) {
    st.toast = msg;
    st.toast_until = interrupts::ticks() + interrupts::TIMER_HZ * 2;
}

fn scan_files() -> Vec<(String, usize)> {
    let mut f = ramfs::list();
    f.sort_by(|a, b| a.0.cmp(&b.0));
    f
}

fn load_into_slot(st: &mut HasherState, path: &str, slot: ActiveSlot) {
    let resolved = crate::shell::resolve_arns_path(path);
    let data = match ramfs::read(&resolved).or_else(|| ramfs::read(path)) {
        Some(d) => d,
        None => {
            show_toast(st, format!("Not found: {}", path));
            return;
        }
    };
    let hs = HashSet::compute(path.to_string(), &data);
    let msg = format!("Hashed {} ({} B, {} ms)", path, hs.size_bytes, hs.elapsed_ms);
    match slot {
        ActiveSlot::SlotA => st.slot_a = Some(hs),
        ActiveSlot::SlotB => st.slot_b = Some(hs),
    }
    st.text_mode = false;
    recheck_verify(st);
    show_toast(st, msg);
}

fn recheck_verify(st: &mut HasherState) {
    let needle = st.verify_input.trim().to_ascii_lowercase();
    if needle.is_empty() {
        st.verify_result = None;
        return;
    }
    if let Some(ref a) = st.slot_a {
        for (i, d) in a.digests.iter().enumerate() {
            if d == &needle {
                st.verify_result = Some((true, format!("VERIFIED MATCH: {}", ALGO_NAMES[i])));
                return;
            }
        }
        st.verify_result = Some((false, String::from("MISMATCH: Hash does not match Slot A")));
    } else {
        st.verify_result = None;
    }
}

fn paste_verify(st: &mut HasherState) {
    let clip = interrupts::clipboard_get();
    let clean: String = clip.trim().chars().filter(|c| !c.is_control()).take(128).collect();
    if clean.is_empty() {
        show_toast(st, String::from("Clipboard is empty"));
        return;
    }
    if st.text_mode {
        st.live_text.push_str(&clean);
        st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
        show_toast(st, format!("Pasted {} chars into Live Text", clean.len()));
    } else {
        st.verify_input = clean;
        recheck_verify(st);
        if let Some((ok, ref msg)) = st.verify_result {
            let toast_msg = if ok { msg.clone() } else { String::from("Hash mismatch!") };
            show_toast(st, toast_msg);
        }
    }
}

// ============================================================================
// Public Lifecycle
// ============================================================================

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(arg: &str) {
    let files = scan_files();
    let z = Button::new(0, 0, 0, 0);

    let mut st = HasherState {
        files,
        file_scroll: 0,
        active_slot: ActiveSlot::SlotA,
        slot_a: None,
        slot_b: None,
        text_mode: false,
        live_text: String::from("Hello ArnsOS!"),
        verify_input: String::new(),
        verify_result: None,
        left_split: Splitter::new(SplitAxis::Vertical, 240, 160, 420),
        last_mouse_l: false,
        last_mouse_r: false,
        file_list_rect: z,
        copy_btns: [z; 8],
        btn_slot_a: z,
        btn_slot_b: z,
        btn_clear_b: z,
        btn_text_mode: z,
        btn_paste_verify: z,
        btn_quit: z,
        toast: String::from("Click a file to hash (Right-Click = Slot B) | Ctrl+V = Verify Hash"),
        toast_until: interrupts::ticks() + interrupts::TIMER_HZ * 3,
    };

    let mut parts = arg.split_whitespace();
    if let Some(fa) = parts.next() {
        load_into_slot(&mut st, fa, ActiveSlot::SlotA);
        if let Some(fb) = parts.next() {
            load_into_slot(&mut st, fb, ActiveSlot::SlotB);
        }
    } else if let Some((first, _)) = st.files.first().cloned() {
        load_into_slot(&mut st, &first, ActiveSlot::SlotA);
    } else {
        st.text_mode = true;
        st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
    }

    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::SeqCst);
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::SeqCst);
    *STATE.lock() = None;
}

// ============================================================================
// Keyboard Input
// ============================================================================

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    match key {
        DecodedKey::RawKey(KeyCode::Escape) => {
            if st.text_mode {
                st.text_mode = false;
            } else {
                drop(guard);
                close_silent();
            }
            return;
        }
        DecodedKey::RawKey(KeyCode::Backspace) => {
            if st.text_mode {
                st.live_text.pop();
                st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
                recheck_verify(st);
            }
        }
        DecodedKey::Unicode(c) => {
            if c == '\x16' {
                // Ctrl+V: Paste & Verify (or paste into Live Text)
                paste_verify(st);
                return;
            }
            if st.text_mode {
                if c == '\x08' {
                    st.live_text.pop();
                } else if !c.is_control() && st.live_text.len() < 256 {
                    st.live_text.push(c);
                }
                st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
                recheck_verify(st);
                return;
            }
            match c {
                'q' | 'Q' => {
                    drop(guard);
                    close_silent();
                    return;
                }
                'a' | 'A' => st.active_slot = ActiveSlot::SlotA,
                'b' | 'B' => st.active_slot = ActiveSlot::SlotB,
                'x' | 'X' => {
                    st.slot_b = None;
                    st.verify_input.clear();
                    st.verify_result = None;
                }
                't' | 'T' => {
                    st.text_mode = true;
                    st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
                    recheck_verify(st);
                }
                '1'..='8' => {
                    let idx = (c as usize) - ('1' as usize);
                    if let Some(ref a) = st.slot_a {
                        interrupts::clipboard_set(&a.digests[idx]);
                        show_toast(st, format!("Copied {} to clipboard", ALGO_NAMES[idx]));
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

// ============================================================================
// Mouse & Update Loop
// ============================================================================

pub fn update() {
    if !is_active() {
        return;
    }

    let (fw, fh) = fb::dimensions();
    let (mx, my, buttons) = mouse::state_hd();
    let l_down = (buttons & 1) != 0;
    let r_down = (buttons & 2) != 0;
    let wheel = mouse::take_scroll();

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    let prev_l = st.last_mouse_l;
    let l_pressed = l_down && !prev_l;
    let r_pressed = r_down && !st.last_mouse_r;
    st.last_mouse_l = l_down;
    st.last_mouse_r = r_down;

    let body_top = TOP_H;
    let body_bot = fh.saturating_sub(BOT_H);
    let now_tick = interrupts::ticks();
    let dbl_ticks = interrupts::TIMER_HZ / 3;

    st.left_split.update(mx, my, l_down, prev_l, 0, fw, body_top, body_bot, now_tick, dbl_ticks);

    if l_pressed && !st.left_split.dragging {
        if st.btn_quit.hit(mx, my) {
            drop(guard);
            close_silent();
            return;
        } else if st.btn_slot_a.hit(mx, my) {
            st.active_slot = ActiveSlot::SlotA;
            st.text_mode = false;
        } else if st.btn_slot_b.hit(mx, my) {
            st.active_slot = ActiveSlot::SlotB;
            st.text_mode = false;
        } else if st.btn_clear_b.hit(mx, my) {
            st.slot_b = None;
            st.verify_input.clear();
            st.verify_result = None;
        } else if st.btn_text_mode.hit(mx, my) {
            st.text_mode = !st.text_mode;
            if st.text_mode {
                st.slot_a = Some(HashSet::compute(String::from("[Live Text]"), st.live_text.as_bytes()));
                recheck_verify(st);
            }
        } else if st.btn_paste_verify.hit(mx, my) {
            paste_verify(st);
        } else if st.file_list_rect.hit(mx, my) {
            let row_h = 20usize;
            let idx = st.file_scroll + ((my as usize).saturating_sub(st.file_list_rect.y)) / row_h;
            if idx < st.files.len() {
                let fname = st.files[idx].0.clone();
                let slot = st.active_slot;
                load_into_slot(st, &fname, slot);
            }
        } else {
            for i in 0..8 {
                if st.copy_btns[i].hit(mx, my) {
                    if let Some(ref a) = st.slot_a {
                        interrupts::clipboard_set(&a.digests[i]);
                        show_toast(st, format!("Copied {} digest to clipboard", ALGO_NAMES[i]));
                    }
                    break;
                }
            }
        }
    } else if r_pressed && st.file_list_rect.hit(mx, my) {
        // Right-click on any file loads it directly into Slot B for instant comparison!
        let row_h = 20usize;
        let idx = st.file_scroll + ((my as usize).saturating_sub(st.file_list_rect.y)) / row_h;
        if idx < st.files.len() {
            let fname = st.files[idx].0.clone();
            load_into_slot(st, &fname, ActiveSlot::SlotB);
        }
    }

    if wheel != 0 && st.file_list_rect.hit(mx, my) {
        if wheel > 0 {
            st.file_scroll = st.file_scroll.saturating_sub(3);
        } else {
            let max_s = st.files.len().saturating_sub(1);
            st.file_scroll = (st.file_scroll + 3).min(max_s);
        }
    }

    fb::with_fb(|f| {
        draw_ui(f, st, mx, my, now_tick);
        ui::draw_cursor(f, mx, my);
    });
}

// ============================================================================
// Rendering (`arns_ui` Tokyo Night Hash Studio)
// ============================================================================

fn fmt_size(b: usize) -> String {
    if b >= 1024 * 1024 {
        format!("{}.{:01} MiB", b / (1024 * 1024), (b % (1024 * 1024)) * 10 / (1024 * 1024))
    } else if b >= 1024 {
        format!("{}.{:01} KiB", b / 1024, (b % 1024) * 10 / 1024)
    } else {
        format!("{} B", b)
    }
}

fn draw_btn(c: &mut Framebuffer, r: Button, label: &str, active: bool, accent: Rgb, hover: bool) {
    let bg = if active { accent } else if hover { (52, 60, 88) } else { (34, 39, 58) };
    let fg = if active { (16, 18, 26) } else { (220, 226, 246) };
    let bc = if active { accent } else { (64, 72, 102) };
    c.fill_rect(r.x, r.y, r.w, r.h, bg.0, bg.1, bg.2);
    c.draw_rect_outline(r.x, r.y, r.w, r.h, bc.0, bc.1, bc.2);
    let tx = r.x + r.w.saturating_sub(label.len() * 8) / 2;
    let ty = r.y + r.h.saturating_sub(8) / 2;
    c.draw_text(tx.max(r.x + 2), ty, label, fg.0, fg.1, fg.2);
}

fn draw_ui(f: &mut Framebuffer, st: &mut HasherState, mx: i32, my: i32, now_tick: u64) {
    let fw = f.width();
    let fh = f.height();
    let cyan: Rgb = (125, 207, 255);
    let green: Rgb = (158, 206, 106);
    let gold: Rgb = (224, 175, 104);
    let red: Rgb = (247, 118, 142);
    let purple: Rgb = (187, 154, 247);

    f.fill_rect(0, 0, fw, fh, 16, 18, 28);

    // ---- Top Bar ----
    f.fill_rect(0, 0, fw, TOP_H, 24, 27, 42);
    f.fill_rect(0, TOP_H - 1, fw, 1, 52, 60, 88);

    f.fill_rect(10, 7, 22, 22, cyan.0, cyan.1, cyan.2);
    f.draw_text(17, 14, "#", 16, 18, 26);
    f.draw_text(40, 10, "ArnsHasher", cyan.0, cyan.1, cyan.2);
    f.draw_text(130, 10, "8-Algo Digest & Compare", purple.0, purple.1, purple.2);

    let mut bx = fw.saturating_sub(10);
    bx = bx.saturating_sub(48);
    st.btn_quit = Button::new(bx, 7, 48, 22);
    draw_btn(f, st.btn_quit, "Quit", false, red, st.btn_quit.hit(mx, my));

    bx = bx.saturating_sub(114);
    st.btn_paste_verify = Button::new(bx, 7, 108, 22);
    draw_btn(f, st.btn_paste_verify, "Paste Verify", false, green, st.btn_paste_verify.hit(mx, my));

    bx = bx.saturating_sub(92);
    st.btn_text_mode = Button::new(bx, 7, 86, 22);
    draw_btn(f, st.btn_text_mode, "Live Text", st.text_mode, gold, st.btn_text_mode.hit(mx, my));

    bx = bx.saturating_sub(74);
    st.btn_clear_b = Button::new(bx, 7, 68, 22);
    draw_btn(f, st.btn_clear_b, "Clear B", false, red, st.btn_clear_b.hit(mx, my));

    bx = bx.saturating_sub(68);
    st.btn_slot_b = Button::new(bx, 7, 62, 22);
    draw_btn(f, st.btn_slot_b, "Slot B", st.active_slot == ActiveSlot::SlotB, purple, st.btn_slot_b.hit(mx, my));

    bx = bx.saturating_sub(68);
    st.btn_slot_a = Button::new(bx, 7, 62, 22);
    draw_btn(f, st.btn_slot_a, "Slot A", st.active_slot == ActiveSlot::SlotA, cyan, st.btn_slot_a.hit(mx, my));

    // ---- Body Layout ----
    let body_y = TOP_H;
    let body_bot = fh.saturating_sub(BOT_H);
    let body_h = body_bot.saturating_sub(body_y);

    let left_w = st.left_split.pos(0, fw).clamp(180, (fw / 2).max(200));
    let main_x = left_w + 5;
    let main_w = fw.saturating_sub(main_x);

    // ---- Left File Browser ----
    f.fill_rect(0, body_y, left_w, body_h, 20, 23, 36);
    f.draw_text(10, body_y + 8, "FILES (ArnsFS)", cyan.0, cyan.1, cyan.2);
    f.draw_text(10, body_y + 20, "L-Click:Slot  R-Click:B", 122, 134, 168);
    f.fill_rect(8, body_y + 32, left_w.saturating_sub(16), 1, 48, 56, 84);

    let list_y = body_y + 38;
    let list_h = body_h.saturating_sub(44).max(20);
    st.file_list_rect = Button::new(6, list_y, left_w.saturating_sub(12), list_h);
    let row_h = 20usize;
    let visible = list_h / row_h;
    let max_c = (left_w.saturating_sub(24) / 8).max(4);

    for row in 0..visible {
        let idx = st.file_scroll + row;
        if idx >= st.files.len() {
            break;
        }
        let (ref name, _sz) = st.files[idx];
        let ry = list_y + row * row_h;
        let r = Button::new(6, ry, left_w.saturating_sub(12), row_h - 2);
        let is_a = st.slot_a.as_ref().map_or(false, |s| &s.name == name);
        let is_b = st.slot_b.as_ref().map_or(false, |s| &s.name == name);
        let hov = r.hit(mx, my);
        if is_a {
            f.fill_rect(r.x, r.y, r.w, r.h, 36, 52, 82);
            f.draw_rect_outline(r.x, r.y, r.w, r.h, cyan.0, cyan.1, cyan.2);
        } else if is_b {
            f.fill_rect(r.x, r.y, r.w, r.h, 52, 38, 78);
            f.draw_rect_outline(r.x, r.y, r.w, r.h, purple.0, purple.1, purple.2);
        } else if hov {
            f.fill_rect(r.x, r.y, r.w, r.h, 32, 37, 56);
        }
        let prefix = if is_a && is_b { "[AB] " } else if is_a { "[A] " } else if is_b { "[B] " } else { "" };
        let disp = format!("{}{}", prefix, name);
        let fg = if is_a { cyan } else if is_b { purple } else { (196, 204, 232) };
        f.draw_text(r.x + 5, r.y + 5, ui::trunc_str(&disp, max_c), fg.0, fg.1, fg.2);
    }

    st.left_split.draw(f, 0, fw, body_y, body_bot);

    // ---- Main Right Workspace ----
    let pad = 12usize;
    let cx = main_x + pad;
    let cw = main_w.saturating_sub(pad * 2);
    let mut cy = body_y + pad;

    // 1. Live Text input box (if text_mode) OR Dual-Slot Summary Header
    if st.text_mode {
        f.fill_rect(cx, cy, cw, 44, 26, 30, 48);
        f.draw_rect_outline(cx, cy, cw, 44, gold.0, gold.1, gold.2);
        f.draw_text(cx + 10, cy + 7, "LIVE TEXT INPUT (type to hash in real-time, Esc to exit):", gold.0, gold.1, gold.2);
        let shown = format!("{}_", st.live_text);
        f.draw_text(cx + 10, cy + 24, ui::trunc_str(&shown, cw.saturating_sub(24) / 8), 245, 248, 255);
        cy += 54;
    } else {
        let half_w = cw.saturating_sub(10) / 2;
        // Slot A Card
        f.fill_rect(cx, cy, half_w, 54, 22, 26, 40);
        f.draw_rect_outline(cx, cy, half_w, 54, cyan.0, cyan.1, cyan.2);
        f.fill_rect(cx, cy, 4, 54, cyan.0, cyan.1, cyan.2);
        f.draw_text(cx + 12, cy + 8, "SLOT A (PRIMARY)", cyan.0, cyan.1, cyan.2);
        if let Some(ref a) = st.slot_a {
            let mc = half_w.saturating_sub(20) / 8;
            f.draw_text(cx + 12, cy + 22, ui::trunc_str(&a.name, mc), 236, 242, 255);
            let sub = format!("{} | {} ms", fmt_size(a.size_bytes), a.elapsed_ms);
            f.draw_text(cx + 12, cy + 38, ui::trunc_str(&sub, mc), 150, 165, 200);
        } else {
            f.draw_text(cx + 12, cy + 26, "(Click a file on the left)", 120, 130, 160);
        }

        // Slot B Card
        let bx2 = cx + half_w + 10;
        f.fill_rect(bx2, cy, half_w, 54, 22, 26, 40);
        f.draw_rect_outline(bx2, cy, half_w, 54, purple.0, purple.1, purple.2);
        f.fill_rect(bx2, cy, 4, 54, purple.0, purple.1, purple.2);
        f.draw_text(bx2 + 12, cy + 8, "SLOT B (COMPARE)", purple.0, purple.1, purple.2);
        if let Some(ref b) = st.slot_b {
            let mc = half_w.saturating_sub(20) / 8;
            f.draw_text(bx2 + 12, cy + 22, ui::trunc_str(&b.name, mc), 236, 242, 255);
            let sub = format!("{} | {} ms", fmt_size(b.size_bytes), b.elapsed_ms);
            f.draw_text(bx2 + 12, cy + 38, ui::trunc_str(&sub, mc), 150, 165, 200);
        } else {
            f.draw_text(bx2 + 12, cy + 26, "(Right-click any file to compare)", 120, 130, 160);
        }
        cy += 64;
    }

    // 2. Comparison Verdict Banner (if Slot A & Slot B both loaded) OR Verify Result Banner
    if let (Some(a), Some(b)) = (&st.slot_a, &st.slot_b) {
        let all_match = a.digests == b.digests && a.size_bytes == b.size_bytes;
        let col = if all_match { green } else { red };
        let bg = if all_match { (20, 42, 28) } else { (48, 20, 28) };
        f.fill_rect(cx, cy, cw, 30, bg.0, bg.1, bg.2);
        f.draw_rect_outline(cx, cy, cw, 30, col.0, col.1, col.2);
        let verdict = if all_match {
            format!("IDENTICAL — All 8 cryptographic & checksum digests match! ({})", fmt_size(a.size_bytes))
        } else {
            format!("DIFFERENT — Files do NOT match! (A: {} vs B: {})", fmt_size(a.size_bytes), fmt_size(b.size_bytes))
        };
        f.draw_text(cx + 12, cy + 11, ui::trunc_str(&verdict, cw.saturating_sub(24) / 8), col.0, col.1, col.2);
        cy += 38;
    } else if let Some((ok, ref msg)) = st.verify_result {
        let col = if ok { green } else { red };
        let bg = if ok { (20, 42, 28) } else { (48, 20, 28) };
        f.fill_rect(cx, cy, cw, 30, bg.0, bg.1, bg.2);
        f.draw_rect_outline(cx, cy, cw, 30, col.0, col.1, col.2);
        let full = format!("{}  |  {}", msg, st.verify_input);
        f.draw_text(cx + 12, cy + 11, ui::trunc_str(&full, cw.saturating_sub(24) / 8), col.0, col.1, col.2);
        cy += 38;
    }

    // 3. The 8 Hash Rows Table
    let row_h = if st.slot_b.is_some() { 50usize } else { 42usize };
    for i in 0..8 {
        if cy + row_h > body_bot {
            break;
        }
        let is_match_b = match (&st.slot_a, &st.slot_b) {
            (Some(a), Some(b)) => Some(a.digests[i] == b.digests[i]),
            _ => None,
        };
        let border = match is_match_b {
            Some(true) => (52, 92, 62),
            Some(false) => (108, 46, 60),
            None => (46, 54, 80),
        };
        f.fill_rect(cx, cy, cw, row_h - 4, 22, 25, 38);
        f.draw_rect_outline(cx, cy, cw, row_h - 4, border.0, border.1, border.2);

        // Algo badge
        let badge_w = 104usize;
        f.fill_rect(cx + 4, cy + 4, badge_w, row_h - 12, 30, 35, 54);
        let num_lbl = format!("{}. {}", i + 1, ALGO_NAMES[i]);
        f.draw_text(cx + 8, cy + 12, ui::trunc_str(&num_lbl, 12), gold.0, gold.1, gold.2);

        // Copy button on right
        let cbtn = Button::new(cx + cw.saturating_sub(56), cy + 7, 48, 22);
        st.copy_btns[i] = cbtn;
        draw_btn(f, cbtn, "Copy", false, cyan, cbtn.hit(mx, my));

        // Digest text(s)
        let dx = cx + badge_w + 12;
        let max_d = cw.saturating_sub(badge_w + 78) / 8;
        if let Some(ref a) = st.slot_a {
            let d_col = match is_match_b {
                Some(true) => green,
                Some(false) => cyan,
                None => (224, 232, 252),
            };
            let y_a = if st.slot_b.is_some() { cy + 8 } else { cy + 14 };
            f.draw_text(dx, y_a, ui::trunc_str(&a.digests[i], max_d), d_col.0, d_col.1, d_col.2);
        }
        if let Some(ref b) = st.slot_b {
            let b_col = if is_match_b == Some(true) { green } else { red };
            f.draw_text(dx, cy + 25, ui::trunc_str(&b.digests[i], max_d), b_col.0, b_col.1, b_col.2);
        }

        cy += row_h;
    }

    // ---- Bottom Bar ----
    let by = fh.saturating_sub(BOT_H);
    f.fill_rect(0, by, fw, BOT_H, 24, 27, 42);
    f.fill_rect(0, by, fw, 1, 52, 60, 88);
    let foot = if now_tick < st.toast_until && !st.toast.is_empty() {
        st.toast.as_str()
    } else {
        "1-8:Copy Digest  A/B:Slot  T:Live Text  Ctrl+V:Paste & Verify  X:Clear B  Esc:Quit"
    };
    let col = if now_tick < st.toast_until { green } else { cyan };
    f.draw_text(10, by + 8, ui::trunc_str(foot, fw.saturating_sub(20) / 8), col.0, col.1, col.2);
}
