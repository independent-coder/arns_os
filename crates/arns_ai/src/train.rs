//! Pure-Rust `#![no_std]` Character-Level Neural Language Model Trainer (Embeddings + Context MLP + Softmax/CE + AdamW).
//!
//! Designed for fast, real-time on-device training inside ArnsOS (`ai train [file.txt] [steps]`).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use libm::{expf, logf, sqrtf, tanhf};

#[inline]
fn has_avx2_fma() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        let leaf0 = core::arch::x86_64::__cpuid(0);
        let leaf1 = core::arch::x86_64::__cpuid(1);
        let has_fma = (leaf1.ecx & (1 << 12)) != 0;
        let has_osxsave = (leaf1.ecx & (1 << 27)) != 0;
        if leaf0.eax >= 7 && has_fma && has_osxsave {
            let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
            return (leaf7.ebx & (1 << 5)) != 0;
        }
        false
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn dot_f32_avx2_fma(a: &[f32], b: &[f32]) -> f32 {
    use core::arch::x86_64::*;
    let n = a.len().min(b.len());
    let mut i = 0usize;
    let mut acc0 = _mm256_setzero_ps();
    let mut acc1 = _mm256_setzero_ps();
    let pa = a.as_ptr();
    let pb = b.as_ptr();
    unsafe {
        while i + 16 <= n {
            let va0 = _mm256_loadu_ps(pa.add(i));
            let vb0 = _mm256_loadu_ps(pb.add(i));
            acc0 = _mm256_fmadd_ps(va0, vb0, acc0);
            let va1 = _mm256_loadu_ps(pa.add(i + 8));
            let vb1 = _mm256_loadu_ps(pb.add(i + 8));
            acc1 = _mm256_fmadd_ps(va1, vb1, acc1);
            i += 16;
        }
        acc0 = _mm256_add_ps(acc0, acc1);
        while i + 8 <= n {
            let va = _mm256_loadu_ps(pa.add(i));
            let vb = _mm256_loadu_ps(pb.add(i));
            acc0 = _mm256_fmadd_ps(va, vb, acc0);
            i += 8;
        }
        let hi = _mm256_extractf128_ps::<1>(acc0);
        let lo = _mm256_castps256_ps128(acc0);
        let s4 = _mm_add_ps(lo, hi);
        let shuf = _mm_movehdup_ps(s4);
        let s2 = _mm_add_ps(s4, shuf);
        let shuf2 = _mm_movehl_ps(shuf, s2);
        let mut sum = _mm_cvtss_f32(_mm_add_ss(s2, shuf2));
        while i < n {
            sum += *pa.add(i) * *pb.add(i);
            i += 1;
        }
        sum
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn axpy_f32_avx2_fma(dst: &mut [f32], src: &[f32], alpha: f32) {
    use core::arch::x86_64::*;
    let n = dst.len().min(src.len());
    let va = _mm256_set1_ps(alpha);
    let pd = dst.as_mut_ptr();
    let ps = src.as_ptr();
    let mut i = 0usize;
    unsafe {
        while i + 8 <= n {
            let vd = _mm256_loadu_ps(pd.add(i));
            let vs = _mm256_loadu_ps(ps.add(i));
            _mm256_storeu_ps(pd.add(i), _mm256_fmadd_ps(va, vs, vd));
            i += 8;
        }
        while i < n {
            *pd.add(i) += alpha * *ps.add(i);
            i += 1;
        }
    }
}

#[inline(always)]
fn dot_f32(a: &[f32], b: &[f32], avx2: bool) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if avx2 {
        return unsafe { dot_f32_avx2_fma(a, b) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = avx2;
    let mut acc = 0.0f32;
    for i in 0..a.len().min(b.len()) {
        acc += a[i] * b[i];
    }
    acc
}

#[inline(always)]
fn axpy_f32(dst: &mut [f32], src: &[f32], alpha: f32, avx2: bool) {
    #[cfg(target_arch = "x86_64")]
    if avx2 {
        unsafe { axpy_f32_avx2_fma(dst, src, alpha) };
        return;
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = avx2;
    for i in 0..dst.len().min(src.len()) {
        dst[i] += alpha * src[i];
    }
}

pub const CTX_LEN: usize = 8;
pub const EMB_DIM: usize = 24;
pub const HID_DIM: usize = 64;
const IN_DIM: usize = CTX_LEN * EMB_DIM;

pub const BUILTIN_CORPUS: &str = "\
ArnsOS is a pure Rust bare-metal operating system running on x86_64 hardware.\n\
The kernel boots in higher-half memory with multi-core SMP and Ring 3 isolation.\n\
ArnsScript compiles directly to native x86_64 machine code and ELF64 binaries.\n\
ArnsDoom renders real WAD maps at sixty frames per second in Ring 3 userspace.\n\
ArnsAI trains neural language models directly on bare metal with AdamW and backprop.\n\
Every pixel, packet, and sound wave is written in pure safe Rust with zero C code.\n";

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
    }
    fn next_sym(&mut self, scale: f32) -> f32 {
        (self.next_f32() * 2.0 - 1.0) * scale
    }
}

struct AdamParam {
    w: Vec<f32>,
    g: Vec<f32>,
    m: Vec<f32>,
    v: Vec<f32>,
}

impl AdamParam {
    fn new(len: usize, rng: &mut Rng, scale: f32) -> Self {
        let mut w = Vec::with_capacity(len);
        for _ in 0..len {
            w.push(rng.next_sym(scale));
        }
        Self {
            w,
            g: vec![0.0; len],
            m: vec![0.0; len],
            v: vec![0.0; len],
        }
    }

    fn zeros(len: usize) -> Self {
        Self {
            w: vec![0.0; len],
            g: vec![0.0; len],
            m: vec![0.0; len],
            v: vec![0.0; len],
        }
    }

    fn zero_grad(&mut self) {
        self.g.fill(0.0);
    }

    fn step(&mut self, lr: f32, inv_batch: f32, beta1: f32, beta2: f32, bc1: f32, bc2: f32, wd: f32) {
        for i in 0..self.w.len() {
            let grad = self.g[i] * inv_batch;
            self.m[i] = beta1 * self.m[i] + (1.0 - beta1) * grad;
            self.v[i] = beta2 * self.v[i] + (1.0 - beta2) * grad * grad;
            let m_hat = self.m[i] / bc1;
            let v_hat = self.v[i] / bc2;
            self.w[i] -= lr * (m_hat / (sqrtf(v_hat) + 1e-8) + wd * self.w[i]);
        }
    }
}

pub struct CharLmTrainer {
    pub vocab: Vec<u8>,
    char_to_id: [u16; 256],
    tokens: Vec<u16>,
    emb: AdamParam, // [V * EMB_DIM]
    w1: AdamParam,  // [HID_DIM * IN_DIM]
    b1: AdamParam,  // [HID_DIM]
    w2: AdamParam,  // [V * HID_DIM]
    b2: AdamParam,  // [V]
    rng: Rng,
    pub step_count: usize,
    // Reusable scratch buffers (zero alloc during training!)
    x_buf: Vec<f32>,
    h_buf: Vec<f32>,
    logits: Vec<f32>,
    probs: Vec<f32>,
    dh: Vec<f32>,
}

impl CharLmTrainer {
    pub fn new(corpus: &[u8], seed: u64) -> Result<Self, &'static str> {
        if corpus.len() < CTX_LEN + 2 {
            return Err("Corpus too short (need at least 10 bytes)");
        }
        let mut seen = [false; 256];
        for &b in corpus {
            seen[b as usize] = true;
        }
        let mut vocab = Vec::new();
        let mut char_to_id = [0u16; 256];
        for (b, &present) in seen.iter().enumerate() {
            if present {
                char_to_id[b] = vocab.len() as u16;
                vocab.push(b as u8);
            }
        }
        let v = vocab.len();
        if v < 2 {
            return Err("Corpus needs at least 2 distinct characters");
        }
        let mut tokens = Vec::with_capacity(corpus.len());
        for &b in corpus {
            tokens.push(char_to_id[b as usize]);
        }

        let mut rng = Rng::new(seed);
        let emb = AdamParam::new(v * EMB_DIM, &mut rng, 0.25);
        let w1 = AdamParam::new(HID_DIM * IN_DIM, &mut rng, sqrtf(2.0 / (IN_DIM as f32)));
        let b1 = AdamParam::zeros(HID_DIM);
        let w2 = AdamParam::new(v * HID_DIM, &mut rng, sqrtf(1.0 / (HID_DIM as f32)));
        let b2 = AdamParam::zeros(v);

        Ok(Self {
            vocab,
            char_to_id,
            tokens,
            emb,
            w1,
            b1,
            w2,
            b2,
            rng,
            step_count: 0,
            x_buf: vec![0.0; IN_DIM],
            h_buf: vec![0.0; HID_DIM],
            logits: vec![0.0; v],
            probs: vec![0.0; v],
            dh: vec![0.0; HID_DIM],
        })
    }

    pub fn param_count(&self) -> usize {
        self.emb.w.len() + self.w1.w.len() + self.b1.w.len() + self.w2.w.len() + self.b2.w.len()
    }

    /// Run one mini-batch AdamW training step and return average cross-entropy loss.
    pub fn train_step(&mut self, batch_size: usize, lr: f32) -> f32 {
        let v = self.vocab.len();
        let max_start = self.tokens.len() - CTX_LEN - 1;
        let bs = batch_size.max(1);
        let avx2 = has_avx2_fma();

        self.emb.zero_grad();
        self.w1.zero_grad();
        self.b1.zero_grad();
        self.w2.zero_grad();
        self.b2.zero_grad();

        let mut loss_sum = 0.0f32;

        for _ in 0..bs {
            let start = if max_start == 0 {
                0
            } else {
                (self.rng.next_u64() as usize) % (max_start + 1)
            };
            let target = self.tokens[start + CTX_LEN] as usize;

            // 1. Gather context embeddings -> x_buf[IN_DIM]
            for c in 0..CTX_LEN {
                let tid = self.tokens[start + c] as usize;
                let e_off = tid * EMB_DIM;
                let x_off = c * EMB_DIM;
                self.x_buf[x_off..x_off + EMB_DIM]
                    .copy_from_slice(&self.emb.w[e_off..e_off + EMB_DIM]);
            }

            // 2. Hidden layer: h = tanh(W1 * x + b1)
            for j in 0..HID_DIM {
                let row = j * IN_DIM;
                let acc = self.b1.w[j] + dot_f32(&self.w1.w[row..row + IN_DIM], &self.x_buf, avx2);
                self.h_buf[j] = tanhf(acc);
            }

            // 3. Output logits: logits = W2 * h + b2
            let mut max_l = f32::NEG_INFINITY;
            for k in 0..v {
                let row = k * HID_DIM;
                let acc = self.b2.w[k] + dot_f32(&self.w2.w[row..row + HID_DIM], &self.h_buf, avx2);
                self.logits[k] = acc;
                if acc > max_l {
                    max_l = acc;
                }
            }

            // 4. Softmax + Cross-Entropy loss
            let mut sum_e = 0.0f32;
            for k in 0..v {
                let e = expf(self.logits[k] - max_l);
                self.probs[k] = e;
                sum_e += e;
            }
            let inv_sum = 1.0 / sum_e.max(1e-12);
            for k in 0..v {
                self.probs[k] *= inv_sum;
            }
            loss_sum += -logf(self.probs[target].max(1e-9));

            // 5. Backward: dlogits = probs - one_hot(target)
            self.dh.fill(0.0);
            for k in 0..v {
                let dl = self.probs[k] - if k == target { 1.0 } else { 0.0 };
                self.b2.g[k] += dl;
                let row = k * HID_DIM;
                axpy_f32(&mut self.w2.g[row..row + HID_DIM], &self.h_buf, dl, avx2);
                axpy_f32(&mut self.dh, &self.w2.w[row..row + HID_DIM], dl, avx2);
            }

            // 6. Backward through tanh & W1 -> dEmb
            for j in 0..HID_DIM {
                let h = self.h_buf[j];
                let dz = self.dh[j] * (1.0 - h * h);
                self.b1.g[j] += dz;
                let row = j * IN_DIM;
                axpy_f32(&mut self.w1.g[row..row + IN_DIM], &self.x_buf, dz, avx2);
                for c in 0..CTX_LEN {
                    let tid = self.tokens[start + c] as usize;
                    let e_off = tid * EMB_DIM;
                    let x_off = c * EMB_DIM;
                    axpy_f32(
                        &mut self.emb.g[e_off..e_off + EMB_DIM],
                        &self.w1.w[row + x_off..row + x_off + EMB_DIM],
                        dz,
                        avx2,
                    );
                }
            }
        }

        // 7. AdamW update
        self.step_count += 1;
        let t = self.step_count as i32;
        let beta1 = 0.9f32;
        let beta2 = 0.999f32;
        let bc1 = 1.0 - libm::powf(beta1, t as f32);
        let bc2 = 1.0 - libm::powf(beta2, t as f32);
        let inv_b = 1.0 / (bs as f32);

        self.emb.step(lr, inv_b, beta1, beta2, bc1, bc2, 1e-4);
        self.w1.step(lr, inv_b, beta1, beta2, bc1, bc2, 1e-4);
        self.b1.step(lr, inv_b, beta1, beta2, bc1, bc2, 0.0);
        self.w2.step(lr, inv_b, beta1, beta2, bc1, bc2, 1e-4);
        self.b2.step(lr, inv_b, beta1, beta2, bc1, bc2, 0.0);

        loss_sum * inv_b
    }

    /// Generate `num_chars` characters starting from `prompt` with temperature sampling.
    pub fn generate(&mut self, prompt: &str, num_chars: usize, temp: f32) -> String {
        let v = self.vocab.len();
        let mut ctx = [0u16; CTX_LEN];
        let pbytes = prompt.as_bytes();
        for i in 0..CTX_LEN {
            let b = if pbytes.len() >= CTX_LEN {
                pbytes[pbytes.len() - CTX_LEN + i]
            } else if i < CTX_LEN - pbytes.len() {
                self.vocab[0]
            } else {
                pbytes[i - (CTX_LEN - pbytes.len())]
            };
            ctx[i] = self.char_to_id[b as usize];
        }

        let mut out = String::from(prompt);
        let inv_t = 1.0 / temp.max(0.15);

        for _ in 0..num_chars {
            for c in 0..CTX_LEN {
                let e_off = (ctx[c] as usize) * EMB_DIM;
                let x_off = c * EMB_DIM;
                self.x_buf[x_off..x_off + EMB_DIM]
                    .copy_from_slice(&self.emb.w[e_off..e_off + EMB_DIM]);
            }
            for j in 0..HID_DIM {
                let row = j * IN_DIM;
                let mut acc = self.b1.w[j];
                for i in 0..IN_DIM {
                    acc += self.w1.w[row + i] * self.x_buf[i];
                }
                self.h_buf[j] = tanhf(acc);
            }
            let mut max_l = f32::NEG_INFINITY;
            for k in 0..v {
                let row = k * HID_DIM;
                let mut acc = self.b2.w[k];
                for j in 0..HID_DIM {
                    acc += self.w2.w[row + j] * self.h_buf[j];
                }
                let scaled = acc * inv_t;
                self.logits[k] = scaled;
                if scaled > max_l {
                    max_l = scaled;
                }
            }
            let mut sum_e = 0.0f32;
            for k in 0..v {
                let e = expf(self.logits[k] - max_l);
                self.probs[k] = e;
                sum_e += e;
            }
            let r = self.rng.next_f32() * sum_e;
            let mut cdf = 0.0f32;
            let mut chosen = 0usize;
            for k in 0..v {
                cdf += self.probs[k];
                if cdf >= r {
                    chosen = k;
                    break;
                }
            }
            let ch = self.vocab[chosen] as char;
            if ch.is_ascii_graphic() || ch == ' ' || ch == '\n' {
                out.push(ch);
            }
            ctx.copy_within(1..CTX_LEN, 0);
            ctx[CTX_LEN - 1] = chosen as u16;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn char_lm_loss_decreases_and_generates() {
        let mut tr = CharLmTrainer::new(BUILTIN_CORPUS.as_bytes(), 42).expect("valid corpus");
        let l0 = tr.train_step(16, 0.01);
        let mut last = l0;
        for _ in 0..150 {
            last = tr.train_step(16, 0.01);
        }
        assert!(last < l0 * 0.65, "loss did not drop enough: {} -> {}", l0, last);
        let sample = tr.generate("ArnsOS ", 32, 0.6);
        assert!(sample.len() > 10);
    }
}
