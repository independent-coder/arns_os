use linked_list_allocator::LockedHeap;

pub const HEAP_SIZE: usize = 128 * 1024 * 1024; // 128 MiB (HD double-buffer + 64 MiB ArnsFS + high-res JPEG/PNG + apps)

#[repr(align(16))]
struct HeapMem([u8; HEAP_SIZE]);

static mut HEAP_MEM: HeapMem = HeapMem([0; HEAP_SIZE]);

#[global_allocator]
static ALLOCATOR: LockedHeap = LockedHeap::empty();

pub fn init() {
    unsafe {
        let heap_start = core::ptr::addr_of_mut!(HEAP_MEM.0) as *mut u8;
        ALLOCATOR.lock().init(heap_start, HEAP_SIZE);
    }
}

/// Returns `(used_bytes, free_bytes, total_bytes)`.
pub fn stats() -> (usize, usize, usize) {
    let alloc = ALLOCATOR.lock();
    let used = alloc.used();
    let free = alloc.free();
    (used, free, HEAP_SIZE)
}
