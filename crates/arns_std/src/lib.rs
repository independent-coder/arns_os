//! `arns_std` — Pure-Rust Ring 3 Userspace SDK for ArnsOS (`x86_64` `syscall` ABI).
//!
//! Link Ring 3 ELF64 binaries at `0x400000` and invoke ArnsOS kernel services safely via `syscall`.

#![no_std]

use core::arch::asm;
use core::fmt::{self, Write};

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

#[inline(always)]
pub unsafe fn syscall0(num: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall1(num: u64, a1: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            in("rdi") a1,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall2(num: u64, a1: u64, a2: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            in("rdi") a1,
            in("rsi") a2,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall3(num: u64, a1: u64, a2: u64, a3: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall5(num: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            in("r8") a5,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    ret
}

pub fn exit(code: i64) -> ! {
    unsafe {
        syscall1(SYS_EXIT, code as u64);
    }
    loop {}
}

pub fn write_stdout(s: &str) -> isize {
    unsafe { syscall3(SYS_WRITE, 1, s.as_ptr() as u64, s.len() as u64) as isize }
}

pub fn ticks() -> u64 {
    unsafe { syscall0(SYS_TICKS) as u64 }
}

pub fn uptime_ms() -> u64 {
    unsafe { syscall0(SYS_UPTIME_MS) as u64 }
}

pub fn getpid() -> u64 {
    unsafe { syscall0(SYS_GETPID) as u64 }
}

pub fn sleep_ms(ms: u64) {
    unsafe {
        syscall1(SYS_SLEEP_MS, ms);
    }
}

pub fn read_key() -> u8 {
    unsafe { syscall0(SYS_READ_KEY) as u8 }
}

pub fn wait_key() {
    unsafe {
        syscall0(SYS_WAIT_KEY);
    }
}

pub fn fb_dimensions() -> (u64, u64) {
    let mut dims = [0u64; 2];
    unsafe {
        syscall1(SYS_GET_FB_INFO, dims.as_mut_ptr() as u64);
    }
    (dims[0], dims[1])
}

pub fn fb_rect(x: u64, y: u64, w: u64, h: u64, rgb: u32) {
    unsafe {
        syscall5(SYS_FB_RECT, x, y, w, h, rgb as u64);
    }
}

pub fn fb_text(x: u64, y: u64, s: &str, rgb: u32) {
    unsafe {
        syscall5(SYS_FB_TEXT, x, y, s.as_ptr() as u64, s.len() as u64, rgb as u64);
    }
}

pub fn beep(hz: u32, ms: u32) {
    unsafe {
        syscall2(SYS_BEEP, hz as u64, ms as u64);
    }
}

pub fn read_file(path: &str, buf: &mut [u8]) -> isize {
    unsafe {
        syscall5(
            SYS_FILE_READ,
            path.as_ptr() as u64,
            path.len() as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            0,
        ) as isize
    }
}

pub struct Stdout;

impl Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_stdout(s);
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::Stdout, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::write_stdout("\n"); };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::Stdout, $($arg)*);
    }};
}
