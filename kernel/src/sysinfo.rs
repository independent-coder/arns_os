use core::arch::x86_64::{__cpuid, _rdtsc};
use core::hint::black_box;

use crate::vga_buffer::{self, Color};
use crate::{print, println};

#[inline]
fn rdtsc() -> u64 {
    unsafe { _rdtsc() }
}

pub fn print_cpuid() {
    let leaf0 = { __cpuid(0) };
    let max_basic = leaf0.eax;

    // Vendor string: EBX, EDX, ECX (12 bytes)
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&leaf0.ecx.to_le_bytes());
    let vendor_str = core::str::from_utf8(&vendor).unwrap_or("Unknown");

    // Brand string (48 bytes from extended leaves 0x80000002..=0x80000004)
    let ext0 = { __cpuid(0x8000_0000) };
    let mut brand = [0u8; 48];
    let has_brand = ext0.eax >= 0x8000_0004;
    if has_brand {
        for i in 0..3u32 {
            let r = { __cpuid(0x8000_0002 + i) };
            let off = (i as usize) * 16;
            brand[off..off + 4].copy_from_slice(&r.eax.to_le_bytes());
            brand[off + 4..off + 8].copy_from_slice(&r.ebx.to_le_bytes());
            brand[off + 8..off + 12].copy_from_slice(&r.ecx.to_le_bytes());
            brand[off + 12..off + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
    }
    let brand_str = if has_brand {
        let nul = brand.iter().position(|&b| b == 0).unwrap_or(48);
        core::str::from_utf8(&brand[..nul]).unwrap_or("Unknown").trim()
    } else {
        "N/A"
    };

    let leaf1 = { __cpuid(1) };
    let ecx = leaf1.ecx;
    let edx = leaf1.edx;

    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("--- CPUID INFO ---");
    vga_buffer::clear_color();
    println!("  Vendor : {}", vendor_str);
    println!("  Brand  : {}", brand_str);
    println!("  Leaves : basic=0x{:X} ext=0x{:X}", max_basic, ext0.eax);
    println!(
        "  Hypervisor: {}",
        if (ecx & (1 << 31)) != 0 { "Yes (VM/QEMU)" } else { "No (Bare metal)" }
    );

    print!("  Features  :");
    let features: [(&str, bool); 11] = [
        ("FPU", (edx & (1 << 0)) != 0),
        ("TSC", (edx & (1 << 4)) != 0),
        ("APIC", (edx & (1 << 9)) != 0),
        ("SSE", (edx & (1 << 25)) != 0),
        ("SSE2", (edx & (1 << 26)) != 0),
        ("SSE3", (ecx & (1 << 0)) != 0),
        ("SSSE3", (ecx & (1 << 9)) != 0),
        ("SSE4.1", (ecx & (1 << 19)) != 0),
        ("SSE4.2", (ecx & (1 << 20)) != 0),
        ("AVX", (ecx & (1 << 28)) != 0),
        ("RDRAND", (ecx & (1 << 30)) != 0),
    ];
    for (name, supported) in features {
        if supported {
            print!(" {}", name);
        }
    }
    println!();
}

pub fn run_bench() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!("--- ArnsOS CPU & MEM BENCHMARK (RDTSC) ---");
    vga_buffer::clear_color();

    // 1. Integer ALU (xorshift64)
    const ALU_ITERS: u64 = 2_000_000;
    let t0 = rdtsc();
    let mut x: u64 = black_box(0x1234_5678_9ABC_DEF0);
    for _ in 0..ALU_ITERS {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
    }
    let _ = black_box(x);
    let alu_cycles = rdtsc().wrapping_sub(t0);
    println!(
        "  [ALU]  xorshift64 x2M  : {:10} cycles ({}.{} cyc/op)",
        alu_cycles,
        alu_cycles / ALU_ITERS,
        ((alu_cycles % ALU_ITERS) * 10) / ALU_ITERS
    );

    // 2. Prime counting (trial division up to 15_000)
    const PRIME_MAX: u32 = 15_000;
    let t0 = rdtsc();
    let mut count: u32 = 0;
    for n in 2..=PRIME_MAX {
        let mut is_prime = true;
        let mut d = 2u32;
        while d * d <= n {
            if n % d == 0 {
                is_prime = false;
                break;
            }
            d += 1;
        }
        if is_prime {
            count += 1;
        }
    }
    let _ = black_box(count);
    let prime_cycles = rdtsc().wrapping_sub(t0);
    println!(
        "  [CPU]  primes <= 15000 : {:10} cycles ({} found)",
        prime_cycles, count
    );

    // 3. RAM fill on 64 KiB buffer (500 passes = 32 MB)
    const MEM_PASSES: u64 = 500;
    const BUF_SIZE: usize = 64 * 1024;
    let mut buf = alloc::vec![0u8; BUF_SIZE];
    let t0 = rdtsc();
    for i in 0..MEM_PASSES {
        buf.fill(black_box(i as u8));
        black_box(buf.as_ptr());
    }
    let mem_cycles = rdtsc().wrapping_sub(t0);
    let kb_total = (MEM_PASSES * BUF_SIZE as u64) / 1024;
    println!(
        "  [RAM]  fill 32 MB      : {:10} cycles ({} cyc/KB)",
        mem_cycles,
        mem_cycles / kb_total.max(1)
    );

    // 4. Fixed-point Q47.16 multiply/divide (like grapher)
    const FP_ITERS: u64 = 500_000;
    let t0 = rdtsc();
    let mut acc: i64 = black_box(1 << 16);
    for i in 1..=FP_ITERS as i64 {
        let a = (acc as i128 * (i << 8) as i128) >> 16;
        acc = ((a << 16) / ((i << 8) + 1) as i128) as i64;
    }
    let _ = black_box(acc);
    let fp_cycles = rdtsc().wrapping_sub(t0);
    println!(
        "  [MATH] Q47.16 x500K    : {:10} cycles ({} cyc/op)",
        fp_cycles,
        fp_cycles / FP_ITERS
    );

    // 5. Hardware FPU / SSE2 (f64)
    const F64_ITERS: u64 = 500_000;
    let t0 = rdtsc();
    let mut f: f64 = black_box(1.5);
    for _ in 0..F64_ITERS {
        f = f * 1.000_001 + 0.000_001;
    }
    let _ = black_box(f);
    let f64_cycles = rdtsc().wrapping_sub(t0);
    println!(
        "  [SSE2] f64 x500K       : {:10} cycles ({} cyc/op)",
        f64_cycles,
        f64_cycles / F64_ITERS
    );

    // 6. SMP Multi-Core Benchmark (1 core vs N online cores)
    let n_cpus = crate::smp::online_cpus();
    const SMP_LIMIT: usize = 80_000;
    let count_primes_range = |start: usize, end: usize| -> u64 {
        let mut c = 0u64;
        for n in start.max(2)..end {
            let mut prime = true;
            let mut d = 2usize;
            while d * d <= n {
                if n % d == 0 {
                    prime = false;
                    break;
                }
                d += 1;
            }
            if prime {
                c += 1;
            }
        }
        c
    };

    let t0 = rdtsc();
    let p1 = black_box(count_primes_range(2, SMP_LIMIT));
    let cyc_1 = rdtsc().wrapping_sub(t0).max(1);

    let total_mt = core::sync::atomic::AtomicU64::new(0);
    let t0 = rdtsc();
    crate::smp::parallel_for(SMP_LIMIT, |s, e| {
        let local = count_primes_range(s, e);
        total_mt.fetch_add(local, core::sync::atomic::Ordering::Relaxed);
    });
    let cyc_n = rdtsc().wrapping_sub(t0).max(1);
    let pn = total_mt.load(core::sync::atomic::Ordering::Relaxed);
    let speedup_x10 = (cyc_1 * 10) / cyc_n;
    println!(
        "  [SMP]  1 CPU vs {} CPUs : {:10} vs {:10} cycles ({}.{}x speedup, {}=={} primes)",
        n_cpus,
        cyc_1,
        cyc_n,
        speedup_x10 / 10,
        speedup_x10 % 10,
        p1,
        pn
    );
}