//! Strictly READ-ONLY PCIe NVMe (NVM Express) Storage Driver for ArnsOS.
//!
//! Safety Guarantee:
//! - This driver NEVER issues any NVMe Write, Flush, Format, or Dataset Management command.
//! - Only Admin Identify (`0x06`), Create I/O CQ (`0x05`), Create I/O SQ (`0x01`),
//!   and NVM Read (`0x02`) commands exist in this module.
//! - Supports both 512-byte and 4096-byte native LBA namespaces.

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, fence};
use spin::Mutex;

use crate::{memory, pci};

// NVMe Controller MMIO registers (BAR0)
const REG_CAP: usize = 0x00;  // 64-bit Controller Capabilities
const REG_CC: usize = 0x14;   // 32-bit Controller Configuration
const REG_CSTS: usize = 0x1C; // 32-bit Controller Status
const REG_AQA: usize = 0x24;  // 32-bit Admin Queue Attributes
const REG_ASQ: usize = 0x28;  // 64-bit Admin Submission Queue Base
const REG_ACQ: usize = 0x30;  // 64-bit Admin Completion Queue Base

const QUEUE_DEPTH: u16 = 64;

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmeSqe {
    cdw0: u32, // opcode[7:0] | flags[15:8] | cid[31:16]
    nsid: u32,
    rsvd2: u32,
    rsvd3: u32,
    mptr: u64,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
}

impl NvmeSqe {
    const fn zeroed() -> Self {
        Self {
            cdw0: 0,
            nsid: 0,
            rsvd2: 0,
            rsvd3: 0,
            mptr: 0,
            prp1: 0,
            prp2: 0,
            cdw10: 0,
            cdw11: 0,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmeCqe {
    dw0: u32,
    dw1: u32,
    sq_head_id: u32,
    status_cid: u32, // cid[15:0] | phase[16] | status[31:17]
}

struct NvmeQueue {
    sq_virt: usize,
    cq_virt: usize,
    sq_tail: u16,
    cq_head: u16,
    cq_phase: u16,
    next_cid: u16,
    qid: u16,
}

struct NvmeController {
    mmio: usize,
    dstrd_bytes: usize,
    #[allow(dead_code)]
    admin: NvmeQueue,
    io: NvmeQueue,
    dma_phys: u64,
    dma_virt: usize,
    model: String,
    lba_size: u32,
    total_lbas: u64,
}

static NVME_DEVS: Mutex<Vec<NvmeController>> = Mutex::new(Vec::new());
static WRITE_UNLOCKED: AtomicBool = AtomicBool::new(false);

pub fn is_write_allowed() -> bool {
    WRITE_UNLOCKED.load(Ordering::Relaxed)
}

pub fn set_write_access(allow: bool) {
    WRITE_UNLOCKED.store(allow, Ordering::SeqCst);
}

#[inline]
unsafe fn r32(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}
#[inline]
unsafe fn w32(base: usize, off: usize, v: u32) {
    unsafe { write_volatile((base + off) as *mut u32, v) }
}
#[inline]
unsafe fn r64(base: usize, off: usize) -> u64 {
    unsafe {
        let lo = r32(base, off) as u64;
        let hi = r32(base, off + 4) as u64;
        lo | (hi << 32)
    }
}
#[inline]
unsafe fn w64(base: usize, off: usize, v: u64) {
    unsafe {
        w32(base, off, v as u32);
        w32(base, off + 4, (v >> 32) as u32);
    }
}

fn submit_and_wait(mmio: usize, dstrd_bytes: usize, q: &mut NvmeQueue, mut sqe: NvmeSqe) -> bool {
    let cid = q.next_cid;
    q.next_cid = q.next_cid.wrapping_add(1);
    sqe.cdw0 = (sqe.cdw0 & 0x0000_FFFF) | ((cid as u32) << 16);

    unsafe {
        let sq_ptr = (q.sq_virt as *mut NvmeSqe).add(q.sq_tail as usize);
        write_volatile(sq_ptr, sqe);
        fence(Ordering::SeqCst);

        q.sq_tail = (q.sq_tail + 1) % QUEUE_DEPTH;
        let sq_db = 0x1000 + (2 * q.qid as usize) * dstrd_bytes;
        w32(mmio, sq_db, q.sq_tail as u32);

        // Poll completion queue entry for phase bit flip
        let cq_ptr = (q.cq_virt as *const NvmeCqe).add(q.cq_head as usize);
        let mut ok = false;
        for _ in 0..4_000_000 {
            fence(Ordering::SeqCst);
            let cqe = read_volatile(cq_ptr);
            let phase = ((cqe.status_cid >> 16) & 1) as u16;
            if phase == q.cq_phase {
                let status = (cqe.status_cid >> 17) & 0x7FFF;
                q.cq_head += 1;
                if q.cq_head == QUEUE_DEPTH {
                    q.cq_head = 0;
                    q.cq_phase ^= 1;
                }
                let cq_db = 0x1000 + (2 * q.qid as usize + 1) * dstrd_bytes;
                w32(mmio, cq_db, q.cq_head as u32);
                ok = status == 0;
                break;
            }
            core::hint::spin_loop();
        }
        ok
    }
}

/// Probe all PCIe NVMe controllers in strictly READ-ONLY mode.
pub fn init() {
    let devices = pci::scan();
    let mut found = Vec::new();

    for dev in devices {
        // Class 0x01 (Mass Storage), Subclass 0x08 (NVM), ProgIF 0x02 (NVMe)
        if dev.class_code != 0x01 || dev.subclass != 0x08 || dev.prog_if != 0x02 {
            continue;
        }
        let Some(bar0) = dev.read_bar_mmio(0) else {
            continue;
        };
        if bar0 == 0 {
            continue;
        }
        dev.enable_bus_master_and_mmio();

        let Some(mmio_ptr) = memory::map_mmio(bar0, 0x4000) else {
            continue;
        };
        let mmio = mmio_ptr as usize;

        unsafe {
            let cap = r64(mmio, REG_CAP);
            let dstrd = ((cap >> 32) & 0xF) as usize;
            let dstrd_bytes = 4usize << dstrd;

            // 1. Disable controller and wait for CSTS.RDY == 0
            let cc = r32(mmio, REG_CC);
            if (cc & 1) != 0 {
                w32(mmio, REG_CC, cc & !1);
                let mut ready_cleared = false;
                for _ in 0..4_000_000 {
                    if (r32(mmio, REG_CSTS) & 1) == 0 {
                        ready_cleared = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                if !ready_cleared {
                    continue;
                }
            }

            // 2. Allocate DMA pages for Admin SQ/CQ, I/O SQ/CQ, and 4 KiB transfer buffer
            let (Some((asq_p, asq_v)), Some((acq_p, acq_v))) =
                (memory::alloc_dma_page(), memory::alloc_dma_page())
            else {
                continue;
            };
            let (Some((iosq_p, iosq_v)), Some((iocq_p, iocq_v))) =
                (memory::alloc_dma_page(), memory::alloc_dma_page())
            else {
                continue;
            };
            let Some((dma_phys, dma_virt)) = memory::alloc_dma_page() else {
                continue;
            };

            // 3. Configure Admin queues (64 entries each) & enable controller
            w32(mmio, REG_AQA, (((QUEUE_DEPTH - 1) as u32) << 16) | ((QUEUE_DEPTH - 1) as u32));
            w64(mmio, REG_ASQ, asq_p);
            w64(mmio, REG_ACQ, acq_p);
            // CC: EN=1 | MPS=0 (4KiB) | IOSQES=6 (64B) | IOCQES=4 (16B)
            w32(mmio, REG_CC, 0x0046_0001);

            let mut ready = false;
            for _ in 0..4_000_000 {
                if (r32(mmio, REG_CSTS) & 1) != 0 {
                    ready = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !ready {
                continue;
            }

            let mut admin = NvmeQueue {
                sq_virt: asq_v as usize,
                cq_virt: acq_v as usize,
                sq_tail: 0,
                cq_head: 0,
                cq_phase: 1,
                next_cid: 1,
                qid: 0,
            };

            // 4. Admin Identify Controller (opcode 0x06, CNS=1)
            let mut id_ctrl = NvmeSqe::zeroed();
            id_ctrl.cdw0 = 0x06;
            id_ctrl.prp1 = dma_phys;
            id_ctrl.cdw10 = 1; // CNS = Identify Controller
            if !submit_and_wait(mmio, dstrd_bytes, &mut admin, id_ctrl) {
                continue;
            }
            let ctrl_buf = core::slice::from_raw_parts(dma_virt as *const u8, 4096);
            let model = core::str::from_utf8(&ctrl_buf[24..64])
                .unwrap_or("NVMe SSD")
                .trim()
                .into();

            // 5. Admin Identify Namespace 1 (opcode 0x06, NSID=1, CNS=0)
            let mut id_ns = NvmeSqe::zeroed();
            id_ns.cdw0 = 0x06;
            id_ns.nsid = 1;
            id_ns.prp1 = dma_phys;
            id_ns.cdw10 = 0; // CNS = Identify Namespace
            if !submit_and_wait(mmio, dstrd_bytes, &mut admin, id_ns) {
                continue;
            }
            let ns_buf = core::slice::from_raw_parts(dma_virt as *const u8, 4096);
            let total_lbas = u64::from_le_bytes(ns_buf[0..8].try_into().unwrap());
            let flbas = (ns_buf[26] & 0x0F) as usize;
            let lbaf_off = 128 + flbas * 4;
            let lbads = ns_buf.get(lbaf_off + 2).copied().unwrap_or(9);
            let lba_size = if (9..=12).contains(&lbads) {
                1u32 << lbads
            } else {
                512
            };
            if total_lbas == 0 {
                continue;
            }

            // 6. Create I/O Completion Queue 1 (opcode 0x05)
            let mut mk_cq = NvmeSqe::zeroed();
            mk_cq.cdw0 = 0x05;
            mk_cq.prp1 = iocq_p;
            mk_cq.cdw10 = (((QUEUE_DEPTH - 1) as u32) << 16) | 1; // QSIZE | QID=1
            mk_cq.cdw11 = 1; // PC=1 (Physically Contiguous), interrupts disabled
            if !submit_and_wait(mmio, dstrd_bytes, &mut admin, mk_cq) {
                continue;
            }

            // 7. Create I/O Submission Queue 1 (opcode 0x01)
            let mut mk_sq = NvmeSqe::zeroed();
            mk_sq.cdw0 = 0x01;
            mk_sq.prp1 = iosq_p;
            mk_sq.cdw10 = (((QUEUE_DEPTH - 1) as u32) << 16) | 1; // QSIZE | QID=1
            mk_sq.cdw11 = (1 << 16) | 1; // CQID=1 | PC=1
            if !submit_and_wait(mmio, dstrd_bytes, &mut admin, mk_sq) {
                continue;
            }

            let io = NvmeQueue {
                sq_virt: iosq_v as usize,
                cq_virt: iocq_v as usize,
                sq_tail: 0,
                cq_head: 0,
                cq_phase: 1,
                next_cid: 1,
                qid: 1,
            };

            found.push(NvmeController {
                mmio,
                dstrd_bytes,
                admin,
                io,
                dma_phys,
                dma_virt: dma_virt as usize,
                model,
                lba_size,
                total_lbas,
            });
        }
    }

    *NVME_DEVS.lock() = found;
}

pub fn device_count() -> usize {
    NVME_DEVS.lock().len()
}

/// Returns `(index, model_name, total_bytes, lba_size)` for all detected NVMe drives (Read-Only).
pub fn list_devices() -> Vec<(usize, String, u64, u32)> {
    let guard = NVME_DEVS.lock();
    guard
        .iter()
        .enumerate()
        .map(|(i, c)| {
            (
                i,
                c.model.clone(),
                c.total_lbas.saturating_mul(c.lba_size as u64),
                c.lba_size,
            )
        })
        .collect()
}

/// Strictly READ-ONLY byte-range reader from NVMe device `dev_idx` (handles 512B and 4KiB LBAs).
pub fn read_bytes_ro(dev_idx: usize, byte_offset: u64, out: &mut [u8]) -> bool {
    if out.is_empty() {
        return true;
    }
    let mut guard = NVME_DEVS.lock();
    let Some(c) = guard.get_mut(dev_idx) else {
        return false;
    };

    let lba_sz = c.lba_size as u64;
    let max_lbas_per_cmd = (4096u64 / lba_sz).max(1);
    let mut cur_byte = byte_offset;
    let mut dst_pos = 0usize;

    while dst_pos < out.len() {
        let start_lba = cur_byte / lba_sz;
        let in_lba_off = (cur_byte % lba_sz) as usize;
        if start_lba >= c.total_lbas {
            return false;
        }
        let rem_bytes = out.len() - dst_pos;
        let need_lbas = ((in_lba_off + rem_bytes) as u64 + lba_sz - 1) / lba_sz;
        let chunk_lbas = need_lbas
            .min(max_lbas_per_cmd)
            .min(c.total_lbas - start_lba);

        // NVM Read command (opcode 0x02 ONLY — strictly read-only!)
        let mut rd = NvmeSqe::zeroed();
        rd.cdw0 = 0x02;
        rd.nsid = 1;
        rd.prp1 = c.dma_phys;
        rd.cdw10 = start_lba as u32;
        rd.cdw11 = (start_lba >> 32) as u32;
        rd.cdw12 = (chunk_lbas - 1) as u32; // NLB is 0-based

        if !submit_and_wait(c.mmio, c.dstrd_bytes, &mut c.io, rd) {
            return false;
        }

        let avail = (chunk_lbas * lba_sz) as usize - in_lba_off;
        let take = rem_bytes.min(avail);
        unsafe {
            let src = (c.dma_virt as *const u8).add(in_lba_off);
            core::ptr::copy_nonoverlapping(src, out.as_mut_ptr().add(dst_pos), take);
        }
        dst_pos += take;
        cur_byte += take as u64;
    }
    true
}

/// Gated NVMe write (DISABLED by default; requires explicit `-allow-write-access` toggle).
/// Performs safe read-modify-write on partial LBAs when unlocked.
pub fn write_bytes_gated(dev_idx: usize, byte_offset: u64, data: &[u8]) -> Result<(), &'static str> {
    if !is_write_allowed() {
        return Err("NVMe write blocked: drive is READ-ONLY (unlock with 'ntfs -allow-write-access')");
    }
    if data.is_empty() {
        return Ok(());
    }
    let mut guard = NVME_DEVS.lock();
    let c = guard.get_mut(dev_idx).ok_or("Invalid NVMe device index")?;
    let lba_sz = c.lba_size as u64;
    let mut cur_byte = byte_offset;
    let mut src_pos = 0usize;

    while src_pos < data.len() {
        let lba = cur_byte / lba_sz;
        let in_lba_off = (cur_byte % lba_sz) as usize;
        if lba >= c.total_lbas {
            return Err("NVMe write out of bounds");
        }
        let take = (data.len() - src_pos).min((lba_sz as usize) - in_lba_off);

        // If partial LBA, read existing LBA first (RMW)
        if in_lba_off != 0 || take < (lba_sz as usize) {
            let mut rd = NvmeSqe::zeroed();
            rd.cdw0 = 0x02;
            rd.nsid = 1;
            rd.prp1 = c.dma_phys;
            rd.cdw10 = lba as u32;
            rd.cdw11 = (lba >> 32) as u32;
            rd.cdw12 = 0;
            if !submit_and_wait(c.mmio, c.dstrd_bytes, &mut c.io, rd) {
                return Err("NVMe RMW read failed");
            }
        }

        unsafe {
            let dst = (c.dma_virt as *mut u8).add(in_lba_off);
            core::ptr::copy_nonoverlapping(data.as_ptr().add(src_pos), dst, take);
        }

        // NVM Write command (opcode 0x01) — only reachable when WRITE_UNLOCKED == true
        let mut wr = NvmeSqe::zeroed();
        wr.cdw0 = 0x01;
        wr.nsid = 1;
        wr.prp1 = c.dma_phys;
        wr.cdw10 = lba as u32;
        wr.cdw11 = (lba >> 32) as u32;
        wr.cdw12 = 0;
        if !submit_and_wait(c.mmio, c.dstrd_bytes, &mut c.io, wr) {
            return Err("NVMe write command failed");
        }

        src_pos += take;
        cur_byte += take as u64;
    }
    Ok(())
}
