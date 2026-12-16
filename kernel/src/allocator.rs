use core::alloc::{GlobalAlloc, Layout};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use linked_list_allocator::Heap;
use spin::Mutex;
use x86_64::instructions::interrupts;

/// Tiny 2 MiB fallback heap only used if the bootloader provides no physical memory map.
const FALLBACK_HEAP_SIZE: usize = 2 * 1024 * 1024;

#[repr(align(16))]
struct FallbackHeap([u8; FALLBACK_HEAP_SIZE]);

static mut FALLBACK_MEM: FallbackHeap = FallbackHeap([0; FALLBACK_HEAP_SIZE]);

static HEAP_TOTAL: AtomicUsize = AtomicUsize::new(0);
static PHYS_RAM_TOTAL: AtomicU64 = AtomicU64::new(0);

struct SafeHeap(Mutex<Heap>);

impl SafeHeap {
    const fn empty() -> Self {
        Self(Mutex::new(Heap::empty()))
    }
}

unsafe impl GlobalAlloc for SafeHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        interrupts::without_interrupts(|| {
            self.0
                .lock()
                .allocate_first_fit(layout)
                .ok()
                .map_or(core::ptr::null_mut(), |p| p.as_ptr())
        })
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        interrupts::without_interrupts(|| {
            if let Some(nn) = NonNull::new(ptr) {
                unsafe { self.0.lock().deallocate(nn, layout) };
            }
        });
    }
}

#[global_allocator]
static ALLOCATOR: SafeHeap = SafeHeap::empty();

/// Lock-free check used by the preemptive scheduler to avoid switching while heap is locked.
pub fn is_locked() -> bool {
    ALLOCATOR.0.is_locked()
}

/// Initialize the kernel heap dynamically from physical RAM mapped at `virt_start`.
pub fn init_dynamic(region: Option<(*mut u8, usize)>, total_phys_ram: u64) {
    PHYS_RAM_TOTAL.store(total_phys_ram, Ordering::Relaxed);
    unsafe {
        if let Some((start, size)) = region {
            HEAP_TOTAL.store(size, Ordering::Relaxed);
            ALLOCATOR.0.lock().init(start, size);
        } else {
            let start = core::ptr::addr_of_mut!(FALLBACK_MEM.0) as *mut u8;
            HEAP_TOTAL.store(FALLBACK_HEAP_SIZE, Ordering::Relaxed);
            ALLOCATOR.0.lock().init(start, FALLBACK_HEAP_SIZE);
        }
    }
}

/// Returns `(used_bytes, free_bytes, total_bytes)`.
pub fn stats() -> (usize, usize, usize) {
    interrupts::without_interrupts(|| {
        let alloc = ALLOCATOR.0.lock();
        let used = alloc.used();
        let free = alloc.free();
        (used, free, HEAP_TOTAL.load(Ordering::Relaxed))
    })
}

/// Non-blocking heap stats for panic/OOM handlers (never deadlocks if heap lock is held).
pub fn try_stats() -> (usize, usize, usize) {
    let total = HEAP_TOTAL.load(Ordering::Relaxed);
    if let Some(alloc) = ALLOCATOR.0.try_lock() {
        (alloc.used(), alloc.free(), total)
    } else {
        (total, 0, total)
    }
}

/// Returns total usable physical RAM detected at boot (in bytes).
pub fn phys_ram_bytes() -> u64 {
    PHYS_RAM_TOTAL.load(Ordering::Relaxed)
}
