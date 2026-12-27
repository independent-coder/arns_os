use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use x86_64::registers::control::Cr3;

use crate::{interrupts, memory};

pub const MAX_CPUS: usize = 16;
const TRAMPOLINE_PHYS: u64 = 0x8000;
const MAILBOX_PHYS: u64 = 0x8F00;
const AP_STACK_SIZE: usize = 256 * 1024;

// 16-bit Real Mode -> 32-bit Protected Mode -> 64-bit Long Mode AP startup trampoline.
// Copied verbatim to identity-mapped physical page 0x8000 before sending SIPI (vector 0x08).
global_asm!(
    ".pushsection .rodata",
    ".align 16",
    ".global ap_trampoline_start",
    ".global ap_trampoline_end",
    "ap_trampoline_start:",
    ".code16",
    "cli",
    "cld",
    "xor ax, ax",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    "lgdt [0x8F20]",
    "mov eax, cr0",
    "or eax, 1",
    "mov cr0, eax",
    ".byte 0x66, 0xEA",
    ".long 0x8000 + (ap_pm32 - ap_trampoline_start)",
    ".word 0x08",
    ".code32",
    "ap_pm32:",
    "mov ax, 0x10",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    "mov fs, ax",
    "mov gs, ax",
    "mov eax, cr4",
    "or eax, 0x620",
    "mov cr4, eax",
    "mov eax, 0x8F18",
    "mov eax, [eax]",
    "mov cr3, eax",
    "mov ecx, 0xC0000080",
    "rdmsr",
    "or eax, 0x900",
    "wrmsr",
    "mov eax, cr0",
    "and eax, 0xFFFFFFFB",
    "or eax, 0x80010003",
    "mov cr0, eax",
    ".byte 0xEA",
    ".long 0x8000 + (ap_lm64 - ap_trampoline_start)",
    ".word 0x18",
    ".code64",
    "ap_lm64:",
    "mov ax, 0x20",
    "mov ds, ax",
    "mov es, ax",
    "mov ss, ax",
    "mov fs, ax",
    "mov gs, ax",
    "mov eax, 0x8F00",
    "mov rsp, [rax]",
    "mov rdi, [rax + 8]",
    "mov rax, [rax + 16]",
    "xor rbp, rbp",
    "call rax",
    "ap_trampoline_end:",
    ".popsection",
);

unsafe extern "C" {
    static ap_trampoline_start: u8;
    static ap_trampoline_end: u8;
}

static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static DETECTED_CPUS: AtomicUsize = AtomicUsize::new(1);
static AP_READY: AtomicBool = AtomicBool::new(false);
static LAPIC_VIRT: AtomicU64 = AtomicU64::new(0);

// Per-CPU busy cycle counters (for live htop per-core load!)
static CPU_BUSY_CYC: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static CPU_LOAD_PERMILLE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static LAST_SAMPLE_TSC: AtomicU64 = AtomicU64::new(0);

// Lock-free SMP dynamic work-stealing parallel_for worker pool
static JOB_EPOCH: AtomicU64 = AtomicU64::new(0);
static JOB_DONE: AtomicUsize = AtomicUsize::new(0);
static JOB_NEXT: AtomicUsize = AtomicUsize::new(0);
static JOB_CHUNK: AtomicUsize = AtomicUsize::new(1);
static JOB_FN: AtomicUsize = AtomicUsize::new(0);
static JOB_CTX: AtomicUsize = AtomicUsize::new(0);
static JOB_TOTAL: AtomicUsize = AtomicUsize::new(0);
static JOB_WORKERS: AtomicUsize = AtomicUsize::new(1);
static SLEEPING_APS: AtomicUsize = AtomicUsize::new(0);

/// Acknowledge a Local APIC interrupt (EOI register 0xB0).
#[inline]
pub fn lapic_eoi() {
    unsafe {
        lapic_write(0xB0, 0);
    }
}

pub fn online_cpus() -> usize {
    ONLINE_CPUS.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn detected_cpus() -> usize {
    DETECTED_CPUS.load(Ordering::Relaxed)
}

/// Live load (0..=1000 permille) for CPU `idx` (0 = BSP, 1..N = APs).
pub fn cpu_load_permille(idx: usize) -> u64 {
    if idx == 0 {
        return interrupts::cpu_load_permille();
    }
    if idx < MAX_CPUS {
        CPU_LOAD_PERMILLE[idx].load(Ordering::Relaxed)
    } else {
        0
    }
}

/// Called periodically from BSP (`hlt_loop` every ~250 ms) to refresh per-AP CPU load percentages.
pub fn sample_ap_loads(now_tsc: u64) {
    let prev = LAST_SAMPLE_TSC.swap(now_tsc, Ordering::Relaxed);
    if prev == 0 {
        return;
    }
    let dt = now_tsc.saturating_sub(prev).max(1);
    let n = online_cpus().min(MAX_CPUS);
    for i in 1..n {
        let busy = CPU_BUSY_CYC[i].swap(0, Ordering::Relaxed);
        let pm = (busy.saturating_mul(1000) / dt).min(1000);
        CPU_LOAD_PERMILLE[i].store(pm, Ordering::Relaxed);
    }
}

#[inline]
unsafe fn lapic_read(offset: usize) -> u32 {
    let base = LAPIC_VIRT.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    unsafe { core::ptr::read_volatile((base as *const u8).add(offset) as *const u32) }
}

#[inline]
unsafe fn lapic_write(offset: usize, val: u32) {
    let base = LAPIC_VIRT.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    unsafe { core::ptr::write_volatile((base as *mut u8).add(offset) as *mut u32, val) }
}

fn wait_apic_icr_idle() {
    for _ in 0..100_000 {
        let low = unsafe { lapic_read(0x300) };
        if (low & (1 << 12)) == 0 {
            return;
        }
        core::hint::spin_loop();
    }
}

fn delay_approx_ms(ms: u64) {
    let ticks_wait = ((ms * interrupts::TIMER_HZ) + 999) / 1000;
    let start = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start) < ticks_wait.max(1) {
        core::hint::spin_loop();
    }
}

// ============================= ACPI MADT PARSER =============================

fn map_acpi_slice(phys: u64, len: usize) -> Option<&'static [u8]> {
    if phys == 0 || len == 0 {
        return None;
    }
    // Use map_mmio so even ACPI Reclaimable / NVS regions outside RAM are safely mapped!
    let ptr = memory::map_mmio(phys, len)?;
    Some(unsafe { core::slice::from_raw_parts(ptr as *const u8, len) })
}

fn parse_madt(rsdp_phys: u64) -> Option<(u64, Vec<u8>)> {
    let rsdp = map_acpi_slice(rsdp_phys, 36)?;
    if &rsdp[0..8] != b"RSD PTR " {
        return None;
    }
    let rev = rsdp[15];
    let mut sdt_addrs: Vec<u64> = Vec::new();

    if rev >= 2 {
        let xsdt_phys = u64::from_le_bytes([
            rsdp[24], rsdp[25], rsdp[26], rsdp[27], rsdp[28], rsdp[29], rsdp[30], rsdp[31],
        ]);
        if xsdt_phys != 0 {
            if let Some(hdr) = map_acpi_slice(xsdt_phys, 36) {
                if &hdr[0..4] == b"XSDT" {
                    let total_len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
                    if total_len >= 36 && total_len <= 65536 {
                        if let Some(xsdt) = map_acpi_slice(xsdt_phys, total_len) {
                            let mut pos = 36;
                            while pos + 8 <= xsdt.len() {
                                let a = u64::from_le_bytes([
                                    xsdt[pos], xsdt[pos + 1], xsdt[pos + 2], xsdt[pos + 3],
                                    xsdt[pos + 4], xsdt[pos + 5], xsdt[pos + 6], xsdt[pos + 7],
                                ]);
                                sdt_addrs.push(a);
                                pos += 8;
                            }
                        }
                    }
                }
            }
        }
    }

    if sdt_addrs.is_empty() {
        let rsdt_phys = u32::from_le_bytes([rsdp[16], rsdp[17], rsdp[18], rsdp[19]]) as u64;
        if rsdt_phys != 0 {
            if let Some(hdr) = map_acpi_slice(rsdt_phys, 36) {
                if &hdr[0..4] == b"RSDT" {
                    let total_len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
                    if total_len >= 36 && total_len <= 65536 {
                        if let Some(rsdt) = map_acpi_slice(rsdt_phys, total_len) {
                            let mut pos = 36;
                            while pos + 4 <= rsdt.len() {
                                let a = u32::from_le_bytes([
                                    rsdt[pos], rsdt[pos + 1], rsdt[pos + 2], rsdt[pos + 3],
                                ]) as u64;
                                sdt_addrs.push(a);
                                pos += 4;
                            }
                        }
                    }
                }
            }
        }
    }

    for addr in sdt_addrs {
        let Some(hdr) = map_acpi_slice(addr, 36) else {
            continue;
        };
        if &hdr[0..4] != b"APIC" {
            continue;
        }
        let total_len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if total_len < 44 || total_len > 65536 {
            continue;
        }
        let Some(madt) = map_acpi_slice(addr, total_len) else {
            continue;
        };
        let lapic_phys = u32::from_le_bytes([madt[36], madt[37], madt[38], madt[39]]) as u64;
        let mut apic_ids = Vec::new();
        let mut pos = 44usize;
        while pos + 2 <= madt.len() {
            let entry_type = madt[pos];
            let entry_len = madt[pos + 1] as usize;
            if entry_len < 2 || pos + entry_len > madt.len() {
                break;
            }
            if entry_type == 0 && entry_len >= 8 {
                let apic_id = madt[pos + 3];
                let flags = u32::from_le_bytes([
                    madt[pos + 4], madt[pos + 5], madt[pos + 6], madt[pos + 7],
                ]);
                // Bit 0 = Processor Enabled, Bit 1 = Online Capable
                if (flags & 0x03) != 0 && apic_ids.len() < MAX_CPUS {
                    apic_ids.push(apic_id);
                }
            }
            pos += entry_len;
        }
        return Some((lapic_phys, apic_ids));
    }
    None
}

// ============================= AP ENTRY & WORKER LOOP =============================

extern "C" fn ap_entry(cpu_idx: u64) -> ! {
    crate::user::load_kernel_gdt_for_ap();
    crate::enable_fpu_sse();
    memory::configure_pat_wc_current_cpu();
    interrupts::init_idt();

    // Enable this AP's Local APIC (spurious vector 0xFF, bit 8 = SW enable)
    unsafe {
        lapic_write(0xF0, 0x1FF);
    }

    let my_idx = (cpu_idx as usize).min(MAX_CPUS - 1);
    ONLINE_CPUS.fetch_add(1, Ordering::SeqCst);
    AP_READY.store(true, Ordering::Release);

    let mut seen_epoch = JOB_EPOCH.load(Ordering::Acquire);
    let mut idle_spins: u32 = 0;
    loop {
        let cur = JOB_EPOCH.load(Ordering::Acquire);
        if cur != seen_epoch {
            seen_epoch = cur;
            idle_spins = 0;
            let workers = JOB_WORKERS.load(Ordering::Relaxed);
            if my_idx < workers {
                let total = JOB_TOTAL.load(Ordering::Relaxed);
                let chunk = JOB_CHUNK.load(Ordering::Relaxed).max(1);
                let fn_ptr = JOB_FN.load(Ordering::Relaxed);
                let ctx_ptr = JOB_CTX.load(Ordering::Relaxed);
                if fn_ptr != 0 && total > 0 {
                    let func: fn(usize, usize, usize) = unsafe { core::mem::transmute(fn_ptr) };
                    let t0 = unsafe { core::arch::x86_64::_rdtsc() };
                    loop {
                        let start = JOB_NEXT.fetch_add(chunk, Ordering::Relaxed);
                        if start >= total {
                            break;
                        }
                        let end = (start + chunk).min(total);
                        func(ctx_ptr, start, end);
                    }
                    let t1 = unsafe { core::arch::x86_64::_rdtsc() };
                    CPU_BUSY_CYC[my_idx].fetch_add(t1.wrapping_sub(t0), Ordering::Relaxed);
                }
                JOB_DONE.fetch_add(1, Ordering::Release);
            }
        } else if idle_spins < 4096 {
            idle_spins += 1;
            core::hint::spin_loop();
        } else {
            // Park AP in low-power HLT state so idle vCPUs consume 0% host CPU under WHPX/KVM!
            SLEEPING_APS.fetch_add(1, Ordering::SeqCst);
            if JOB_EPOCH.load(Ordering::Acquire) == seen_epoch {
                x86_64::instructions::interrupts::enable_and_hlt();
                x86_64::instructions::interrupts::disable();
            }
            SLEEPING_APS.fetch_sub(1, Ordering::SeqCst);
            idle_spins = 0;
        }
    }
}

// ============================= SMP INITIALIZATION =============================

pub fn init(rsdp_addr: Option<u64>) {
    let Some(rsdp_phys) = rsdp_addr else {
        return;
    };
    let Some((lapic_phys, apic_ids)) = parse_madt(rsdp_phys) else {
        return;
    };
    if apic_ids.len() <= 1 {
        return;
    }
    DETECTED_CPUS.store(apic_ids.len().min(MAX_CPUS), Ordering::Relaxed);

    // Ensure kernel PML4 fits in 32 bits for the 32-bit -> 64-bit trampoline
    let (l4_frame, _) = Cr3::read();
    let pml4_phys = l4_frame.start_address().as_u64();
    if pml4_phys >= 0x1_0000_0000 {
        return;
    }

    // Identity-map trampoline page 0x8000 (PRESENT | WRITABLE, executable)
    if !memory::identity_map_4k(TRAMPOLINE_PHYS) {
        return;
    }

    // Map Local APIC MMIO registers (4 KiB, uncached)
    let Some(lapic_ptr) = memory::map_mmio(lapic_phys, 4096) else {
        return;
    };
    LAPIC_VIRT.store(lapic_ptr as u64, Ordering::SeqCst);

    // Enable BSP Local APIC and read BSP APIC ID
    let bsp_apic_id = unsafe {
        lapic_write(0xF0, 0x1FF);
        (lapic_read(0x20) >> 24) as u8
    };

    // Copy 16->32->64-bit trampoline code to 0x8000
    let tramp_start = unsafe { &ap_trampoline_start as *const u8 };
    let tramp_end = unsafe { &ap_trampoline_end as *const u8 };
    let tramp_len = (tramp_end as usize).saturating_sub(tramp_start as usize);
    if tramp_len == 0 || tramp_len > 0xE00 {
        return;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(tramp_start, TRAMPOLINE_PHYS as *mut u8, tramp_len);
        // Write 5-entry AP GDT at 0x8F30 and 6-byte GDT descriptor at 0x8F20
        let gdt: [u64; 5] = [
            0x0000_0000_0000_0000, // 0x00: null
            0x00CF_9A00_0000_FFFF, // 0x08: 32-bit code
            0x00CF_9200_0000_FFFF, // 0x10: 32-bit data
            0x00AF_9A00_0000_FFFF, // 0x18: 64-bit code
            0x00AF_9200_0000_FFFF, // 0x20: 64-bit data
        ];
        let gdt_phys = MAILBOX_PHYS + 0x30;
        let gdt_ptr = gdt_phys as *mut u64;
        for (i, &entry) in gdt.iter().enumerate() {
            core::ptr::write_volatile(gdt_ptr.add(i), entry);
        }
        let gdtr_ptr = (MAILBOX_PHYS + 0x20) as *mut u8;
        core::ptr::write_volatile(gdtr_ptr as *mut u16, (gdt.len() * 8 - 1) as u16);
        for (i, &b) in (gdt_phys as u32).to_le_bytes().iter().enumerate() {
            core::ptr::write_volatile(gdtr_ptr.add(2 + i), b);
        }
    }

    // Boot each AP via INIT -> SIPI -> SIPI
    let mut next_cpu_idx: usize = 1;
    for apic_id in apic_ids {
        if apic_id == bsp_apic_id || next_cpu_idx >= MAX_CPUS {
            continue;
        }
        // Allocate dedicated 64 KiB kernel stack for this AP (leaked intentionally for lifetime of OS)
        let stack = vec![0u8; AP_STACK_SIZE].into_boxed_slice();
        let stack_base = alloc::boxed::Box::into_raw(stack) as *const u8 as u64;
        let stack_top = (stack_base + AP_STACK_SIZE as u64) & !0xFu64;

        // Populate mailbox at 0x8F00:
        // [0x8F00] u64 stack_top
        // [0x8F08] u64 cpu_idx
        // [0x8F10] u64 ap_entry
        // [0x8F18] u32 pml4_phys
        unsafe {
            let mb = MAILBOX_PHYS as *mut u64;
            core::ptr::write_volatile(mb.add(0), stack_top);
            core::ptr::write_volatile(mb.add(1), next_cpu_idx as u64);
            core::ptr::write_volatile(mb.add(2), ap_entry as *const () as usize as u64);
            core::ptr::write_volatile((MAILBOX_PHYS + 24) as *mut u32, pml4_phys as u32);
        }

        AP_READY.store(false, Ordering::SeqCst);

        // 1. INIT IPI
        unsafe {
            wait_apic_icr_idle();
            lapic_write(0x310, (apic_id as u32) << 24);
            lapic_write(0x300, 0x0000_4500);
            wait_apic_icr_idle();
        }
        delay_approx_ms(10);

        // 2. SIPI #1 (vector 0x08 -> 0x8000)
        unsafe {
            lapic_write(0x310, (apic_id as u32) << 24);
            lapic_write(0x300, 0x0000_4608);
            wait_apic_icr_idle();
        }

        let mut booted = false;
        for _ in 0..200_000 {
            if AP_READY.load(Ordering::Acquire) {
                booted = true;
                break;
            }
            core::hint::spin_loop();
        }

        // 3. SIPI #2 if needed
        if !booted {
            unsafe {
                lapic_write(0x310, (apic_id as u32) << 24);
                lapic_write(0x300, 0x0000_4608);
                wait_apic_icr_idle();
            }
            let start = interrupts::ticks();
            while interrupts::ticks().wrapping_sub(start) < 6 {
                if AP_READY.load(Ordering::Acquire) {
                    booted = true;
                    break;
                }
                core::hint::spin_loop();
            }
        }

        if booted {
            next_cpu_idx += 1;
        }
    }
}

// ============================= ZERO-LOCK PARALLEL_FOR =============================

/// Execute `f(start, end)` in parallel across all online CPU cores, partitioning `0..total`.
/// Safe to call from BSP (Core 0); falls back to direct single-core execution if only 1 CPU is online.
pub fn parallel_for<F>(total: usize, f: F)
where
    F: Fn(usize, usize) + Sync,
{
    if total == 0 {
        return;
    }
    let workers = online_cpus().min(MAX_CPUS);
    if workers <= 1 || total < 2 {
        f(0, total);
        return;
    }

    fn trampoline<F: Fn(usize, usize) + Sync>(ctx: usize, start: usize, end: usize) {
        let f = unsafe { &*(ctx as *const F) };
        f(start, end);
    }

    let chunk = (total / (workers * 16)).max(1);
    JOB_DONE.store(0, Ordering::Relaxed);
    JOB_NEXT.store(0, Ordering::Relaxed);
    JOB_CHUNK.store(chunk, Ordering::Relaxed);
    JOB_FN.store(trampoline::<F> as *const () as usize, Ordering::Relaxed);
    JOB_CTX.store(&f as *const F as usize, Ordering::Relaxed);
    JOB_TOTAL.store(total, Ordering::Relaxed);
    JOB_WORKERS.store(workers, Ordering::Relaxed);

    // Release fence + publish new epoch; wake any HLT-parked APs with a broadcast IPI (vector 0xFE)
    JOB_EPOCH.fetch_add(1, Ordering::SeqCst);
    if SLEEPING_APS.load(Ordering::SeqCst) > 0 {
        unsafe {
            wait_apic_icr_idle();
            lapic_write(0x300, 0x000C_40FE);
        }
    }

    // BSP (Core 0) dynamically steals chunks alongside all APs!
    loop {
        let start = JOB_NEXT.fetch_add(chunk, Ordering::Relaxed);
        if start >= total {
            break;
        }
        let end = (start + chunk).min(total);
        f(start, end);
    }

    // Wait for all (workers - 1) APs to finish
    let expected = workers - 1;
    let mut wait_spins: u32 = 0;
    while JOB_DONE.load(Ordering::Acquire) < expected {
        wait_spins = wait_spins.wrapping_add(1);
        if (wait_spins & 0xFFFF) == 0 && SLEEPING_APS.load(Ordering::Relaxed) > 0 {
            unsafe {
                wait_apic_icr_idle();
                lapic_write(0x300, 0x000C_40FE);
            }
        }
        core::hint::spin_loop();
    }
}

/// Dynamic-dispatch wrapper for `parallel_for` so `#![no_std]` library crates (like `rusty_h265`)
/// can invoke the kernel's lock-free SMP worker pool via a function pointer callback.
pub fn parallel_for_dyn(total: usize, f: &(dyn Fn(usize, usize) + Sync)) {
    parallel_for(total, |s, e| f(s, e));
}
