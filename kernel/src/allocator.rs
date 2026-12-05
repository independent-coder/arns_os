use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use linked_list_allocator::LockedHeap;

/// Tiny 2 MiB fallback heap only used if the bootloader provides no physical memory map.
const FALLBACK_HEAP_SIZE: usize = 2 * 1024 * 1024;

#[repr(align(16))]
struct FallbackHeap([u8; FALLBACK_HEAP_SIZE]);

static mut FALLBACK_MEM: FallbackHeap = FallbackHeap([0; FALLBACK_HEAP_SIZE]);

static HEAP_TOTAL: AtomicUsize = AtomicUsize::new(0);
static PHYS_RAM_TOTAL: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

/// Initialize the kernel heap dynamically from physical RAM mapped at `virt_start`.
pub fn init_dynamic(region: Option<(*mut u8, usize)>, total_phys_ram: u64) {
    PHYS_RAM_TOTAL.store(total_phys_ram, Ordering::Relaxed);
    unsafe {
        if let Some((start, size)) = region {
            HEAP_TOTAL.store(size, Ordering::Relaxed);
            ALLOCATOR.lock().init(start, size);
        } else {
            let start = core::ptr::addr_of_mut!(FALLBACK_MEM.0) as *mut u8;
            HEAP_TOTAL.store(FALLBACK_HEAP_SIZE, Ordering::Relaxed);
            ALLOCATOR.lock().init(start, FALLBACK_HEAP_SIZE);
        }
    }
}

/// Returns `(used_bytes, free_bytes, total_bytes)`.
pub fn stats() -> (usize, usize, usize) {
    let alloc = ALLOCATOR.lock();
    let used = alloc.used();
    let free = alloc.free();
    (used, free, HEAP_TOTAL.load(Ordering::Relaxed))
}

/// Returns total usable physical RAM detected at boot (in bytes).
pub fn phys_ram_bytes() -> u64 {
    PHYS_RAM_TOTAL.load(Ordering::Relaxed)
}
