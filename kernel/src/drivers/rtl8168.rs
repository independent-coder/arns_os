use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::{memory, pci};

// Realtek RTL8168/8111 MMIO registers
const REG_IDR0: usize = 0x00;
const REG_TNPDS_LO: usize = 0x20;
const REG_TNPDS_HI: usize = 0x24;
const REG_CR: usize = 0x37;
const REG_TPPOLL: usize = 0x38;
const REG_IMR: usize = 0x3C;
const REG_ISR: usize = 0x3E;
const REG_TCR: usize = 0x40;
const REG_RCR: usize = 0x44;
const REG_9346CR: usize = 0x50;
const REG_PHYSTATUS: usize = 0x6C;
const REG_RMS: usize = 0xDA;
const REG_CPLUS_CMD: usize = 0xE0;
const REG_RDSAR_LO: usize = 0xE4;
const REG_RDSAR_HI: usize = 0xE8;
const REG_MTPS: usize = 0xEC;

const CR_RST: u8 = 1 << 4;
const CR_RE: u8 = 1 << 3;
const CR_TE: u8 = 1 << 2;
const TPPOLL_NPQ: u8 = 1 << 6;

const DESC_OWN: u32 = 1 << 31;
const DESC_EOR: u32 = 1 << 30;
const DESC_FS: u32 = 1 << 29;
const DESC_LS: u32 = 1 << 28;

const RX_COUNT: usize = 16;
const TX_COUNT: usize = 8;
const BUF_SIZE: usize = 2048;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct RtlDesc {
    opts1: u32,
    opts2: u32,
    addr_lo: u32,
    addr_hi: u32,
}

struct Rtl8168 {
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

static RTL: Mutex<Option<Rtl8168>> = Mutex::new(None);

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

/// Probe PCI for a Realtek RTL8168/8111/8169 Gigabit Ethernet NIC and initialize DMA rings.
pub fn init() -> bool {
    let devices = pci::scan();
    let Some(dev) = devices.into_iter().find(|d| {
        d.vendor_id == 0x10EC && matches!(d.device_id, 0x8168 | 0x8169 | 0x8136 | 0x8167)
    }) else {
        return false;
    };

    // RTL8168 PCIe typically uses BAR2 for MMIO (older variants use BAR1 or BAR0)
    let bar = dev
        .read_bar_mmio(2)
        .or_else(|| dev.read_bar_mmio(1))
        .or_else(|| dev.read_bar_mmio(0));
    let Some(mmio_phys) = bar else {
        return false;
    };
    if mmio_phys == 0 {
        return false;
    }

    dev.enable_bus_master_and_mmio();

    let Some(mmio_ptr) = memory::map_mmio(mmio_phys, 0x1000) else {
        return false;
    };
    let mmio = mmio_ptr as usize;

    unsafe {
        // Software reset
        w8(mmio, REG_CR, CR_RST);
        for _ in 0..200_000 {
            if (r8(mmio, REG_CR) & CR_RST) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Read 6-byte hardware MAC address from IDR0..IDR5
        let mut mac = [0u8; 6];
        for i in 0..6 {
            mac[i] = r8(mmio, REG_IDR0 + i);
        }

        // Disable all interrupts (polling mode)
        w16(mmio, REG_IMR, 0x0000);
        w16(mmio, REG_ISR, 0xFFFF);

        // Allocate RX descriptor ring (1 page, 256B-aligned) + RX buffers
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

        // Allocate TX descriptor ring (1 page, 256B-aligned) + TX buffers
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

        // Unlock config registers
        w8(mmio, REG_9346CR, 0xC0);

        w16(mmio, REG_CPLUS_CMD, 0x0000);
        w16(mmio, REG_RMS, BUF_SIZE as u16);
        w8(mmio, REG_MTPS, 0x3B);

        // Set RX and TX descriptor ring base addresses
        w32(mmio, REG_RDSAR_LO, rx_ring_phys as u32);
        w32(mmio, REG_RDSAR_HI, (rx_ring_phys >> 32) as u32);
        w32(mmio, REG_TNPDS_LO, tx_ring_phys as u32);
        w32(mmio, REG_TNPDS_HI, (tx_ring_phys >> 32) as u32);

        // Configure RX (Accept Physical Match, Broadcast, Multicast + Unlimited DMA burst)
        w32(mmio, REG_RCR, 0x0000_E70E);
        // Configure TX (Standard IFG + Unlimited DMA burst)
        w32(mmio, REG_TCR, 0x0300_0700);

        // Enable RX and TX engines
        w8(mmio, REG_CR, CR_RE | CR_TE);

        // Lock config registers
        w8(mmio, REG_9346CR, 0x00);

        *RTL.lock() = Some(Rtl8168 {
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
    RTL.lock().is_some()
}

pub fn mac_address() -> Option<[u8; 6]> {
    RTL.lock().as_ref().map(|n| n.mac)
}

pub fn link_up() -> bool {
    let guard = RTL.lock();
    let Some(nic) = guard.as_ref() else {
        return false;
    };
    unsafe { (r8(nic.mmio, REG_PHYSTATUS) & 0x02) != 0 }
}

pub fn send_frame(frame: &[u8]) -> bool {
    if frame.is_empty() || frame.len() > BUF_SIZE {
        return false;
    }
    let mut guard = RTL.lock();
    let Some(nic) = guard.as_mut() else {
        return false;
    };

    let idx = nic.tx_cur;
    let buf_virt = nic.tx_bufs_virt[idx] as *mut u8;
    let buf_phys = nic.tx_bufs_phys[idx];
    let desc_ptr = (nic.tx_ring_virt as *mut RtlDesc).wrapping_add(idx);

    // Minimum Ethernet payload is 60 bytes (before 4-byte hardware FCS)
    let tx_len = frame.len().max(60);

    unsafe {
        if frame.len() < 60 {
            core::ptr::write_bytes(buf_virt, 0, 60);
        }
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buf_virt, frame.len());

        let mut opts1 = DESC_OWN | DESC_FS | DESC_LS | (tx_len as u32);
        if idx == TX_COUNT - 1 {
            opts1 |= DESC_EOR;
        }
        write_volatile(
            desc_ptr,
            RtlDesc {
                opts1,
                opts2: 0,
                addr_lo: buf_phys as u32,
                addr_hi: (buf_phys >> 32) as u32,
            },
        );

        fence(Ordering::SeqCst);

        // Ring Normal Priority Queue doorbell
        w8(nic.mmio, REG_TPPOLL, TPPOLL_NPQ);

        nic.tx_cur = (idx + 1) % TX_COUNT;

        // Wait until NIC clears OWN bit
        for _ in 0..1_000_000 {
            let cur_opts = read_volatile(desc_ptr).opts1;
            if (cur_opts & DESC_OWN) == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut guard = RTL.lock();
    let nic = guard.as_mut()?;

    let idx = nic.rx_cur;
    let desc_ptr = (nic.rx_ring_virt as *mut RtlDesc).wrapping_add(idx);

    unsafe {
        let d = read_volatile(desc_ptr);
        if (d.opts1 & DESC_OWN) != 0 {
            return None; // Still owned by NIC
        }
        fence(Ordering::SeqCst);

        let raw_len = (d.opts1 & 0x3FFF) as usize;
        // Strip 4-byte Ethernet FCS CRC if present
        let payload_len = raw_len.saturating_sub(4).min(out.len()).min(BUF_SIZE);
        let src = nic.rx_bufs_virt[idx] as *const u8;
        core::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), payload_len);

        // Hand descriptor back to NIC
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

pub struct Rtl8168Driver;

pub fn probe() -> Option<Rtl8168Driver> {
    if init() {
        Some(Rtl8168Driver)
    } else {
        None
    }
}

impl crate::drivers::NetDevice for Rtl8168Driver {
    fn name(&self) -> &'static str {
        "Realtek RTL8168/8111 Gigabit Ethernet"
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
