//! ArnsOS Ring 3 Userspace: GDT/TSS, `syscall`/`sysret`, ELF64 Loader, and Syscall Dispatcher.
//!
//! Enables true hardware privilege-level isolation (CPL=3) for ELF64 binaries loaded from ArnsFS
//! or FAT32/USB, with safe Ring 3 fault recovery (SIGSEGV/SIGFPE/SIGILL/SIGBUS without Kernel Panic).

use alloc::vec;
use alloc::vec::Vec;
use core::arch::global_asm;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Once;
use x86_64::VirtAddr;
use x86_64::instructions::segmentation::{CS, DS, ES, SS, Segment};
use x86_64::instructions::tables::load_tss;
use x86_64::registers::model_specific::Msr;
use x86_64::structures::gdt::{Descriptor, GlobalDescriptorTable, SegmentSelector};
use x86_64::structures::tss::TaskStateSegment;

use crate::{fb, interrupts, memory, print, println, ramfs, sound, vga_buffer};

// ============================= GDT / TSS / SELECTORS =============================

// Exact GDT layout required by x86_64 `syscall`/`sysret`:
//   0x00: Null
//   0x08: Kernel Code 64  (STAR[47:32] = 0x08 -> syscall CS=0x08, SS=0x10)
//   0x10: Kernel Data     (STAR[63:48] = 0x10 -> sysretq SS=0x18|3=0x1B, CS=0x20|3=0x23)
//   0x18: User Data       (RPL=3 -> 0x1B)
//   0x20: User Code 64    (RPL=3 -> 0x23)
//   0x28: TSS (16 bytes)
pub const USER_DATA_SEL: u16 = 0x1B;
pub const USER_CODE_SEL: u16 = 0x23;

/// User virtual address space bounds (canonical lower-half, PML4 entry 0).
pub const USER_VA_MIN: u64 = 0x0000_0000_0040_0000; // 4 MiB
pub const USER_VA_MAX: u64 = 0x0000_0000_8000_0000; // 2 GiB
const USER_STACK_BASE: u64 = 0x0000_0000_7FF0_0000;
const USER_STACK_PAGES: usize = 16; // 64 KiB user stack
const USER_STACK_TOP: u64 = USER_STACK_BASE + (USER_STACK_PAGES as u64) * 0x1000;

/// 64 KiB dedicated Ring 0 stack for TSS RSP0 and `syscall` entry.
#[repr(align(16))]
struct AlignedStack([u8; 65536]);
static mut RING0_STACK: AlignedStack = AlignedStack([0u8; 65536]);

static TSS: Once<TaskStateSegment> = Once::new();
static GDT: Once<(GlobalDescriptorTable, SegmentSelector, SegmentSelector, SegmentSelector)> =
    Once::new();

#[unsafe(no_mangle)]
static mut KERNEL_SYSCALL_RSP: u64 = 0;
#[unsafe(no_mangle)]
static mut USER_SAVED_RSP: u64 = 0;
#[unsafe(no_mangle)]
static mut KERNEL_RETURN_RSP: u64 = 0;

static IN_USER_MODE: AtomicBool = AtomicBool::new(false);
static NEXT_PID: AtomicU64 = AtomicU64::new(100);
static CURRENT_PID: AtomicU64 = AtomicU64::new(0);

pub fn is_in_user_mode() -> bool {
    IN_USER_MODE.load(Ordering::Relaxed)
}

/// Load the kernel's 64-bit GDT (`CS = 0x08`, `DS/ES/SS = 0x10`) on an SMP AP core
/// so its code segment matches the IDT gates initialized by BSP.
pub fn load_kernel_gdt_for_ap() {
    if let Some((gdt, kcs, kds, _)) = GDT.get() {
        gdt.load();
        unsafe {
            CS::set_reg(*kcs);
            SS::set_reg(*kds);
            DS::set_reg(*kds);
            ES::set_reg(*kds);
        }
    }
}

/// Initialize Ring 0/3 GDT, TSS (RSP0), and `IA32_EFER`/`STAR`/`LSTAR`/`FMASK` MSRs.
pub fn init() {
    let kstack_top = unsafe {
        let base = core::ptr::addr_of!(RING0_STACK.0) as u64;
        (base + 65536) & !0xF
    };

    unsafe {
        KERNEL_SYSCALL_RSP = kstack_top;
    }

    let tss = TSS.call_once(|| {
        let mut t = TaskStateSegment::new();
        t.privilege_stack_table[0] = VirtAddr::new(kstack_top);
        t
    });

    let (gdt, kcs, kds, tss_sel) = GDT.call_once(|| {
        let mut g = GlobalDescriptorTable::new();
        let kcs = g.append(Descriptor::kernel_code_segment()); // 0x08
        let kds = g.append(Descriptor::kernel_data_segment()); // 0x10
        let _uds = g.append(Descriptor::user_data_segment());  // 0x18 (0x1B)
        let _ucs = g.append(Descriptor::user_code_segment());  // 0x20 (0x23)
        let tss_sel = g.append(Descriptor::tss_segment(tss));  // 0x28
        (g, kcs, kds, tss_sel)
    });

    gdt.load();
    unsafe {
        CS::set_reg(*kcs);
        SS::set_reg(*kds);
        DS::set_reg(*kds);
        ES::set_reg(*kds);
        load_tss(*tss_sel);

        // Enable SCE (bit 0) in IA32_EFER (0xC000_0080)
        let mut efer = Msr::new(0xC000_0080);
        efer.write(efer.read() | 1);

        // IA32_STAR (0xC000_0081):
        //   bits 47:32 = 0x08 (kernel CS; SS = 0x10)
        //   bits 63:48 = 0x10 (sysretq base; SS = 0x18|3 = 0x1B, CS = 0x20|3 = 0x23)
        let mut star = Msr::new(0xC000_0081);
        star.write((0x0010u64 << 48) | (0x0008u64 << 32));

        // IA32_LSTAR (0xC000_0082): syscall entry point
        let mut lstar = Msr::new(0xC000_0082);
        lstar.write(arns_syscall_entry as *const () as u64);

        // IA32_FMASK (0xC000_0084): mask IF (0x200) and DF (0x400) on syscall entry
        let mut fmask = Msr::new(0xC000_0084);
        fmask.write(0x600);
    }
}

// ============================= RING 3 ASM TRAMPOLINES =============================

global_asm!(
    ".global arns_enter_ring3",
    "arns_enter_ring3:",
    // rdi = user entry RIP, rsi = user RSP
    "push rbx",
    "push rbp",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rip + KERNEL_RETURN_RSP], rsp",
    "cli",
    "mov ax, 0x1B",
    "mov ds, ax",
    "mov es, ax",
    // Build iretq frame: SS, RSP, RFLAGS, CS, RIP
    "push 0x1B",      // User SS
    "push rsi",       // User RSP
    "push 0x202",     // RFLAGS (IF=1, reserved bit 1=1)
    "push 0x23",      // User CS (64-bit CPL=3)
    "push rdi",       // User RIP
    // Clear GP regs so no kernel pointers leak to Ring 3
    "xor rax, rax",
    "xor rbx, rbx",
    "xor rcx, rcx",
    "xor rdx, rdx",
    "xor rsi, rsi",
    "xor rdi, rdi",
    "xor rbp, rbp",
    "xor r8, r8",
    "xor r9, r9",
    "xor r10, r10",
    "xor r11, r11",
    "xor r12, r12",
    "xor r13, r13",
    "xor r14, r14",
    "xor r15, r15",
    "iretq",

    ".global arns_return_to_kernel",
    "arns_return_to_kernel:",
    // rdi = exit code (i64)
    "cli",
    "mov ax, 0x10",
    "mov ds, ax",
    "mov es, ax",
    "mov rsp, [rip + KERNEL_RETURN_RSP]",
    "mov rax, rdi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbp",
    "pop rbx",
    "sti",
    "ret",

    ".global arns_syscall_entry",
    "arns_syscall_entry:",
    // Entered in Ring 0 (IF=0): rcx = user RIP, r11 = user RFLAGS, rax = num,
    // rdi = a1, rsi = a2, rdx = a3, r10 = a4, r8 = a5.
    "mov [rip + USER_SAVED_RSP], rsp",
    "mov rsp, [rip + KERNEL_SYSCALL_RSP]",
    // Save user context (9 pushes = 72 bytes; sub 8 -> 80 bytes = 16-byte aligned!)
    "push qword ptr [rip + USER_SAVED_RSP]",
    "push rcx",
    "push r11",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "sub rsp, 8",
    "mov bx, 0x10",
    "mov ds, bx",
    "mov es, bx",
    "sti",
    // Marshal C ABI args: syscall_dispatch(num, a1, a2, a3, a4, a5)
    "mov r9, r8",
    "mov r8, r10",
    "mov rcx, rdx",
    "mov rdx, rsi",
    "mov rsi, rdi",
    "mov rdi, rax",
    "call arns_syscall_dispatch",
    "cli",
    "add rsp, 8",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "pop r11",
    "pop rcx",
    "mov dx, 0x1B",
    "mov ds, dx",
    "mov es, dx",
    "pop rsp",
    "sysretq",
);

unsafe extern "C" {
    fn arns_enter_ring3(entry: u64, user_rsp: u64) -> i64;
    fn arns_return_to_kernel(code: i64) -> !;
    fn arns_syscall_entry();
}

/// Called by IDT exception handlers when a fault occurs in Ring 3 (CPL=3).
/// Terminates the offending user process cleanly and returns to the shell without Kernel Panic.
pub fn abort_current_user_process(signal_name: &str, code: i64, rip: u64, extra: u64) -> ! {
    IN_USER_MODE.store(false, Ordering::SeqCst);
    vga_buffer::set_color(vga_buffer::Color::LightRed, vga_buffer::Color::Black);
    println!(
        "\n[Ring 3] Process (PID {}) terminated by {} at RIP=0x{:016X} (info=0x{:X})",
        CURRENT_PID.load(Ordering::Relaxed),
        signal_name,
        rip,
        extra
    );
    vga_buffer::clear_color();
    unsafe { arns_return_to_kernel(code) }
}

// ============================= SYSCALL DISPATCHER =============================

pub const SYS_EXIT: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_READ_KEY: u64 = 2;
pub const SYS_WAIT_KEY: u64 = 3;
pub const SYS_TICKS: u64 = 4;
pub const SYS_SLEEP_MS: u64 = 5;
pub const SYS_GET_FB_INFO: u64 = 6;
pub const SYS_FB_RECT: u64 = 7;
pub const SYS_FB_TEXT: u64 = 8;
pub const SYS_BEEP: u64 = 9;
pub const SYS_FILE_READ: u64 = 10;
pub const SYS_GETPID: u64 = 11;
pub const SYS_UPTIME_MS: u64 = 12;

#[inline]
fn validate_user_range(ptr: u64, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = ptr.checked_add(len) else {
        return false;
    };
    ptr >= USER_VA_MIN && end <= USER_VA_MAX
}

#[unsafe(no_mangle)]
extern "C" fn arns_syscall_dispatch(
    num: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> i64 {
    match num {
        SYS_EXIT => {
            IN_USER_MODE.store(false, Ordering::SeqCst);
            unsafe { arns_return_to_kernel(a1 as i64) }
        }
        SYS_WRITE => {
            let _fd = a1;
            let ptr = a2;
            let len = a3.min(65536);
            if !validate_user_range(ptr, len) {
                return -14; // EFAULT
            }
            let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) };
            if let Ok(s) = core::str::from_utf8(slice) {
                print!("{}", s);
            } else {
                for &b in slice {
                    if b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\t' {
                        print!("{}", b as char);
                    }
                }
            }
            len as i64
        }
        SYS_READ_KEY => interrupts::pop_scancode().map(|s| s as i64).unwrap_or(0),
        SYS_WAIT_KEY => {
            interrupts::wait_any_key();
            1
        }
        SYS_TICKS => interrupts::ticks() as i64,
        SYS_SLEEP_MS => {
            let ms = a1.min(30_000);
            let ticks_wait = ((ms * interrupts::TIMER_HZ) + 999) / 1000;
            let start = interrupts::ticks();
            while interrupts::ticks().wrapping_sub(start) < ticks_wait.max(1) {
                x86_64::instructions::hlt();
            }
            0
        }
        SYS_GET_FB_INFO => {
            if !validate_user_range(a1, 16) {
                return -14;
            }
            let (w, h) = fb::dimensions();
            let out = a1 as *mut u64;
            unsafe {
                out.write(w as u64);
                out.add(1).write(h as u64);
            }
            0
        }
        SYS_FB_RECT => {
            let x = a1 as usize;
            let y = a2 as usize;
            let w = a3 as usize;
            let h = a4 as usize;
            let r = ((a5 >> 16) & 0xFF) as u8;
            let g = ((a5 >> 8) & 0xFF) as u8;
            let b = (a5 & 0xFF) as u8;
            fb::with_fb_no_present(|f| {
                f.fill_rect(x, y, w, h, r, g, b);
                f.present_rect(x, y, w, h);
            });
            0
        }
        SYS_FB_TEXT => {
            let x = a1 as usize;
            let y = a2 as usize;
            let ptr = a3;
            let len = a4.min(256);
            if !validate_user_range(ptr, len) {
                return -14;
            }
            let slice = unsafe { core::slice::from_raw_parts(ptr as *const u8, len as usize) };
            let txt = core::str::from_utf8(slice).unwrap_or("");
            let r = ((a5 >> 16) & 0xFF) as u8;
            let g = ((a5 >> 8) & 0xFF) as u8;
            let b = (a5 & 0xFF) as u8;
            fb::with_fb_no_present(|f| {
                f.draw_str_8x8(x, y, txt, r, g, b, 1);
                f.present_rect(x, y, txt.len() * 8 + 8, 12);
            });
            0
        }
        SYS_BEEP => {
            let hz = (a1 as u32).clamp(60, 8000);
            let ms = (a2 as u32).clamp(10, 2000);
            sound::play_tone(hz, ms);
            0
        }
        SYS_FILE_READ => {
            let path_ptr = a1;
            let path_len = a2.min(256);
            let buf_ptr = a3;
            let buf_len = a4.min(1024 * 1024);
            if !validate_user_range(path_ptr, path_len) || !validate_user_range(buf_ptr, buf_len) {
                return -14;
            }
            let pbytes = unsafe { core::slice::from_raw_parts(path_ptr as *const u8, path_len as usize) };
            let Ok(path) = core::str::from_utf8(pbytes) else {
                return -22;
            };
            let Some(data) = ramfs::read(path) else {
                return -2; // ENOENT
            };
            let n = data.len().min(buf_len as usize);
            unsafe {
                core::ptr::copy_nonoverlapping(data.as_ptr(), buf_ptr as *mut u8, n);
            }
            n as i64
        }
        SYS_GETPID => CURRENT_PID.load(Ordering::Relaxed) as i64,
        SYS_UPTIME_MS => ((interrupts::ticks() * 1000) / interrupts::TIMER_HZ) as i64,
        _ => -38, // ENOSYS
    }
}

// ============================= ELF64 LOADER =============================

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

/// Validate, load, map into Ring 3 user pages, and execute an x86_64 ELF64 binary.
/// Returns `Ok(exit_code)` or `Err(reason)`.
pub fn exec_elf(elf: &[u8]) -> Result<i64, &'static str> {
    if elf.len() < 64 {
        return Err("ELF too small (< 64 bytes)");
    }
    if &elf[0..4] != b"\x7FELF" {
        return Err("Invalid ELF magic");
    }
    if elf[4] != 2 || elf[5] != 1 {
        return Err("Only 64-bit little-endian ELF64 is supported");
    }
    let e_type = u16::from_le_bytes([elf[16], elf[17]]);
    let e_machine = u16::from_le_bytes([elf[18], elf[19]]);
    if e_type != 2 && e_type != 3 {
        return Err("ELF must be ET_EXEC or ET_DYN");
    }
    if e_machine != 62 {
        return Err("ELF machine must be x86_64 (EM_X86_64)");
    }

    let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
    let phoff = u64::from_le_bytes(elf[32..40].try_into().unwrap()) as usize;
    let phentsize = u16::from_le_bytes([elf[54], elf[55]]) as usize;
    let phnum = u16::from_le_bytes([elf[56], elf[57]]) as usize;

    if entry < USER_VA_MIN || entry >= USER_VA_MAX {
        return Err("ELF entry point outside user address space (0x400000..0x80000000)");
    }
    if phnum == 0 || phentsize < 56 || phoff + phnum * phentsize > elf.len() {
        return Err("Invalid ELF program header table");
    }

    let mut mapped_pages: Vec<u64> = Vec::new();
    let cleanup = |pages: &[u64]| {
        for &va in pages {
            memory::unmap_user_page(va);
        }
    };

    // Load all PT_LOAD segments
    for i in 0..phnum {
        let ph = &elf[phoff + i * phentsize..phoff + (i + 1) * phentsize];
        let p_type = u32::from_le_bytes(ph[0..4].try_into().unwrap());
        if p_type != PT_LOAD {
            continue;
        }
        let p_flags = u32::from_le_bytes(ph[4..8].try_into().unwrap());
        let p_offset = u64::from_le_bytes(ph[8..16].try_into().unwrap()) as usize;
        let p_vaddr = u64::from_le_bytes(ph[16..24].try_into().unwrap());
        let p_filesz = u64::from_le_bytes(ph[32..40].try_into().unwrap()) as usize;
        let p_memsz = u64::from_le_bytes(ph[40..48].try_into().unwrap()) as usize;

        if p_memsz == 0 {
            continue;
        }
        if p_filesz > p_memsz || p_offset + p_filesz > elf.len() {
            cleanup(&mapped_pages);
            return Err("ELF segment out of bounds");
        }
        if p_vaddr < USER_VA_MIN || p_vaddr.saturating_add(p_memsz as u64) > USER_STACK_BASE {
            cleanup(&mapped_pages);
            return Err("ELF segment outside allowed user virtual space");
        }

        let writable = (p_flags & PF_W) != 0;
        let executable = (p_flags & PF_X) != 0;
        let page_start = p_vaddr & !0xFFF;
        let page_end = (p_vaddr + p_memsz as u64 + 0xFFF) & !0xFFF;

        let mut va = page_start;
        while va < page_end {
            let Some((kvirt, _)) = memory::map_user_page(va, writable, executable) else {
                cleanup(&mapped_pages);
                return Err("Out of physical memory mapping ELF segment");
            };
            mapped_pages.push(va);

            // Copy overlapping portion of file bytes into this page
            let seg_end_file = p_vaddr + p_filesz as u64;
            let copy_start = va.max(p_vaddr);
            let copy_end = (va + 0x1000).min(seg_end_file);
            if copy_end > copy_start {
                let dst_off = (copy_start - va) as usize;
                let src_off = p_offset + (copy_start - p_vaddr) as usize;
                let n = (copy_end - copy_start) as usize;
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        elf.as_ptr().add(src_off),
                        kvirt.add(dst_off),
                        n,
                    );
                }
            }
            va += 0x1000;
        }
    }

    // Map 64 KiB user stack (RW, NX)
    for p in 0..USER_STACK_PAGES {
        let va = USER_STACK_BASE + (p as u64) * 0x1000;
        if memory::map_user_page(va, true, false).is_none() {
            cleanup(&mapped_pages);
            return Err("Out of physical memory mapping user stack");
        }
        mapped_pages.push(va);
    }

    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    CURRENT_PID.store(pid, Ordering::SeqCst);
    IN_USER_MODE.store(true, Ordering::SeqCst);

    // Jump to Ring 3! Returns here cleanly on SYS_EXIT or Ring 3 fault recovery.
    let exit_code = unsafe { arns_enter_ring3(entry, USER_STACK_TOP - 16) };

    IN_USER_MODE.store(false, Ordering::SeqCst);
    CURRENT_PID.store(0, Ordering::SeqCst);
    cleanup(&mapped_pages);

    Ok(exit_code)
}

// ============================= BUILT-IN DEMO ELF64 BINARIES =============================

/// Build a minimal valid x86_64 ELF64 executable (`PT_LOAD` at `vaddr = 0x400000`, `RWX`).
fn pack_elf64(code: &[u8]) -> Vec<u8> {
    const VADDR: u64 = 0x0040_0000;
    const HEADER_SIZE: usize = 64 + 56; // ELF64 header + 1 Phdr
    let total = HEADER_SIZE + code.len();
    let mut elf = vec![0u8; total];

    // ELF64 Header
    elf[0..4].copy_from_slice(b"\x7FELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
    elf[20..24].copy_from_slice(&1u32.to_le_bytes()); // EV_CURRENT
    elf[24..32].copy_from_slice(&(VADDR + HEADER_SIZE as u64).to_le_bytes()); // e_entry
    elf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    elf[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    elf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    elf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    // Program Header 0 (PT_LOAD)
    let ph = &mut elf[64..120];
    ph[0..4].copy_from_slice(&PT_LOAD.to_le_bytes());
    ph[4..8].copy_from_slice(&(PF_X | PF_W | 4).to_le_bytes()); // PF_R | PF_W | PF_X
    ph[8..16].copy_from_slice(&0u64.to_le_bytes()); // p_offset
    ph[16..24].copy_from_slice(&VADDR.to_le_bytes()); // p_vaddr
    ph[24..32].copy_from_slice(&VADDR.to_le_bytes()); // p_paddr
    ph[32..40].copy_from_slice(&(total as u64).to_le_bytes()); // p_filesz
    ph[40..48].copy_from_slice(&(total as u64).to_le_bytes()); // p_memsz
    ph[48..56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align

    elf[HEADER_SIZE..].copy_from_slice(code);
    elf
}

/// Real x86_64 Ring 3 ELF64 demo (`hello.elf`):
/// Calls `SYS_WRITE`, `SYS_BEEP`, and `SYS_EXIT(0)` directly from CPL=3 via `syscall`!
pub fn build_demo_hello_elf() -> Vec<u8> {
    let msg = b"\n[hello.elf] Hello from Ring 3 Userspace (CPL=3) via hardware syscall/sysret!\n";
    let mut code: Vec<u8> = Vec::new();
    // lea rsi, [rip + disp] -> placeholder patched below
    code.extend_from_slice(&[0x48, 0x8D, 0x35, 0, 0, 0, 0]);
    let disp_pos = code.len() - 4;
    let rip_after_lea = code.len();
    // mov eax, 1 (SYS_WRITE)
    code.extend_from_slice(&[0xB8, 1, 0, 0, 0]);
    // mov edi, 1 (stdout)
    code.extend_from_slice(&[0xBF, 1, 0, 0, 0]);
    // mov edx, msg.len()
    code.push(0xBA);
    code.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    // syscall
    code.extend_from_slice(&[0x0F, 0x05]);

    // mov eax, 9 (SYS_BEEP); mov edi, 880; mov esi, 90; syscall
    code.extend_from_slice(&[0xB8, 9, 0, 0, 0]);
    code.push(0xBF);
    code.extend_from_slice(&880u32.to_le_bytes());
    code.push(0xBE);
    code.extend_from_slice(&90u32.to_le_bytes());
    code.extend_from_slice(&[0x0F, 0x05]);

    // mov eax, 0 (SYS_EXIT); xor edi, edi; syscall
    code.extend_from_slice(&[0xB8, 0, 0, 0, 0]);
    code.extend_from_slice(&[0x31, 0xFF]);
    code.extend_from_slice(&[0x0F, 0x05]);

    let msg_off = code.len();
    let disp = (msg_off - rip_after_lea) as i32;
    code[disp_pos..disp_pos + 4].copy_from_slice(&disp.to_le_bytes());
    code.extend_from_slice(msg);

    pack_elf64(&code)
}

/// Real x86_64 Ring 3 ELF64 protection test (`crash.elf`):
/// Prints a message via `SYS_WRITE`, then deliberately dereferences NULL (`0x0`) in Ring 3
/// to verify hardware page-fault isolation (kills process without Kernel Panic!).
pub fn build_demo_crash_elf() -> Vec<u8> {
    let msg = b"\n[crash.elf] Running in Ring 3 -> deliberately dereferencing NULL (0x0)...\n";
    let mut code: Vec<u8> = Vec::new();
    // lea rsi, [rip + disp]
    code.extend_from_slice(&[0x48, 0x8D, 0x35, 0, 0, 0, 0]);
    let disp_pos = code.len() - 4;
    let rip_after_lea = code.len();
    // mov eax, 1 (SYS_WRITE); mov edi, 1; mov edx, msg.len(); syscall
    code.extend_from_slice(&[0xB8, 1, 0, 0, 0]);
    code.extend_from_slice(&[0xBF, 1, 0, 0, 0]);
    code.push(0xBA);
    code.extend_from_slice(&(msg.len() as u32).to_le_bytes());
    code.extend_from_slice(&[0x0F, 0x05]);

    // xor rax, rax; mov rax, [rax] -> triggers Ring 3 #PF (SIGSEGV)!
    code.extend_from_slice(&[0x48, 0x31, 0xC0, 0x48, 0x8B, 0x00]);
    // Fallback SYS_EXIT(1)
    code.extend_from_slice(&[0xB8, 0, 0, 0, 0, 0xBF, 1, 0, 0, 0, 0x0F, 0x05]);

    let msg_off = code.len();
    let disp = (msg_off - rip_after_lea) as i32;
    code[disp_pos..disp_pos + 4].copy_from_slice(&disp.to_le_bytes());
    code.extend_from_slice(msg);

    pack_elf64(&code)
}
