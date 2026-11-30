use alloc::vec::Vec;
use x86_64::instructions::port::Port;

const PCI_CONFIG_ADDR: u16 = 0xCF8;
const PCI_CONFIG_DATA: u16 = 0xCFC;

#[derive(Clone, Copy, Debug)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
    pub prog_if: u8,
    pub header_type: u8,
    #[allow(dead_code)]
    pub irq_line: u8,
}

fn config_address(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    0x8000_0000
        | ((bus as u32) << 16)
        | (((device & 0x1F) as u32) << 11)
        | (((function & 0x07) as u32) << 8)
        | ((offset & 0xFC) as u32)
}

pub fn read_u32(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    unsafe {
        let mut addr = Port::<u32>::new(PCI_CONFIG_ADDR);
        let mut data = Port::<u32>::new(PCI_CONFIG_DATA);
        addr.write(config_address(bus, device, function, offset));
        data.read()
    }
}

pub fn write_u32(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    unsafe {
        let mut addr = Port::<u32>::new(PCI_CONFIG_ADDR);
        let mut data = Port::<u32>::new(PCI_CONFIG_DATA);
        addr.write(config_address(bus, device, function, offset));
        data.write(value);
    }
}

impl PciDevice {
    /// Read BAR `index` (0..=5). For 64-bit MMIO BARs, combines BAR[index] and BAR[index+1].
    pub fn read_bar_mmio(&self, index: u8) -> Option<u64> {
        if index > 5 {
            return None;
        }
        let offset = 0x10 + index * 4;
        let lo = read_u32(self.bus, self.device, self.function, offset);
        if lo == 0 || (lo & 1) != 0 {
            // Bit 0 == 1 means I/O space BAR, not MMIO
            return None;
        }
        let mem_type = (lo >> 1) & 0x3;
        let base_lo = (lo & !0xF) as u64;
        if mem_type == 0x2 && index < 5 {
            let hi = read_u32(self.bus, self.device, self.function, offset + 4) as u64;
            Some((hi << 32) | base_lo)
        } else {
            Some(base_lo)
        }
    }

    /// Enable PCI Memory Space (bit 1) and Bus Master DMA (bit 2) in the PCI Command register.
    pub fn enable_bus_master_and_mmio(&self) {
        let cmd_status = read_u32(self.bus, self.device, self.function, 0x04);
        let new_val = (cmd_status & 0x0000_FFFF) | (1 << 1) | (1 << 2);
        write_u32(self.bus, self.device, self.function, 0x04, new_val);
    }

    /// Read an I/O-space BAR `index` (0..=5). Returns the 16-bit I/O port base.
    pub fn read_bar_io(&self, index: u8) -> Option<u16> {
        if index > 5 {
            return None;
        }
        let offset = 0x10 + index * 4;
        let lo = read_u32(self.bus, self.device, self.function, offset);
        if lo == 0 || (lo & 1) == 0 {
            return None;
        }
        Some((lo & 0xFFFC) as u16)
    }

    /// Enable PCI I/O Space (bit 0) and Bus Master DMA (bit 2) in the PCI Command register.
    pub fn enable_bus_master_and_io(&self) {
        let cmd_status = read_u32(self.bus, self.device, self.function, 0x04);
        let new_val = (cmd_status & 0x0000_FFFF) | (1 << 0) | (1 << 2);
        write_u32(self.bus, self.device, self.function, 0x04, new_val);
    }

    pub fn class_name(&self) -> &'static str {
        match (self.class_code, self.subclass, self.prog_if) {
            (0x01, 0x01, _) => "IDE Controller",
            (0x01, 0x06, 0x01) => "SATA AHCI Controller",
            (0x01, 0x06, _) => "SATA Controller",
            (0x01, 0x08, _) => "NVMe Controller",
            (0x01, _, _) => "Mass Storage",
            (0x02, 0x00, _) => "Ethernet Controller",
            (0x02, 0x80, _) => "Wireless/Network",
            (0x02, _, _) => "Network Controller",
            (0x03, 0x00, _) => "VGA Compatible GPU",
            (0x03, _, _) => "Display Controller",
            (0x04, 0x03, _) => "HD Audio Controller",
            (0x04, _, _) => "Multimedia Device",
            (0x06, 0x00, _) => "Host Bridge",
            (0x06, 0x01, _) => "ISA Bridge",
            (0x06, 0x04, _) => "PCI-to-PCI Bridge",
            (0x06, 0x80, _) => "Other Bridge",
            (0x06, _, _) => "Bridge Device",
            (0x0C, 0x03, 0x00) => "USB UHCI Controller",
            (0x0C, 0x03, 0x10) => "USB OHCI Controller",
            (0x0C, 0x03, 0x20) => "USB EHCI (2.0)",
            (0x0C, 0x03, 0x30) => "USB xHCI (3.0)",
            (0x0C, 0x05, _) => "SMBus Controller",
            (0x0C, _, _) => "Serial Bus Controller",
            _ => "PCI Device",
        }
    }
}

fn probe_function(bus: u8, device: u8, function: u8) -> Option<PciDevice> {
    let reg0 = read_u32(bus, device, function, 0x00);
    let vendor_id = (reg0 & 0xFFFF) as u16;
    if vendor_id == 0xFFFF {
        return None;
    }
    let device_id = ((reg0 >> 16) & 0xFFFF) as u16;
    let reg2 = read_u32(bus, device, function, 0x08);
    let prog_if = ((reg2 >> 8) & 0xFF) as u8;
    let subclass = ((reg2 >> 16) & 0xFF) as u8;
    let class_code = ((reg2 >> 24) & 0xFF) as u8;
    let reg3 = read_u32(bus, device, function, 0x0C);
    let header_type = ((reg3 >> 16) & 0xFF) as u8;
    let regf = read_u32(bus, device, function, 0x3C);
    let irq_line = (regf & 0xFF) as u8;

    Some(PciDevice {
        bus,
        device,
        function,
        vendor_id,
        device_id,
        class_code,
        subclass,
        prog_if,
        header_type,
        irq_line,
    })
}

/// Scan PCI buses 0..=255 for attached devices.
pub fn scan() -> Vec<PciDevice> {
    let mut devices = Vec::new();
    for bus in 0u16..=255 {
        for dev in 0u8..32 {
            if let Some(d0) = probe_function(bus as u8, dev, 0) {
                let multi = (d0.header_type & 0x80) != 0;
                devices.push(d0);
                if multi {
                    for func in 1u8..8 {
                        if let Some(df) = probe_function(bus as u8, dev, func) {
                            devices.push(df);
                        }
                    }
                }
            }
        }
    }
    devices
}
