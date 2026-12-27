//! Automated Headless Kernel Self-Test Suite (QEMU COM1 + `isa-debug-exit` on port `0xF4`).
//!
//! Enabled only with `--features selftest` (zero overhead in normal builds).

use alloc::vec;
use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicU64, Ordering};
use x86_64::instructions::port::Port;

const COM1: u16 = 0x3F8;
const ISA_DEBUG_EXIT_PORT: u16 = 0xF4;
pub const EXIT_SUCCESS: u32 = 0x10; // QEMU exit code = (0x10 << 1) | 1 = 33
pub const EXIT_FAILURE: u32 = 0x11; // QEMU exit code = (0x11 << 1) | 1 = 35

struct SerialWriter;

impl SerialWriter {
    fn write_byte(b: u8) {
        unsafe {
            let mut lsr = Port::<u8>::new(COM1 + 5);
            let mut data = Port::<u8>::new(COM1);
            for _ in 0..10_000 {
                if (lsr.read() & 0x20) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            data.write(b);
        }
    }
}

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                Self::write_byte(b'\r');
            }
            Self::write_byte(b);
        }
        Ok(())
    }
}

pub fn serial_log(args: fmt::Arguments<'_>) {
    let _ = SerialWriter.write_fmt(args);
}

pub fn exit_qemu(code: u32) -> ! {
    unsafe {
        Port::<u32>::new(ISA_DEBUG_EXIT_PORT).write(code);
    }
    loop {
        x86_64::instructions::hlt();
    }
}

fn run_one(name: &str, f: fn() -> Result<(), &'static str>, passed: &mut usize, failed: &mut usize) {
    serial_log(format_args!("[SELFTEST] {:<28} ... ", name));
    match f() {
        Ok(()) => {
            *passed += 1;
            serial_log(format_args!("OK\n"));
        }
        Err(e) => {
            *failed += 1;
            serial_log(format_args!("FAIL ({})\n", e));
        }
    }
}

fn test_heap_alloc() -> Result<(), &'static str> {
    let mut v = vec![0u8; 1024 * 1024];
    for (i, b) in v.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(7);
    }
    if v[0] != 7 || v[12345] != (12345usize as u8).wrapping_mul(31).wrapping_add(7) {
        return Err("heap memory corruption");
    }
    let (used, free, total) = crate::allocator::stats();
    if total == 0 || used == 0 || free == 0 {
        return Err("invalid allocator stats");
    }
    Ok(())
}

fn test_phys_frame_recycling() -> Result<(), &'static str> {
    let base = 0x0000_0000_2000_0000u64;
    let mut first_phys = Vec::with_capacity(16);
    for i in 0..16u64 {
        let (_, phys) = crate::memory::map_user_page(base + i * 0x1000, true, false)
            .ok_or("map_user_page failed")?;
        first_phys.push(phys);
    }
    for i in 0..16u64 {
        crate::memory::unmap_user_page(base + i * 0x1000);
    }
    // Second round must recycle freed frames
    let mut recycled = 0usize;
    for i in 0..16u64 {
        let (_, phys) = crate::memory::map_user_page(base + i * 0x1000, true, false)
            .ok_or("map_user_page round 2 failed")?;
        if first_phys.contains(&phys) {
            recycled += 1;
        }
    }
    for i in 0..16u64 {
        crate::memory::unmap_user_page(base + i * 0x1000);
    }
    if recycled != 16 {
        return Err("frames were not recycled");
    }
    Ok(())
}

fn test_ramfs_roundtrip() -> Result<(), &'static str> {
    let path = "__selftest_tmp.txt";
    let data = b"ArnsOS automated kernel selftest payload!";
    crate::ramfs::write(path, data);
    let read = crate::ramfs::read(path).ok_or("ramfs::read returned None")?;
    let _ = crate::ramfs::remove(path);
    if read.as_slice() != data {
        return Err("ramfs data mismatch");
    }
    Ok(())
}

fn test_smp_parallel_for() -> Result<(), &'static str> {
    let sum = AtomicU64::new(0);
    let n = 4096usize;
    crate::smp::parallel_for(n, |y0, y1| {
        let mut local = 0u64;
        for i in y0..y1 {
            local += i as u64;
        }
        sum.fetch_add(local, Ordering::Relaxed);
    });
    let expected = ((n as u64) * ((n as u64) - 1)) / 2;
    if sum.load(Ordering::Relaxed) != expected {
        return Err("smp::parallel_for sum mismatch");
    }
    Ok(())
}

fn test_ring3_elf_exit() -> Result<(), &'static str> {
    // Minimal 128-byte x86_64 ELF64 binary at 0x400000:
    //   xor eax, eax        (31 C0)         -> SYS_EXIT = 0
    //   mov edi, 42         (BF 2A 00 00 00)-> exit code = 42
    //   syscall             (0F 05)
    let code: [u8; 9] = [0x31, 0xC0, 0xBF, 0x2A, 0x00, 0x00, 0x00, 0x0F, 0x05];
    let entry: u64 = 0x0040_0078; // 64 (ehdr) + 56 (phdr) = 120 = 0x78
    let mut elf = vec![0u8; 120 + code.len()];
    // ELF64 header
    elf[0..4].copy_from_slice(b"\x7FELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..32].copy_from_slice(&entry.to_le_bytes());
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    elf[56..58].copy_from_slice(&1u16.to_le_bytes());  // e_phnum
    // Program header (PT_LOAD)
    let ph = 64usize;
    elf[ph..ph + 4].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    elf[ph + 4..ph + 8].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    elf[ph + 8..ph + 16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
    elf[ph + 16..ph + 24].copy_from_slice(&0x0040_0000u64.to_le_bytes()); // p_vaddr
    elf[ph + 24..ph + 32].copy_from_slice(&0x0040_0000u64.to_le_bytes()); // p_paddr
    let filesz = elf.len() as u64;
    elf[ph + 32..ph + 40].copy_from_slice(&filesz.to_le_bytes());
    elf[ph + 40..ph + 48].copy_from_slice(&filesz.to_le_bytes());
    elf[ph + 48..ph + 56].copy_from_slice(&0x1000u64.to_le_bytes());
    // Machine code at offset 120
    elf[120..].copy_from_slice(&code);

    let rc = crate::user::exec_elf_with_args(&elf, "")?;
    if rc != 42 {
        return Err("unexpected Ring 3 exit code");
    }
    Ok(())
}

fn test_arns_cc_compile_and_exec() -> Result<(), &'static str> {
    let src = r#"
        fn fact(n) {
            if n <= 1 { return 1 }
            return n * fact(n - 1)
        }
        let s = 0
        let i = 1
        while i <= 5 {
            s = s + i
            i = i + 1
        }
        exit(fact(5) + s)
    "#;
    let elf = arns_cc::compile_arnsscript_to_elf(src).map_err(|_| "arns_cc compile failed")?;
    let rc = crate::user::exec_elf_with_args(&elf, "")?;
    if rc != 135 {
        return Err("unexpected compiled Ring 3 result (expected 135)");
    }
    Ok(())
}

pub fn run_and_exit() -> ! {
    serial_log(format_args!(
        "\n=== ArnsOS v{} Kernel Self-Test Suite ({} CPU cores) ===\n",
        env!("CARGO_PKG_VERSION"),
        crate::smp::online_cpus()
    ));

    let mut passed = 0usize;
    let mut failed = 0usize;

    run_one("heap_alloc_and_stats", test_heap_alloc, &mut passed, &mut failed);
    run_one("phys_frame_recycling", test_phys_frame_recycling, &mut passed, &mut failed);
    run_one("ramfs_write_read_delete", test_ramfs_roundtrip, &mut passed, &mut failed);
    run_one("smp_parallel_for_sum", test_smp_parallel_for, &mut passed, &mut failed);
    run_one("ring3_elf_syscall_exit", test_ring3_elf_exit, &mut passed, &mut failed);
    run_one("arns_cc_compile_and_exec", test_arns_cc_compile_and_exec, &mut passed, &mut failed);

    serial_log(format_args!(
        "=== Result: {} passed, {} failed ===\n",
        passed, failed
    ));

    if failed == 0 {
        exit_qemu(EXIT_SUCCESS);
    } else {
        exit_qemu(EXIT_FAILURE);
    }
}
