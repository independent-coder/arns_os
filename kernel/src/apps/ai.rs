//! ArnsAI — Pure-Rust `#![no_std]` Local LLM Inference Engine (GGUF v2/v3) for ArnsOS.
//!
//! Features:
//! - 3-tier runtime SIMD dispatch: **AVX-512F** (16-wide FMA) -> **AVX2+FMA3** (8-wide FMA) -> **SSE2** (4-wide)
//! - Multi-core **SMP `smp::parallel_for`** row-parallel quantized MatMul across all CPU cores
//! - Native GGUF v2/v3 parser with zero-copy tensor views (`F32`, `F16`, `Q4_0`, `Q8_0`, `Q4_K`, `Q5_K`, `Q6_K`)
//! - Embedded BPE / SentencePiece tokenizer + auto ChatML / Llama-3 / Zephyr chat templates
//! - Full LLaMA / Qwen2 / SmolLM / Mistral Transformer (RMSNorm, RoPE, GQA + KV-Cache, SwiGLU)
//! - Streaming token-by-token multi-turn interactive chat (`ai <model.gguf>`) & inspector (`ai info <model.gguf>`)

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::arch::x86_64::*;

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, ramfs, smp};

// ============================= RUNTIME SIMD TIER DETECTION =============================

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SimdTier {
    Avx512,
    Avx2Fma,
    Sse2,
}

impl SimdTier {
    pub fn name(self) -> &'static str {
        match self {
            SimdTier::Avx512 => "AVX-512F",
            SimdTier::Avx2Fma => "AVX2+FMA3",
            SimdTier::Sse2 => "SSE2",
        }
    }
}

pub fn detect_simd_tier() -> SimdTier {
    unsafe {
        let max_leaf = __cpuid(0).eax;
        if max_leaf < 7 {
            return SimdTier::Sse2;
        }
        let l1 = __cpuid(1);
        let has_osxsave = (l1.ecx & (1 << 27)) != 0;
        let has_avx = (l1.ecx & (1 << 28)) != 0;
        let has_fma = (l1.ecx & (1 << 12)) != 0;
        if !has_osxsave || !has_avx {
            return SimdTier::Sse2;
        }
        let xcr0_lo: u32;
        let _xcr0_hi: u32;
        core::arch::asm!(
            "xgetbv",
            in("ecx") 0u32,
            lateout("eax") xcr0_lo,
            lateout("edx") _xcr0_hi,
            options(nomem, nostack, preserves_flags),
        );
        let l7 = __cpuid_count(7, 0);
        let has_avx512f = (l7.ebx & (1 << 16)) != 0;
        let has_avx2 = (l7.ebx & (1 << 5)) != 0;
        if has_avx512f && (xcr0_lo & 0xE6) == 0xE6 {
            return SimdTier::Avx512;
        }
        if has_avx2 && has_fma && (xcr0_lo & 0x06) == 0x06 {
            return SimdTier::Avx2Fma;
        }
        SimdTier::Sse2
    }
}

// ============================= FAST #![no_std] MATH HELPERS =============================

#[inline(always)]
fn sqrtf(x: f32) -> f32 {
    if x <= 0.0 {
        return 0.0;
    }
    unsafe { _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(x))) }
}

/// Fast accurate `expf(x)` via Cody-Waite range reduction `e^x = 2^k * e^r`.
#[inline]
fn expf(x: f32) -> f32 {
    let x = x.clamp(-88.0, 88.0);
    const LN2: f32 = 0.693_147_18;
    const INV_LN2: f32 = 1.442_695_04;
    let kf = (x * INV_LN2 + if x >= 0.0 { 0.5 } else { -0.5 }) as i32;
    let r = x - (kf as f32) * LN2;
    // Degree-5 Taylor polynomial on [-ln2/2, ln2/2]
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (0.166_666_67 + r * (0.041_666_668 + r * 0.008_333_334))));
    let bits = (((kf + 127).clamp(1, 254)) as u32) << 23;
    p * f32::from_bits(bits)
}

#[inline]
fn sin_cos_f32(x: f32) -> (f32, f32) {
    const TWO_PI: f32 = 6.283_185_5;
    const PI: f32 = 3.141_592_7;
    const HALF_PI: f32 = 1.570_796_4;
    let mut y = x % TWO_PI;
    if y > PI {
        y -= TWO_PI;
    } else if y < -PI {
        y += TWO_PI;
    }
    // Fold into [-PI/2, PI/2]
    let (y_s, cos_sign) = if y > HALF_PI {
        (PI - y, -1.0f32)
    } else if y < -HALF_PI {
        (-PI - y, -1.0f32)
    } else {
        (y, 1.0f32)
    };
    let y2 = y_s * y_s;
    let s = y_s * (1.0 + y2 * (-0.166_666_67 + y2 * (0.008_333_334 - y2 * 0.000_198_412_7)));
    let c = cos_sign * (1.0 + y2 * (-0.5 + y2 * (0.041_666_668 - y2 * 0.001_388_889)));
    (s, c)
}

#[inline]
fn powf_base_exp(base: f32, exp: f32) -> f32 {
    // base > 0: base^exp = exp(exp * ln(base))
    if base <= 0.0 {
        return 0.0;
    }
    let bits = base.to_bits();
    let e = ((bits >> 23) as i32) - 127;
    let m = f32::from_bits((bits & 0x007F_FFFF) | 0x3F80_0000);
    // ln(m) for m in [1, 2) via atanh series: t = (m-1)/(m+1)
    let t = (m - 1.0) / (m + 1.0);
    let t2 = t * t;
    let ln_m = 2.0 * t * (1.0 + t2 * (0.333_333_34 + t2 * (0.2 + t2 * 0.142_857_15)));
    let ln_base = ln_m + (e as f32) * 0.693_147_18;
    expf(exp * ln_base)
}

/// IEEE-754 half-precision (`f16`) to `f32` conversion (pure Rust, branchless).
#[inline(always)]
fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h & 0x8000) as u32) << 16;
    let exp = ((h >> 10) & 0x1F) as u32;
    let mant = (h & 0x03FF) as u32;
    if exp == 0 {
        if mant == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal
        let mut m = mant;
        let mut e = 127u32 - 14;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        let bits = sign | (e << 23) | ((m & 0x03FF) << 13);
        f32::from_bits(bits)
    } else if exp == 31 {
        f32::from_bits(sign | 0x7F80_0000 | (mant << 13))
    } else {
        f32::from_bits(sign | ((exp + 112) << 23) | (mant << 13))
    }
}

// ============================= 3-TIER SIMD DOT-PRODUCT KERNELS =============================

#[inline(always)]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn dot_f32_sse2(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut i = 0usize;
    let mut acc = _mm_setzero_ps();
    while i + 4 <= n {
        let va = _mm_loadu_ps(a.as_ptr().add(i));
        let vb = _mm_loadu_ps(b.as_ptr().add(i));
        acc = _mm_add_ps(acc, _mm_mul_ps(va, vb));
        i += 4;
    }
    let mut tmp = [0.0f32; 4];
    _mm_storeu_ps(tmp.as_mut_ptr(), acc);
    let mut sum = tmp[0] + tmp[1] + tmp[2] + tmp[3];
    while i < n {
        sum += *a.get_unchecked(i) * *b.get_unchecked(i);
        i += 1;
    }
    sum
}

#[target_feature(enable = "avx2,fma")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn dot_f32_avx2(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut i = 0usize;
    let mut acc = _mm256_setzero_ps();
    while i + 8 <= n {
        let va = _mm256_loadu_ps(a.as_ptr().add(i));
        let vb = _mm256_loadu_ps(b.as_ptr().add(i));
        acc = _mm256_fmadd_ps(va, vb, acc);
        i += 8;
    }
    let mut tmp = [0.0f32; 8];
    _mm256_storeu_ps(tmp.as_mut_ptr(), acc);
    let mut sum = (tmp[0] + tmp[1]) + (tmp[2] + tmp[3]) + (tmp[4] + tmp[5]) + (tmp[6] + tmp[7]);
    while i < n {
        sum += *a.get_unchecked(i) * *b.get_unchecked(i);
        i += 1;
    }
    sum
}

#[target_feature(enable = "avx512f")]
#[allow(unsafe_op_in_unsafe_fn)]
unsafe fn dot_f32_avx512(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let mut i = 0usize;
    let mut acc = _mm512_setzero_ps();
    while i + 16 <= n {
        let va = _mm512_loadu_ps(a.as_ptr().add(i));
        let vb = _mm512_loadu_ps(b.as_ptr().add(i));
        acc = _mm512_fmadd_ps(va, vb, acc);
        i += 16;
    }
    let mut sum = _mm512_reduce_add_ps(acc);
    while i < n {
        sum += *a.get_unchecked(i) * *b.get_unchecked(i);
        i += 1;
    }
    sum
}

/// Quantized Q4_0 row dot product (block = 2B f16 scale + 16B packed 4-bit = 18 bytes / 32 weights).
/// Low nibbles = weights 0..16, High nibbles = weights 16..32, each offset by -8.
fn dot_q4_0_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let nb = x.len() / 32;
    let mut total = 0.0f32;
    let mut deq = [0.0f32; 32];
    for b in 0..nb {
        let blk = &row_bytes[b * 18..(b + 1) * 18];
        let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
        for j in 0..16 {
            let byte = blk[2 + j];
            deq[j] = ((byte & 0x0F) as i32 - 8) as f32;
            deq[16 + j] = ((byte >> 4) as i32 - 8) as f32;
        }
        let xs = &x[b * 32..(b + 1) * 32];
        let prod = match tier {
            SimdTier::Avx512 => unsafe { dot_f32_avx512(&deq, xs) },
            SimdTier::Avx2Fma => unsafe { dot_f32_avx2(&deq, xs) },
            SimdTier::Sse2 => unsafe { dot_f32_sse2(&deq, xs) },
        };
        total += d * prod;
    }
    total
}

/// Quantized Q8_0 row dot product (block = 2B f16 scale + 32B i8 = 34 bytes / 32 weights).
fn dot_q8_0_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let nb = x.len() / 32;
    let mut total = 0.0f32;
    let mut deq = [0.0f32; 32];
    for b in 0..nb {
        let blk = &row_bytes[b * 34..(b + 1) * 34];
        let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
        for j in 0..32 {
            deq[j] = (blk[2 + j] as i8) as f32;
        }
        let xs = &x[b * 32..(b + 1) * 32];
        let prod = match tier {
            SimdTier::Avx512 => unsafe { dot_f32_avx512(&deq, xs) },
            SimdTier::Avx2Fma => unsafe { dot_f32_avx2(&deq, xs) },
            SimdTier::Sse2 => unsafe { dot_f32_sse2(&deq, xs) },
        };
        total += d * prod;
    }
    total
}

fn dot_f16_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let n = x.len();
    let mut total = 0.0f32;
    let mut buf = [0.0f32; 32];
    let mut i = 0usize;
    while i < n {
        let take = (n - i).min(32);
        for j in 0..take {
            let off = (i + j) * 2;
            buf[j] = f16_to_f32(u16::from_le_bytes([row_bytes[off], row_bytes[off + 1]]));
        }
        let xs = &x[i..i + take];
        total += match tier {
            SimdTier::Avx512 => unsafe { dot_f32_avx512(&buf[..take], xs) },
            SimdTier::Avx2Fma => unsafe { dot_f32_avx2(&buf[..take], xs) },
            SimdTier::Sse2 => unsafe { dot_f32_sse2(&buf[..take], xs) },
        };
        i += take;
    }
    total
}

fn dot_f32_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let n = x.len();
    // Safe even if row_bytes is not 4-byte aligned (though GGUF aligns tensors to 32 bytes)
    if (row_bytes.as_ptr() as usize) % 4 == 0 && row_bytes.len() >= n * 4 {
        let w = unsafe { core::slice::from_raw_parts(row_bytes.as_ptr() as *const f32, n) };
        return match tier {
            SimdTier::Avx512 => unsafe { dot_f32_avx512(w, x) },
            SimdTier::Avx2Fma => unsafe { dot_f32_avx2(w, x) },
            SimdTier::Sse2 => unsafe { dot_f32_sse2(w, x) },
        };
    }
    let mut sum = 0.0f32;
    for i in 0..n {
        let w = f32::from_le_bytes(row_bytes[i * 4..i * 4 + 4].try_into().unwrap());
        sum += w * x[i];
    }
    sum
}

/// Unpack 6-bit scale and min for K-quants (`Q4_K` / `Q5_K`), matching `get_scale_min_k4` in ggml.
#[inline(always)]
fn get_scale_min_k4(j: usize, q: &[u8]) -> (u8, u8) {
    if j < 4 {
        (q[j] & 63, q[j + 4] & 63)
    } else {
        (
            (q[j + 4] & 0x0F) | ((q[j - 4] >> 6) << 4),
            (q[j + 4] >> 4) | ((q[j] >> 6) << 4),
        )
    }
}

#[inline(always)]
fn dot_dispatch(a: &[f32], b: &[f32], tier: SimdTier) -> f32 {
    match tier {
        SimdTier::Avx512 => unsafe { dot_f32_avx512(a, b) },
        SimdTier::Avx2Fma => unsafe { dot_f32_avx2(a, b) },
        SimdTier::Sse2 => unsafe { dot_f32_sse2(a, b) },
    }
}

/// Quantized Q4_K row dot product (super-block = 144 bytes / 256 weights).
fn dot_q4_k_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let nb = x.len() / 256;
    let mut total = 0.0f32;
    let mut deq = [0.0f32; 32];
    for b in 0..nb {
        let blk = &row_bytes[b * 144..(b + 1) * 144];
        let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
        let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
        let scales = &blk[4..16];
        let qs = &blk[16..144];

        for chunk in 0..4 {
            let is = chunk * 2;
            let (sc1, m1) = get_scale_min_k4(is, scales);
            let (sc2, m2) = get_scale_min_k4(is + 1, scales);
            let d1 = d * (sc1 as f32);
            let min1 = dmin * (m1 as f32);
            let d2 = d * (sc2 as f32);
            let min2 = dmin * (m2 as f32);
            let q_off = chunk * 32;
            let x_off = b * 256 + chunk * 64;

            for l in 0..32 {
                deq[l] = d1 * ((qs[q_off + l] & 0x0F) as f32) - min1;
            }
            total += dot_dispatch(&deq, &x[x_off..x_off + 32], tier);

            for l in 0..32 {
                deq[l] = d2 * ((qs[q_off + l] >> 4) as f32) - min2;
            }
            total += dot_dispatch(&deq, &x[x_off + 32..x_off + 64], tier);
        }
    }
    total
}

/// Quantized Q5_K row dot product (super-block = 176 bytes / 256 weights).
fn dot_q5_k_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let nb = x.len() / 256;
    let mut total = 0.0f32;
    let mut deq = [0.0f32; 32];
    for b in 0..nb {
        let blk = &row_bytes[b * 176..(b + 1) * 176];
        let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
        let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
        let scales = &blk[4..16];
        let qh = &blk[16..48];
        let qs = &blk[48..176];

        for chunk in 0..4 {
            let is = chunk * 2;
            let (sc1, m1) = get_scale_min_k4(is, scales);
            let (sc2, m2) = get_scale_min_k4(is + 1, scales);
            let d1 = d * (sc1 as f32);
            let min1 = dmin * (m1 as f32);
            let d2 = d * (sc2 as f32);
            let min2 = dmin * (m2 as f32);
            let u1 = 1u8 << (chunk * 2);
            let u2 = 1u8 << (chunk * 2 + 1);
            let q_off = chunk * 32;
            let x_off = b * 256 + chunk * 64;

            for l in 0..32 {
                let hbit = if (qh[l] & u1) != 0 { 16 } else { 0 };
                deq[l] = d1 * (((qs[q_off + l] & 0x0F) + hbit) as f32) - min1;
            }
            total += dot_dispatch(&deq, &x[x_off..x_off + 32], tier);

            for l in 0..32 {
                let hbit = if (qh[l] & u2) != 0 { 16 } else { 0 };
                deq[l] = d2 * (((qs[q_off + l] >> 4) + hbit) as f32) - min2;
            }
            total += dot_dispatch(&deq, &x[x_off + 32..x_off + 64], tier);
        }
    }
    total
}

/// Quantized Q6_K row dot product (super-block = 210 bytes / 256 weights).
fn dot_q6_k_row(row_bytes: &[u8], x: &[f32], tier: SimdTier) -> f32 {
    let nb = x.len() / 256;
    let mut total = 0.0f32;
    let mut deq = [0.0f32; 128];
    for b in 0..nb {
        let blk = &row_bytes[b * 210..(b + 1) * 210];
        let d = f16_to_f32(u16::from_le_bytes([blk[208], blk[209]]));
        for half in 0..2 {
            let ql = &blk[half * 64..half * 64 + 64];
            let qh = &blk[128 + half * 32..128 + half * 32 + 32];
            let sc = &blk[192 + half * 8..192 + half * 8 + 8];
            for l in 0..32 {
                let is = l / 16;
                let q1 = (((ql[l] & 0x0F) | (((qh[l] >> 0) & 3) << 4)) as i32) - 32;
                let q2 = (((ql[l + 32] & 0x0F) | (((qh[l] >> 2) & 3) << 4)) as i32) - 32;
                let q3 = (((ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4)) as i32) - 32;
                let q4 = (((ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4)) as i32) - 32;
                deq[l] = d * ((sc[is] as i8) as f32) * (q1 as f32);
                deq[l + 32] = d * ((sc[is + 2] as i8) as f32) * (q2 as f32);
                deq[l + 64] = d * ((sc[is + 4] as i8) as f32) * (q3 as f32);
                deq[l + 96] = d * ((sc[is + 6] as i8) as f32) * (q4 as f32);
            }
            let x_off = b * 256 + half * 128;
            total += dot_dispatch(&deq, &x[x_off..x_off + 128], tier);
        }
    }
    total
}

// ============================= GGUF v2 / v3 PARSER =============================

#[derive(Clone, Copy, PartialEq, Eq)]
enum GgmlType {
    F32 = 0,
    F16 = 1,
    Q4_0 = 2,
    Q8_0 = 8,
    Q4K = 12,
    Q5K = 13,
    Q6K = 14,
}

impl GgmlType {
    fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::F32),
            1 => Some(Self::F16),
            2 => Some(Self::Q4_0),
            8 => Some(Self::Q8_0),
            12 => Some(Self::Q4K),
            13 => Some(Self::Q5K),
            14 => Some(Self::Q6K),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::F32 => "F32",
            Self::F16 => "F16",
            Self::Q4_0 => "Q4_0",
            Self::Q8_0 => "Q8_0",
            Self::Q4K => "Q4_K",
            Self::Q5K => "Q5_K",
            Self::Q6K => "Q6_K",
        }
    }

    fn row_bytes(self, cols: usize) -> usize {
        match self {
            Self::F32 => cols * 4,
            Self::F16 => cols * 2,
            Self::Q4_0 => (cols / 32) * 18,
            Self::Q8_0 => (cols / 32) * 34,
            Self::Q4K => (cols / 256) * 144,
            Self::Q5K => (cols / 256) * 176,
            Self::Q6K => (cols / 256) * 210,
        }
    }
}

#[derive(Clone, Copy)]
struct TensorView {
    offset: usize, // Byte offset into GGUF data section
    rows: usize,
    cols: usize,
    qtype: GgmlType,
}

struct GgufReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> GgufReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    #[allow(dead_code)]
    fn u8(&mut self) -> Option<u8> {
        let v = *self.data.get(self.pos)?;
        self.pos += 1;
        Some(v)
    }
    #[allow(dead_code)]
    fn u16(&mut self) -> Option<u16> {
        let s = self.data.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        let s = self.data.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(u32::from_le_bytes(s.try_into().unwrap()))
    }
    fn u64(&mut self) -> Option<u64> {
        let s = self.data.get(self.pos..self.pos + 8)?;
        self.pos += 8;
        Some(u64::from_le_bytes(s.try_into().unwrap()))
    }
    fn f32(&mut self) -> Option<f32> {
        Some(f32::from_bits(self.u32()?))
    }
    fn str(&mut self) -> Option<&'a str> {
        let len = self.u64()? as usize;
        let s = self.data.get(self.pos..self.pos + len)?;
        self.pos += len;
        core::str::from_utf8(s).ok()
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        if self.pos + n > self.data.len() {
            return None;
        }
        self.pos += n;
        Some(())
    }
    fn skip_val(&mut self, vtype: u32) -> Option<()> {
        match vtype {
            0 | 1 | 7 => self.skip(1),
            2 | 3 => self.skip(2),
            4 | 5 | 6 => self.skip(4),
            10 | 11 | 12 => self.skip(8),
            8 => {
                let len = self.u64()? as usize;
                self.skip(len)
            }
            9 => {
                let elem_type = self.u32()?;
                let count = self.u64()? as usize;
                for _ in 0..count {
                    self.skip_val(elem_type)?;
                }
                Some(())
            }
            _ => None,
        }
    }
}

struct GgufModel {
    arch: String,
    dim: usize,
    hidden_dim: usize,
    n_layers: usize,
    n_heads: usize,
    n_kv_heads: usize,
    vocab_size: usize,
    max_seq_len: usize,
    rope_freq_base: f32,
    rms_eps: f32,
    bos_id: usize,
    eos_id: usize,
    neox_rope: bool,
    tokens: Vec<String>,
    #[allow(dead_code)]
    scores: Vec<f32>,
    data_offset: usize,
    tensors: BTreeMap<String, TensorView>,
}

fn parse_gguf(data: &[u8]) -> Result<GgufModel, String> {
    if data.len() < 24 || &data[0..4] != b"GGUF" {
        return Err("Not a valid GGUF file (missing 'GGUF' magic)".to_string());
    }
    let mut r = GgufReader::new(data);
    r.skip(4);
    let version = r.u32().ok_or("Truncated GGUF version")?;
    if version != 2 && version != 3 {
        return Err(format!("Unsupported GGUF version {} (supported: v2, v3)", version));
    }
    let tensor_count = r.u64().ok_or("Truncated tensor count")? as usize;
    let kv_count = r.u64().ok_or("Truncated KV count")? as usize;

    let mut arch = String::from("llama");
    let mut dim = 0usize;
    let mut hidden_dim = 0usize;
    let mut n_layers = 0usize;
    let mut n_heads = 0usize;
    let mut n_kv_heads = 0usize;
    let mut max_seq_len = 512usize;
    let mut rope_freq_base = 10_000.0f32;
    let mut rms_eps = 1e-5f32;
    let mut bos_id = 1usize;
    let mut eos_id = 2usize;
    let mut alignment = 32usize;
    let mut tokens: Vec<String> = Vec::new();
    let mut scores: Vec<f32> = Vec::new();

    for _ in 0..kv_count {
        let key = r.str().ok_or("Truncated metadata key")?;
        let vtype = r.u32().ok_or("Truncated metadata type")?;
        if key == "general.architecture" && vtype == 8 {
            arch = r.str().unwrap_or("llama").to_string();
        } else if key == "general.alignment" && vtype == 4 {
            alignment = (r.u32().unwrap_or(32) as usize).max(1);
        } else if key.ends_with(".embedding_length") && vtype == 4 {
            dim = r.u32().unwrap_or(0) as usize;
        } else if key.ends_with(".feed_forward_length") && vtype == 4 {
            hidden_dim = r.u32().unwrap_or(0) as usize;
        } else if key.ends_with(".block_count") && vtype == 4 {
            n_layers = r.u32().unwrap_or(0) as usize;
        } else if key.ends_with(".attention.head_count") && vtype == 4 {
            n_heads = r.u32().unwrap_or(0) as usize;
        } else if key.ends_with(".attention.head_count_kv") && vtype == 4 {
            n_kv_heads = r.u32().unwrap_or(0) as usize;
        } else if key.ends_with(".context_length") && vtype == 4 {
            max_seq_len = (r.u32().unwrap_or(512) as usize).min(1024);
        } else if key.ends_with(".rope.freq_base") && vtype == 6 {
            rope_freq_base = r.f32().unwrap_or(10_000.0);
        } else if key.ends_with(".attention.layer_norm_rms_epsilon") && vtype == 6 {
            rms_eps = r.f32().unwrap_or(1e-5);
        } else if key == "tokenizer.ggml.bos_token_id" && vtype == 4 {
            bos_id = r.u32().unwrap_or(1) as usize;
        } else if key == "tokenizer.ggml.eos_token_id" && vtype == 4 {
            eos_id = r.u32().unwrap_or(2) as usize;
        } else if key == "tokenizer.ggml.tokens" && vtype == 9 {
            let et = r.u32().ok_or("Truncated tokens array")?;
            let cnt = r.u64().ok_or("Truncated tokens count")? as usize;
            if et == 8 {
                tokens.reserve(cnt);
                for _ in 0..cnt {
                    tokens.push(r.str().unwrap_or("").to_string());
                }
            } else {
                for _ in 0..cnt {
                    r.skip_val(et).ok_or("Skip token failed")?;
                }
            }
        } else if key == "tokenizer.ggml.scores" && vtype == 9 {
            let et = r.u32().ok_or("Truncated scores array")?;
            let cnt = r.u64().ok_or("Truncated scores count")? as usize;
            if et == 6 {
                scores.reserve(cnt);
                for _ in 0..cnt {
                    scores.push(r.f32().unwrap_or(0.0));
                }
            } else {
                for _ in 0..cnt {
                    r.skip_val(et).ok_or("Skip score failed")?;
                }
            }
        } else {
            r.skip_val(vtype).ok_or_else(|| format!("Failed skipping KV '{}'", key))?;
        }
    }

    if n_kv_heads == 0 {
        n_kv_heads = n_heads;
    }

    let mut tensors = BTreeMap::new();
    let mut unsupported_qtype: Option<u32> = None;
    for _ in 0..tensor_count {
        let name = r.str().ok_or("Truncated tensor name")?.to_string();
        let ndims = r.u32().ok_or("Truncated tensor ndims")? as usize;
        let mut dims = [1usize; 4];
        for d in 0..ndims.min(4) {
            dims[d] = r.u64().ok_or("Truncated tensor dim")? as usize;
        }
        for _ in 4..ndims {
            r.u64().ok_or("Truncated extra dim")?;
        }
        let qtype_raw = r.u32().ok_or("Truncated tensor type")?;
        let offset = r.u64().ok_or("Truncated tensor offset")? as usize;
        if let Some(qtype) = GgmlType::from_u32(qtype_raw) {
            // In GGUF, dims[0] = inner (cols), dims[1] = outer (rows)
            let cols = dims[0];
            let rows = if ndims >= 2 { dims[1] } else { 1 };
            tensors.insert(name, TensorView { offset, rows, cols, qtype });
        } else if unsupported_qtype.is_none() {
            unsupported_qtype = Some(qtype_raw);
        }
    }

    let data_offset = (r.pos + alignment - 1) & !(alignment - 1);
    let vocab_size = tokens.len();
    if dim == 0 || n_layers == 0 || n_heads == 0 || vocab_size == 0 {
        return Err("Incomplete GGUF model metadata (missing dim/layers/heads/vocab)".to_string());
    }
    if let Some(qt) = unsupported_qtype {
        // Warn only if a required weight tensor was skipped
        if !tensors.contains_key("blk.0.attn_q.weight") {
            return Err(format!(
                "Model uses unsupported quant type #{} (supported: F32, F16, Q4_0, Q8_0, Q4_K, Q5_K, Q6_K)",
                qt
            ));
        }
    }

    let neox_rope = arch == "qwen2" || arch == "phi3" || arch == "gemma" || arch == "gemma2";

    Ok(GgufModel {
        arch,
        dim,
        hidden_dim,
        n_layers,
        n_heads,
        n_kv_heads,
        vocab_size,
        max_seq_len,
        rope_freq_base,
        rms_eps,
        bos_id,
        eos_id,
        neox_rope,
        tokens,
        scores,
        data_offset,
        tensors,
    })
}

// ============================= SMP + SIMD TRANSFORMER ENGINE =============================

fn read_tensor_f32(data: &[u8], data_off: usize, tv: &TensorView, out: &mut [f32]) {
    let base = data_off + tv.offset;
    match tv.qtype {
        GgmlType::F32 => {
            for (i, o) in out.iter_mut().enumerate() {
                let p = base + i * 4;
                *o = f32::from_le_bytes(data[p..p + 4].try_into().unwrap());
            }
        }
        GgmlType::F16 => {
            for (i, o) in out.iter_mut().enumerate() {
                let p = base + i * 2;
                *o = f16_to_f32(u16::from_le_bytes([data[p], data[p + 1]]));
            }
        }
        GgmlType::Q4_0 => {
            let nb = out.len() / 32;
            for b in 0..nb {
                let blk = &data[base + b * 18..base + (b + 1) * 18];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                for j in 0..16 {
                    let byte = blk[2 + j];
                    out[b * 32 + j] = (((byte & 0x0F) as i32 - 8) as f32) * d;
                    out[b * 32 + 16 + j] = (((byte >> 4) as i32 - 8) as f32) * d;
                }
            }
        }
        GgmlType::Q8_0 => {
            let nb = out.len() / 32;
            for b in 0..nb {
                let blk = &data[base + b * 34..base + (b + 1) * 34];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                for j in 0..32 {
                    out[b * 32 + j] = ((blk[2 + j] as i8) as f32) * d;
                }
            }
        }
        GgmlType::Q4K => {
            let nb = out.len() / 256;
            for b in 0..nb {
                let blk = &data[base + b * 144..base + (b + 1) * 144];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
                let scales = &blk[4..16];
                let qs = &blk[16..144];
                for chunk in 0..4 {
                    let is = chunk * 2;
                    let (sc1, m1) = get_scale_min_k4(is, scales);
                    let (sc2, m2) = get_scale_min_k4(is + 1, scales);
                    let d1 = d * (sc1 as f32);
                    let min1 = dmin * (m1 as f32);
                    let d2 = d * (sc2 as f32);
                    let min2 = dmin * (m2 as f32);
                    let q_off = chunk * 32;
                    let o_off = b * 256 + chunk * 64;
                    for l in 0..32 {
                        out[o_off + l] = d1 * ((qs[q_off + l] & 0x0F) as f32) - min1;
                        out[o_off + 32 + l] = d2 * ((qs[q_off + l] >> 4) as f32) - min2;
                    }
                }
            }
        }
        GgmlType::Q5K => {
            let nb = out.len() / 256;
            for b in 0..nb {
                let blk = &data[base + b * 176..base + (b + 1) * 176];
                let d = f16_to_f32(u16::from_le_bytes([blk[0], blk[1]]));
                let dmin = f16_to_f32(u16::from_le_bytes([blk[2], blk[3]]));
                let scales = &blk[4..16];
                let qh = &blk[16..48];
                let qs = &blk[48..176];
                for chunk in 0..4 {
                    let is = chunk * 2;
                    let (sc1, m1) = get_scale_min_k4(is, scales);
                    let (sc2, m2) = get_scale_min_k4(is + 1, scales);
                    let d1 = d * (sc1 as f32);
                    let min1 = dmin * (m1 as f32);
                    let d2 = d * (sc2 as f32);
                    let min2 = dmin * (m2 as f32);
                    let u1 = 1u8 << (chunk * 2);
                    let u2 = 1u8 << (chunk * 2 + 1);
                    let q_off = chunk * 32;
                    let o_off = b * 256 + chunk * 64;
                    for l in 0..32 {
                        let h1 = if (qh[l] & u1) != 0 { 16 } else { 0 };
                        let h2 = if (qh[l] & u2) != 0 { 16 } else { 0 };
                        out[o_off + l] = d1 * (((qs[q_off + l] & 0x0F) + h1) as f32) - min1;
                        out[o_off + 32 + l] = d2 * (((qs[q_off + l] >> 4) + h2) as f32) - min2;
                    }
                }
            }
        }
        GgmlType::Q6K => {
            let nb = out.len() / 256;
            for b in 0..nb {
                let blk = &data[base + b * 210..base + (b + 1) * 210];
                let d = f16_to_f32(u16::from_le_bytes([blk[208], blk[209]]));
                for half in 0..2 {
                    let ql = &blk[half * 64..half * 64 + 64];
                    let qh = &blk[128 + half * 32..128 + half * 32 + 32];
                    let sc = &blk[192 + half * 8..192 + half * 8 + 8];
                    let o_off = b * 256 + half * 128;
                    for l in 0..32 {
                        let is = l / 16;
                        let q1 = (((ql[l] & 0x0F) | (((qh[l] >> 0) & 3) << 4)) as i32) - 32;
                        let q2 = (((ql[l + 32] & 0x0F) | (((qh[l] >> 2) & 3) << 4)) as i32) - 32;
                        let q3 = (((ql[l] >> 4) | (((qh[l] >> 4) & 3) << 4)) as i32) - 32;
                        let q4 = (((ql[l + 32] >> 4) | (((qh[l] >> 6) & 3) << 4)) as i32) - 32;
                        out[o_off + l] = d * ((sc[is] as i8) as f32) * (q1 as f32);
                        out[o_off + l + 32] = d * ((sc[is + 2] as i8) as f32) * (q2 as f32);
                        out[o_off + l + 64] = d * ((sc[is + 4] as i8) as f32) * (q3 as f32);
                        out[o_off + l + 96] = d * ((sc[is + 6] as i8) as f32) * (q4 as f32);
                    }
                }
            }
        }
    }
}

fn read_embedding_row(data: &[u8], data_off: usize, tv: &TensorView, token: usize, out: &mut [f32]) {
    let rbytes = tv.qtype.row_bytes(tv.cols);
    let row_tv = TensorView {
        offset: tv.offset + token * rbytes,
        rows: 1,
        cols: tv.cols,
        qtype: tv.qtype,
    };
    read_tensor_f32(data, data_off, &row_tv, out);
}

/// Multi-core SMP + 3-tier SIMD Matrix-Vector multiplication: `out[rows] = W[rows x cols] * x[cols]`.
fn matmul_smp(
    out: &mut [f32],
    x: &[f32],
    data: &[u8],
    data_off: usize,
    tv: &TensorView,
    tier: SimdTier,
) {
    let rows = out.len().min(tv.rows);
    let cols = x.len().min(tv.cols);
    let rbytes = tv.qtype.row_bytes(cols);
    let w_base = data_off + tv.offset;
    let out_ptr = out.as_mut_ptr() as usize;
    let x_ptr = x.as_ptr() as usize;
    let d_ptr = data.as_ptr() as usize;
    let qtype = tv.qtype;

    smp::parallel_for(rows, |r_start, r_end| {
        let xs = unsafe { core::slice::from_raw_parts(x_ptr as *const f32, cols) };
        let op = out_ptr as *mut f32;
        for r in r_start..r_end {
            let row_slice = unsafe {
                core::slice::from_raw_parts((d_ptr + w_base + r * rbytes) as *const u8, rbytes)
            };
            let val = match qtype {
                GgmlType::Q4_0 => dot_q4_0_row(row_slice, xs, tier),
                GgmlType::Q8_0 => dot_q8_0_row(row_slice, xs, tier),
                GgmlType::Q4K => dot_q4_k_row(row_slice, xs, tier),
                GgmlType::Q5K => dot_q5_k_row(row_slice, xs, tier),
                GgmlType::Q6K => dot_q6_k_row(row_slice, xs, tier),
                GgmlType::F16 => dot_f16_row(row_slice, xs, tier),
                GgmlType::F32 => dot_f32_row(row_slice, xs, tier),
            };
            unsafe {
                *op.add(r) = val;
            }
        }
    });
}

fn rmsnorm(out: &mut [f32], x: &[f32], weight: &[f32], eps: f32) {
    let mut ss = 0.0f32;
    for &v in x {
        ss += v * v;
    }
    let inv = 1.0 / sqrtf(ss / (x.len() as f32) + eps);
    for i in 0..x.len() {
        out[i] = x[i] * inv * weight[i];
    }
}

fn softmax(x: &mut [f32]) {
    let mut max_v = f32::NEG_INFINITY;
    for &v in x.iter() {
        if v > max_v {
            max_v = v;
        }
    }
    let mut sum = 0.0f32;
    for v in x.iter_mut() {
        *v = expf(*v - max_v);
        sum += *v;
    }
    let inv = 1.0 / sum.max(1e-20);
    for v in x.iter_mut() {
        *v *= inv;
    }
}

struct RunState {
    x: Vec<f32>,
    xb: Vec<f32>,
    xb2: Vec<f32>,
    hb: Vec<f32>,
    hb2: Vec<f32>,
    q: Vec<f32>,
    k: Vec<f32>,
    v: Vec<f32>,
    att: Vec<f32>,
    logits: Vec<f32>,
    key_cache: Vec<f32>,
    val_cache: Vec<f32>,
    norm_tmp: Vec<f32>,
    bias_tmp: Vec<f32>,
}

impl RunState {
    fn new(m: &GgufModel) -> Self {
        let kv_dim = (m.dim * m.n_kv_heads) / m.n_heads;
        Self {
            x: vec![0.0; m.dim],
            xb: vec![0.0; m.dim],
            xb2: vec![0.0; m.dim],
            hb: vec![0.0; m.hidden_dim],
            hb2: vec![0.0; m.hidden_dim],
            q: vec![0.0; m.dim],
            k: vec![0.0; kv_dim],
            v: vec![0.0; kv_dim],
            att: vec![0.0; m.n_heads * m.max_seq_len],
            logits: vec![0.0; m.vocab_size],
            key_cache: vec![0.0; m.n_layers * m.max_seq_len * kv_dim],
            val_cache: vec![0.0; m.n_layers * m.max_seq_len * kv_dim],
            norm_tmp: vec![0.0; m.dim],
            bias_tmp: vec![0.0; m.dim],
        }
    }
}

fn forward_token(
    m: &GgufModel,
    data: &[u8],
    st: &mut RunState,
    token: usize,
    pos: usize,
    tier: SimdTier,
) -> Result<(), &'static str> {
    let dim = m.dim;
    let head_size = dim / m.n_heads;
    let kv_dim = head_size * m.n_kv_heads;
    let kv_mul = (m.n_heads / m.n_kv_heads).max(1);

    let emb = m.tensors.get("token_embd.weight").ok_or("Missing token_embd.weight")?;
    read_embedding_row(data, m.data_offset, emb, token.min(m.vocab_size - 1), &mut st.x);

    for l in 0..m.n_layers {
        // 1. Attention RMSNorm
        let an_name = format!("blk.{}.attn_norm.weight", l);
        let an_tv = m.tensors.get(&an_name).ok_or("Missing attn_norm.weight")?;
        read_tensor_f32(data, m.data_offset, an_tv, &mut st.norm_tmp);
        rmsnorm(&mut st.xb, &st.x, &st.norm_tmp, m.rms_eps);

        // 2. Q, K, V projections (SMP + SIMD)
        let wq = m.tensors.get(&format!("blk.{}.attn_q.weight", l)).ok_or("Missing attn_q")?;
        let wk = m.tensors.get(&format!("blk.{}.attn_k.weight", l)).ok_or("Missing attn_k")?;
        let wv = m.tensors.get(&format!("blk.{}.attn_v.weight", l)).ok_or("Missing attn_v")?;
        matmul_smp(&mut st.q, &st.xb, data, m.data_offset, wq, tier);
        matmul_smp(&mut st.k, &st.xb, data, m.data_offset, wk, tier);
        matmul_smp(&mut st.v, &st.xb, data, m.data_offset, wv, tier);

        // Optional Qwen2 attention biases
        if let Some(bq) = m.tensors.get(&format!("blk.{}.attn_q.bias", l)) {
            read_tensor_f32(data, m.data_offset, bq, &mut st.bias_tmp[..dim]);
            for i in 0..dim { st.q[i] += st.bias_tmp[i]; }
        }
        if let Some(bk) = m.tensors.get(&format!("blk.{}.attn_k.bias", l)) {
            read_tensor_f32(data, m.data_offset, bk, &mut st.bias_tmp[..kv_dim]);
            for i in 0..kv_dim { st.k[i] += st.bias_tmp[i]; }
        }
        if let Some(bv) = m.tensors.get(&format!("blk.{}.attn_v.bias", l)) {
            read_tensor_f32(data, m.data_offset, bv, &mut st.bias_tmp[..kv_dim]);
            for i in 0..kv_dim { st.v[i] += st.bias_tmp[i]; }
        }

        // 3. RoPE (Rotary Positional Embeddings)
        let half = head_size / 2;
        for h in 0..m.n_heads {
            let q_off = h * head_size;
            for i in 0..half {
                let freq = 1.0 / powf_base_exp(m.rope_freq_base, (2 * i) as f32 / head_size as f32);
                let (sin_v, cos_v) = sin_cos_f32((pos as f32) * freq);
                if m.neox_rope {
                    let q0 = st.q[q_off + i];
                    let q1 = st.q[q_off + i + half];
                    st.q[q_off + i] = q0 * cos_v - q1 * sin_v;
                    st.q[q_off + i + half] = q0 * sin_v + q1 * cos_v;
                    if h < m.n_kv_heads {
                        let k0 = st.k[q_off + i];
                        let k1 = st.k[q_off + i + half];
                        st.k[q_off + i] = k0 * cos_v - k1 * sin_v;
                        st.k[q_off + i + half] = k0 * sin_v + k1 * cos_v;
                    }
                } else {
                    let q0 = st.q[q_off + 2 * i];
                    let q1 = st.q[q_off + 2 * i + 1];
                    st.q[q_off + 2 * i] = q0 * cos_v - q1 * sin_v;
                    st.q[q_off + 2 * i + 1] = q0 * sin_v + q1 * cos_v;
                    if h < m.n_kv_heads {
                        let k0 = st.k[q_off + 2 * i];
                        let k1 = st.k[q_off + 2 * i + 1];
                        st.k[q_off + 2 * i] = k0 * cos_v - k1 * sin_v;
                        st.k[q_off + 2 * i + 1] = k0 * sin_v + k1 * cos_v;
                    }
                }
            }
        }

        // 4. Store K, V in KV-Cache
        let loff = l * m.max_seq_len * kv_dim;
        let coff = loff + pos * kv_dim;
        st.key_cache[coff..coff + kv_dim].copy_from_slice(&st.k);
        st.val_cache[coff..coff + kv_dim].copy_from_slice(&st.v);

        // 5. Multi-Head Grouped-Query Attention
        let inv_sqrt_hs = 1.0 / sqrtf(head_size as f32);
        for h in 0..m.n_heads {
            let q_h = &st.q[h * head_size..(h + 1) * head_size];
            let att_h = &mut st.att[h * m.max_seq_len..h * m.max_seq_len + pos + 1];
            let kvh = h / kv_mul;
            for t in 0..=pos {
                let k_off = loff + t * kv_dim + kvh * head_size;
                let k_t = &st.key_cache[k_off..k_off + head_size];
                let mut score = 0.0f32;
                for i in 0..head_size {
                    score += q_h[i] * k_t[i];
                }
                att_h[t] = score * inv_sqrt_hs;
            }
            softmax(att_h);
            let out_h = &mut st.xb[h * head_size..(h + 1) * head_size];
            out_h.fill(0.0);
            for t in 0..=pos {
                let a = att_h[t];
                let v_off = loff + t * kv_dim + kvh * head_size;
                for i in 0..head_size {
                    out_h[i] += a * st.val_cache[v_off + i];
                }
            }
        }

        // 6. Output projection + residual
        let wo = m.tensors.get(&format!("blk.{}.attn_output.weight", l)).ok_or("Missing attn_output")?;
        matmul_smp(&mut st.xb2, &st.xb, data, m.data_offset, wo, tier);
        for i in 0..dim {
            st.x[i] += st.xb2[i];
        }

        // 7. FFN RMSNorm + SwiGLU MLP
        let fn_tv = m.tensors.get(&format!("blk.{}.ffn_norm.weight", l)).ok_or("Missing ffn_norm")?;
        read_tensor_f32(data, m.data_offset, fn_tv, &mut st.norm_tmp);
        rmsnorm(&mut st.xb, &st.x, &st.norm_tmp, m.rms_eps);

        let w1 = m.tensors.get(&format!("blk.{}.ffn_gate.weight", l)).ok_or("Missing ffn_gate")?;
        let w3 = m.tensors.get(&format!("blk.{}.ffn_up.weight", l)).ok_or("Missing ffn_up")?;
        let w2 = m.tensors.get(&format!("blk.{}.ffn_down.weight", l)).ok_or("Missing ffn_down")?;
        matmul_smp(&mut st.hb, &st.xb, data, m.data_offset, w1, tier);
        matmul_smp(&mut st.hb2, &st.xb, data, m.data_offset, w3, tier);

        for i in 0..m.hidden_dim {
            let v = st.hb[i];
            let silu = v / (1.0 + expf(-v));
            st.hb[i] = silu * st.hb2[i];
        }

        matmul_smp(&mut st.xb, &st.hb, data, m.data_offset, w2, tier);
        for i in 0..dim {
            st.x[i] += st.xb[i];
        }
    }

    // 8. Final RMSNorm + LM Head
    let on_tv = m.tensors.get("output_norm.weight").ok_or("Missing output_norm.weight")?;
    read_tensor_f32(data, m.data_offset, on_tv, &mut st.norm_tmp);
    rmsnorm(&mut st.xb, &st.x, &st.norm_tmp, m.rms_eps);

    let lm = m
        .tensors
        .get("output.weight")
        .or_else(|| m.tensors.get("token_embd.weight"))
        .ok_or("Missing output.weight")?;
    matmul_smp(&mut st.logits, &st.xb, data, m.data_offset, lm, tier);
    Ok(())
}

// ============================= BPE TOKENIZER, CHAT TEMPLATES & SAMPLER =============================

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChatTemplate {
    ChatMl { im_start: usize, im_end: usize },
    Llama3 { start_hdr: usize, end_hdr: usize, eot: usize },
    Zephyr,
    Raw,
}

impl ChatTemplate {
    fn name(self) -> &'static str {
        match self {
            Self::ChatMl { .. } => "ChatML",
            Self::Llama3 { .. } => "Llama-3",
            Self::Zephyr => "Zephyr",
            Self::Raw => "Raw",
        }
    }
}

struct Tokenizer<'a> {
    tok_map: BTreeMap<&'a str, usize>,
    uses_sp: bool,
    uses_g: bool,
    template: ChatTemplate,
    bos_id: usize,
    eos_id: usize,
    vocab_size: usize,
}

impl<'a> Tokenizer<'a> {
    fn new(m: &'a GgufModel) -> Self {
        let mut tok_map: BTreeMap<&'a str, usize> = BTreeMap::new();
        for (id, t) in m.tokens.iter().enumerate() {
            tok_map.insert(t.as_str(), id);
        }
        let uses_sp = tok_map.contains_key("\u{2581}the") || tok_map.contains_key("\u{2581}");
        let uses_g = !uses_sp && (tok_map.contains_key("\u{0120}the") || tok_map.contains_key("\u{0120}"));

        let template = if let (Some(&im_start), Some(&im_end)) =
            (tok_map.get("<|im_start|>"), tok_map.get("<|im_end|>"))
        {
            ChatTemplate::ChatMl { im_start, im_end }
        } else if let (Some(&start_hdr), Some(&end_hdr), Some(&eot)) = (
            tok_map.get("<|start_header_id|>"),
            tok_map.get("<|end_header_id|>"),
            tok_map.get("<|eot_id|>"),
        ) {
            ChatTemplate::Llama3 { start_hdr, end_hdr, eot }
        } else if tok_map.contains_key("<|user|>") && tok_map.contains_key("<|assistant|>") {
            ChatTemplate::Zephyr
        } else {
            ChatTemplate::Raw
        };

        Self {
            tok_map,
            uses_sp,
            uses_g,
            template,
            bos_id: m.bos_id,
            eos_id: m.eos_id,
            vocab_size: m.vocab_size,
        }
    }

    fn is_stop(&self, id: usize) -> bool {
        if id == self.eos_id {
            return true;
        }
        match self.template {
            ChatTemplate::ChatMl { im_end, .. } => id == im_end,
            ChatTemplate::Llama3 { eot, .. } => id == eot,
            _ => false,
        }
    }

    fn encode_text_into(&self, text: &str, add_sp_prefix: bool, out: &mut Vec<usize>) {
        let norm = if self.uses_sp {
            let mut s = String::new();
            if add_sp_prefix {
                s.push('\u{2581}');
            }
            for ch in text.chars() {
                if ch == ' ' { s.push('\u{2581}'); } else { s.push(ch); }
            }
            s
        } else if self.uses_g {
            let mut s = String::new();
            for ch in text.chars() {
                if ch == ' ' {
                    s.push('\u{0120}');
                } else if ch == '\n' {
                    s.push('\u{010A}');
                } else {
                    s.push(ch);
                }
            }
            s
        } else {
            text.to_string()
        };

        // Greedy longest-match tokenization (fast, zero-dependency, works across SentencePiece & BPE!)
        let mut pos = 0usize;
        while pos < norm.len() {
            let rem = &norm[pos..];
            let mut best_len = 0usize;
            let mut best_id = None;
            let max_try = rem.len().min(32);
            for end in (1..=max_try).rev() {
                if !rem.is_char_boundary(end) {
                    continue;
                }
                if let Some(&id) = self.tok_map.get(&rem[..end]) {
                    best_len = end;
                    best_id = Some(id);
                    break;
                }
            }
            if let Some(id) = best_id {
                out.push(id);
                pos += best_len;
            } else {
                let b = rem.as_bytes()[0];
                let hex = format!("<0x{:02X}>", b);
                if let Some(&id) = self.tok_map.get(hex.as_str()) {
                    out.push(id);
                }
                pos += 1;
            }
        }
    }

    /// Format a user turn using the auto-detected chat template.
    /// `first_turn == true` emits BOS + system prompt; subsequent turns append cleanly to the KV cache!
    fn encode_chat_turn(&self, user_msg: &str, first_turn: bool) -> Vec<usize> {
        let mut out = Vec::new();
        const SYS_PROMPT: &str = "You are a helpful, concise AI assistant running bare-metal on ArnsOS.";
        match self.template {
            ChatTemplate::ChatMl { im_start, im_end } => {
                if first_turn {
                    out.push(im_start);
                    self.encode_text_into("system\n", false, &mut out);
                    self.encode_text_into(SYS_PROMPT, false, &mut out);
                    out.push(im_end);
                    self.encode_text_into("\n", false, &mut out);
                } else {
                    out.push(im_end);
                    self.encode_text_into("\n", false, &mut out);
                }
                out.push(im_start);
                self.encode_text_into("user\n", false, &mut out);
                self.encode_text_into(user_msg, false, &mut out);
                out.push(im_end);
                self.encode_text_into("\n", false, &mut out);
                out.push(im_start);
                self.encode_text_into("assistant\n", false, &mut out);
            }
            ChatTemplate::Llama3 { start_hdr, end_hdr, eot } => {
                if first_turn {
                    if self.bos_id < self.vocab_size {
                        out.push(self.bos_id);
                    }
                    out.push(start_hdr);
                    self.encode_text_into("system", false, &mut out);
                    out.push(end_hdr);
                    self.encode_text_into("\n\n", false, &mut out);
                    self.encode_text_into(SYS_PROMPT, false, &mut out);
                    out.push(eot);
                } else {
                    out.push(eot);
                }
                out.push(start_hdr);
                self.encode_text_into("user", false, &mut out);
                out.push(end_hdr);
                self.encode_text_into("\n\n", false, &mut out);
                self.encode_text_into(user_msg, false, &mut out);
                out.push(eot);
                out.push(start_hdr);
                self.encode_text_into("assistant", false, &mut out);
                out.push(end_hdr);
                self.encode_text_into("\n\n", false, &mut out);
            }
            ChatTemplate::Zephyr => {
                if first_turn {
                    if self.bos_id < self.vocab_size {
                        out.push(self.bos_id);
                    }
                    self.encode_text_into("<|system|>\n", false, &mut out);
                    self.encode_text_into(SYS_PROMPT, true, &mut out);
                    out.push(self.eos_id);
                    self.encode_text_into("\n", false, &mut out);
                } else {
                    out.push(self.eos_id);
                    self.encode_text_into("\n", false, &mut out);
                }
                self.encode_text_into("<|user|>\n", false, &mut out);
                self.encode_text_into(user_msg, true, &mut out);
                out.push(self.eos_id);
                self.encode_text_into("\n<|assistant|>\n", false, &mut out);
            }
            ChatTemplate::Raw => {
                if first_turn && self.bos_id < self.vocab_size {
                    out.push(self.bos_id);
                }
                self.encode_text_into(user_msg, true, &mut out);
            }
        }
        out
    }
}

fn decode_token(m: &GgufModel, id: usize) -> String {
    let raw = m.tokens.get(id).map(|s| s.as_str()).unwrap_or("");
    if raw.starts_with("<0x") && raw.ends_with('>') && raw.len() == 6 {
        if let Ok(b) = u8::from_str_radix(&raw[3..5], 16) {
            if b.is_ascii() {
                return (b as char).to_string();
            }
        }
        return String::new();
    }
    raw.replace('\u{2581}', " ")
        .replace('\u{0120}', " ")
        .replace('\u{010A}', "\n")
}

fn sample_next(logits: &mut [f32], temp: f32, rng: &mut u64) -> usize {
    if temp <= 0.05 {
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in logits.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        return best_i;
    }
    let inv_t = 1.0 / temp;
    for v in logits.iter_mut() {
        *v *= inv_t;
    }
    softmax(logits);

    // Xorshift64* PRNG
    *rng ^= *rng >> 12;
    *rng ^= *rng << 25;
    *rng ^= *rng >> 27;
    let r = ((*rng).wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u32 << 24) as f32;

    let mut cdf = 0.0f32;
    for (i, &p) in logits.iter().enumerate() {
        cdf += p;
        if r < cdf {
            return i;
        }
    }
    logits.len().saturating_sub(1)
}

// ============================= PUBLIC ENTRY POINT =============================

fn load_model_bytes(path: &str) -> Result<Vec<u8>, String> {
    if let Some(sub) = path.strip_prefix("/ntfs/") {
        return crate::ntfs::read_file(sub).map_err(|e| format!("NTFS read error: {}", e));
    }
    if path.starts_with("/ntfs") && path[5..].chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
        if let Some((num_s, rest)) = path[5..].split_once('/') {
            if let Ok(vidx) = num_s.parse::<usize>() {
                if !crate::ntfs::select_volume(vidx) {
                    return Err(format!("NTFS volume {} not found", vidx));
                }
                return crate::ntfs::read_file(rest).map_err(|e| format!("NTFS{} read error: {}", vidx, e));
            }
        }
    }
    if let Some(sub) = path.strip_prefix("/fat/") {
        return crate::fat32::read_file(sub).map_err(|e| format!("FAT32 read error: {}", e));
    }
    let (in_ntfs, ncwd) = crate::shell::cwd_is_ntfs();
    if in_ntfs {
        let full = crate::shell::resolve_fat_path(&ncwd, path);
        return crate::ntfs::read_file(&full).map_err(|e| format!("NTFS read error ({}): {}", full, e));
    }
    let (in_fat, fcwd) = crate::shell::cwd_is_fat32();
    if in_fat {
        let full = crate::shell::resolve_fat_path(&fcwd, path);
        return crate::fat32::read_file(&full).map_err(|e| format!("FAT32 read error ({}): {}", full, e));
    }
    ramfs::read(path).ok_or_else(|| format!("File not found: '{}'", path))
}

pub fn run(arg: &str) {
    let trimmed = arg.trim();
    let tier = detect_simd_tier();
    let cores = smp::online_cpus();

    if trimmed.is_empty() {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!(
            "=== ArnsAI — Local Bare-Metal LLM Engine ({} cores | SIMD: {}) ===",
            cores,
            tier.name()
        );
        vga_buffer::clear_color();
        println!("Usage:");
        println!("  ai <model.gguf>                  - Interactive streaming chat");
        println!("  ai <model.gguf> \"<prompt>\"       - Single-shot generation");
        println!("  ai info <model.gguf>             - Inspect GGUF model metadata");
        println!("Supported: GGUF v2/v3 (LLaMA / Qwen2 / SmolLM) in Q4_0, Q8_0, Q4_K, Q5_K, Q6_K, F16, F32.");
        println!("Tip: Models can be loaded from ArnsFS, /ntfs/..., or /fat/...");
        return;
    }

    if let Some(path) = trimmed.strip_prefix("info ") {
        let p = path.trim().trim_matches('"');
        println!("Loading '{}'...", p);
        let data = match load_model_bytes(p) {
            Ok(d) => d,
            Err(e) => { println!("ai: {}", e); return; }
        };
        match parse_gguf(&data) {
            Ok(m) => {
                let sample_q = m
                    .tensors
                    .get("blk.0.attn_q.weight")
                    .map(|t| t.qtype.name())
                    .unwrap_or("?");
                let tok = Tokenizer::new(&m);
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== GGUF Model Info: '{}' ===", p);
                vga_buffer::clear_color();
                println!("  Architecture : {} (RoPE: {} | Chat: {})", m.arch, if m.neox_rope { "NeoX/Split" } else { "LLaMA" }, tok.template.name());
                println!("  Dimensions   : dim={} | ffn={} | layers={} | heads={} (kv={})", m.dim, m.hidden_dim, m.n_layers, m.n_heads, m.n_kv_heads);
                println!("  Vocab / Ctx  : {} tokens | ctx_len={} | quant={}", m.vocab_size, m.max_seq_len, sample_q);
                println!("  File / SIMD  : {} | {} cores | {}", crate::shell::fmt_size(data.len() as u64), cores, tier.name());
            }
            Err(e) => println!("ai info: {}", e),
        }
        return;
    }

    // Parse `<model_path>` and optional `"<prompt>"`
    let (model_path, single_prompt) = if let Some(rest) = trimmed.strip_prefix('"') {
        if let Some((p, after)) = rest.split_once('"') {
            let pr = after.trim().trim_matches('"');
            (p, if pr.is_empty() { None } else { Some(pr) })
        } else {
            (rest, None)
        }
    } else if let Some((p, after)) = trimmed.split_once(' ') {
        let pr = after.trim().trim_matches('"');
        (p, if pr.is_empty() { None } else { Some(pr) })
    } else {
        (trimmed, None)
    };

    println!("ArnsAI: Loading '{}' ({} cores | {})...", model_path, cores, tier.name());
    let data = match load_model_bytes(model_path) {
        Ok(d) => d,
        Err(e) => { println!("ai: {}", e); return; }
    };
    let model = match parse_gguf(&data) {
        Ok(m) => m,
        Err(e) => { println!("ai: {}", e); return; }
    };

    let tokenizer = Tokenizer::new(&model);

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "Loaded {} ({}L, dim={}, vocab={}, chat={}) | {} cores | {}",
        model.arch,
        model.n_layers,
        model.dim,
        model.vocab_size,
        tokenizer.template.name(),
        cores,
        tier.name()
    );
    vga_buffer::clear_color();

    let mut state = RunState::new(&model);
    let mut rng = unsafe { core::arch::x86_64::_rdtsc() } | 1;
    let mut kv_pos = 0usize;

    let mut generate = |prompt: &str, max_new: usize, keep_history: bool, kv_pos: &mut usize| {
        if !keep_history || *kv_pos + 128 >= model.max_seq_len {
            *kv_pos = 0;
        }
        let first_turn = *kv_pos == 0;
        let prompt_tokens = tokenizer.encode_chat_turn(prompt, first_turn);
        if prompt_tokens.is_empty() {
            return;
        }
        // If prompt wouldn't fit in remaining context, reset KV cache and retry as first turn
        let (prompt_tokens, mut pos) = if *kv_pos + prompt_tokens.len() + 16 >= model.max_seq_len {
            *kv_pos = 0;
            (tokenizer.encode_chat_turn(prompt, true), 0usize)
        } else {
            (prompt_tokens, *kv_pos)
        };

        let mut token = prompt_tokens[0];
        let prompt_end = pos + prompt_tokens.len();
        let limit = (prompt_end + max_new).min(model.max_seq_len);
        let mut gen_start_tick = 0u64;
        let mut gen_count = 0usize;

        vga_buffer::set_color(Color::LightCyan, Color::Black);
        while pos < limit {
            if let Err(e) = forward_token(&model, &data, &mut state, token, pos, tier) {
                println!("\n[ai error: {}]", e);
                break;
            }
            let next = if pos + 1 < prompt_end {
                prompt_tokens[pos + 1 - (prompt_end - prompt_tokens.len())]
            } else {
                if gen_count == 0 {
                    gen_start_tick = interrupts::ticks();
                }
                let n = sample_next(&mut state.logits, 0.7, &mut rng);
                if tokenizer.is_stop(n) {
                    pos += 1;
                    break;
                }
                let piece = decode_token(&model, n);
                print!("{}", piece);
                gen_count += 1;
                // Allow Esc to stop streaming mid-reply
                if interrupts::pop_scancode() == Some(0x01) {
                    pos += 1;
                    break;
                }
                n
            };
            token = next;
            pos += 1;
        }
        vga_buffer::clear_color();
        *kv_pos = if keep_history { pos } else { 0 };

        let dt_ticks = if gen_count > 0 {
            interrupts::ticks().wrapping_sub(gen_start_tick).max(1)
        } else {
            1
        };
        let tok_x10 = (gen_count as u64 * interrupts::TIMER_HZ * 10) / dt_ticks;
        vga_buffer::set_color(Color::DarkGray, Color::Black);
        println!(
            "\n  [{} tokens | {}.{} tok/s | ctx {}/{} | {} cores | {}]",
            gen_count,
            tok_x10 / 10,
            tok_x10 % 10,
            *kv_pos,
            model.max_seq_len,
            cores,
            tier.name()
        );
        vga_buffer::clear_color();
    };

    if let Some(p) = single_prompt {
        generate(p, 256, false, &mut kv_pos);
        return;
    }

    println!("Interactive chat ready! Commands: 'clear' (reset memory), 'exit'/'quit' (Esc stops reply).\n");
    loop {
        vga_buffer::set_color(Color::Yellow, Color::Black);
        print!("You> ");
        vga_buffer::clear_color();
        let line = interrupts::read_line_blocking();
        let q = line.trim();
        if q.is_empty() {
            continue;
        }
        if q == "exit" || q == "quit" {
            break;
        }
        if q == "clear" || q == "reset" {
            kv_pos = 0;
            println!("  [Conversation memory cleared]");
            continue;
        }
        generate(q, 256, true, &mut kv_pos);
    }
}
