use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::{memory, pci};

// Intel e1000 MMIO register offsets
const REG_CTRL: usize = 0x0000;
const REG_STATUS: usize = 0x0008;
const REG_EERD: usize = 0x0014;
const REG_IMC: usize = 0x00D8;
const REG_RCTL: usize = 0x0100;
const REG_TCTL: usize = 0x0400;
const REG_TIPG: usize = 0x0410;
const REG_RDBAL: usize = 0x2800;
const REG_RDBAH: usize = 0x2804;
const REG_RDLEN: usize = 0x2808;
const REG_RDH: usize = 0x2810;
const REG_RDT: usize = 0x2818;
const REG_TDBAL: usize = 0x3800;
const REG_TDBAH: usize = 0x3804;
const REG_TDLEN: usize = 0x3808;
const REG_TDH: usize = 0x3810;
const REG_TDT: usize = 0x3818;
const REG_MTA_BASE: usize = 0x5200;
const REG_RAL0: usize = 0x5400;
const REG_RAH0: usize = 0x5404;

// CTRL bits
const CTRL_SLU: u32 = 1 << 6;
const CTRL_RST: u32 = 1 << 26;

// RCTL bits
const RCTL_EN: u32 = 1 << 1;
const RCTL_SBP: u32 = 1 << 2;
const RCTL_UPE: u32 = 1 << 3;
const RCTL_MPE: u32 = 1 << 4;
const RCTL_BAM: u32 = 1 << 15;
const RCTL_SECRC: u32 = 1 << 26;

// TCTL bits
const TCTL_EN: u32 = 1 << 1;
const TCTL_PSP: u32 = 1 << 3;
const TCTL_CT_SHIFT: u32 = 4;
const TCTL_COLD_SHIFT: u32 = 12;

// TX Descriptor command bits
const TDESC_CMD_EOP: u8 = 1 << 0;
const TDESC_CMD_IFCS: u8 = 1 << 1;
const TDESC_CMD_RS: u8 = 1 << 3;
const TDESC_STA_DD: u8 = 1 << 0;

// RX Descriptor status bits
const RDESC_STA_DD: u8 = 1 << 0;

const RX_COUNT: usize = 16;
const TX_COUNT: usize = 8;
const BUF_SIZE: usize = 2048;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct RxDesc {
    addr: u64,
    length: u16,
    checksum: u16,
    status: u8,
    errors: u8,
    special: u16,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct TxDesc {
    addr: u64,
    length: u16,
    cso: u8,
    cmd: u8,
    status: u8,
    css: u8,
    special: u16,
}

struct E1000 {
    mmio: usize,
    mac: [u8; 6],
    rx_ring_virt: usize,
    rx_bufs_virt: [usize; RX_COUNT],
    rx_cur: usize,
    tx_ring_virt: usize,
    tx_bufs_virt: [usize; TX_COUNT],
    tx_cur: usize,
}

static NIC: Mutex<Option<E1000>> = Mutex::new(None);

#[inline]
unsafe fn mmio_read(base: usize, offset: usize) -> u32 {
    unsafe { read_volatile((base + offset) as *const u32) }
}

#[inline]
unsafe fn mmio_write(base: usize, offset: usize, val: u32) {
    unsafe { write_volatile((base + offset) as *mut u32, val) }
}

fn read_eeprom(mmio: usize, addr: u8) -> Option<u16> {
    unsafe {
        mmio_write(mmio, REG_EERD, 1 | ((addr as u32) << 8));
        for _ in 0..100_000 {
            let val = mmio_read(mmio, REG_EERD);
            if (val & (1 << 4)) != 0 {
                return Some((val >> 16) as u16);
            }
            core::hint::spin_loop();
        }
    }
    None
}

fn read_mac(mmio: usize) -> [u8; 6] {
    // First try RAL0 / RAH0 (pre-programmed by QEMU/BIOS)
    let (ral, rah) = unsafe { (mmio_read(mmio, REG_RAL0), mmio_read(mmio, REG_RAH0)) };
    if ral != 0 || (rah & 0xFFFF) != 0 {
        return [
            (ral & 0xFF) as u8,
            ((ral >> 8) & 0xFF) as u8,
            ((ral >> 16) & 0xFF) as u8,
            ((ral >> 24) & 0xFF) as u8,
            (rah & 0xFF) as u8,
            ((rah >> 8) & 0xFF) as u8,
        ];
    }
    // Fallback to EEPROM words 0, 1, 2
    if let (Some(w0), Some(w1), Some(w2)) = (
        read_eeprom(mmio, 0),
        read_eeprom(mmio, 1),
        read_eeprom(mmio, 2),
    ) {
        return [
            (w0 & 0xFF) as u8,
            (w0 >> 8) as u8,
            (w1 & 0xFF) as u8,
            (w1 >> 8) as u8,
            (w2 & 0xFF) as u8,
            (w2 >> 8) as u8,
        ];
    }
    [0x52, 0x54, 0x00, 0x12, 0x34, 0x56]
}

/// Probe PCI for an Intel e1000 NIC and initialize RX/TX DMA rings.
pub fn init() -> bool {
    let devices = pci::scan();
    let Some(dev) = devices.into_iter().find(|d| {
        d.vendor_id == 0x8086 && matches!(d.device_id, 0x1000 | 0x100E | 0x100F | 0x10D3)
    }) else {
        return false;
    };

    let Some(bar0) = dev.read_bar_mmio(0) else {
        return false;
    };
    if bar0 == 0 {
        return false;
    }

    dev.enable_bus_master_and_mmio();

    let Some(mmio_ptr) = memory::map_mmio(bar0, 0x20000) else {
        return false;
    };
    let mmio = mmio_ptr as usize;

    unsafe {
        // Mask all interrupts (polling mode)
        mmio_write(mmio, REG_IMC, 0xFFFF_FFFF);

        // Read MAC before software reset
        let mac = read_mac(mmio);

        // Software reset
        let ctrl = mmio_read(mmio, REG_CTRL);
        mmio_write(mmio, REG_CTRL, ctrl | CTRL_RST);
        for _ in 0..50_000 {
            core::hint::spin_loop();
        }
        mmio_write(mmio, REG_IMC, 0xFFFF_FFFF);

        // Set Link Up (SLU)
        let ctrl = mmio_read(mmio, REG_CTRL);
        mmio_write(mmio, REG_CTRL, ctrl | CTRL_SLU);

        // Program MAC address into RAL0 / RAH0 with Address Valid (bit 31)
        let ral = (mac[0] as u32)
            | ((mac[1] as u32) << 8)
            | ((mac[2] as u32) << 16)
            | ((mac[3] as u32) << 24);
        let rah = (mac[4] as u32) | ((mac[5] as u32) << 8) | (1 << 31);
        mmio_write(mmio, REG_RAL0, ral);
        mmio_write(mmio, REG_RAH0, rah);

        // Clear multicast table array
        for i in 0..128 {
            mmio_write(mmio, REG_MTA_BASE + i * 4, 0);
        }

        // Allocate RX descriptor ring (1 page) + RX buffers (2 buffers per 4 KiB page)
        let Some((rx_ring_phys, rx_ring_ptr)) = memory::alloc_dma_page() else {
            return false;
        };
        let rx_descs = rx_ring_ptr as *mut RxDesc;
        let mut rx_bufs_virt = [0usize; RX_COUNT];
        for pair in 0..(RX_COUNT / 2) {
            let Some((page_phys, page_virt)) = memory::alloc_dma_page() else {
                return false;
            };
            for sub in 0..2 {
                let idx = pair * 2 + sub;
                let off = sub * BUF_SIZE;
                rx_bufs_virt[idx] = (page_virt as usize) + off;
                write_volatile(
                    rx_descs.add(idx),
                    RxDesc {
                        addr: page_phys + (off as u64),
                        length: 0,
                        checksum: 0,
                        status: 0,
                        errors: 0,
                        special: 0,
                    },
                );
            }
        }

        mmio_write(mmio, REG_RDBAL, rx_ring_phys as u32);
        mmio_write(mmio, REG_RDBAH, (rx_ring_phys >> 32) as u32);
        mmio_write(mmio, REG_RDLEN, (RX_COUNT * core::mem::size_of::<RxDesc>()) as u32);
        mmio_write(mmio, REG_RDH, 0);
        mmio_write(mmio, REG_RDT, (RX_COUNT - 1) as u32);

        // Allocate TX descriptor ring (1 page) + TX buffers (2 buffers per 4 KiB page)
        let Some((tx_ring_phys, tx_ring_ptr)) = memory::alloc_dma_page() else {
            return false;
        };
        let tx_descs = tx_ring_ptr as *mut TxDesc;
        let mut tx_bufs_virt = [0usize; TX_COUNT];
        for pair in 0..(TX_COUNT / 2) {
            let Some((page_phys, page_virt)) = memory::alloc_dma_page() else {
                return false;
            };
            for sub in 0..2 {
                let idx = pair * 2 + sub;
                let off = sub * BUF_SIZE;
                tx_bufs_virt[idx] = (page_virt as usize) + off;
                write_volatile(
                    tx_descs.add(idx),
                    TxDesc {
                        addr: page_phys + (off as u64),
                        length: 0,
                        cso: 0,
                        cmd: 0,
                        status: TDESC_STA_DD,
                        css: 0,
                        special: 0,
                    },
                );
            }
        }

        mmio_write(mmio, REG_TDBAL, tx_ring_phys as u32);
        mmio_write(mmio, REG_TDBAH, (tx_ring_phys >> 32) as u32);
        mmio_write(mmio, REG_TDLEN, (TX_COUNT * core::mem::size_of::<TxDesc>()) as u32);
        mmio_write(mmio, REG_TDH, 0);
        mmio_write(mmio, REG_TDT, 0);

        // Enable RX (2048B buffers, broadcast accept, strip Ethernet CRC)
        mmio_write(
            mmio,
            REG_RCTL,
            RCTL_EN | RCTL_SBP | RCTL_UPE | RCTL_MPE | RCTL_BAM | RCTL_SECRC,
        );

        // Enable TX (pad short packets, standard collision thresholds)
        mmio_write(
            mmio,
            REG_TCTL,
            TCTL_EN | TCTL_PSP | (0x10 << TCTL_CT_SHIFT) | (0x40 << TCTL_COLD_SHIFT),
        );
        mmio_write(mmio, REG_TIPG, 10 | (8 << 10) | (6 << 20));

        *NIC.lock() = Some(E1000 {
            mmio,
            mac,
            rx_ring_virt: rx_ring_ptr as usize,
            rx_bufs_virt,
            rx_cur: 0,
            tx_ring_virt: tx_ring_ptr as usize,
            tx_bufs_virt,
            tx_cur: 0,
        });
    }

    true
}

pub fn is_present() -> bool {
    NIC.lock().is_some()
}

pub fn mac_address() -> Option<[u8; 6]> {
    NIC.lock().as_ref().map(|n| n.mac)
}

pub fn link_up() -> bool {
    let guard = NIC.lock();
    let Some(nic) = guard.as_ref() else {
        return false;
    };
    unsafe { (mmio_read(nic.mmio, REG_STATUS) & (1 << 1)) != 0 }
}

/// Transmit a raw Ethernet frame via DMA and poll until TX descriptor Done (DD).
pub fn send_frame(frame: &[u8]) -> bool {
    if frame.is_empty() || frame.len() > BUF_SIZE {
        return false;
    }
    let mut guard = NIC.lock();
    let Some(nic) = guard.as_mut() else {
        return false;
    };

    let idx = nic.tx_cur;
    let buf_virt = nic.tx_bufs_virt[idx] as *mut u8;
    let desc_ptr = (nic.tx_ring_virt as *mut TxDesc).wrapping_add(idx);

    unsafe {
        core::ptr::copy_nonoverlapping(frame.as_ptr(), buf_virt, frame.len());

        let mut d = read_volatile(desc_ptr);
        d.length = frame.len() as u16;
        d.cmd = TDESC_CMD_EOP | TDESC_CMD_IFCS | TDESC_CMD_RS;
        d.status = 0;
        write_volatile(desc_ptr, d);

        fence(Ordering::SeqCst);

        nic.tx_cur = (idx + 1) % TX_COUNT;
        mmio_write(nic.mmio, REG_TDT, nic.tx_cur as u32);

        for _ in 0..1_000_000 {
            let st = read_volatile(desc_ptr).status;
            if (st & TDESC_STA_DD) != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

/// Poll the RX ring for an incoming Ethernet frame. Returns its byte length if available.
pub fn recv_frame(out: &mut [u8]) -> Option<usize> {
    let mut guard = NIC.lock();
    let nic = guard.as_mut()?;

    let idx = nic.rx_cur;
    let desc_ptr = (nic.rx_ring_virt as *mut RxDesc).wrapping_add(idx);

    unsafe {
        let d = read_volatile(desc_ptr);
        if (d.status & RDESC_STA_DD) == 0 {
            return None;
        }
        fence(Ordering::SeqCst);

        let len = (d.length as usize).min(out.len()).min(BUF_SIZE);
        let src = nic.rx_bufs_virt[idx] as *const u8;
        core::ptr::copy_nonoverlapping(src, out.as_mut_ptr(), len);

        // Reset descriptor status and return it to hardware via RDT
        let mut reset_d = d;
        reset_d.status = 0;
        write_volatile(desc_ptr, reset_d);

        fence(Ordering::SeqCst);
        mmio_write(nic.mmio, REG_RDT, idx as u32);
        nic.rx_cur = (idx + 1) % RX_COUNT;

        Some(len)
    }
}

pub struct E1000Driver;

pub fn probe() -> Option<E1000Driver> {
    if init() {
        Some(E1000Driver)
    } else {
        None
    }
}

impl crate::drivers::NetDevice for E1000Driver {
    fn name(&self) -> &'static str {
        "Intel e1000 Gigabit Ethernet"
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
