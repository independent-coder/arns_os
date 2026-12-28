use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::x86_64::_rdtsc;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicU64, Ordering};
use spin::Mutex;

use crate::vga_buffer::{self, Color};
use crate::{interrupts, print, println, smp};

const MAX_PI_DIGITS: usize = 500;
const PI_BUF_LEN: usize = (10 * MAX_PI_DIGITS) / 3 + 2;

const MAX_SIEVE: usize = 5_000_000;
const SIEVE_BYTES: usize = MAX_SIEVE / 8 + 1;

// Buffers en BSS pour garder la pile du noyau légère
static PI_BUF: Mutex<[u32; PI_BUF_LEN]> = Mutex::new([0; PI_BUF_LEN]);
static SIEVE_BUF: Mutex<[u8; SIEVE_BYTES]> = Mutex::new([0; SIEVE_BYTES]);

#[inline]
fn rdtsc() -> u64 {
    unsafe { _rdtsc() }
}

pub fn run(arg: &str) {
    let mut parts = arg.split_whitespace();
    let sub = parts.next().unwrap_or("");
    let val_str = parts.next().unwrap_or("");

    match sub {
        "pi" => {
            let digits = val_str.parse::<usize>().unwrap_or(100).clamp(1, MAX_PI_DIGITS);
            crunch_pi(digits);
        }
        "factor" => match val_str.parse::<u64>() {
            Ok(n) if n >= 2 => crunch_factor(n),
            _ => println!("Usage: crunch factor <n >= 2>"),
        },
        "primes" => {
            let limit = val_str.parse::<usize>().unwrap_or(100_000).clamp(2, MAX_SIEVE);
            crunch_primes(limit);
        }
        "fib" => match val_str.parse::<u32>() {
            Ok(n) if n <= 50_000 => crunch_fib(n),
            _ => println!("Usage: crunch fib <0..=50000>"),
        },
        "collatz" => match val_str.parse::<u64>() {
            Ok(n) if n >= 1 => crunch_collatz(n),
            _ => println!("Usage: crunch collatz <n >= 1>"),
        },
        "gflops" | "flops" | "fma" => {
            let iters = val_str.parse::<u64>().unwrap_or(4_000_000).clamp(100_000, 100_000_000);
            crunch_gflops(iters);
        }
        "sha256" | "sha" => {
            let mh = val_str.parse::<u64>().unwrap_or(4).clamp(1, 100);
            crunch_sha256(mh * 1_000_000);
        }
        "matmul" | "sgemm" => {
            let n = val_str.parse::<usize>().unwrap_or(256).clamp(32, 512);
            let n_aligned = (n + 7) & !7;
            crunch_matmul(n_aligned);
        }
        _ => {
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!("Usage: crunch <mode> [n]");
            vga_buffer::clear_color();
            println!("  crunch gflops [iters]      - SMP x AVX2+FMA3 peak FP32 GFLOPS benchmark");
            println!("  crunch sha256 [M_hashes]   - SMP x SHA-NI / AVX2 8-way SHA-256d benchmark");
            println!("  crunch matmul [32..512]    - SMP x AVX2+FMA3 dense NxN SGEMM benchmark");
            println!("  crunch pi [1..500]         - Compute digits of Pi (spigot)");
            println!("  crunch factor <u64>        - Prime factorization");
            println!("  crunch primes [2..5000000] - Sieve of Eratosthenes");
            println!("  crunch fib <0..50000>      - Arbitrary-precision Fibonacci (RAM BigInt)");
            println!("  crunch collatz <u64>       - 3n+1 steps & peak");
        }
    }
}

fn crunch_pi(digits: usize) {
    let len = (10 * digits) / 3 + 1;
    let mut out = [0u8; MAX_PI_DIGITS + 4];
    let mut out_len: usize = 0;

    let t0 = rdtsc();

    let mut a = PI_BUF.lock();
    for slot in a[..len].iter_mut() {
        *slot = 2;
    }

    let mut nines: usize = 0;
    let mut predigit: u32 = 0;
    let mut emitted: usize = 0;

    let mut emit = |d: u32| {
        if emitted == 0 {
            if out_len + 2 <= out.len() {
                out[out_len] = b'0' + d as u8;
                out[out_len + 1] = b'.';
                out_len += 2;
            }
        } else if out_len < out.len() {
            out[out_len] = b'0' + d as u8;
            out_len += 1;
        }
        emitted += 1;
    };

    for j in 1..=digits {
        let mut q: u32 = 0;
        for i in (1..=len).rev() {
            let idx = i - 1;
            let x = 10 * a[idx] + q * (i as u32);
            let denom = (2 * i - 1) as u32;
            a[idx] = x % denom;
            q = x / denom;
        }
        a[0] = q % 10;
        q /= 10;

        if q == 9 {
            nines += 1;
        } else if q == 10 {
            emit(predigit + 1);
            for _ in 0..nines {
                emit(0);
            }
            predigit = 0;
            nines = 0;
        } else {
            if j > 1 {
                emit(predigit);
            }
            predigit = q;
            for _ in 0..nines {
                emit(9);
            }
            nines = 0;
        }
    }
    emit(predigit);

    let cycles = rdtsc().wrapping_sub(t0);
    drop(a);

    if let Ok(s) = core::str::from_utf8(&out[..out_len]) {
        println!("{}", s);
    }
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} digits in {} cycles)", digits, cycles);
    vga_buffer::clear_color();
}
fn crunch_factor(orig: u64) {
    let t0 = rdtsc();
    let mut n = orig;
    let mut first = true;

    print!("{} = ", orig);

    let mut d: u64 = 2;
    while d <= n / d {
        if n % d == 0 {
            let mut exp = 0u32;
            while n % d == 0 {
                n /= d;
                exp += 1;
            }
            if !first {
                print!(" * ");
            }
            first = false;
            if exp > 1 {
                print!("{}^{}", d, exp);
            } else {
                print!("{}", d);
            }
        }
        d += if d == 2 { 1 } else { 2 };
    }

    if n > 1 {
        if !first {
            print!(" * ");
        }
        print!("{}", n);
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!();
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}

fn crunch_primes(limit: usize) {
    let t0 = rdtsc();
    let mut bits = SIEVE_BUF.lock();
    let bytes_needed = limit / 8 + 1;
    bits[..bytes_needed].fill(0); // 0 = prime, 1 = composite

    let mut p = 2usize;
    while p * p <= limit {
        if (bits[p >> 3] & (1 << (p & 7))) == 0 {
            let mut m = p * p;
            while m <= limit {
                bits[m >> 3] |= 1 << (m & 7);
                m += p;
            }
        }
        p += 1;
    }

    let mut count = 0usize;
    let mut largest = 2usize;
    for n in 2..=limit {
        if (bits[n >> 3] & (1 << (n & 7))) == 0 {
            count += 1;
            largest = n;
        }
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!(
        "Primes <= {}: {} found (largest: {})",
        limit, count, largest
    );
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}

const BIG_BASE: u64 = 1_000_000_000;

fn big_add_into(a: &[u32], b: &[u32], out: &mut Vec<u32>) {
    out.clear();
    let len = a.len().max(b.len());
    let mut carry: u64 = 0;
    for i in 0..len {
        let av = *a.get(i).unwrap_or(&0) as u64;
        let bv = *b.get(i).unwrap_or(&0) as u64;
        let sum = av + bv + carry;
        if sum >= BIG_BASE {
            out.push((sum - BIG_BASE) as u32);
            carry = 1;
        } else {
            out.push(sum as u32);
            carry = 0;
        }
    }
    if carry > 0 {
        out.push(carry as u32);
    }
}

fn big_to_string(limbs: &[u32]) -> String {
    if limbs.is_empty() {
        return String::from("0");
    }
    let mut s = String::with_capacity(limbs.len() * 9);
    let last = limbs.len() - 1;
    let _ = write!(s, "{}", limbs[last]);
    for &limb in limbs[..last].iter().rev() {
        let _ = write!(s, "{:09}", limb);
    }
    s
}

fn crunch_fib(n: u32) {
    if n <= 186 {
        let t0 = rdtsc();
        let val = if n == 0 {
            0u128
        } else {
            let mut a: u128 = 0;
            let mut b: u128 = 1;
            for _ in 1..n {
                let next = a + b;
                a = b;
                b = next;
            }
            b
        };
        let cycles = rdtsc().wrapping_sub(t0);
        println!("fib({}) = {}", n, val);
        vga_buffer::set_color(Color::DarkGray, Color::Black);
        println!("({} cycles, u128)", cycles);
        vga_buffer::clear_color();
        return;
    }

    let t0 = rdtsc();
    let mut a: Vec<u32> = vec![0];
    let mut b: Vec<u32> = vec![1];
    let mut next: Vec<u32> = Vec::with_capacity((n as usize) / 40 + 4);

    for _ in 1..n {
        big_add_into(&a, &b, &mut next);
        core::mem::swap(&mut a, &mut b);
        core::mem::swap(&mut b, &mut next);
    }
    let cycles = rdtsc().wrapping_sub(t0);
    let digits = big_to_string(&b);
    let len = digits.len();

    if len <= 600 {
        println!("fib({}) = {}", n, digits);
    } else {
        let preview = format!("{}...{}", &digits[..40], &digits[len - 40..]);
        println!("fib({}) = {} ({} digits)", n, preview, len);
        crate::ramfs::write("fib.txt", digits.as_bytes());
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!("Full result saved to 'fib.txt' (use 'cat fib.txt' or 'edit fib.txt')");
    }

    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles, {} limbs in RAM)", cycles, b.len());
    vga_buffer::clear_color();
}

fn crunch_collatz(orig: u64) {
    let t0 = rdtsc();
    let mut n: u128 = orig as u128;
    let mut steps: u64 = 0;
    let mut peak: u128 = n;

    while n != 1 {
        if n & 1 == 0 {
            n >>= 1;
        } else {
            n = 3 * n + 1;
            if n > peak {
                peak = n;
            }
        }
        steps += 1;
    }

    let cycles = rdtsc().wrapping_sub(t0);
    println!("collatz({}): {} steps, peak = {}", orig, steps, peak);
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("({} cycles)", cycles);
    vga_buffer::clear_color();
}

// ============================================================================
// Hardware SIMD (AVX2 + FMA3 + SHA-NI) & SMP Compute Benchmarks
// ============================================================================

fn cpu_has_avx2_fma() -> bool {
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

/// 8 independent 256-bit FMA chains = 8 * 8 * 2 = 128 FLOPs per loop iteration!
#[target_feature(enable = "avx2,fma")]
unsafe fn fma_kernel_avx2(iters: u64) -> f32 {
    use core::arch::x86_64::*;
    let a = _mm256_set1_ps(1.000_000_1);
    let b = _mm256_set1_ps(0.999_999_9);
    let mut c0 = _mm256_set1_ps(1.0);
    let mut c1 = _mm256_set1_ps(2.0);
    let mut c2 = _mm256_set1_ps(3.0);
    let mut c3 = _mm256_set1_ps(4.0);
    let mut c4 = _mm256_set1_ps(5.0);
    let mut c5 = _mm256_set1_ps(6.0);
    let mut c6 = _mm256_set1_ps(7.0);
    let mut c7 = _mm256_set1_ps(8.0);

    for _ in 0..iters {
        c0 = _mm256_fmadd_ps(c0, a, b);
        c1 = _mm256_fmadd_ps(c1, a, b);
        c2 = _mm256_fmadd_ps(c2, a, b);
        c3 = _mm256_fmadd_ps(c3, a, b);
        c4 = _mm256_fmadd_ps(c4, a, b);
        c5 = _mm256_fmadd_ps(c5, a, b);
        c6 = _mm256_fmadd_ps(c6, a, b);
        c7 = _mm256_fmadd_ps(c7, a, b);
    }

    let sum = _mm256_add_ps(
        _mm256_add_ps(_mm256_add_ps(c0, c1), _mm256_add_ps(c2, c3)),
        _mm256_add_ps(_mm256_add_ps(c4, c5), _mm256_add_ps(c6, c7)),
    );
    let mut out = [0.0f32; 8];
    unsafe { _mm256_storeu_ps(out.as_mut_ptr(), sum) };
    out[0] + out[1] + out[2] + out[3] + out[4] + out[5] + out[6] + out[7]
}

/// SSE2 fallback: 4 independent 128-bit mul+add chains = 4 * 4 * 2 = 32 FLOPs per iteration.
fn fma_kernel_sse2(iters: u64) -> f32 {
    let mut c0 = 1.0f32;
    let mut c1 = 2.0f32;
    let mut c2 = 3.0f32;
    let mut c3 = 4.0f32;
    let a = 1.000_000_1f32;
    let b = 0.999_999_9f32;
    for _ in 0..iters {
        c0 = c0 * a + b;
        c1 = c1 * a + b;
        c2 = c2 * a + b;
        c3 = c3 * a + b;
    }
    c0 + c1 + c2 + c3
}

fn crunch_gflops(iters_per_core: u64) {
    let cores = smp::online_cpus().clamp(1, 32);
    let has_avx2 = cpu_has_avx2_fma();
    let isa = if has_avx2 { "AVX2 + FMA3 (256-bit)" } else { "SSE2 Scalar" };
    let flops_per_iter: u64 = if has_avx2 { 128 } else { 8 };
    let total_flops: u64 = (cores as u64).saturating_mul(iters_per_core).saturating_mul(flops_per_iter);

    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("[crunch] Peak FP32 Compute Benchmark: {} core(s), ISA = {}", cores, isa);
    vga_buffer::clear_color();

    let sink = AtomicU64::new(0);
    let t0 = interrupts::ticks();
    let c0 = rdtsc();

    smp::parallel_for(cores, |c_start, c_end| {
        let mut local = 0.0f32;
        for _ in c_start..c_end {
            local += if has_avx2 {
                unsafe { fma_kernel_avx2(iters_per_core) }
            } else {
                fma_kernel_sse2(iters_per_core)
            };
        }
        sink.fetch_xor(local.to_bits() as u64, Ordering::Relaxed);
    });

    let cycles = rdtsc().wrapping_sub(c0);
    let dt = interrupts::ticks().saturating_sub(t0).max(1);
    let ms = dt.saturating_mul(1000) / interrupts::TIMER_HZ;
    // GFLOPS * 100 = (total_flops * TIMER_HZ) / (dt * 10_000_000)
    let gflops_x100 = (total_flops as u128 * interrupts::TIMER_HZ as u128)
        / ((dt as u128) * 10_000_000);
    let flops_per_cycle_x10 = (total_flops as u128 * 10) / (cycles.max(1) as u128);
    let _ = sink.load(Ordering::Relaxed);

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "  Peak Throughput : {}.{:02} GFLOP/s  ({}.{} FLOP/cycle aggregate)",
        gflops_x100 / 100,
        gflops_x100 % 100,
        flops_per_cycle_x10 / 10,
        flops_per_cycle_x10 % 10,
    );
    vga_buffer::clear_color();
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!(
        "  Total FLOPs     : {} MFLOPs in {} ms ({} cycles)",
        total_flops / 1_000_000,
        ms,
        cycles
    );
    vga_buffer::clear_color();
}

fn crunch_sha256(target_hashes: u64) {
    let cores = smp::online_cpus().clamp(1, 32);
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "[crunch] Hardware SHA-256d Benchmark: {} core(s), backend = [{}]",
        cores,
        crate::miner::sha256_backend_name()
    );
    vga_buffer::clear_color();

    let (hashes, dt, cycles, backend, genesis_ok) = crate::miner::bench_sha256d_smp(target_hashes);
    let ms = dt.saturating_mul(1000) / interrupts::TIMER_HZ;
    let hps = (hashes as u128 * interrupts::TIMER_HZ as u128) / (dt as u128);
    let mh_x100 = hps / 10_000;
    let cph = cycles / hashes.max(1);

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "  Hashrate        : {}.{:02} MH/s  ({} cycles/double-hash, backend: {})",
        mh_x100 / 100,
        mh_x100 % 100,
        cph,
        backend
    );
    vga_buffer::clear_color();
    println!(
        "  Genesis #0 Check: {}",
        if genesis_ok { "PASS (000000000019d668...)" } else { "FAIL" }
    );
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("  Completed {} hashes in {} ms ({} cycles)", hashes, ms, cycles);
    vga_buffer::clear_color();
}

#[target_feature(enable = "avx2,fma")]
unsafe fn dot_row_avx2(a: *const f32, b: *const f32, n: usize) -> f32 {
    use core::arch::x86_64::*;
    let mut acc0 = _mm256_setzero_ps();
    let mut acc1 = _mm256_setzero_ps();
    let mut k = 0usize;
    unsafe {
        while k + 16 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a.add(k)), _mm256_loadu_ps(b.add(k)), acc0);
            acc1 = _mm256_fmadd_ps(_mm256_loadu_ps(a.add(k + 8)), _mm256_loadu_ps(b.add(k + 8)), acc1);
            k += 16;
        }
        acc0 = _mm256_add_ps(acc0, acc1);
        while k + 8 <= n {
            acc0 = _mm256_fmadd_ps(_mm256_loadu_ps(a.add(k)), _mm256_loadu_ps(b.add(k)), acc0);
            k += 8;
        }
    }
    let hi = _mm256_extractf128_ps::<1>(acc0);
    let lo = _mm256_castps256_ps128(acc0);
    let s4 = _mm_add_ps(lo, hi);
    let shuf = _mm_movehdup_ps(s4);
    let s2 = _mm_add_ps(s4, shuf);
    let shuf2 = _mm_movehl_ps(shuf, s2);
    _mm_cvtss_f32(_mm_add_ss(s2, shuf2))
}

fn crunch_matmul(n: usize) {
    let cores = smp::online_cpus().clamp(1, 32);
    let has_avx2 = cpu_has_avx2_fma();
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!(
        "[crunch] Dense {}x{} FP32 SGEMM: {} core(s), ISA = {}",
        n,
        n,
        cores,
        if has_avx2 { "AVX2 + FMA3" } else { "SSE2 Scalar" }
    );
    vga_buffer::clear_color();

    let len = n * n;
    let mut a = vec![0.0f32; len];
    let mut bt = vec![0.0f32; len]; // B transposed for sequential cache streaming
    let mut c = vec![0.0f32; len];
    for i in 0..len {
        a[i] = ((i % 97) as f32) * 0.01;
        bt[i] = ((i % 89) as f32) * 0.01;
    }

    let a_ptr = a.as_ptr() as usize;
    let bt_ptr = bt.as_ptr() as usize;
    let c_ptr = c.as_mut_ptr() as usize;

    let t0 = interrupts::ticks();
    let cyc0 = rdtsc();

    smp::parallel_for(n, |row_start, row_end| {
        let ap = a_ptr as *const f32;
        let btp = bt_ptr as *const f32;
        let cp = c_ptr as *mut f32;
        for i in row_start..row_end {
            let a_row = unsafe { ap.add(i * n) };
            for j in 0..n {
                let b_row = unsafe { btp.add(j * n) };
                let val = if has_avx2 {
                    unsafe { dot_row_avx2(a_row, b_row, n) }
                } else {
                    let mut s = 0.0f32;
                    for k in 0..n {
                        s += unsafe { *a_row.add(k) * *b_row.add(k) };
                    }
                    s
                };
                unsafe { *cp.add(i * n + j) = val };
            }
        }
    });

    let cycles = rdtsc().wrapping_sub(cyc0);
    let dt = interrupts::ticks().saturating_sub(t0).max(1);
    let ms = dt.saturating_mul(1000) / interrupts::TIMER_HZ;
    let total_flops: u128 = 2u128 * (n as u128) * (n as u128) * (n as u128);
    let gflops_x100 = (total_flops * interrupts::TIMER_HZ as u128) / ((dt as u128) * 10_000_000);
    let checksum: f32 = c.iter().step_by(n + 1).sum();

    vga_buffer::set_color(Color::LightGreen, Color::Black);
    println!(
        "  SGEMM Throughput: {}.{:02} GFLOP/s  (trace checksum: {:.2})",
        gflops_x100 / 100,
        gflops_x100 % 100,
        checksum
    );
    vga_buffer::clear_color();
    vga_buffer::set_color(Color::DarkGray, Color::Black);
    println!("  {} MFLOPs in {} ms ({} cycles)", total_flops / 1_000_000, ms, cycles);
    vga_buffer::clear_color();
}