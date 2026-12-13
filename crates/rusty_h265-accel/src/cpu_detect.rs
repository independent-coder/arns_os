//! `#![no_std]` runtime x86-64 CPU feature detection (SSE4.1, AVX2) via CPUID + XGETBV.
//!
//! Checks both hardware support (CPUID) and OS XSAVE/AVX state enablement (CR4.OSXSAVE + XCR0[2:1])
//! so AVX2 instructions are never executed unless both CPU and OS have enabled YMM registers.

use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::sync::atomic::{AtomicU8, Ordering};

const INIT_BIT: u8 = 1 << 0;
const SSE41_BIT: u8 = 1 << 1;
const AVX2_BIT: u8 = 1 << 2;

static FEATURES: AtomicU8 = AtomicU8::new(0);

#[inline(never)]
fn detect() -> u8 {
    let mut flags = INIT_BIT;
    unsafe {
        let leaf0 = __cpuid(0);
        let max_leaf = leaf0.eax;
        if max_leaf >= 1 {
            let leaf1 = __cpuid(1);
            // ECX bit 19 = SSE4.1
            if (leaf1.ecx & (1 << 19)) != 0 {
                flags |= SSE41_BIT;
            }
            // ECX bit 27 = OSXSAVE, bit 28 = AVX
            let has_osxsave = (leaf1.ecx & (1 << 27)) != 0;
            let has_avx = (leaf1.ecx & (1 << 28)) != 0;
            if has_osxsave && has_avx && max_leaf >= 7 {
                // Verify XCR0 has XMM (bit 1) and YMM (bit 2) enabled by the OS
                let xcr0_lo: u32;
                let _xcr0_hi: u32;
                core::arch::asm!(
                    "xgetbv",
                    in("ecx") 0u32,
                    lateout("eax") xcr0_lo,
                    lateout("edx") _xcr0_hi,
                    options(nomem, nostack, preserves_flags),
                );
                if (xcr0_lo & 0x6) == 0x6 {
                    let leaf7 = __cpuid_count(7, 0);
                    // EBX bit 5 = AVX2
                    if (leaf7.ebx & (1 << 5)) != 0 {
                        flags |= AVX2_BIT;
                    }
                }
            }
        }
    }
    FEATURES.store(flags, Ordering::Relaxed);
    flags
}

#[inline]
fn get_flags() -> u8 {
    let f = FEATURES.load(Ordering::Relaxed);
    if f != 0 { f } else { detect() }
}

#[inline]
pub(crate) fn has_sse41() -> bool {
    (get_flags() & SSE41_BIT) != 0
}

#[inline]
pub(crate) fn has_avx2() -> bool {
    (get_flags() & AVX2_BIT) != 0
}
