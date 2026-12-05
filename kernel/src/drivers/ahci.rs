use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};
use spin::Mutex;

use crate::{memory, pci};

// HBA global register offsets
const HBA_GHC: usize = 0x04;
const HBA_PI: usize = 0x0C;
const HBA_VS: usize = 0x10;
const HBA_GHC_AE: u32 = 1 << 31;

// Per-port register offsets (relative to port_base = hba_base + 0x100 + port * 0x80)
const PORT_CLB: usize = 0x00;
const PORT_CLBU: usize = 0x04;
const PORT_FB: usize = 0x08;
const PORT_FBU: usize = 0x0C;
const PORT_IS: usize = 0x10;
const PORT_IE: usize = 0x14;
const PORT_CMD: usize = 0x18;
const PORT_TFD: usize = 0x20;
const PORT_SIG: usize = 0x24;
const PORT_SSTS: usize = 0x28;
const PORT_SERR: usize = 0x30;
const PORT_CI: usize = 0x38;

const PORT_CMD_ST: u32 = 1 << 0;
const PORT_CMD_FRE: u32 = 1 << 4;
const PORT_CMD_FR: u32 = 1 << 14;
const PORT_CMD_CR: u32 = 1 << 15;

const PORT_IS_TFES: u32 = 1 << 30;
const PORT_TFD_BSY: u32 = 1 << 7;
const PORT_TFD_DRQ: u32 = 1 << 3;
const PORT_TFD_ERR: u32 = 1 << 0;

// Device signatures
const SATA_SIG_ATA: u32 = 0x0000_0101;
const SATA_SIG_ATAPI: u32 = 0xEB14_0101;

// ATA commands
const ATA_CMD_IDENTIFY: u8 = 0xEC;
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const FIS_TYPE_REG_H2D: u8 = 0x27;

#[derive(Clone, Debug)]
pub struct AhciDriveInfo {
    pub index: usize,
    pub port: u8,
    pub is_atapi: bool,
    pub model: String,
    pub sectors: u64,
}

pub const MAX_BURST_SECTORS: usize = 896; // 112 x 4 KiB PRDT pages = 448 KiB per DMA command
const DMA_PAGES: usize = 112;

struct AhciPort {
    port_num: u8,
    port_mmio: usize, // virtual address of port registers
    ctrl_phys: u64,
    ctrl_virt: usize, // Page 1: CLB (0x000), FB (0x400), CTBA (0x800)
    data_phys: [u64; DMA_PAGES],
    data_virt: [usize; DMA_PAGES], // 16 x 4 KiB = 64 KiB scatter-gather DMA buffer
    data_pages: usize,
    is_atapi: bool,
    model: String,
    sectors: u64,
}

struct AhciState {
    controller_count: usize,
    hba_version: u32,
    drives: Vec<AhciPort>,
}

static AHCI: Mutex<AhciState> = Mutex::new(AhciState {
    controller_count: 0,
    hba_version: 0,
    drives: Vec::new(),
});

#[inline]
unsafe fn mmio_read32(base: usize, offset: usize) -> u32 {
    unsafe { read_volatile((base + offset) as *const u32) }
}

#[inline]
unsafe fn mmio_write32(base: usize, offset: usize, val: u32) {
    unsafe { write_volatile((base + offset) as *mut u32, val) }
}

fn stop_cmd(port_mmio: usize) -> bool {
    unsafe {
        let mut cmd = mmio_read32(port_mmio, PORT_CMD);
        cmd &= !PORT_CMD_ST;
        cmd &= !PORT_CMD_FRE;
        mmio_write32(port_mmio, PORT_CMD, cmd);

        for _ in 0..500_000 {
            let c = mmio_read32(port_mmio, PORT_CMD);
            if (c & (PORT_CMD_FR | PORT_CMD_CR)) == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

fn start_cmd(port_mmio: usize) -> bool {
    unsafe {
        for _ in 0..500_000 {
            let c = mmio_read32(port_mmio, PORT_CMD);
            if (c & PORT_CMD_CR) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        let mut cmd = mmio_read32(port_mmio, PORT_CMD);
        cmd |= PORT_CMD_FRE;
        mmio_write32(port_mmio, PORT_CMD, cmd);
        cmd |= PORT_CMD_ST;
        mmio_write32(port_mmio, PORT_CMD, cmd);
    }
    true
}

impl AhciPort {
    /// Issue a single-PRDT DMA command on slot 0 and poll until completion.
    fn issue_cmd(&mut self, ata_cmd: u8, lba: u64, sector_count: u16, is_write: bool) -> bool {
        let byte_count = (sector_count as usize) * 512;
        let max_bytes = self.data_pages * 4096;
        if byte_count == 0 || byte_count > max_bytes {
            return false;
        }
        let prdt_count = (byte_count + 4095) / 4096;

        unsafe {
            // Wait until port is not busy (BSY | DRQ)
            let mut spin = 0u32;
            while (mmio_read32(self.port_mmio, PORT_TFD) & (PORT_TFD_BSY | PORT_TFD_DRQ)) != 0 {
                spin += 1;
                if spin > 1_000_000 {
                    return false;
                }
                core::hint::spin_loop();
            }

            // Clear pending interrupt status and SATA errors
            mmio_write32(self.port_mmio, PORT_IS, 0xFFFF_FFFF);
            mmio_write32(self.port_mmio, PORT_SERR, 0xFFFF_FFFF);

            // Command Header slot 0 at ctrl_virt + 0x000
            let hdr = self.ctrl_virt as *mut u32;
            let ctba_phys = self.ctrl_phys + 0x800;
            // CFL = 5 DWORDS (20-byte H2D FIS), W bit = bit 6, PRDTL = prdt_count (bits 16..31)
            let dw0: u32 = 5 | (if is_write { 1 << 6 } else { 0 }) | ((prdt_count as u32) << 16);
            write_volatile(hdr.add(0), dw0);
            write_volatile(hdr.add(1), 0); // PRDBC = 0
            write_volatile(hdr.add(2), ctba_phys as u32);
            write_volatile(hdr.add(3), (ctba_phys >> 32) as u32);
            for i in 4..8 {
                write_volatile(hdr.add(i), 0);
            }

            // Command Table at ctrl_virt + 0x800 (clear 128B header + 16*16B PRDT = 384B)
            let ctba_virt = (self.ctrl_virt + 0x800) as *mut u8;
            core::ptr::write_bytes(ctba_virt, 0, 128 + prdt_count * 16);

            // Build Register H2D FIS (20 bytes)
            let fis = core::slice::from_raw_parts_mut(ctba_virt, 20);
            fis[0] = FIS_TYPE_REG_H2D;
            fis[1] = 0x80; // Command bit
            fis[2] = ata_cmd;
            fis[3] = 0; // feature low
            fis[4] = (lba & 0xFF) as u8;
            fis[5] = ((lba >> 8) & 0xFF) as u8;
            fis[6] = ((lba >> 16) & 0xFF) as u8;
            fis[7] = if ata_cmd == ATA_CMD_IDENTIFY { 0x00 } else { 0x40 }; // LBA mode
            fis[8] = ((lba >> 24) & 0xFF) as u8;
            fis[9] = ((lba >> 32) & 0xFF) as u8;
            fis[10] = ((lba >> 40) & 0xFF) as u8;
            fis[11] = 0; // feature high
            fis[12] = (sector_count & 0xFF) as u8;
            fis[13] = ((sector_count >> 8) & 0xFF) as u8;

            // PRDT[0..prdt_count] at ctba_virt + 0x80 (each entry covers up to 4 KiB)
            let prdt = (self.ctrl_virt + 0x880) as *mut u32;
            let mut rem = byte_count;
            for i in 0..prdt_count {
                let chunk = rem.min(4096);
                let base = prdt.add(i * 4);
                write_volatile(base.add(0), self.data_phys[i] as u32);
                write_volatile(base.add(1), (self.data_phys[i] >> 32) as u32);
                write_volatile(base.add(2), 0);
                // DBC is 0-based byte count (chunk - 1)
                write_volatile(base.add(3), (chunk as u32) - 1);
                rem -= chunk;
            }

            // Memory barrier before ringing the Command Issue doorbell
            fence(Ordering::SeqCst);

            // Issue slot 0
            mmio_write32(self.port_mmio, PORT_CI, 1);

            // Poll until slot 0 completes or Task File Error occurs
            for _ in 0..5_000_000 {
                let ci = mmio_read32(self.port_mmio, PORT_CI);
                let is = mmio_read32(self.port_mmio, PORT_IS);
                if (is & PORT_IS_TFES) != 0 {
                    return false;
                }
                if (ci & 1) == 0 {
                    fence(Ordering::SeqCst);
                    let tfd = mmio_read32(self.port_mmio, PORT_TFD);
                    return (tfd & PORT_TFD_ERR) == 0;
                }
                core::hint::spin_loop();
            }
        }
        false
    }

    fn identify(&mut self) {
        if !self.issue_cmd(ATA_CMD_IDENTIFY, 0, 1, false) {
            return;
        }
        let words = unsafe { core::slice::from_raw_parts(self.data_virt[0] as *const u16, 256) };

        // Model string: words 27..47, each u16 is big-endian ASCII pair
        let mut model = String::new();
        for &w in &words[27..47] {
            let hi = ((w >> 8) & 0xFF) as u8;
            let lo = (w & 0xFF) as u8;
            if hi >= 0x20 && hi <= 0x7E {
                model.push(hi as char);
            }
            if lo >= 0x20 && lo <= 0x7E {
                model.push(lo as char);
            }
        }
        let trimmed = model.trim();
        if !trimmed.is_empty() {
            self.model = String::from(trimmed);
        }

        // LBA48 sector count: words 100..104
        let lba48 = (words[100] as u64)
            | ((words[101] as u64) << 16)
            | ((words[102] as u64) << 32)
            | ((words[103] as u64) << 48);
        let lba28 = (words[60] as u64) | ((words[61] as u64) << 16);
        self.sectors = if lba48 > 0 { lba48 } else { lba28 };
    }
}

/// Discover AHCI controllers via PCI and initialize all attached SATA ports.
pub fn init() {
    let devices = pci::scan();
    let mut state = AHCI.lock();

    for dev in devices {
        // Class 0x01 (Mass Storage), Subclass 0x06 (SATA), ProgIF 0x01 (AHCI 1.0)
        if dev.class_code != 0x01 || dev.subclass != 0x06 || dev.prog_if != 0x01 {
            continue;
        }
        let Some(bar5) = dev.read_bar_mmio(5) else {
            continue;
        };
        if bar5 == 0 {
            continue;
        }

        dev.enable_bus_master_and_mmio();

        // Map 8 KiB of HBA MMIO space (0x100 global + 32 ports * 0x80 = 0x1100 bytes)
        let Some(hba_ptr) = memory::map_mmio(bar5, 0x2000) else {
            continue;
        };
        let hba_base = hba_ptr as usize;
        state.controller_count += 1;

        unsafe {
            // Enable AHCI mode in Global Host Control (keep interrupts disabled for polling)
            let ghc = mmio_read32(hba_base, HBA_GHC);
            mmio_write32(hba_base, HBA_GHC, (ghc | HBA_GHC_AE) & !(1 << 1));

            state.hba_version = mmio_read32(hba_base, HBA_VS);
            let pi = mmio_read32(hba_base, HBA_PI);

            for port_num in 0u8..32 {
                if (pi & (1 << port_num)) == 0 {
                    continue;
                }
                let port_mmio = hba_base + 0x100 + (port_num as usize) * 0x80;
                let ssts = mmio_read32(port_mmio, PORT_SSTS);
                let det = ssts & 0x0F;
                let ipm = (ssts >> 8) & 0x0F;
                if det != 3 || ipm != 1 {
                    continue; // No active device connected on this port
                }

                let sig = mmio_read32(port_mmio, PORT_SIG);
                if sig == SATA_SIG_ATAPI {
                    state.drives.push(AhciPort {
                        port_num,
                        port_mmio,
                        ctrl_phys: 0,
                        ctrl_virt: 0,
                        data_phys: [0; DMA_PAGES],
                        data_virt: [0; DMA_PAGES],
                        data_pages: 0,
                        is_atapi: true,
                        model: String::from("SATAPI Optical Drive"),
                        sectors: 0,
                    });
                    continue;
                }
                if sig != SATA_SIG_ATA {
                    continue;
                }

                if !stop_cmd(port_mmio) {
                    continue;
                }

                let Some((ctrl_phys, ctrl_virt)) = memory::alloc_dma_page() else {
                    continue;
                };
                let mut data_phys = [0u64; DMA_PAGES];
                let mut data_virt = [0usize; DMA_PAGES];
                let mut data_pages = 0usize;
                for i in 0..DMA_PAGES {
                    if let Some((dp, dv)) = memory::alloc_dma_page() {
                        data_phys[i] = dp;
                        data_virt[i] = dv as usize;
                        data_pages += 1;
                    } else {
                        break;
                    }
                }
                if data_pages == 0 {
                    continue;
                }

                let fb_phys = ctrl_phys + 0x400;
                mmio_write32(port_mmio, PORT_CLB, ctrl_phys as u32);
                mmio_write32(port_mmio, PORT_CLBU, (ctrl_phys >> 32) as u32);
                mmio_write32(port_mmio, PORT_FB, fb_phys as u32);
                mmio_write32(port_mmio, PORT_FBU, (fb_phys >> 32) as u32);
                mmio_write32(port_mmio, PORT_IE, 0);
                mmio_write32(port_mmio, PORT_IS, 0xFFFF_FFFF);
                mmio_write32(port_mmio, PORT_SERR, 0xFFFF_FFFF);

                if !start_cmd(port_mmio) {
                    continue;
                }

                let mut port = AhciPort {
                    port_num,
                    port_mmio,
                    ctrl_phys,
                    ctrl_virt: ctrl_virt as usize,
                    data_phys,
                    data_virt,
                    data_pages,
                    is_atapi: false,
                    model: String::from("SATA Disk"),
                    sectors: 0,
                };
                port.identify();
                state.drives.push(port);
            }
        }
    }
}

pub fn controller_count() -> usize {
    AHCI.lock().controller_count
}

pub fn hba_version() -> (u16, u16) {
    let v = AHCI.lock().hba_version;
    (((v >> 16) & 0xFFFF) as u16, (v & 0xFFFF) as u16)
}

pub fn list_drives() -> Vec<AhciDriveInfo> {
    let state = AHCI.lock();
    state
        .drives
        .iter()
        .enumerate()
        .map(|(index, d)| AhciDriveInfo {
            index,
            port: d.port_num,
            is_atapi: d.is_atapi,
            model: d.model.clone(),
            sectors: d.sectors,
        })
        .collect()
}

/// Read up to 128 contiguous 512-byte sectors (max 64 KiB) from AHCI drive `drive_idx` in one DMA command.
pub fn read_sectors(drive_idx: usize, lba: u64, count: usize, buf: &mut [u8]) -> bool {
    if count == 0 || count > MAX_BURST_SECTORS || buf.len() < count * 512 {
        return false;
    }
    let mut state = AHCI.lock();
    let Some(drive) = state.drives.get_mut(drive_idx) else {
        return false;
    };
    if drive.is_atapi || drive.ctrl_virt == 0 || drive.data_pages == 0 {
        return false;
    }
    let max_sec = drive.data_pages * 8;
    let mut done = 0usize;
    while done < count {
        let chunk_sec = (count - done).min(max_sec);
        if !drive.issue_cmd(ATA_CMD_READ_DMA_EXT, lba + done as u64, chunk_sec as u16, false) {
            return false;
        }
        let mut rem_bytes = chunk_sec * 512;
        let mut dst_off = done * 512;
        let mut page = 0usize;
        while rem_bytes > 0 {
            let take = rem_bytes.min(4096);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    drive.data_virt[page] as *const u8,
                    buf.as_mut_ptr().add(dst_off),
                    take,
                );
            }
            dst_off += take;
            rem_bytes -= take;
            page += 1;
        }
        done += chunk_sec;
    }
    true
}

/// Write up to 128 contiguous 512-byte sectors (max 64 KiB) to AHCI drive `drive_idx` in one DMA command.
pub fn write_sectors(drive_idx: usize, lba: u64, count: usize, buf: &[u8]) -> bool {
    if count == 0 || count > MAX_BURST_SECTORS || buf.len() < count * 512 {
        return false;
    }
    let mut state = AHCI.lock();
    let Some(drive) = state.drives.get_mut(drive_idx) else {
        return false;
    };
    if drive.is_atapi || drive.ctrl_virt == 0 || drive.data_pages == 0 {
        return false;
    }
    let max_sec = drive.data_pages * 8;
    let mut done = 0usize;
    while done < count {
        let chunk_sec = (count - done).min(max_sec);
        let mut rem_bytes = chunk_sec * 512;
        let mut src_off = done * 512;
        let mut page = 0usize;
        while rem_bytes > 0 {
            let take = rem_bytes.min(4096);
            unsafe {
                core::ptr::copy_nonoverlapping(
                    buf.as_ptr().add(src_off),
                    drive.data_virt[page] as *mut u8,
                    take,
                );
            }
            src_off += take;
            rem_bytes -= take;
            page += 1;
        }
        if !drive.issue_cmd(ATA_CMD_WRITE_DMA_EXT, lba + done as u64, chunk_sec as u16, true) {
            return false;
        }
        done += chunk_sec;
    }
    true
}

/// Read a single 512-byte sector from AHCI drive `drive_idx` at LBA48 `lba`.
pub fn read_sector(drive_idx: usize, lba: u64, buf: &mut [u8; 512]) -> bool {
    read_sectors(drive_idx, lba, 1, buf)
}

/// Write a single 512-byte sector to AHCI drive `drive_idx` at LBA48 `lba`.
#[allow(dead_code)]
pub fn write_sector(drive_idx: usize, lba: u64, buf: &[u8; 512]) -> bool {
    write_sectors(drive_idx, lba, 1, buf)
}
