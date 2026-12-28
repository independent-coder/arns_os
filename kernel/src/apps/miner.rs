//! ArnsMiner — Pure-Rust `#![no_std]` Multi-Core (SMP) Bitcoin SHA-256d Miner
//!
//! Features:
//! - True Bitcoin double-SHA256 (`SHA256(SHA256(80-byte header))`) with Midstate optimization
//! - Multi-core SMP parallel mining (`crate::smp::parallel_for`) across all online CPU cores
//! - 3 Modes:
//!   1. `Solo Local`   : Mines a real Bitcoin-format local chain with adjustable difficulty (16..28 bits)
//!   2. `Genesis #0`   : Live verification of Satoshi Nakamoto's real Jan 3, 2009 Genesis Block
//!   3. `Stratum Pool` : Real non-blocking Stratum v1 TCP client (`solo.ckpool.org:3333` or custom pool)
//! - HD Tokyo Night + Bitcoin Gold `arns_ui` dashboard with live MH/s graph, SMP core bars,
//!   80-byte block header hex inspector, best hash tracker, and live event log.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::net::{
    dns_resolve, handle_arp, nic_is_present, nic_recv, send_tcp_segment, ETHERTYPE_ARP,
    ETHERTYPE_IPV4, IP_PROTO_TCP,
};
use crate::ui::{self, Button, Canvas, Rgb};
use crate::{interrupts, mouse, rtc, smp};

const TOP_H: usize = 36;
const BOT_H: usize = 24;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STRATUM_NET_ACTIVE: AtomicBool = AtomicBool::new(false);

/// True while ArnsMiner owns the NIC for Stratum TCP so background `services::poll()` doesn't steal packets.
pub fn uses_net() -> bool {
    ACTIVE.load(Ordering::Relaxed) && STRATUM_NET_ACTIVE.load(Ordering::Relaxed)
}

// ============================================================================
// Pure-Rust SHA-256 + Bitcoin Midstate Double-SHA256 Engine
// ============================================================================

const SHA256_H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
    0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ShaBackend {
    ShaNi,
    Avx2x8,
    Scalar,
}

pub fn detect_sha_backend() -> ShaBackend {
    let max_leaf = core::arch::x86_64::__cpuid(0).eax;
    let leaf1 = core::arch::x86_64::__cpuid(1);
    let has_ssse3 = (leaf1.ecx & (1 << 9)) != 0;
    let has_sse41 = (leaf1.ecx & (1 << 19)) != 0;
    let has_osxsave = (leaf1.ecx & (1 << 27)) != 0;
    if max_leaf >= 7 {
        let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
        let has_sha = (leaf7.ebx & (1 << 29)) != 0;
        let has_avx2 = (leaf7.ebx & (1 << 5)) != 0;
        if has_sha && has_sse41 && has_ssse3 {
            return ShaBackend::ShaNi;
        }
        if has_avx2 && has_osxsave {
            return ShaBackend::Avx2x8;
        }
    }
    ShaBackend::Scalar
}

pub fn sha256_backend_name() -> &'static str {
    match detect_sha_backend() {
        ShaBackend::ShaNi => "SHA-NI HW",
        ShaBackend::Avx2x8 => "AVX2 8-WAY",
        ShaBackend::Scalar => "SCALAR",
    }
}

/// Hardware-accelerated SHA-256 compression using Intel/AMD SHA-NI instructions.
#[target_feature(enable = "sha,sse4.1,ssse3")]
unsafe fn sha256_compress_shani(state: &mut [u32; 8], w0: &[u32; 16]) {
    use core::arch::x86_64::*;

    // State layout expected by SHA256RNDS2:
    //   abef = [a, b, e, f] (lanes 3, 2, 1, 0)
    //   cdgh = [c, d, g, h] (lanes 3, 2, 1, 0)
    let abef_save = _mm_set_epi32(
        state[0] as i32,
        state[1] as i32,
        state[4] as i32,
        state[5] as i32,
    );
    let cdgh_save = _mm_set_epi32(
        state[2] as i32,
        state[3] as i32,
        state[6] as i32,
        state[7] as i32,
    );
    let mut abef = abef_save;
    let mut cdgh = cdgh_save;

    let mut m0 = _mm_set_epi32(w0[3] as i32, w0[2] as i32, w0[1] as i32, w0[0] as i32);
    let mut m1 = _mm_set_epi32(w0[7] as i32, w0[6] as i32, w0[5] as i32, w0[4] as i32);
    let mut m2 = _mm_set_epi32(w0[11] as i32, w0[10] as i32, w0[9] as i32, w0[8] as i32);
    let mut m3 = _mm_set_epi32(w0[15] as i32, w0[14] as i32, w0[13] as i32, w0[12] as i32);

    macro_rules! kvec {
        ($i:expr) => {
            _mm_set_epi32(
                SHA256_K[$i + 3] as i32,
                SHA256_K[$i + 2] as i32,
                SHA256_K[$i + 1] as i32,
                SHA256_K[$i] as i32,
            )
        };
    }

    macro_rules! rounds4 {
        ($msg:expr, $kidx:expr) => {{
            let wk = _mm_add_epi32($msg, kvec!($kidx));
            cdgh = _mm_sha256rnds2_epu32(cdgh, abef, wk);
            let wk_hi = _mm_shuffle_epi32::<0x0E>(wk);
            abef = _mm_sha256rnds2_epu32(abef, cdgh, wk_hi);
        }};
    }

    macro_rules! sched4 {
        ($a:ident, $b:ident, $c:ident, $d:ident) => {{
            $a = _mm_sha256msg1_epu32($a, $b);
            let tmp = _mm_alignr_epi8::<4>($d, $c);
            $a = _mm_add_epi32($a, tmp);
            $a = _mm_sha256msg2_epu32($a, $d);
        }};
    }

    // Rounds 0..16
    rounds4!(m0, 0);
    rounds4!(m1, 4);
    rounds4!(m2, 8);
    rounds4!(m3, 12);

    // Rounds 16..32
    sched4!(m0, m1, m2, m3);
    rounds4!(m0, 16);
    sched4!(m1, m2, m3, m0);
    rounds4!(m1, 20);
    sched4!(m2, m3, m0, m1);
    rounds4!(m2, 24);
    sched4!(m3, m0, m1, m2);
    rounds4!(m3, 28);

    // Rounds 32..48
    sched4!(m0, m1, m2, m3);
    rounds4!(m0, 32);
    sched4!(m1, m2, m3, m0);
    rounds4!(m1, 36);
    sched4!(m2, m3, m0, m1);
    rounds4!(m2, 40);
    sched4!(m3, m0, m1, m2);
    rounds4!(m3, 44);

    // Rounds 48..64
    sched4!(m0, m1, m2, m3);
    rounds4!(m0, 48);
    sched4!(m1, m2, m3, m0);
    rounds4!(m1, 52);
    sched4!(m2, m3, m0, m1);
    rounds4!(m2, 56);
    sched4!(m3, m0, m1, m2);
    rounds4!(m3, 60);

    abef = _mm_add_epi32(abef, abef_save);
    cdgh = _mm_add_epi32(cdgh, cdgh_save);

    let mut abef_arr = [0u32; 4];
    let mut cdgh_arr = [0u32; 4];
    unsafe {
        _mm_storeu_si128(abef_arr.as_mut_ptr() as *mut __m128i, abef);
        _mm_storeu_si128(cdgh_arr.as_mut_ptr() as *mut __m128i, cdgh);
    }

    state[0] = abef_arr[3];
    state[1] = abef_arr[2];
    state[2] = cdgh_arr[3];
    state[3] = cdgh_arr[2];
    state[4] = abef_arr[1];
    state[5] = abef_arr[0];
    state[6] = cdgh_arr[1];
    state[7] = cdgh_arr[0];
}

#[target_feature(enable = "sha,sse4.1,ssse3")]
unsafe fn sha256d_midstate_shani(midstate: &[u32; 8], tail3: &[u32; 3], nonce_le: u32) -> [u32; 8] {
    let mut s1 = *midstate;
    let w1: [u32; 16] = [
        tail3[0],
        tail3[1],
        tail3[2],
        nonce_le.swap_bytes(),
        0x8000_0000,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        640,
    ];
    unsafe { sha256_compress_shani(&mut s1, &w1) };

    let mut s2 = SHA256_H0;
    let w2: [u32; 16] = [
        s1[0], s1[1], s1[2], s1[3], s1[4], s1[5], s1[6], s1[7],
        0x8000_0000,
        0, 0, 0, 0, 0, 0,
        256,
    ];
    unsafe { sha256_compress_shani(&mut s2, &w2) };
    s2
}

/// AVX2 8-way SIMD SHA-256 compression (computes 8 independent hashes simultaneously!).
#[target_feature(enable = "avx2")]
unsafe fn sha256_compress_avx2_8x(state: &mut [core::arch::x86_64::__m256i; 8], w0: &[core::arch::x86_64::__m256i; 16]) {
    use core::arch::x86_64::*;

    #[inline(always)]
    #[target_feature(enable = "avx2")]
    unsafe fn rotr<const K: i32, const RK: i32>(x: __m256i) -> __m256i {
        _mm256_or_si256(_mm256_srli_epi32::<K>(x), _mm256_slli_epi32::<RK>(x))
    }

    let mut w = [_mm256_setzero_si256(); 64];
    w[..16].copy_from_slice(w0);
    unsafe {
        for i in 16..64 {
            let w15 = w[i - 15];
            let s0 = _mm256_xor_si256(
                _mm256_xor_si256(rotr::<7, 25>(w15), rotr::<18, 14>(w15)),
                _mm256_srli_epi32::<3>(w15),
            );
            let w2 = w[i - 2];
            let s1 = _mm256_xor_si256(
                _mm256_xor_si256(rotr::<17, 15>(w2), rotr::<19, 13>(w2)),
                _mm256_srli_epi32::<10>(w2),
            );
            w[i] = _mm256_add_epi32(
                _mm256_add_epi32(w[i - 16], s0),
                _mm256_add_epi32(w[i - 7], s1),
            );
        }

        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];

        for i in 0..64 {
            let s1 = _mm256_xor_si256(
                _mm256_xor_si256(rotr::<6, 26>(e), rotr::<11, 21>(e)),
                rotr::<25, 7>(e),
            );
            let ch = _mm256_xor_si256(_mm256_and_si256(e, f), _mm256_andnot_si256(e, g));
            let k_vec = _mm256_set1_epi32(SHA256_K[i] as i32);
            let t1 = _mm256_add_epi32(
                _mm256_add_epi32(_mm256_add_epi32(h, s1), ch),
                _mm256_add_epi32(k_vec, w[i]),
            );

            let s0 = _mm256_xor_si256(
                _mm256_xor_si256(rotr::<2, 30>(a), rotr::<13, 19>(a)),
                rotr::<22, 10>(a),
            );
            let maj = _mm256_xor_si256(
                _mm256_xor_si256(_mm256_and_si256(a, b), _mm256_and_si256(a, c)),
                _mm256_and_si256(b, c),
            );
            let t2 = _mm256_add_epi32(s0, maj);

            h = g;
            g = f;
            f = e;
            e = _mm256_add_epi32(d, t1);
            d = c;
            c = b;
            b = a;
            a = _mm256_add_epi32(t1, t2);
        }

        state[0] = _mm256_add_epi32(state[0], a);
        state[1] = _mm256_add_epi32(state[1], b);
        state[2] = _mm256_add_epi32(state[2], c);
        state[3] = _mm256_add_epi32(state[3], d);
        state[4] = _mm256_add_epi32(state[4], e);
        state[5] = _mm256_add_epi32(state[5], f);
        state[6] = _mm256_add_epi32(state[6], g);
        state[7] = _mm256_add_epi32(state[7], h);
    }
}

/// Evaluate 8 consecutive nonces `[base_nonce .. base_nonce + 7]` in parallel with AVX2!
/// Returns `(s2_word7_per_lane, s2_word6_per_lane)` where `word7.swap_bytes()` is the MSB 32 bits
/// of the Bitcoin display hash (allowing O(1) rejection of 99.99% of nonces).
#[target_feature(enable = "avx2")]
unsafe fn sha256d_midstate_avx2_8x(
    midstate: &[u32; 8],
    tail3: &[u32; 3],
    base_nonce: u32,
) -> ([u32; 8], [u32; 8]) {
    use core::arch::x86_64::*;

    let zero = _mm256_setzero_si256();
    let mut s1 = [
        _mm256_set1_epi32(midstate[0] as i32),
        _mm256_set1_epi32(midstate[1] as i32),
        _mm256_set1_epi32(midstate[2] as i32),
        _mm256_set1_epi32(midstate[3] as i32),
        _mm256_set1_epi32(midstate[4] as i32),
        _mm256_set1_epi32(midstate[5] as i32),
        _mm256_set1_epi32(midstate[6] as i32),
        _mm256_set1_epi32(midstate[7] as i32),
    ];

    let nonces_be = _mm256_setr_epi32(
        base_nonce.wrapping_add(0).swap_bytes() as i32,
        base_nonce.wrapping_add(1).swap_bytes() as i32,
        base_nonce.wrapping_add(2).swap_bytes() as i32,
        base_nonce.wrapping_add(3).swap_bytes() as i32,
        base_nonce.wrapping_add(4).swap_bytes() as i32,
        base_nonce.wrapping_add(5).swap_bytes() as i32,
        base_nonce.wrapping_add(6).swap_bytes() as i32,
        base_nonce.wrapping_add(7).swap_bytes() as i32,
    );

    let w1: [__m256i; 16] = [
        _mm256_set1_epi32(tail3[0] as i32),
        _mm256_set1_epi32(tail3[1] as i32),
        _mm256_set1_epi32(tail3[2] as i32),
        nonces_be,
        _mm256_set1_epi32(0x8000_0000u32 as i32),
        zero, zero, zero, zero, zero, zero, zero, zero, zero, zero,
        _mm256_set1_epi32(640),
    ];
    unsafe { sha256_compress_avx2_8x(&mut s1, &w1) };

    let mut s2 = [
        _mm256_set1_epi32(SHA256_H0[0] as i32),
        _mm256_set1_epi32(SHA256_H0[1] as i32),
        _mm256_set1_epi32(SHA256_H0[2] as i32),
        _mm256_set1_epi32(SHA256_H0[3] as i32),
        _mm256_set1_epi32(SHA256_H0[4] as i32),
        _mm256_set1_epi32(SHA256_H0[5] as i32),
        _mm256_set1_epi32(SHA256_H0[6] as i32),
        _mm256_set1_epi32(SHA256_H0[7] as i32),
    ];
    let w2: [__m256i; 16] = [
        s1[0], s1[1], s1[2], s1[3], s1[4], s1[5], s1[6], s1[7],
        _mm256_set1_epi32(0x8000_0000u32 as i32),
        zero, zero, zero, zero, zero, zero,
        _mm256_set1_epi32(256),
    ];
    unsafe { sha256_compress_avx2_8x(&mut s2, &w2) };

    let mut w7 = [0u32; 8];
    let mut w6 = [0u32; 8];
    unsafe {
        _mm256_storeu_si256(w7.as_mut_ptr() as *mut __m256i, s2[7]);
        _mm256_storeu_si256(w6.as_mut_ptr() as *mut __m256i, s2[6]);
    }
    (w7, w6)
}

/// Public multi-core hardware-accelerated SHA-256d benchmark (used by `crunch sha256`).
/// Returns `(hashes_computed, elapsed_ticks, rdtsc_cycles, backend_name, genesis_ok)`.
pub fn bench_sha256d_smp(total_hashes: u64) -> (u64, u64, u64, &'static str, bool) {
    let backend = detect_sha_backend();
    let backend_name = sha256_backend_name();
    let hdr = satoshi_genesis_header();
    let (mid, tail3) = compute_midstate(&hdr);

    // Self-check against real Satoshi Genesis #0 nonce = 2083236893 (0x7c2bac1d)
    let genesis_nonce: u32 = 2_083_236_893;
    let check_words = match backend {
        ShaBackend::ShaNi => unsafe { sha256d_midstate_shani(&mid, &tail3, genesis_nonce) },
        ShaBackend::Avx2x8 => {
            let (w7, _) = unsafe { sha256d_midstate_avx2_8x(&mid, &tail3, genesis_nonce) };
            let mut sc = sha256d_midstate(&mid, &tail3, genesis_nonce);
            if w7[0] != sc[7] {
                sc[7] = 0xFFFF_FFFF; // force mismatch if AVX2 lane 0 differs
            }
            sc
        }
        ShaBackend::Scalar => sha256d_midstate(&mid, &tail3, genesis_nonce),
    };
    let genesis_ok = leading_zero_bits_btc(&check_words) >= 32;

    let cores = smp::online_cpus().clamp(1, 16);
    let chunk: u32 = 8192;
    let chunks = ((total_hashes / chunk as u64) as usize).max(cores * 2);
    let actual_hashes = (chunks as u64) * (chunk as u64);

    let sink = AtomicU64::new(0);
    let t0 = interrupts::ticks();
    let c0 = unsafe { core::arch::x86_64::_rdtsc() };

    smp::parallel_for(chunks, |c_start, c_end| {
        let mut acc = 0u64;
        for cidx in c_start..c_end {
            let start_n = (cidx as u32).wrapping_mul(chunk);
            match backend {
                ShaBackend::ShaNi => {
                    for k in 0..chunk {
                        let h = unsafe { sha256d_midstate_shani(&mid, &tail3, start_n.wrapping_add(k)) };
                        acc ^= h[7] as u64;
                    }
                }
                ShaBackend::Avx2x8 => {
                    let mut k = 0u32;
                    while k + 8 <= chunk {
                        let (w7, _) = unsafe { sha256d_midstate_avx2_8x(&mid, &tail3, start_n.wrapping_add(k)) };
                        acc ^= (w7[0] ^ w7[1] ^ w7[2] ^ w7[3] ^ w7[4] ^ w7[5] ^ w7[6] ^ w7[7]) as u64;
                        k += 8;
                    }
                }
                ShaBackend::Scalar => {
                    for k in 0..chunk {
                        let h = sha256d_midstate(&mid, &tail3, start_n.wrapping_add(k));
                        acc ^= h[7] as u64;
                    }
                }
            }
        }
        sink.fetch_xor(acc, Ordering::Relaxed);
    });

    let cycles = unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(c0);
    let dt = interrupts::ticks().saturating_sub(t0).max(1);
    let _ = sink.load(Ordering::Relaxed);
    (actual_hashes, dt, cycles, backend_name, genesis_ok)
}

#[inline(always)]
fn sha256_compress(state: &mut [u32; 8], w0: &[u32; 16]) {
    let mut w = [0u32; 64];
    w[..16].copy_from_slice(w0);
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut state = SHA256_H0;
    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 16];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        sha256_compress(&mut state, &w);
    }

    let mut out = [0u8; 32];
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&state[i].to_be_bytes());
    }
    out
}

fn sha256d_bytes(data: &[u8]) -> [u8; 32] {
    let first = sha256_bytes(data);
    sha256_bytes(&first)
}

/// Precompute SHA-256 midstate from the first 64 bytes of an 80-byte Bitcoin header.
fn compute_midstate(header: &[u8; 80]) -> ([u32; 8], [u32; 3]) {
    let mut state = SHA256_H0;
    let mut w = [0u32; 16];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            header[i * 4],
            header[i * 4 + 1],
            header[i * 4 + 2],
            header[i * 4 + 3],
        ]);
    }
    sha256_compress(&mut state, &w);
    let tail3 = [
        u32::from_be_bytes([header[64], header[65], header[66], header[67]]),
        u32::from_be_bytes([header[68], header[69], header[70], header[71]]),
        u32::from_be_bytes([header[72], header[73], header[74], header[75]]),
    ];
    (state, tail3)
}

/// Fast midstate Bitcoin double-SHA256 for a candidate 32-bit little-endian nonce.
/// Returns the 32-byte raw hash (Bitcoin display order is reversed).
#[inline(always)]
fn sha256d_midstate(midstate: &[u32; 8], tail3: &[u32; 3], nonce_le: u32) -> [u32; 8] {
    // Pass 1 (bytes 64..80 + padding for 80-byte = 640-bit message)
    let mut s1 = *midstate;
    let w1: [u32; 16] = [
        tail3[0],
        tail3[1],
        tail3[2],
        nonce_le.swap_bytes(), // Header stores nonce LE; SHA-256 reads words BE
        0x8000_0000,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        640, // 80 * 8 bits
    ];
    sha256_compress(&mut s1, &w1);

    // Pass 2 (32-byte = 256-bit digest + padding)
    let mut s2 = SHA256_H0;
    let w2: [u32; 16] = [
        s1[0], s1[1], s1[2], s1[3], s1[4], s1[5], s1[6], s1[7],
        0x8000_0000,
        0, 0, 0, 0, 0, 0,
        256, // 32 * 8 bits
    ];
    sha256_compress(&mut s2, &w2);
    s2
}

/// Count leading zero bits in Bitcoin display order (MSB of byte 31 down to byte 0).
#[inline(always)]
fn leading_zero_bits_btc(words: &[u32; 8]) -> u32 {
    let mut zeros = 0u32;
    for i in (0..8).rev() {
        let rev_w = words[i].swap_bytes();
        if rev_w == 0 {
            zeros += 32;
        } else {
            zeros += rev_w.leading_zeros();
            break;
        }
    }
    zeros
}

fn words_to_btc_hex(words: &[u32; 8]) -> String {
    let mut raw = [0u8; 32];
    for i in 0..8 {
        raw[i * 4..i * 4 + 4].copy_from_slice(&words[i].to_be_bytes());
    }
    let mut s = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in raw.iter().rev() {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

fn hex_to_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = match b[i] {
            b'0'..=b'9' => b[i] - b'0',
            b'a'..=b'f' => b[i] - b'a' + 10,
            b'A'..=b'F' => b[i] - b'A' + 10,
            _ => 0,
        };
        let lo = match b[i + 1] {
            b'0'..=b'9' => b[i + 1] - b'0',
            b'a'..=b'f' => b[i + 1] - b'a' + 10,
            b'A'..=b'F' => b[i + 1] - b'A' + 10,
            _ => 0,
        };
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

/// Real Satoshi Nakamoto Genesis Block #0 (Jan 3, 2009 18:15:05 UTC).
/// Real nonce = 2083236893 (0x7c2bac1d) -> 000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f
fn satoshi_genesis_header() -> [u8; 80] {
    let mut hdr = [0u8; 80];
    // Version = 1 (LE)
    hdr[0..4].copy_from_slice(&1u32.to_le_bytes());
    // Prev block hash = 32 zero bytes (hdr[4..36])
    // Merkle root (internal byte order = reversed display hex)
    let merkle_disp = hex_to_bytes("4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b");
    for i in 0..32 {
        hdr[36 + i] = merkle_disp[31 - i];
    }
    // Timestamp = 1231006505 (0x495fab29)
    hdr[68..72].copy_from_slice(&1231006505u32.to_le_bytes());
    // Bits = 0x1d00ffff
    hdr[72..76].copy_from_slice(&0x1d00ffffu32.to_le_bytes());
    // Nonce starts near 2083236893 so user sees live mining hit the exact historic block!
    hdr[76..80].copy_from_slice(&2083236893u32.to_le_bytes());
    hdr
}

fn build_local_header(height: u64, prev_hash_raw: &[u8; 32], diff_bits: u32) -> [u8; 80] {
    let mut hdr = [0u8; 80];
    hdr[0..4].copy_from_slice(&0x2000_0000u32.to_le_bytes()); // BIP9 version
    hdr[4..36].copy_from_slice(prev_hash_raw);
    let coinbase = format!("ArnsOS v1.5.0 Bare-Metal Miner | Block #{}", height);
    let merkle = sha256d_bytes(coinbase.as_bytes());
    hdr[36..68].copy_from_slice(&merkle);
    let dt = rtc::read_datetime();
    let ts: u32 = ((dt.year as u32).saturating_sub(1970)) * 31_536_000
        + (dt.month as u32) * 2_592_000
        + (dt.day as u32) * 86_400
        + (dt.hour as u32) * 3_600
        + (dt.minute as u32) * 60
        + (dt.second as u32);
    hdr[68..72].copy_from_slice(&ts.to_le_bytes());
    let bits: u32 = 0x1f00_ffffu32.saturating_sub(diff_bits << 16);
    hdr[72..76].copy_from_slice(&bits.to_le_bytes());
    hdr
}

// ============================================================================
// Non-Blocking Stratum v1 TCP Client (for real pool solo lottery mining)
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum StratumPhase {
    Idle,
    Connecting,
    Subscribed,
    Mining,
    Error,
}

impl StratumPhase {
    fn label(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Connecting => "CONNECTING",
            Self::Subscribed => "AUTHORIZING",
            Self::Mining => "POOL LIVE",
            Self::Error => "NET ERROR",
        }
    }
}

struct StratumClient {
    host: String,
    port: u16,
    wallet: String,
    phase: StratumPhase,
    dst_ip: [u8; 4],
    src_port: u16,
    seq: u32,
    ack: u32,
    rx_line: String,
    extranonce1: String,
    #[allow(dead_code)]
    extranonce2_size: usize,
    job_id: String,
    ntime_hex: String,
    pool_diff_bits: u32,
    shares_sent: u32,
    shares_accepted: u32,
    last_rx_tick: u64,
}

impl StratumClient {
    fn new(host: String, port: u16, wallet: String) -> Self {
        Self {
            host,
            port,
            wallet,
            phase: StratumPhase::Idle,
            dst_ip: [0; 4],
            src_port: 0,
            seq: 0,
            ack: 0,
            rx_line: String::new(),
            extranonce1: String::new(),
            extranonce2_size: 4,
            job_id: String::new(),
            ntime_hex: String::new(),
            pool_diff_bits: 24,
            shares_sent: 0,
            shares_accepted: 0,
            last_rx_tick: 0,
        }
    }

    fn connect(&mut self, logs: &mut VecDeque<(String, Rgb)>) {
        if !nic_is_present() {
            self.phase = StratumPhase::Error;
            push_log(logs, String::from("Stratum: No Ethernet NIC detected"), (247, 118, 142));
            return;
        }
        push_log(logs, format!("Stratum: Resolving {}...", self.host), (125, 207, 255));
        let Some(ip) = dns_resolve(&self.host) else {
            self.phase = StratumPhase::Error;
            push_log(logs, format!("Stratum: DNS failed for {}", self.host), (247, 118, 142));
            return;
        };
        self.dst_ip = ip;
        let tsc = unsafe { core::arch::x86_64::_rdtsc() };
        self.src_port = 50000 + ((tsc as u16) % 12000);
        self.seq = 0x4254_4300 ^ (tsc as u32);
        self.ack = 0;
        self.rx_line.clear();

        if !send_tcp_segment(self.dst_ip, self.src_port, self.port, self.seq, 0, 0x02, &[]) {
            self.phase = StratumPhase::Error;
            STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
            push_log(logs, String::from("Stratum: TCP SYN failed"), (247, 118, 142));
            return;
        }
        STRATUM_NET_ACTIVE.store(true, Ordering::SeqCst);
        self.phase = StratumPhase::Connecting;
        self.last_rx_tick = interrupts::ticks();
        push_log(
            logs,
            format!("Stratum: SYN -> {}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], self.port),
            (224, 175, 104),
        );
    }

    fn send_json(&mut self, line: &str) {
        let bytes = line.as_bytes();
        if send_tcp_segment(self.dst_ip, self.src_port, self.port, self.seq, self.ack, 0x18, bytes) {
            self.seq = self.seq.wrapping_add(bytes.len() as u32);
        }
    }

    fn poll(&mut self, logs: &mut VecDeque<(String, Rgb)>) -> Option<[u8; 80]> {
        if matches!(self.phase, StratumPhase::Idle | StratumPhase::Error) {
            return None;
        }
        let mut new_header: Option<[u8; 80]> = None;
        let mut buf = [0u8; 2048];
        for _ in 0..8 {
            let Some(len) = nic_recv(&mut buf) else { break; };
            if len < 14 {
                continue;
            }
            let et = u16::from_be_bytes([buf[12], buf[13]]);
            if et == ETHERTYPE_ARP {
                handle_arp(&buf[14..len]);
                continue;
            }
            if et != ETHERTYPE_IPV4 || len < 34 {
                continue;
            }
            let ip_raw = &buf[14..len];
            let ihl = ((ip_raw[0] & 0x0F) as usize) * 4;
            let ip_total = u16::from_be_bytes([ip_raw[2], ip_raw[3]]) as usize;
            let ip = &ip_raw[..ip_total.min(ip_raw.len())];
            if ip.len() < ihl + 20 || ip[9] != IP_PROTO_TCP {
                continue;
            }
            if ip[12..16] != self.dst_ip {
                continue;
            }
            let tcp = &ip[ihl..];
            let sp = u16::from_be_bytes([tcp[0], tcp[1]]);
            let dp = u16::from_be_bytes([tcp[2], tcp[3]]);
            if sp != self.port || dp != self.src_port {
                continue;
            }
            let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
            let doff = ((tcp[12] >> 4) as usize) * 4;
            let flags = tcp[13];
            self.last_rx_tick = interrupts::ticks();

            if self.phase == StratumPhase::Connecting && (flags & 0x12) == 0x12 {
                // SYN-ACK received!
                self.seq = self.seq.wrapping_add(1);
                self.ack = seq.wrapping_add(1);
                send_tcp_segment(self.dst_ip, self.src_port, self.port, self.seq, self.ack, 0x10, &[]);
                self.phase = StratumPhase::Subscribed;
                push_log(logs, String::from("Stratum: Connected! Sending subscribe..."), (158, 206, 106));
                self.send_json("{\"id\":1,\"method\":\"mining.subscribe\",\"params\":[\"ArnsMiner/1.5\"]}\n");
                let auth = format!(
                    "{{\"id\":2,\"method\":\"mining.authorize\",\"params\":[\"{}\",\"x\"]}}\n",
                    self.wallet
                );
                self.send_json(&auth);
                continue;
            }

            if (flags & 0x05) != 0 {
                // RST or FIN
                self.phase = StratumPhase::Error;
                STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
                push_log(logs, String::from("Stratum: Pool closed connection"), (247, 118, 142));
                break;
            }

            if tcp.len() > doff {
                let payload = &tcp[doff..];
                self.ack = seq.wrapping_add(payload.len() as u32);
                send_tcp_segment(self.dst_ip, self.src_port, self.port, self.seq, self.ack, 0x10, &[]);
                for &b in payload {
                    if b == b'\n' {
                        let line = core::mem::take(&mut self.rx_line);
                        if let Some(h) = self.handle_json_line(&line, logs) {
                            new_header = Some(h);
                        }
                    } else if self.rx_line.len() < 4096 {
                        self.rx_line.push(b as char);
                    }
                }
            }
        }
        new_header
    }

    fn handle_json_line(&mut self, line: &str, logs: &mut VecDeque<(String, Rgb)>) -> Option<[u8; 80]> {
        if line.contains("\"id\":1") && line.contains("\"result\"") {
            // Extract extranonce1 from subscribe reply: ..., "extranonce1", extranonce2_size]
            let quotes = extract_quoted_strings(line);
            if quotes.len() >= 2 {
                for q in quotes.iter().rev() {
                    if q.len() >= 4 && q.len() <= 16 && q.bytes().all(|c| c.is_ascii_hexdigit()) {
                        self.extranonce1 = q.clone();
                        break;
                    }
                }
            }
            push_log(logs, format!("Stratum: Subscribed (en1={})", self.extranonce1), (158, 206, 106));
        } else if line.contains("\"id\":2") && line.contains("true") {
            push_log(logs, format!("Stratum: Authorized worker {}", ui::trunc_str(&self.wallet, 18)), (158, 206, 106));
        } else if line.contains("mining.set_difficulty") {
            // Parse difficulty number inside `"params":[10000]`
            if let Some(p) = line.find("\"params\"") {
                if let Some(lb) = line[p..].find('[') {
                    let rest = &line[p + lb + 1..];
                    let num_str: String = rest
                        .chars()
                        .skip_while(|c| !c.is_ascii_digit())
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if let Ok(diff) = num_str.parse::<u64>() {
                        if diff > 0 {
                            // Pool diff 1 = 32 leading zero bits; diff D = 32 + floor(log2(D))
                            let extra = 63 - diff.leading_zeros();
                            self.pool_diff_bits = (32 + extra).min(64);
                        }
                    }
                }
            }
            push_log(logs, format!("Stratum: Pool diff set (target >= {}z)", self.pool_diff_bits), (125, 207, 255));
        } else if line.contains("mining.notify") {
            // Extract ONLY inside `"params":[...]` (matching outer bracket depth) so trailing `"id"/"method"` aren't included!
            let params_slice = if let Some(p) = line.find("\"params\"") {
                if let Some(lb) = line[p..].find('[') {
                    let s = &line[p + lb..];
                    let mut depth = 0i32;
                    let mut end = s.len();
                    for (idx, b) in s.bytes().enumerate() {
                        if b == b'[' {
                            depth += 1;
                        } else if b == b']' {
                            depth -= 1;
                            if depth == 0 {
                                end = idx + 1;
                                break;
                            }
                        }
                    }
                    &s[..end]
                } else {
                    line
                }
            } else {
                line
            };
            let rem = extract_quoted_strings(params_slice);
            // Stratum notify params: [job_id, prevhash, coinb1, coinb2, ...merkle..., version, nbits, ntime]
            if rem.len() >= 7 {
                self.job_id = rem[0].clone();
                let prev_hex = &rem[1];
                let coinb1 = &rem[2];
                let coinb2 = &rem[3];
                let n = rem.len();
                let ver_hex = &rem[n - 3];
                let nbits_hex = &rem[n - 2];
                let ntime_hex = &rem[n - 1];
                self.ntime_hex = ntime_hex.clone();

                // Build coinbase & merkle root
                let en2 = "00000001";
                let cb_hex = format!("{}{}{}{}", coinb1, self.extranonce1, en2, coinb2);
                let mut merkle = sha256d_bytes(&hex_to_bytes(&cb_hex));
                for br in &rem[4..n - 3] {
                    let br_bytes = hex_to_bytes(br);
                    if br_bytes.len() == 32 {
                        let mut pair = [0u8; 64];
                        pair[..32].copy_from_slice(&merkle);
                        pair[32..].copy_from_slice(&br_bytes);
                        merkle = sha256d_bytes(&pair);
                    }
                }

                let mut hdr = [0u8; 80];
                let ver_b = hex_to_bytes(ver_hex);
                if ver_b.len() == 4 {
                    hdr[0..4].copy_from_slice(&[ver_b[3], ver_b[2], ver_b[1], ver_b[0]]);
                }
                let prev_b = hex_to_bytes(prev_hex);
                if prev_b.len() == 32 {
                    for chunk in 0..8 {
                        let o = chunk * 4;
                        hdr[4 + o] = prev_b[o + 3];
                        hdr[4 + o + 1] = prev_b[o + 2];
                        hdr[4 + o + 2] = prev_b[o + 1];
                        hdr[4 + o + 3] = prev_b[o];
                    }
                }
                hdr[36..68].copy_from_slice(&merkle);
                let nt_b = hex_to_bytes(ntime_hex);
                if nt_b.len() == 4 {
                    hdr[68..72].copy_from_slice(&[nt_b[3], nt_b[2], nt_b[1], nt_b[0]]);
                }
                let nb_b = hex_to_bytes(nbits_hex);
                if nb_b.len() == 4 {
                    hdr[72..76].copy_from_slice(&[nb_b[3], nb_b[2], nb_b[1], nb_b[0]]);
                }

                self.phase = StratumPhase::Mining;
                push_log(logs, format!("Stratum: New Job #{} (ntime={})", ui::trunc_str(&self.job_id, 10), ntime_hex), (247, 178, 56));
                return Some(hdr);
            }
        } else if line.contains("\"id\":4") && line.contains("true") {
            self.shares_accepted += 1;
            push_log(logs, format!("Stratum: SHARE ACCEPTED! (total={})", self.shares_accepted), (158, 206, 106));
        }
        None
    }

    fn submit_share(&mut self, nonce: u32, logs: &mut VecDeque<(String, Rgb)>) {
        if self.phase != StratumPhase::Mining || self.job_id.is_empty() {
            return;
        }
        let msg = format!(
            "{{\"id\":4,\"method\":\"mining.submit\",\"params\":[\"{}\",\"{}\",\"00000001\",\"{}\",\"{:08x}\"]}}\n",
            self.wallet, self.job_id, self.ntime_hex, nonce
        );
        self.send_json(&msg);
        self.shares_sent += 1;
        push_log(logs, format!("Stratum: Submitted share nonce={:08x}", nonce), (125, 207, 255));
    }
}

fn extract_quoted_strings(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_q = false;
    let mut cur = String::new();
    for ch in s.chars() {
        if ch == '"' {
            if in_q {
                out.push(core::mem::take(&mut cur));
                in_q = false;
            } else {
                in_q = true;
            }
        } else if in_q {
            cur.push(ch);
        }
    }
    out
}

// ============================================================================
// Miner State & SMP Batch Dispatch
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum MinerMode {
    SoloLocal,
    GenesisVerify,
    StratumPool,
}

impl MinerMode {
    #[allow(dead_code)]
    fn label(self) -> &'static str {
        match self {
            Self::SoloLocal => "Solo Local",
            Self::GenesisVerify => "Genesis #0",
            Self::StratumPool => "Stratum Pool",
        }
    }
}

fn push_log(logs: &mut VecDeque<(String, Rgb)>, msg: String, col: Rgb) {
    if logs.len() >= 18 {
        logs.pop_front();
    }
    logs.push_back((msg, col));
}

struct MinerState {
    mode: MinerMode,
    running: bool,
    difficulty_bits: u32,
    header: [u8; 80],
    midstate: [u32; 8],
    tail3: [u32; 3],
    nonce_cursor: u32,

    block_height: u64,
    blocks_found: u64,
    total_hashes: u64,
    genesis_verified: bool,

    best_zeros: u32,
    best_nonce: u32,
    best_hash_hex: String,

    hashrate_hps: u64,
    peak_hps: u64,
    last_sample_tick: u64,
    last_sample_hashes: u64,
    history_khps: VecDeque<u32>,
    per_core_hashes: [u64; 16],

    stratum: StratumClient,
    logs: VecDeque<(String, Rgb)>,
    last_mouse_l: bool,

    // Buttons
    btn_solo: Button,
    btn_genesis: Button,
    btn_pool: Button,
    btn_toggle: Button,
    btn_diff_dn: Button,
    btn_diff_up: Button,
    btn_connect: Button,
    btn_quit: Button,
}

static STATE: Mutex<Option<MinerState>> = Mutex::new(None);

fn setup_mode(st: &mut MinerState, mode: MinerMode) {
    st.mode = mode;
    st.best_zeros = 0;
    st.best_nonce = 0;
    st.best_hash_hex = String::from("0000... (mining)");
    st.genesis_verified = false;

    match mode {
        MinerMode::SoloLocal => {
            STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
            let prev = [0u8; 32];
            st.block_height = 1;
            st.header = build_local_header(st.block_height, &prev, st.difficulty_bits);
            let (m, t) = compute_midstate(&st.header);
            st.midstate = m;
            st.tail3 = t;
            st.nonce_cursor = 0;
            st.running = true;
            push_log(&mut st.logs, format!("Solo Local started (target: {} leading zero bits)", st.difficulty_bits), (247, 178, 56));
        }
        MinerMode::GenesisVerify => {
            STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
            st.header = satoshi_genesis_header();
            let (m, t) = compute_midstate(&st.header);
            st.midstate = m;
            st.tail3 = t;
            // Start 1,200,000 nonces before Satoshi's real nonce (2083236893) so it mines live & hits it!
            st.nonce_cursor = 2_083_236_893u32.wrapping_sub(1_200_000);
            st.running = true;
            push_log(&mut st.logs, String::from("Genesis #0: Searching toward Satoshi nonce 2083236893..."), (125, 207, 255));
        }
        MinerMode::StratumPool => {
            st.header = satoshi_genesis_header();
            let (m, t) = compute_midstate(&st.header);
            st.midstate = m;
            st.tail3 = t;
            st.nonce_cursor = 0;
            st.running = true;
            st.stratum.connect(&mut st.logs);
        }
    }
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start(arg: &str) {
    // Optional CLI syntax: `miner` or `miner solo.ckpool.org:3333 <btc_wallet>`
    let mut parts = arg.split_whitespace();
    let mut pool_host = String::from("solo.ckpool.org");
    let mut pool_port: u16 = 3333;
    let mut wallet = String::from("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa"); // Satoshi Genesis address default
    let mut initial_mode = MinerMode::SoloLocal;

    if let Some(first) = parts.next() {
        if first.eq_ignore_ascii_case("genesis") {
            initial_mode = MinerMode::GenesisVerify;
        } else if first.contains('.') || first.contains(':') {
            initial_mode = MinerMode::StratumPool;
            if let Some((h, p)) = first.split_once(':') {
                pool_host = h.to_string();
                pool_port = p.parse::<u16>().unwrap_or(3333);
            } else {
                pool_host = first.to_string();
            }
            if let Some(w) = parts.next() {
                wallet = w.to_string();
            }
        }
    }

    let z = Button::new(0, 0, 0, 0);
    let mut st = MinerState {
        mode: initial_mode,
        running: true,
        difficulty_bits: 20,
        header: [0u8; 80],
        midstate: SHA256_H0,
        tail3: [0; 3],
        nonce_cursor: 0,
        block_height: 1,
        blocks_found: 0,
        total_hashes: 0,
        genesis_verified: false,
        best_zeros: 0,
        best_nonce: 0,
        best_hash_hex: String::new(),
        hashrate_hps: 0,
        peak_hps: 0,
        last_sample_tick: interrupts::ticks(),
        last_sample_hashes: 0,
        history_khps: VecDeque::with_capacity(120),
        per_core_hashes: [0; 16],
        stratum: StratumClient::new(pool_host, pool_port, wallet),
        logs: VecDeque::with_capacity(20),
        last_mouse_l: false,
        btn_solo: z,
        btn_genesis: z,
        btn_pool: z,
        btn_toggle: z,
        btn_diff_dn: z,
        btn_diff_up: z,
        btn_connect: z,
        btn_quit: z,
    };

    push_log(
        &mut st.logs,
        format!("ArnsMiner SMP initialized on {} CPU core(s) (Midstate SHA-256d)", smp::online_cpus()),
        (158, 206, 106),
    );
    setup_mode(&mut st, initial_mode);

    *STATE.lock() = Some(st);
    ACTIVE.store(true, Ordering::SeqCst);
}

pub fn close_silent() {
    ACTIVE.store(false, Ordering::SeqCst);
    STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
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
            drop(guard);
            close_silent();
            return;
        }
        DecodedKey::Unicode(c) => match c {
            'q' | 'Q' => {
                drop(guard);
                close_silent();
                return;
            }
            ' ' => {
                st.running = !st.running;
                push_log(
                    &mut st.logs,
                    String::from(if st.running { "Mining RESUMED" } else { "Mining PAUSED" }),
                    (224, 175, 104),
                );
            }
            '1' => setup_mode(st, MinerMode::SoloLocal),
            '2' => setup_mode(st, MinerMode::GenesisVerify),
            '3' => setup_mode(st, MinerMode::StratumPool),
            'm' | 'M' => {
                let next = match st.mode {
                    MinerMode::SoloLocal => MinerMode::GenesisVerify,
                    MinerMode::GenesisVerify => MinerMode::StratumPool,
                    MinerMode::StratumPool => MinerMode::SoloLocal,
                };
                setup_mode(st, next);
            }
            '+' | '=' => {
                st.difficulty_bits = (st.difficulty_bits + 1).min(28);
                push_log(&mut st.logs, format!("Target difficulty -> {} leading zero bits", st.difficulty_bits), (125, 207, 255));
            }
            '-' | '_' => {
                st.difficulty_bits = st.difficulty_bits.saturating_sub(1).max(12);
                push_log(&mut st.logs, format!("Target difficulty -> {} leading zero bits", st.difficulty_bits), (125, 207, 255));
            }
            'r' | 'R' => {
                let m = st.mode;
                setup_mode(st, m);
            }
            _ => {}
        },
        _ => {}
    }
}

// ============================================================================
// SMP Mining Batch + Update Loop
// ============================================================================

pub fn update() {
    if !is_active() {
        return;
    }

    let (mx, my, buttons) = mouse::state_hd();
    let l_down = (buttons & 1) != 0;

    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else { return; };

    let l_pressed = l_down && !st.last_mouse_l;
    st.last_mouse_l = l_down;

    if l_pressed {
        if st.btn_quit.hit(mx, my) {
            drop(guard);
            close_silent();
            return;
        } else if st.btn_solo.hit(mx, my) {
            setup_mode(st, MinerMode::SoloLocal);
        } else if st.btn_genesis.hit(mx, my) {
            setup_mode(st, MinerMode::GenesisVerify);
        } else if st.btn_pool.hit(mx, my) {
            setup_mode(st, MinerMode::StratumPool);
        } else if st.btn_toggle.hit(mx, my) {
            st.running = !st.running;
        } else if st.btn_diff_dn.hit(mx, my) {
            st.difficulty_bits = st.difficulty_bits.saturating_sub(1).max(12);
        } else if st.btn_diff_up.hit(mx, my) {
            st.difficulty_bits = (st.difficulty_bits + 1).min(28);
        } else if st.btn_connect.hit(mx, my) && st.mode == MinerMode::StratumPool {
            st.stratum.connect(&mut st.logs);
        }
    }

    // Poll Stratum TCP socket if in Pool mode
    if st.mode == MinerMode::StratumPool {
        if let Some(new_hdr) = st.stratum.poll(&mut st.logs) {
            st.header = new_hdr;
            let (m, t) = compute_midstate(&st.header);
            st.midstate = m;
            st.tail3 = t;
            st.nonce_cursor = 0;
        }
    }

    // Execute one SMP parallel SHA-256d mining burst per frame
    let should_mine = st.running
        && !(st.mode == MinerMode::GenesisVerify && st.genesis_verified)
        && !(st.mode == MinerMode::StratumPool && st.stratum.phase != StratumPhase::Mining);

    if should_mine {
        let backend = detect_sha_backend();
        let cores = smp::online_cpus().clamp(1, 16);
        let chunk_size: u32 = match backend {
            ShaBackend::ShaNi => 32_768,
            ShaBackend::Avx2x8 => 16_384,
            ShaBackend::Scalar => 4_096,
        };
        let chunks = cores * 4;
        let base_nonce = st.nonce_cursor;
        let mid = st.midstate;
        let tail3 = st.tail3;
        let target_bits = match st.mode {
            MinerMode::SoloLocal => st.difficulty_bits,
            MinerMode::GenesisVerify => 32, // Genesis block has 32+ leading zero bits
            MinerMode::StratumPool => st.stratum.pool_diff_bits,
        };

        let found_flag = AtomicBool::new(false);
        let found_nonce = AtomicU32::new(0);
        let best_z_batch = AtomicU32::new(0);
        let best_n_batch = AtomicU32::new(0);
        let hashes_done = AtomicU64::new(0);

        smp::parallel_for(chunks, |c_start, c_end| {
            for cidx in c_start..c_end {
                if found_flag.load(Ordering::Relaxed) {
                    return;
                }
                let start_n = base_nonce.wrapping_add((cidx as u32).wrapping_mul(chunk_size));
                let mut local_best_z = 0u32;
                let mut local_best_n = start_n;
                let mut count = 0u64;

                match backend {
                    ShaBackend::ShaNi => {
                        for k in 0..chunk_size {
                            let n = start_n.wrapping_add(k);
                            let h = unsafe { sha256d_midstate_shani(&mid, &tail3, n) };
                            count += 1;
                            let z = leading_zero_bits_btc(&h);
                            if z > local_best_z {
                                local_best_z = z;
                                local_best_n = n;
                            }
                            if z >= target_bits {
                                if !found_flag.swap(true, Ordering::SeqCst) {
                                    found_nonce.store(n, Ordering::SeqCst);
                                }
                                break;
                            }
                        }
                    }
                    ShaBackend::Avx2x8 => {
                        let mut k = 0u32;
                        while k + 8 <= chunk_size {
                            let bn = start_n.wrapping_add(k);
                            let (w7, w6) = unsafe { sha256d_midstate_avx2_8x(&mid, &tail3, bn) };
                            count += 8;
                            let mut hit = false;
                            for lane in 0..8usize {
                                let rev7 = w7[lane].swap_bytes();
                                let z = if rev7 == 0 {
                                    32 + w6[lane].swap_bytes().leading_zeros()
                                } else {
                                    rev7.leading_zeros()
                                };
                                if z > local_best_z {
                                    let n = bn.wrapping_add(lane as u32);
                                    local_best_z = z;
                                    local_best_n = n;
                                }
                                if z >= target_bits {
                                    let n = bn.wrapping_add(lane as u32);
                                    let full = sha256d_midstate(&mid, &tail3, n);
                                    if leading_zero_bits_btc(&full) >= target_bits {
                                        if !found_flag.swap(true, Ordering::SeqCst) {
                                            found_nonce.store(n, Ordering::SeqCst);
                                        }
                                        hit = true;
                                        break;
                                    }
                                }
                            }
                            if hit {
                                break;
                            }
                            k += 8;
                        }
                    }
                    ShaBackend::Scalar => {
                        for k in 0..chunk_size {
                            let n = start_n.wrapping_add(k);
                            let h = sha256d_midstate(&mid, &tail3, n);
                            count += 1;
                            let z = leading_zero_bits_btc(&h);
                            if z > local_best_z {
                                local_best_z = z;
                                local_best_n = n;
                            }
                            if z >= target_bits {
                                if !found_flag.swap(true, Ordering::SeqCst) {
                                    found_nonce.store(n, Ordering::SeqCst);
                                }
                                break;
                            }
                        }
                    }
                }

                hashes_done.fetch_add(count, Ordering::Relaxed);
                let mut prev = best_z_batch.load(Ordering::Relaxed);
                while local_best_z > prev {
                    match best_z_batch.compare_exchange_weak(
                        prev,
                        local_best_z,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    ) {
                        Ok(_) => {
                            best_n_batch.store(local_best_n, Ordering::Relaxed);
                            break;
                        }
                        Err(p) => prev = p,
                    }
                }
            }
        });

        let done = hashes_done.load(Ordering::Relaxed);
        st.total_hashes = st.total_hashes.wrapping_add(done);
        st.nonce_cursor = base_nonce.wrapping_add((chunks as u32).wrapping_mul(chunk_size));
        st.header[76..80].copy_from_slice(&st.nonce_cursor.to_le_bytes());

        let per_c = done / (cores as u64);
        for c in 0..cores {
            st.per_core_hashes[c] = st.per_core_hashes[c].wrapping_add(per_c);
        }

        let bz = best_z_batch.load(Ordering::Relaxed);
        if bz > st.best_zeros {
            let bn = best_n_batch.load(Ordering::Relaxed);
            let h = sha256d_midstate(&mid, &tail3, bn);
            st.best_zeros = bz;
            st.best_nonce = bn;
            st.best_hash_hex = words_to_btc_hex(&h);
        }

        if found_flag.load(Ordering::SeqCst) {
            let win_nonce = found_nonce.load(Ordering::SeqCst);
            let win_hash = sha256d_midstate(&mid, &tail3, win_nonce);
            let win_hex = words_to_btc_hex(&win_hash);
            let win_z = leading_zero_bits_btc(&win_hash);
            st.best_zeros = win_z;
            st.best_nonce = win_nonce;
            st.best_hash_hex = win_hex.clone();
            st.header[76..80].copy_from_slice(&win_nonce.to_le_bytes());

            match st.mode {
                MinerMode::SoloLocal => {
                    st.blocks_found += 1;
                    push_log(
                        &mut st.logs,
                        format!("BLOCK #{} FOUND! nonce={} ({}z) {}...", st.block_height, win_nonce, win_z, ui::trunc_str(&win_hex, 22)),
                        (158, 206, 106),
                    );
                    // Chain to next block using this block's raw hash!
                    let mut raw_prev = [0u8; 32];
                    for i in 0..8 {
                        raw_prev[i * 4..i * 4 + 4].copy_from_slice(&win_hash[i].to_be_bytes());
                    }
                    st.block_height += 1;
                    st.header = build_local_header(st.block_height, &raw_prev, st.difficulty_bits);
                    let (m, t) = compute_midstate(&st.header);
                    st.midstate = m;
                    st.tail3 = t;
                    st.nonce_cursor = 0;
                    st.best_zeros = 0;
                }
                MinerMode::GenesisVerify => {
            STRATUM_NET_ACTIVE.store(false, Ordering::SeqCst);
                    st.genesis_verified = true;
                    st.blocks_found += 1;
                    push_log(
                        &mut st.logs,
                        format!("SATOSHI GENESIS #0 VERIFIED! nonce={} -> {}...", win_nonce, ui::trunc_str(&win_hex, 24)),
                        (247, 178, 56),
                    );
                }
                MinerMode::StratumPool => {
                    st.stratum.submit_share(win_nonce, &mut st.logs);
                }
            }
        }
    }

    // Sample hashrate every ~0.5s
    let now = interrupts::ticks();
    let dt = now.saturating_sub(st.last_sample_tick);
    if dt >= interrupts::TIMER_HZ / 2 {
        let dh = st.total_hashes.saturating_sub(st.last_sample_hashes);
        let hps = dh.saturating_mul(interrupts::TIMER_HZ) / dt.max(1);
        st.hashrate_hps = hps;
        if hps > st.peak_hps {
            st.peak_hps = hps;
        }
        if st.history_khps.len() >= 100 {
            st.history_khps.pop_front();
        }
        st.history_khps.push_back((hps / 1000) as u32);
        st.last_sample_tick = now;
        st.last_sample_hashes = st.total_hashes;
    }

    fb::with_fb(|f| {
        draw_ui(f, st, mx, my);
        ui::draw_cursor(f, mx, my);
    });
}

// ============================================================================
// Rendering (`arns_ui` Bitcoin Gold & Tokyo Night Dashboard)
// ============================================================================

fn fmt_hashrate(hps: u64) -> String {
    if hps >= 1_000_000 {
        format!("{}.{:02} MH/s", hps / 1_000_000, (hps % 1_000_000) / 10_000)
    } else if hps >= 1_000 {
        format!("{}.{:01} KH/s", hps / 1_000, (hps % 1_000) / 100)
    } else {
        format!("{} H/s", hps)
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

fn draw_ui(f: &mut Framebuffer, st: &mut MinerState, mx: i32, my: i32) {
    let fw = f.width();
    let fh = f.height();
    let gold: Rgb = (247, 178, 56);
    let cyan: Rgb = (125, 207, 255);
    let green: Rgb = (158, 206, 106);

    f.fill_rect(0, 0, fw, fh, 16, 18, 28);

    // ---- Top Header ----
    f.fill_rect(0, 0, fw, TOP_H, 24, 27, 42);
    f.fill_rect(0, TOP_H - 1, fw, 1, 52, 60, 88);

    f.fill_rect(10, 7, 22, 22, gold.0, gold.1, gold.2);
    f.draw_text(17, 14, "B", 16, 18, 26);
    f.draw_text(40, 10, "ArnsMiner", gold.0, gold.1, gold.2);
    let (badge_txt, badge_rgb) = match detect_sha_backend() {
        ShaBackend::ShaNi => ("[SHA-NI HW]", green),
        ShaBackend::Avx2x8 => ("[AVX2 8-WAY]", cyan),
        ShaBackend::Scalar => ("[SCALAR]", (160, 170, 195)),
    };
    f.draw_text(120, 10, badge_txt, badge_rgb.0, badge_rgb.1, badge_rgb.2);

    // Mode tabs
    let mut tx = 236usize;
    st.btn_solo = Button::new(tx, 7, 94, 22);
    draw_btn(f, st.btn_solo, "Solo Local", st.mode == MinerMode::SoloLocal, gold, st.btn_solo.hit(mx, my));
    tx += 100;
    st.btn_genesis = Button::new(tx, 7, 94, 22);
    draw_btn(f, st.btn_genesis, "Genesis #0", st.mode == MinerMode::GenesisVerify, cyan, st.btn_genesis.hit(mx, my));
    tx += 100;
    st.btn_pool = Button::new(tx, 7, 108, 22);
    draw_btn(f, st.btn_pool, "Stratum Pool", st.mode == MinerMode::StratumPool, green, st.btn_pool.hit(mx, my));

    // Right controls
    let mut bx = fw.saturating_sub(10);
    bx = bx.saturating_sub(48);
    st.btn_quit = Button::new(bx, 7, 48, 22);
    draw_btn(f, st.btn_quit, "Quit", false, (247, 118, 142), st.btn_quit.hit(mx, my));

    bx = bx.saturating_sub(74);
    st.btn_toggle = Button::new(bx, 7, 68, 22);
    draw_btn(
        f,
        st.btn_toggle,
        if st.running { "Pause" } else { "Mine" },
        st.running,
        green,
        st.btn_toggle.hit(mx, my),
    );

    if st.mode == MinerMode::SoloLocal {
        bx = bx.saturating_sub(30);
        st.btn_diff_up = Button::new(bx, 7, 24, 22);
        draw_btn(f, st.btn_diff_up, "+", false, cyan, st.btn_diff_up.hit(mx, my));
        bx = bx.saturating_sub(30);
        st.btn_diff_dn = Button::new(bx, 7, 24, 22);
        draw_btn(f, st.btn_diff_dn, "-", false, cyan, st.btn_diff_dn.hit(mx, my));
        st.btn_connect = Button::new(0, 0, 0, 0);
    } else if st.mode == MinerMode::StratumPool {
        bx = bx.saturating_sub(92);
        st.btn_connect = Button::new(bx, 7, 86, 22);
        draw_btn(f, st.btn_connect, "Reconnect", false, gold, st.btn_connect.hit(mx, my));
        st.btn_diff_dn = Button::new(0, 0, 0, 0);
        st.btn_diff_up = Button::new(0, 0, 0, 0);
    } else {
        st.btn_diff_dn = Button::new(0, 0, 0, 0);
        st.btn_diff_up = Button::new(0, 0, 0, 0);
        st.btn_connect = Button::new(0, 0, 0, 0);
    }

    // ---- Body Layout ----
    let pad = 12usize;
    let body_y = TOP_H + pad;
    let body_bot = fh.saturating_sub(BOT_H + pad);
    let content_w = fw.saturating_sub(pad * 2);

    // Row 1: 4 KPI Cards
    let card_h = 74usize;
    let gap = 10usize;
    let cw = content_w.saturating_sub(gap * 3) / 4;

    let hr_str = fmt_hashrate(st.hashrate_hps);
    let peak_str = format!("Peak: {}", fmt_hashrate(st.peak_hps));
    draw_kpi_card(f, pad, body_y, cw, card_h, "HASHRATE (SMP)", &hr_str, &peak_str, gold);

    let th_str = format!("{}.{:02} M", st.total_hashes / 1_000_000, (st.total_hashes % 1_000_000) / 10_000);
    let nc_str = format!("Nonce: 0x{:08X}", st.nonce_cursor);
    draw_kpi_card(f, pad + (cw + gap), body_y, cw, card_h, "TOTAL HASHES", &th_str, &nc_str, cyan);

    let (t3, v3, s3) = match st.mode {
        MinerMode::SoloLocal => (
            "BLOCKS FOUND",
            format!("{} (H#{})", st.blocks_found, st.block_height),
            format!("Diff: {} zero bits", st.difficulty_bits),
        ),
        MinerMode::GenesisVerify => (
            "GENESIS #0",
            String::from(if st.genesis_verified { "VERIFIED!" } else { "MINING..." }),
            String::from("Target: 2083236893"),
        ),
        MinerMode::StratumPool => (
            "STRATUM POOL",
            String::from(st.stratum.phase.label()),
            format!("Shares: {}/{}", st.stratum.shares_accepted, st.stratum.shares_sent),
        ),
    };
    draw_kpi_card(f, pad + (cw + gap) * 2, body_y, cw, card_h, t3, &v3, &s3, green);

    let (t4, rew_str) = match st.mode {
        MinerMode::SoloLocal => {
            let sim = st.blocks_found as f32 * 3.125;
            ("LOCAL SIM", format!("{}.{:03} tBTC", sim as u64, ((sim * 1000.0) as u64) % 1000))
        }
        MinerMode::GenesisVerify => (
            "GENESIS REWARD",
            String::from(if st.genesis_verified { "50.000 BTC" } else { "0.000 BTC" }),
        ),
        MinerMode::StratumPool => (
            "POOL REWARD",
            format!("{}.000 BTC", st.stratum.shares_accepted * 0),
        ),
    };
    let best_z_str = format!("Best: {} zero bits", st.best_zeros);
    draw_kpi_card(f, pad + (cw + gap) * 3, body_y, cw, card_h, t4, &rew_str, &best_z_str, (187, 154, 247));

    // Row 2: Hashrate Sparkline Graph (left 65%) + SMP Cores Panel (right 35%)
    let r2_y = body_y + card_h + gap;
    let r2_h = 160usize;
    let graph_w = (content_w * 65) / 100;
    let cores_x = pad + graph_w + gap;
    let cores_w = content_w.saturating_sub(graph_w + gap);

    // Hashrate Graph Card
    f.fill_rect(pad, r2_y, graph_w, r2_h, 22, 25, 38);
    f.draw_rect_outline(pad, r2_y, graph_w, r2_h, 50, 58, 86);
    f.draw_text(pad + 10, r2_y + 8, "LIVE HASHRATE GRAPH (KH/s)", gold.0, gold.1, gold.2);

    let gx = pad + 10;
    let gy = r2_y + 26;
    let gw = graph_w.saturating_sub(20);
    let gh = r2_h.saturating_sub(36);
    f.fill_rect(gx, gy, gw, gh, 14, 16, 24);
    for gline in 1..4 {
        f.fill_rect(gx, gy + (gh * gline) / 4, gw, 1, 28, 34, 52);
    }

    let max_kh = st.history_khps.iter().copied().max().unwrap_or(100).max(100);
    let n_pts = st.history_khps.len();
    if n_pts > 0 {
        let bar_w = (gw / 100).max(2);
        for (i, &kh) in st.history_khps.iter().enumerate() {
            let bh = ((kh as usize * gh) / max_kh as usize).clamp(2, gh);
            let x = gx + i * bar_w;
            if x + bar_w <= gx + gw {
                f.fill_rect(x, gy + gh - bh, bar_w.saturating_sub(1).max(1), bh, gold.0, gold.1, gold.2);
                f.fill_rect(x, gy + gh - bh, bar_w.saturating_sub(1).max(1), 2, 255, 232, 140);
            }
        }
    }

    // SMP Core Bars Card
    f.fill_rect(cores_x, r2_y, cores_w, r2_h, 22, 25, 38);
    f.draw_rect_outline(cores_x, r2_y, cores_w, r2_h, 50, 58, 86);
    let cores = smp::online_cpus().clamp(1, 16);
    let chdr = format!("SMP CORES ({} ONLINE)", cores);
    f.draw_text(cores_x + 10, r2_y + 8, &chdr, cyan.0, cyan.1, cyan.2);

    let per_core_hps = if st.running { st.hashrate_hps / cores as u64 } else { 0 };
    for c in 0..cores.min(6) {
        let cy = r2_y + 28 + c * 21;
        let lbl = format!("CPU{}", c);
        f.draw_text(cores_x + 10, cy + 3, &lbl, 190, 200, 230);
        let bx0 = cores_x + 50;
        let bw = cores_w.saturating_sub(140).max(30);
        f.fill_rect(bx0, cy + 2, bw, 12, 14, 16, 24);
        let load = if st.running { bw } else { 0 };
        if load > 0 {
            f.fill_rect(bx0, cy + 2, load, 12, green.0, green.1, green.2);
        }
        f.draw_rect_outline(bx0, cy + 2, bw, 12, 50, 58, 86);
        let hlbl = fmt_hashrate(per_core_hps);
        f.draw_text(bx0 + bw + 6, cy + 3, ui::trunc_str(&hlbl, 10), gold.0, gold.1, gold.2);
    }

    // Row 3: 80-Byte Block Header Inspector + Best Hash
    let r3_y = r2_y + r2_h + gap;
    let r3_h = 104usize;
    f.fill_rect(pad, r3_y, content_w, r3_h, 22, 25, 38);
    f.draw_rect_outline(pad, r3_y, content_w, r3_h, 50, 58, 86);
    f.draw_text(pad + 10, r3_y + 8, "BITCOIN 80-BYTE BLOCK HEADER (DOUBLE SHA-256 MIDSTATE)", cyan.0, cyan.1, cyan.2);

    // Best Hash Line (highlight leading zeros in bright green!)
    f.draw_text(pad + 10, r3_y + 26, "BEST HASH:", 160, 170, 200);
    let best_x = pad + 98;
    let max_h = content_w.saturating_sub(110) / 8;
    let bhex = ui::trunc_str(&st.best_hash_hex, max_h);
    let zero_chars = bhex.bytes().take_while(|&b| b == b'0').count();
    if zero_chars > 0 {
        f.draw_text(best_x, r3_y + 26, &bhex[..zero_chars], green.0, green.1, green.2);
        f.draw_text(best_x + zero_chars * 8, r3_y + 26, &bhex[zero_chars..], 210, 218, 242);
    } else {
        f.draw_text(best_x, r3_y + 26, bhex, 210, 218, 242);
    }

    // 2 rows of 40-byte hex dump of the 80-byte header
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for row in 0..2 {
        let mut line = String::with_capacity(96);
        let off = row * 40;
        for i in 0..40 {
            let b = st.header[off + i];
            line.push(HEX[(b >> 4) as usize] as char);
            line.push(HEX[(b & 0x0F) as usize] as char);
            if (i + 1) % 4 == 0 {
                line.push(' ');
            }
        }
        let max_c = content_w.saturating_sub(24) / 8;
        let col = if row == 1 { gold } else { (150, 165, 205) };
        f.draw_text(pad + 10, r3_y + 48 + row * 18, ui::trunc_str(&line, max_c), col.0, col.1, col.2);
    }
    f.draw_text(pad + 10, r3_y + 86, "Last 4 bytes (right) = Live 32-bit Nonce", 120, 130, 162);

    // Row 4: Live Mining & Stratum Event Log
    let r4_y = r3_y + r3_h + gap;
    if body_bot > r4_y + 36 {
        let r4_h = body_bot - r4_y;
        f.fill_rect(pad, r4_y, content_w, r4_h, 18, 20, 32);
        f.draw_rect_outline(pad, r4_y, content_w, r4_h, 50, 58, 86);
        f.draw_text(pad + 10, r4_y + 7, "MINER LOG", gold.0, gold.1, gold.2);
        let max_rows = r4_h.saturating_sub(26) / 14;
        let max_c = content_w.saturating_sub(24) / 8;
        let start = st.logs.len().saturating_sub(max_rows);
        for (i, (msg, col)) in st.logs.iter().skip(start).enumerate() {
            f.draw_text(pad + 10, r4_y + 22 + i * 14, ui::trunc_str(msg, max_c), col.0, col.1, col.2);
        }
    }

    // ---- Bottom Status Bar ----
    let by = fh.saturating_sub(BOT_H);
    f.fill_rect(0, by, fw, BOT_H, 24, 27, 42);
    f.fill_rect(0, by, fw, 1, 52, 60, 88);
    let help = "Space:Pause  1:Solo  2:Genesis #0  3:Stratum Pool  +/-:Difficulty  R:Reset  Esc:Quit";
    f.draw_text(10, by + 8, ui::trunc_str(help, fw.saturating_sub(20) / 8), cyan.0, cyan.1, cyan.2);
}

fn draw_kpi_card(
    f: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: &str,
    value: &str,
    sub: &str,
    accent: Rgb,
) {
    f.fill_rect(x, y, w, h, 22, 25, 38);
    f.draw_rect_outline(x, y, w, h, 50, 58, 86);
    f.fill_rect(x, y, 4, h, accent.0, accent.1, accent.2);
    let mc = w.saturating_sub(18) / 8;
    f.draw_text(x + 12, y + 8, ui::trunc_str(title, mc), 150, 160, 192);
    f.draw_str_8x8(x + 12, y + 26, ui::trunc_str(value, (mc / 2).max(1)), accent.0, accent.1, accent.2, 2);
    f.draw_text(x + 12, y + 54, ui::trunc_str(sub, mc), 175, 185, 215);
}
