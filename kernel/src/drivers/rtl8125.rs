//! Realtek RTL8125 / RTL8125B (2.5GbE) & RTL8126 (5GbE) PCIe Ethernet Driver.
//!
//! Supports:
//! - `10EC:8125` — Realtek Gaming 2.5GbE Family Controller (RTL8125A / RTL8125B)
//! - `10EC:8126` — Realtek 5GbE Family Controller (RTL8126)
//! - `10EC:3000` — Killer E3000 2.5GbE (RTL8125 variant)
//!
//! Key hardware differences vs RTL8168/8111:
//! 1. BAR2 MMIO window is 64 KiB (`0x10000`) instead of 4 KiB.
//! 2. `IMR0` (`0x38`) and `ISR0` (`0x3C`) are 32-bit registers.
//! 3. TX Queue 0 doorbell is at `REG_TPPOLL_8125` (`0x90`), bit 0 (`1 << 0`).

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};
use spin::Mutex;

use crate::{memory, pci};

// Realtek RTL8125 MMIO register offsets
const REG_IDR0: usize = 0x00;         // 6-byte hardware MAC address (0x00..0x05)
const REG_TNPDS_LO: usize = 0x20;     // TX Queue 0 descriptor ring physical address (low 32)
const REG_TNPDS_HI: usize = 0x24;     // TX Queue 0 descriptor ring physical address (high 32)
const REG_CR: usize = 0x37;           // Command register (Reset, RX Enable, TX Enable)
const REG_IMR0_8125: usize = 0x38;    // 32-bit Interrupt Mask Register (Queue 0)
const REG_ISR0_8125: usize = 0x3C;    // 32-bit Interrupt Status Register (Queue 0)
const REG_TCR: usize = 0x40;          // Transmit Configuration Register
const REG_RCR: usize = 0x44;          // Receive Configuration Register
const REG_9346CR: usize = 0x50;       // Config register lock (0xC0 = unlock, 0x00 = lock)
const REG_PHYSTATUS: usize = 0x6C;    // PHY link & speed status (bit 1 = LinkStatus)
const REG_TPPOLL_8125: usize = 0x90;  // RTL8125 TX Queue doorbell (bit 0 = Queue 0)
const REG_RMS: usize = 0xDA;          // RX Max Packet Size (16-bit)
const REG_CPLUS_CMD: usize = 0xE0;    // C+ Command Register
const REG_RDSAR_LO: usize = 0xE4;     // RX descriptor ring physical address (low 32)
const REG_RDSAR_HI: usize = 0xE8;     // RX descriptor ring physical address (high 32)
const REG_MTPS: usize = 0xEC;         // Max TX Packet Size (units of 128 bytes)

const CR_RST: u8 = 1 << 4;
const CR_RE: u8 = 1 << 3;
const CR_TE: u8 = 1 << 2;
const TPPOLL_8125_Q0: u16 = 1 << 0;

// DMA descriptor flags (opts1)
const DESC_OWN: u32 = 1 << 31; // 1 = owned by NIC DMA, 0 = owned by CPU
const DESC_EOR: u32 = 1 << 30; // 1 = last descriptor in ring (wrap to index 0)
const DESC_FS: u32 = 1 << 29;  // First segment of TX frame
const DESC_LS: u32 = 1 << 28;  // Last segment of TX frame

const RX_COUNT: usize = 64;
const TX_COUNT: usize = 16;
const BUF_SIZE: usize = 2048;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct RtlDesc {
    opts1: u32,
    opts2: u32,
    addr_lo: u32,
    addr_hi: u32,
}

struct Rtl8125 {
    mmio: usize,
    mac: [u8; 6],
    rx_ring_virt: usize,
    rx_bufs_virt: [usize; RX_COUNT],
    rx_bufs_phys: [u64; RX_COUNT],
    rx_cur: usize,
    tx_ring_virt: usize,
    tx_bufs_virt: [usize; TX_COUNT],
    tx_bufs_phys: [u64; TX_COUNT],
    tx_cur: usize,
}

static RTL8125: Mutex<Option<Rtl8125>> = Mutex::new(None);

#[inline]
unsafe fn r8(base: usize, off: usize) -> u8 {
    unsafe { read_volatile((base + off) as *const u8) }
}
#[inline]
unsafe fn w8(base: usize, off: usize, v: u8) {
    unsafe { write_volatile((base + off) as *mut u8, v) }
}
#[inline]
unsafe fn w16(base: usize, off: usize, v: u16) {
    unsafe { write_volatile((base + off) as *mut u16, v) }
}
#[inline]
unsafe fn w32(base: usize, off: usize, v: u32) {
    unsafe { write_volatile((base + off) as *mut u32, v) }
}

/// Probe PCI for a Realtek RTL8125/8125B (2.5GbE) or RTL8126 (5GbE) NIC and initialize DMA rings.
pub fn init() -> bool {
    let devices = pci::scan();
    let Some(dev) = devices.into_iter().find(|d| {
        d.vendor_id == 0x10EC && matches!(d.device_id, 0x8125 | 0x8126 | 0x3000)
    }) else {
        return false;
    };

    // RTL8125B exposes its 64 KiB MMIO space on 64-bit BAR2 (fallback BAR0)
    let bar = dev
        .read_bar_mmio(2)
        .or_else(|| dev.read_bar_mmio(0))
        .or_else(|| dev.read_bar_mmio(1));
    let Some(mmio_phys) = bar else {
        return false;
    };
    if mmio_phys == 0 {
        return false;
    }

    // Enable PCI Bus Mastering (DMA) + Memory Space decoding
    dev.enable_bus_master_and_mmio();

    // Map full 64 KiB MMIO window (RTL8125 has extended registers beyond 0xFF)
    let Some(mmio_ptr) = memory::map_mmio(mmio_phys, 0x10000) else {
        return false;
    };
    let mmio = mmio_ptr as usize;

    unsafe {
        // 1. Mask all 32-bit interrupts before reset (polling mode)
        w32(mmio, REG_IMR0_8125, 0x0000_0000);
        w32(mmio, REG_ISR0_8125, 0xFFFF_FFFF);

        // 2. Software reset and wait for hardware to clear CR_RST
        w8(mmio, REG_CR, CR_RST);
        for _ in 0..300_000 {
            if (r8(mmio, REG_CR) & CR_RST) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // 3. Read 6-byte hardware MAC address from IDR0..IDR5
        let mut mac = [0u8; 6];
        for i in 0..6 {
            mac[i] = r8(mmio, REG_IDR0 + i);
        }

        // 4. Allocate RX descriptor ring (1 page, 256B-aligned) + 64 x 2 KiB buffers
        let Some((rx_ring_phys, rx_ring_ptr)) = memory::alloc_dma_page() else {
            return false;
        };
        let rx_descs = rx_ring_ptr as *mut RtlDesc;
        let mut rx_bufs_virt = [0usize; RX_COUNT];
        let mut rx_bufs_phys = [0u64; RX_COUNT];
        for pair in 0..(RX_COUNT / 2) {
            let Some((p_phys, p_virt)) = memory::alloc_dma_page() else {
                return false;
            };
            for sub in 0..2 {
                let idx = pair * 2 + sub;
                let off = sub * BUF_SIZE;
                rx_bufs_virt[idx] = (p_virt as usize) + off;
                rx_bufs_phys[idx] = p_phys + (off as u64);
                let mut opts1 = DESC_OWN | (BUF_SIZE as u32);
                if idx == RX_COUNT - 1 {
                    opts1 |= DESC_EOR;
                }
                write_volatile(
                    rx_descs.add(idx),
                    RtlDesc {
                        opts1,
                        opts2: 0,
                        addr_lo: rx_bufs_phys[idx] as u32,
                        addr_hi: (rx_bufs_phys[idx] >> 32) as u32,
                    },
                );
            }
        }

        // 5. Allocate TX descriptor ring (1 page) + 16 x 2 KiB buffers
        let Some((tx_ring_phys, tx_ring_ptr)) = memory::alloc_dma_page() else {
            return false;
        };
        let tx_descs = tx_ring_ptr as *mut RtlDesc;
        let mut tx_bufs_virt = [0usize; TX_COUNT];
        let mut tx_bufs_phys = [0u64; TX_COUNT];
        for pair in 0..(TX_COUNT / 2) {
            let Some((p_phys, p_virt)) = memory::alloc_dma_page() else {
                return false;
            };
            for sub in 0..2 {
                let idx = pair * 2 + sub;
                let off = sub * BUF_SIZE;
                tx_bufs_virt[idx] = (p_virt as usize) + off;
                tx_bufs_phys[idx] = p_phys + (off as u64);
                let opts1 = if idx == TX_COUNT - 1 { DESC_EOR } else { 0 };
                write_volatile(
                    tx_descs.add(idx),
                    RtlDesc {
                        opts1,
                        opts2: 0,
                        addr_lo: tx_bufs_phys[idx] as u32,
                        addr_hi: (tx_bufs_phys[idx] >> 32) as u32,
                    },
                );
            }
        }

        fence(Ordering::SeqCst);

        // 6. Unlock protected config registers (0xC0 -> REG_9346CR)
        w8(mmio, REG_9346CR, 0xC0);

        // Max RX packet size = 2048 bytes, Max TX packet size = 0x3F (~8 KiB)
        w16(mmio, REG_RMS, BUF_SIZE as u16);
        w8(mmio, REG_MTPS, 0x3F);
        w16(mmio, REG_CPLUS_CMD, 0x0000);

        // Program 64-bit physical DMA ring base addresses
        w32(mmio, REG_TNPDS_LO, tx_ring_phys as u32);
        w32(mmio, REG_TNPDS_HI, (tx_ring_phys >> 32) as u32);
        w32(mmio, REG_RDSAR_LO, rx_ring_phys as u32);
        w32(mmio, REG_RDSAR_HI, (rx_ring_phys >> 32) as u32);

        // Enable RX & TX engines
        w8(mmio, REG_CR, CR_RE | CR_TE);

        // TX Config: standard Interframe Gap (bits 25:24 = 11) + max DMA burst (bits 10:8 = 111)
        w32(mmio, REG_TCR, (0x03 << 24) | (0x07 << 8));

        // RX Config: Accept Physical Match (APM=bit1) | Multicast (AM=bit2) | Broadcast (AB=bit3)
        //            + Max DMA Burst unlimited (bits 10:8 = 111) + RX FIFO no threshold (bits 15:13 = 111)
        w32(mmio, REG_RCR, 0x0000_E70E);

        // Re-lock config registers & keep IRQs masked
        w8(mmio, REG_9346CR, 0x00);
        w32(mmio, REG_IMR0_8125, 0x0000_0000);
        w32(mmio, REG_ISR0_8125, 0xFFFF_FFFF);

        *RTL8125.lock() = Some(Rtl8125 {
            mmio,
            mac,
            rx_ring_virt: rx_ring_ptr as usize,
            rx_bufs_virt,
            rx_bufs_phys,
            rx_cur: 0,
            tx_ring_virt: tx_ring_ptr as usize,
            tx_bufs_virt,
            tx_bufs_phys,
            tx_cur: 0,
        });
    }

    true
}

pub fn is_present() -> bool {
    RTL8125.lock().is_some()
}

pub fn mac_address() -> Option<[u8; 6]> {
    RTL8125.lock().as_ref().map(|n| n.mac)
}

pub fn link_up() -> bool {
    let guard = RTL8125.lock();
    let Some(nic) = guard.as_ref() else {
        return false;
    };
    unsafe { (r8(nic.mmio, REG_PHYSTATUS) & 0x02) != 0 }
}

pub fn send_frame(frame: &[u8]) -> bool {
    if frame.is_empty() || frame.len() > 1518 {
        return false;
    }
    let mut guard = RTL8125.lock();
    let Some(nic) = guard.as_mut() else {
        return false;
    };

    let idx = nic.tx_cur;
    let desc_ptr = unsafe { (nic.tx_ring_virt as *mut RtlDesc).add(idx) };

    unsafe {
        // Wait briefly if this TX descriptor is still owned by the NIC
        for _ in 0..100_000 {
            if (read_volatile(desc_ptr).opts1 & DESC_OWN) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if (read_volatile(desc_ptr).opts1 & DESC_OWN) != 0 {
            return false;
        }

        let dst = nic.tx_bufs_virt[idx] as *mut u8;
        core::ptr::copy_nonoverlapping(frame.as_ptr(), dst, frame.len());
        // Ethernet frames must be at least 60 bytes (before 4-byte hardware FCS)
        let tx_len = if frame.len() < 60 {
            core::ptr::write_bytes(dst.add(frame.len()), 0, 60 - frame.len());
            60
        } else {
            frame.len()
        };

        let mut opts1 = DESC_OWN | DESC_FS | DESC_LS | (tx_len as u32);
        if idx == TX_COUNT - 1 {
            opts1 |= DESC_EOR;
        }

        fence(Ordering::SeqCst);
        write_volatile(
            desc_ptr,
            RtlDesc {
                opts1,
                opts2: 0,
                addr_lo: nic.tx_bufs_phys[idx] as u32,
                addr_hi: (nic.tx_bufs_phys[idx] >> 32) as u32,
            },
        );
        fence(Ordering::SeqCst);

        // Ring RTL8125 TX Queue 0 doorbell (offset 0x90, bit 0!)
        w16(nic.mmio, REG_TPPOLL_8125, TPPOLL_8125_Q0);
    }

    nic.tx_cur = (idx + 1) % TX_COUNT;
    true
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut guard = RTL8125.lock();
    let nic = guard.as_mut()?;

    let idx = nic.rx_cur;
    let desc_ptr = unsafe { (nic.rx_ring_virt as *mut RtlDesc).add(idx) };

    unsafe {
        fence(Ordering::SeqCst);
        let desc = read_volatile(desc_ptr);
        if (desc.opts1 & DESC_OWN) != 0 {
            return None;
        }

        let raw_len = (desc.opts1 & 0x3FFF) as usize;
        // Strip trailing 4-byte Ethernet CRC/FCS if present
        let payload_len = raw_len.saturating_sub(4).min(out.len()).min(BUF_SIZE);
        let src = nic.rx_bufs_virt[idx] as *const u8;
        core::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), payload_len);

        // Recycle RX descriptor back to NIC DMA
        let mut reset_opts = DESC_OWN | (BUF_SIZE as u32);
        if idx == RX_COUNT - 1 {
            reset_opts |= DESC_EOR;
        }
        write_volatile(
            desc_ptr,
            RtlDesc {
                opts1: reset_opts,
                opts2: 0,
                addr_lo: nic.rx_bufs_phys[idx] as u32,
                addr_hi: (nic.rx_bufs_phys[idx] >> 32) as u32,
            },
        );
        fence(Ordering::SeqCst);

        nic.rx_cur = (idx + 1) % RX_COUNT;
        Some(payload_len)
    }
}

pub struct Rtl8125Driver;

pub fn probe() -> Option<Rtl8125Driver> {
    if init() {
        Some(Rtl8125Driver)
    } else {
        None
    }
}

impl crate::drivers::NetDevice for Rtl8125Driver {
    fn name(&self) -> &'static str {
        "Realtek RTL8125/8126 2.5GbE Ethernet"
    }

    fn mac_address(&self) -> [u8; 6] {
        mac_address().unwrap_or([0; 6])
    }

    fn link_up(&self) -> bool {
        link_up()
    }

    fn send_frame(&mut self, frame: &[u8]) -> bool {
        send_frame(frame)
    }

    fn recv_frame(&mut self, out: &mut [u8]) -> Option<usize> {
        recv_frame(out)
    }
}
