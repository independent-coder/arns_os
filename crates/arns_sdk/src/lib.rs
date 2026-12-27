//! **ArnsOS Ring 3 Userspace SDK (`arns_sdk`)** — 100% Pure-Rust `#![no_std]`, Apache-2.0.
//!
//! Provides safe Rust bindings to the ArnsOS x86_64 `syscall` ABI v2:
//! - Dynamic heap allocator (`ArnsAllocator` backed by `SYS_MMAP`) for `alloc` (`Vec`, `Box`, `String`, ...)
//! - Fast RGB32 framebuffer blitting (`fb_blit`, `fb_blit_centered`)
//! - 48 kHz stereo AC'97 audio streaming (`audio_start`, `audio_push_pcm`)
//! - Streaming disk I/O (`File::open`, `read_at`, `size`) across ArnsFS, FAT32, and NTFS
//! - Raw keyboard scancodes, HD mouse state, CLI arguments, and timers.

#![no_std]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

// ============================= SYSCALL NUMBERS (ABI v2) =============================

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
pub const SYS_MMAP: u64 = 13;
pub const SYS_FB_BLIT: u64 = 14;
pub const SYS_AUDIO_START: u64 = 15;
pub const SYS_AUDIO_PUSH: u64 = 16;
pub const SYS_MOUSE_STATE: u64 = 17;
pub const SYS_OPEN: u64 = 18;
pub const SYS_READ_AT: u64 = 19;
pub const SYS_FILE_SIZE: u64 = 20;
pub const SYS_CLOSE: u64 = 21;
pub const SYS_GET_ARGS: u64 = 22;

// ============================= RAW SYSCALL WRAPPERS =============================

#[inline(always)]
pub unsafe fn syscall0(num: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            out("rcx") _,
            out("r11") _,
            options(nostack)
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
            options(nostack)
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
            options(nostack)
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
            options(nostack)
        );
    }
    ret
}

#[inline(always)]
pub unsafe fn syscall4(num: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> i64 {
    let ret: i64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num => ret,
            in("rdi") a1,
            in("rsi") a2,
            in("rdx") a3,
            in("r10") a4,
            out("rcx") _,
            out("r11") _,
            options(nostack)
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
            options(nostack)
        );
    }
    ret
}

// ============================= CORE PROCESS & CONSOLE =============================

pub fn exit(code: i32) -> ! {
    unsafe {
        syscall1(SYS_EXIT, code as i64 as u64);
    }
    loop {
        core::hint::spin_loop();
    }
}

pub fn write_bytes(bytes: &[u8]) {
    let mut off = 0;
    while off < bytes.len() {
        let chunk = (bytes.len() - off).min(65536);
        unsafe {
            syscall3(SYS_WRITE, 1, bytes.as_ptr().add(off) as u64, chunk as u64);
        }
        off += chunk;
    }
}

pub fn write_str(s: &str) {
    write_bytes(s.as_bytes());
}

pub struct Stdout;

impl fmt::Write for Stdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str(s);
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = core::write!($crate::Stdout, $($arg)*);
    }};
}

#[macro_export]
macro_rules! println {
    () => { $crate::write_str("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = core::writeln!($crate::Stdout, $($arg)*);
    }};
}

pub fn getpid() -> u64 {
    unsafe { syscall0(SYS_GETPID) as u64 }
}

pub fn ticks() -> u64 {
    unsafe { syscall0(SYS_TICKS) as u64 }
}

pub fn uptime_ms() -> u64 {
    unsafe { syscall0(SYS_UPTIME_MS) as u64 }
}

pub fn sleep_ms(ms: u64) {
    unsafe {
        syscall1(SYS_SLEEP_MS, ms);
    }
}

/// Return the CLI argument string passed to this ELF binary (empty if none).
pub fn args() -> String {
    let mut buf = [0u8; 1024];
    let n = unsafe { syscall2(SYS_GET_ARGS, buf.as_mut_ptr() as u64, buf.len() as u64) };
    if n <= 0 {
        return String::new();
    }
    String::from(core::str::from_utf8(&buf[..n as usize]).unwrap_or(""))
}

// ============================= INPUT (KEYBOARD & MOUSE) =============================

/// Pop one raw PS/2 Set 1 scancode (`0` if queue is empty).
/// Key press = `0x01..=0x7F`, key release = `scancode | 0x80`, extended prefix = `0xE0`.
pub fn read_scancode() -> u8 {
    unsafe { syscall0(SYS_READ_KEY) as u8 }
}

pub fn wait_key() {
    unsafe {
        syscall0(SYS_WAIT_KEY);
    }
}

/// Return `(x, y, buttons_bitmask)` in framebuffer coordinates.
pub fn mouse_state() -> (i32, i32, u8) {
    let mut out = [0i64; 3];
    unsafe {
        syscall1(SYS_MOUSE_STATE, out.as_mut_ptr() as u64);
    }
    (out[0] as i32, out[1] as i32, out[2] as u8)
}

// ============================= GRAPHICS & AUDIO =============================

pub fn fb_info() -> (usize, usize) {
    let mut out = [0u64; 2];
    unsafe {
        syscall1(SYS_GET_FB_INFO, out.as_mut_ptr() as u64);
    }
    (out[0] as usize, out[1] as usize)
}

pub fn fb_rect(x: usize, y: usize, w: usize, h: usize, rgb: u32) {
    unsafe {
        syscall5(SYS_FB_RECT, x as u64, y as u64, w as u64, h as u64, rgb as u64);
    }
}

pub fn fb_text(x: usize, y: usize, text: &str, rgb: u32) {
    unsafe {
        syscall5(
            SYS_FB_TEXT,
            x as u64,
            y as u64,
            text.as_ptr() as u64,
            text.len() as u64,
            rgb as u64,
        );
    }
}

/// Blit an RGB32 (`0x00RRGGBB`) pixel buffer to `(dst_x, dst_y)` with integer `scale` (`1..=8`).
pub fn fb_blit(pixels: &[u32], w: usize, h: usize, dst_x: usize, dst_y: usize, scale: usize) {
    if pixels.len() < w * h {
        return;
    }
    let dst_xy = ((dst_x as u64) << 32) | (dst_y as u64 & 0xFFFF_FFFF);
    unsafe {
        syscall5(
            SYS_FB_BLIT,
            pixels.as_ptr() as u64,
            w as u64,
            h as u64,
            dst_xy,
            scale as u64,
        );
    }
}

/// Blit an RGB32 (`0x00RRGGBB`) pixel buffer centered on screen with automatic integer scaling.
pub fn fb_blit_centered(pixels: &[u32], w: usize, h: usize) {
    if pixels.len() < w * h {
        return;
    }
    unsafe {
        syscall5(
            SYS_FB_BLIT,
            pixels.as_ptr() as u64,
            w as u64,
            h as u64,
            u64::MAX,
            0,
        );
    }
}

pub fn audio_start(title: &str) {
    unsafe {
        syscall2(SYS_AUDIO_START, title.as_ptr() as u64, title.len() as u64);
    }
}

/// Push interleaved stereo 48 kHz 16-bit PCM samples (`[L0, R0, L1, R1, ...]`).
pub fn audio_push_pcm(samples: &[i16]) {
    if samples.is_empty() {
        return;
    }
    unsafe {
        syscall2(SYS_AUDIO_PUSH, samples.as_ptr() as u64, samples.len() as u64);
    }
}

pub fn beep(hz: u32, ms: u32) {
    unsafe {
        syscall2(SYS_BEEP, hz as u64, ms as u64);
    }
}

// ============================= STREAMING FILE I/O =============================

/// Streaming file handle backed by ArnsFS, FAT32 (`/fat/...`), or NTFS (`/ntfs/...`).
pub struct File {
    fd: u64,
    size: u64,
}

impl File {
    pub fn open(path: &str) -> Result<Self, i64> {
        let fd = unsafe { syscall2(SYS_OPEN, path.as_ptr() as u64, path.len() as u64) };
        if fd < 0 {
            return Err(fd);
        }
        let sz = unsafe { syscall1(SYS_FILE_SIZE, fd as u64) };
        Ok(Self {
            fd: fd as u64,
            size: sz.max(0) as u64,
        })
    }

    #[inline]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Read bytes starting at arbitrary `offset` directly from disk into `buf`.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, i64> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = unsafe {
            syscall4(
                SYS_READ_AT,
                self.fd,
                offset,
                buf.as_mut_ptr() as u64,
                buf.len() as u64,
            )
        };
        if n < 0 {
            Err(n)
        } else {
            Ok(n as usize)
        }
    }

    /// Read the entire file into a `Vec<u8>` (for small/medium files like BIOS or ROMs).
    pub fn read_all(&self) -> Result<Vec<u8>, i64> {
        let total = self.size as usize;
        let mut out = vec![0u8; total];
        let mut off = 0usize;
        while off < total {
            let chunk = (total - off).min(1024 * 1024);
            let n = self.read_at(off as u64, &mut out[off..off + chunk])?;
            if n == 0 {
                break;
            }
            off += n;
        }
        out.truncate(off);
        Ok(out)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        unsafe {
            syscall1(SYS_CLOSE, self.fd);
        }
    }
}

// ============================= DYNAMIC MMAP ALLOCATOR =============================

/// Request `num_pages` (4 KiB each) of RW user memory from the ArnsOS kernel.
pub fn mmap_pages(num_pages: usize) -> Option<*mut u8> {
    let addr = unsafe { syscall1(SYS_MMAP, num_pages as u64) };
    if addr <= 0 {
        None
    } else {
        Some(addr as usize as *mut u8)
    }
}

#[repr(C)]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

/// Pure-Rust Ring 3 `GlobalAlloc` backed by `SYS_MMAP` with free-list reuse.
pub struct ArnsAllocator {
    lock: AtomicBool,
    head: UnsafeCell<*mut FreeNode>,
}

unsafe impl Sync for ArnsAllocator {}

impl ArnsAllocator {
    pub const fn new() -> Self {
        Self {
            lock: AtomicBool::new(false),
            head: UnsafeCell::new(core::ptr::null_mut()),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    /// Insert a free block into the address-sorted free list and coalesce adjacent blocks.
    unsafe fn insert_and_coalesce(&self, addr: usize, size: usize) {
        let head_ptr = self.head.get();
        let node = addr as *mut FreeNode;
        unsafe {
            (*node).size = size;
            (*node).next = core::ptr::null_mut();
        }

        let mut prev: *mut FreeNode = core::ptr::null_mut();
        let mut cur = unsafe { *head_ptr };
        while !cur.is_null() && (cur as usize) < addr {
            prev = cur;
            cur = unsafe { (*cur).next };
        }

        // Link `node` between `prev` and `cur`
        unsafe {
            (*node).next = cur;
            if prev.is_null() {
                *head_ptr = node;
            } else {
                (*prev).next = node;
            }
        }

        // Coalesce with `cur` (next block) if physically/virtually adjacent
        if !cur.is_null() && addr + size == (cur as usize) {
            unsafe {
                (*node).size += (*cur).size;
                (*node).next = (*cur).next;
            }
        }

        // Coalesce with `prev` if adjacent
        if !prev.is_null() {
            let prev_end = (prev as usize) + unsafe { (*prev).size };
            if prev_end == addr {
                unsafe {
                    (*prev).size += (*node).size;
                    (*prev).next = (*node).next;
                }
            }
        }
    }
}

unsafe impl GlobalAlloc for ArnsAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(core::mem::align_of::<FreeNode>()).max(16);
        let size = layout.size().max(core::mem::size_of::<FreeNode>());
        // Store a 16-byte header (original block ptr + block size) right before the returned pointer
        let total_needed = (size + align + 16 + 15) & !15;

        self.acquire();
        let head_ptr = self.head.get();

        // Best-fit search so small allocations don't fragment large reusable blocks
        let mut best_prev: *mut FreeNode = core::ptr::null_mut();
        let mut best: *mut FreeNode = core::ptr::null_mut();
        let mut best_size: usize = usize::MAX;

        let mut prev: *mut FreeNode = core::ptr::null_mut();
        let mut cur = unsafe { *head_ptr };
        while !cur.is_null() {
            let blk_size = unsafe { (*cur).size };
            if blk_size >= total_needed && blk_size < best_size {
                best = cur;
                best_prev = prev;
                best_size = blk_size;
                if blk_size == total_needed {
                    break;
                }
            }
            prev = cur;
            cur = unsafe { (*cur).next };
        }

        if !best.is_null() {
            let next = unsafe { (*best).next };
            let leftover = best_size - total_needed;
            let allocated_size = if leftover >= 64 {
                let split = unsafe { (best as *mut u8).add(total_needed) as *mut FreeNode };
                unsafe {
                    (*split).size = leftover;
                    (*split).next = next;
                }
                if best_prev.is_null() {
                    unsafe { *head_ptr = split };
                } else {
                    unsafe { (*best_prev).next = split };
                }
                total_needed
            } else {
                if best_prev.is_null() {
                    unsafe { *head_ptr = next };
                } else {
                    unsafe { (*best_prev).next = next };
                }
                best_size
            };

            self.release();
            let raw = best as usize;
            let aligned = (raw + 16 + align - 1) & !(align - 1);
            unsafe {
                let hdr = (aligned - 16) as *mut usize;
                hdr.write(raw);
                hdr.add(1).write(allocated_size);
            }
            return aligned as *mut u8;
        }

        // Grow heap via SYS_MMAP (at least 64 KiB = 16 pages per growth)
        let pages = ((total_needed + 4095) / 4096).max(16);
        let Some(mem) = mmap_pages(pages) else {
            self.release();
            return core::ptr::null_mut();
        };
        let chunk_bytes = pages * 4096;
        let leftover = chunk_bytes - total_needed;
        let allocated_size = if leftover >= 64 {
            unsafe {
                self.insert_and_coalesce((mem as usize) + total_needed, leftover);
            }
            total_needed
        } else {
            chunk_bytes
        };

        self.release();
        let raw = mem as usize;
        let aligned = (raw + 16 + align - 1) & !(align - 1);
        unsafe {
            let hdr = (aligned - 16) as *mut usize;
            hdr.write(raw);
            hdr.add(1).write(allocated_size);
        }
        aligned as *mut u8
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let aligned = ptr as usize;
        let (raw, blk_size) = unsafe {
            let hdr = (aligned - 16) as *const usize;
            (hdr.read(), hdr.add(1).read())
        };
        self.acquire();
        unsafe {
            self.insert_and_coalesce(raw, blk_size);
        }
        self.release();
    }
}

// ============================= ENTRYPOINT MACRO =============================

/// Defines `_start`, `#[global_allocator]`, and `#[panic_handler]` for an ArnsOS Ring 3 ELF64 binary.
///
/// ```ignore
/// #![no_std]
/// #![no_main]
/// extern crate alloc;
///
/// arns_sdk::entry!(main);
///
/// fn main() -> i32 {
///     arns_sdk::println!("Hello from Ring 3!");
///     0
/// }
/// ```
#[macro_export]
macro_rules! entry {
    ($main_fn:path) => {
        #[global_allocator]
        static ARNS_GLOBAL_ALLOC: $crate::ArnsAllocator = $crate::ArnsAllocator::new();

        #[unsafe(no_mangle)]
        pub extern "C" fn _start() -> ! {
            let f: fn() -> i32 = $main_fn;
            let code = f();
            $crate::exit(code);
        }

        #[panic_handler]
        fn arns_user_panic(info: &core::panic::PanicInfo) -> ! {
            $crate::println!("\n[Ring 3 PANIC] {}", info);
            $crate::println!("[Press any key to return to shell]");
            $crate::wait_key();
            $crate::exit(101);
        }
    };
}
