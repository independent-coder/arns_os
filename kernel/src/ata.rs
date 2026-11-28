use x86_64::instructions::port::Port;

const DATA: u16 = 0x1F0;
const SECTOR_COUNT: u16 = 0x1F2;
const LBA_LO: u16 = 0x1F3;
const LBA_MID: u16 = 0x1F4;
const LBA_HI: u16 = 0x1F5;
const DRIVE_HEAD: u16 = 0x1F6;
const STATUS_CMD: u16 = 0x1F7;
const ALT_STATUS: u16 = 0x3F6;

const STATUS_BSY: u8 = 0x80;
const STATUS_DRQ: u8 = 0x08;
const STATUS_ERR: u8 = 0x01;
const STATUS_DF: u8 = 0x20;

fn io_delay() {
    unsafe {
        let mut alt = Port::<u8>::new(ALT_STATUS);
        for _ in 0..4 {
            let _ = alt.read();
        }
    }
}

fn wait_not_busy() -> bool {
    unsafe {
        let mut status = Port::<u8>::new(STATUS_CMD);
        for _ in 0..200_000 {
            let s = status.read();
            if s == 0xFF {
                return false; // Floating bus (no controller)
            }
            if (s & STATUS_BSY) == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

fn wait_drq() -> bool {
    unsafe {
        let mut status = Port::<u8>::new(STATUS_CMD);
        for _ in 0..200_000 {
            let s = status.read();
            if s == 0xFF || (s & (STATUS_ERR | STATUS_DF)) != 0 {
                return false;
            }
            if (s & STATUS_BSY) == 0 && (s & STATUS_DRQ) != 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

/// Probe whether a Primary Slave ATA drive (0xF0) is present.
pub fn probe_slave() -> bool {
    unsafe {
        Port::<u8>::new(DRIVE_HEAD).write(0xB0); // Select slave
        io_delay();
        let status = Port::<u8>::new(STATUS_CMD).read();
        if status == 0x00 || status == 0xFF {
            return false;
        }
        // Send IDENTIFY (0xEC)
        Port::<u8>::new(SECTOR_COUNT).write(0);
        Port::<u8>::new(LBA_LO).write(0);
        Port::<u8>::new(LBA_MID).write(0);
        Port::<u8>::new(LBA_HI).write(0);
        Port::<u8>::new(STATUS_CMD).write(0xEC);
        io_delay();
        let s = Port::<u8>::new(STATUS_CMD).read();
        if s == 0x00 || s == 0xFF {
            return false;
        }
        if !wait_drq() {
            return false;
        }
        let mut data = Port::<u16>::new(DATA);
        for _ in 0..256 {
            let _ = data.read();
        }
        true
    }
}

/// Read a single 512-byte sector from Primary Slave (LBA28).
pub fn read_sector(lba: u32, buf: &mut [u8; 512]) -> bool {
    if !wait_not_busy() {
        return false;
    }
    unsafe {
        Port::<u8>::new(DRIVE_HEAD).write(0xF0 | (((lba >> 24) & 0x0F) as u8));
        io_delay();
        Port::<u8>::new(SECTOR_COUNT).write(1);
        Port::<u8>::new(LBA_LO).write((lba & 0xFF) as u8);
        Port::<u8>::new(LBA_MID).write(((lba >> 8) & 0xFF) as u8);
        Port::<u8>::new(LBA_HI).write(((lba >> 16) & 0xFF) as u8);
        Port::<u8>::new(STATUS_CMD).write(0x20); // READ SECTORS

        if !wait_drq() {
            return false;
        }
        let mut data = Port::<u16>::new(DATA);
        for i in 0..256 {
            let w = data.read();
            buf[i * 2] = (w & 0xFF) as u8;
            buf[i * 2 + 1] = (w >> 8) as u8;
        }
    }
    true
}

/// Write a single 512-byte sector to Primary Slave (LBA28) and flush cache.
pub fn write_sector(lba: u32, buf: &[u8; 512]) -> bool {
    if !wait_not_busy() {
        return false;
    }
    unsafe {
        Port::<u8>::new(DRIVE_HEAD).write(0xF0 | (((lba >> 24) & 0x0F) as u8));
        io_delay();
        Port::<u8>::new(SECTOR_COUNT).write(1);
        Port::<u8>::new(LBA_LO).write((lba & 0xFF) as u8);
        Port::<u8>::new(LBA_MID).write(((lba >> 8) & 0xFF) as u8);
        Port::<u8>::new(LBA_HI).write(((lba >> 16) & 0xFF) as u8);
        Port::<u8>::new(STATUS_CMD).write(0x30); // WRITE SECTORS

        if !wait_drq() {
            return false;
        }
        let mut data = Port::<u16>::new(DATA);
        for i in 0..256 {
            let w = (buf[i * 2] as u16) | ((buf[i * 2 + 1] as u16) << 8);
            data.write(w);
        }
        Port::<u8>::new(STATUS_CMD).write(0xE7); // CACHE FLUSH
    }
    wait_not_busy()
}
