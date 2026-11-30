use alloc::vec::Vec;
use bootloader_api::info::{MemoryRegionKind, MemoryRegions};
use spin::Mutex;
use x86_64::registers::control::Cr3;
use x86_64::registers::model_specific::Msr;
use x86_64::structures::paging::mapper::FlagUpdateError;
use x86_64::structures::paging::{
    FrameAllocator, Mapper, OffsetPageTable, Page, PageTable, PageTableFlags, PhysFrame, Size2MiB,
    Size4KiB, Translate,
};
use x86_64::{PhysAddr, VirtAddr};

/// Dedicated virtual address space for MMIO mappings (higher-half canonical).
const MMIO_VIRT_BASE: u64 = 0xFFFF_D000_0000_0000;

struct SimpleFrameAllocator {
    regions: Vec<(u64, u64)>,
    region_idx: usize,
    next_addr: u64,
}

impl SimpleFrameAllocator {
    fn new(memory_regions: &MemoryRegions) -> Self {
        let mut regions = Vec::new();
        for r in memory_regions.iter() {
            if r.kind == MemoryRegionKind::Usable {
                // Skip low memory below 1 MiB (BIOS/VGA/IVT)
                let start = (r.start.max(0x10_0000) + 0xFFF) & !0xFFF;
                if start + 0x1000 <= r.end {
                    regions.push((start, r.end));
                }
            }
        }
        Self {
            regions,
            region_idx: 0,
            next_addr: 0,
        }
    }

    fn alloc_frame_4k(&mut self) -> Option<PhysFrame<Size4KiB>> {
        while self.region_idx < self.regions.len() {
            let (start, end) = self.regions[self.region_idx];
            if self.next_addr < start {
                self.next_addr = start;
            }
            if self.next_addr + 0x1000 <= end {
                let addr = self.next_addr;
                self.next_addr += 0x1000;
                return Some(PhysFrame::containing_address(PhysAddr::new(addr)));
            }
            self.region_idx += 1;
            self.next_addr = 0;
        }
        None
    }
}

unsafe impl FrameAllocator<Size4KiB> for SimpleFrameAllocator {
    fn allocate_frame(&mut self) -> Option<PhysFrame<Size4KiB>> {
        self.alloc_frame_4k()
    }
}

struct MemoryState {
    phys_offset: u64,
    mapper: OffsetPageTable<'static>,
    frame_alloc: SimpleFrameAllocator,
    mmio_cursor: u64,
}

static MEM: Mutex<Option<MemoryState>> = Mutex::new(None);

/// Initialize physical memory offset, page table mapper, and frame allocator.
pub fn init(phys_offset: Option<u64>, memory_regions: &MemoryRegions) {
    let Some(phys_offset) = phys_offset else {
        return;
    };

    let (level_4_frame, _) = Cr3::read();
    let phys = level_4_frame.start_address();
    let virt = VirtAddr::new(phys_offset + phys.as_u64());
    let l4_table: &'static mut PageTable = unsafe { &mut *virt.as_mut_ptr() };
    let mapper = unsafe { OffsetPageTable::new(l4_table, VirtAddr::new(phys_offset)) };
    let frame_alloc = SimpleFrameAllocator::new(memory_regions);

    *MEM.lock() = Some(MemoryState {
        phys_offset,
        mapper,
        frame_alloc,
        mmio_cursor: MMIO_VIRT_BASE,
    });

    configure_pat_wc();
}

/// Configure IA32_PAT (MSR 0x277) entry 1 (PAT=0, PCD=0, PWT=1) to Write-Combining (0x01).
/// Leaves entry 0 (WB), entry 2 (UC-), and entry 3 (UC) untouched.
fn configure_pat_wc() {
    let cpuid = core::arch::x86_64::__cpuid(1);
    // Bit 16 of EDX indicates PAT support
    if (cpuid.edx & (1 << 16)) == 0 {
        return;
    }
    unsafe {
        let mut pat_msr = Msr::new(0x277);
        let mut pat = pat_msr.read();
        // Entry 1 is bits 15:8 -> 0x01 = Write-Combining (WC)
        pat = (pat & !(0xFFu64 << 8)) | (0x01u64 << 8);
        pat_msr.write(pat);
    }
}

/// Mark an already-mapped virtual memory range (such as the framebuffer VRAM) as Write-Combining
/// using PAT entry 1 (PWT=1, PCD=0, PAT=0). Supports both 4 KiB and 2 MiB pages.
pub fn set_write_combining(virt_addr: u64, size: usize) -> bool {
    if size == 0 {
        return false;
    }
    let mut guard = MEM.lock();
    let Some(st) = guard.as_mut() else {
        return false;
    };

    let start = virt_addr & !0xFFF;
    let end = (virt_addr + size as u64 + 0xFFF) & !0xFFF;
    // PAT entry 1: PWT=1, PCD=0, PAT=0 -> Write-Combining
    let wc_flags = PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::WRITE_THROUGH;

    let mut addr = start;
    while addr < end {
        let page4k = Page::<Size4KiB>::containing_address(VirtAddr::new(addr));
        match unsafe { st.mapper.update_flags(page4k, wc_flags) } {
            Ok(flusher) => {
                flusher.flush();
                addr += 0x1000;
            }
            Err(FlagUpdateError::ParentEntryHugePage) => {
                let page2m = Page::<Size2MiB>::containing_address(VirtAddr::new(addr));
                let huge_flags = wc_flags | PageTableFlags::HUGE_PAGE;
                if let Ok(flusher) = unsafe { st.mapper.update_flags(page2m, huge_flags) } {
                    flusher.flush();
                }
                addr = (addr & !0x1F_FFFF) + 0x20_0000;
            }
            Err(_) => {
                addr += 0x1000;
            }
        }
    }
    true
}

#[allow(dead_code)]
pub fn is_ready() -> bool {
    MEM.lock().is_some()
}

/// Convert a physical RAM address to a virtual pointer using the bootloader's physical memory mapping.
#[allow(dead_code)]
pub fn phys_to_virt(phys: u64) -> Option<*mut u8> {
    let guard = MEM.lock();
    let st = guard.as_ref()?;
    Some((st.phys_offset + phys) as *mut u8)
}

/// Translate a virtual address to its physical address via the active page table.
#[allow(dead_code)]
pub fn virt_to_phys(virt: u64) -> Option<u64> {
    let guard = MEM.lock();
    let st = guard.as_ref()?;
    st.mapper
        .translate_addr(VirtAddr::new(virt))
        .map(|p| p.as_u64())
}

/// Allocate a zeroed, 4 KiB-aligned, physically contiguous DMA page.
/// Returns `(physical_address, virtual_pointer)`.
pub fn alloc_dma_page() -> Option<(u64, *mut u8)> {
    let mut guard = MEM.lock();
    let st = guard.as_mut()?;
    let frame = st.frame_alloc.alloc_frame_4k()?;
    let phys = frame.start_address().as_u64();
    let virt = (st.phys_offset + phys) as *mut u8;
    unsafe {
        core::ptr::write_bytes(virt, 0, 4096);
    }
    Some((phys, virt))
}

/// Map a physical MMIO region (e.g., a PCI BAR) into kernel virtual space with NO_CACHE flags.
/// Returns a virtual pointer corresponding to `phys_addr`.
pub fn map_mmio(phys_addr: u64, size: usize) -> Option<*mut u8> {
    if size == 0 {
        return None;
    }
    let mut guard = MEM.lock();
    let st = guard.as_mut()?;

    let page_offset = phys_addr & 0xFFF;
    let phys_start = phys_addr & !0xFFF;
    let total_bytes = (page_offset as usize) + size;
    let num_pages = (total_bytes + 0xFFF) / 0x1000;

    let virt_base = st.mmio_cursor;
    st.mmio_cursor += (num_pages as u64) * 0x1000;

    let flags = PageTableFlags::PRESENT
        | PageTableFlags::WRITABLE
        | PageTableFlags::NO_CACHE
        | PageTableFlags::WRITE_THROUGH;

    for i in 0..num_pages {
        let p = phys_start + (i as u64) * 0x1000;
        let v = virt_base + (i as u64) * 0x1000;
        let page = Page::<Size4KiB>::containing_address(VirtAddr::new(v));
        let frame = PhysFrame::<Size4KiB>::containing_address(PhysAddr::new(p));
        unsafe {
            st.mapper
                .map_to(page, frame, flags, &mut st.frame_alloc)
                .ok()?
                .flush();
        }
    }

    Some((virt_base + page_offset) as *mut u8)
}
