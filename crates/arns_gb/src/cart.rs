//! Game Boy Cartridge & Memory Bank Controllers (ROM-Only, MBC1, MBC3, MBC5) + Battery SRAM.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MbcType {
    RomOnly,
    Mbc1,
    Mbc3,
    Mbc5,
}

impl MbcType {
    pub fn name(self) -> &'static str {
        match self {
            MbcType::RomOnly => "ROM",
            MbcType::Mbc1 => "MBC1",
            MbcType::Mbc3 => "MBC3",
            MbcType::Mbc5 => "MBC5",
        }
    }
}

pub struct Cartridge {
    pub rom: Vec<u8>,
    pub ram: Vec<u8>,
    pub mbc: MbcType,
    pub has_battery: bool,
    pub cgb_mode: bool,
    pub title: String,
    rom_banks: usize,
    ram_banks: usize,
    // MBC state
    ram_enabled: bool,
    rom_bank: usize,
    ram_bank: usize,
    banking_mode: u8, // MBC1: 0 = ROM mode, 1 = RAM/upper-ROM mode
    mbc1_high: usize, // MBC1 2-bit upper register
    rtc_reg: u8,      // MBC3 RTC register select (0x08..=0x0C)
    pub ram_dirty: bool,
}

/// Compact MBC + SRAM snapshot (excludes immutable ROM bytes).
#[derive(Clone)]
pub struct CartState {
    pub ram: Vec<u8>,
    pub ram_enabled: bool,
    pub rom_bank: usize,
    pub ram_bank: usize,
    pub banking_mode: u8,
    pub mbc1_high: usize,
    pub rtc_reg: u8,
}

impl Cartridge {
    pub fn snapshot(&self) -> CartState {
        CartState {
            ram: self.ram.clone(),
            ram_enabled: self.ram_enabled,
            rom_bank: self.rom_bank,
            ram_bank: self.ram_bank,
            banking_mode: self.banking_mode,
            mbc1_high: self.mbc1_high,
            rtc_reg: self.rtc_reg,
        }
    }

    pub fn restore(&mut self, s: &CartState) {
        if self.ram.len() == s.ram.len() {
            self.ram.copy_from_slice(&s.ram);
        }
        self.ram_enabled = s.ram_enabled;
        self.rom_bank = s.rom_bank;
        self.ram_bank = s.ram_bank;
        self.banking_mode = s.banking_mode;
        self.mbc1_high = s.mbc1_high;
        self.rtc_reg = s.rtc_reg;
        self.ram_dirty = true;
    }

    pub fn new(mut rom: Vec<u8>, saved_ram: Option<&[u8]>) -> Result<Self, &'static str> {
        if rom.len() < 0x150 {
            return Err("ROM too small (< 336 bytes)");
        }
        // Pad to at least 32 KiB
        if rom.len() < 0x8000 {
            rom.resize(0x8000, 0xFF);
        }

        // CGB flag at 0x0143: 0x80 = Dual DMG/CGB, 0xC0 = CGB-only
        let cgb_flag = rom[0x0143];
        let cgb_mode = (cgb_flag & 0x80) != 0;

        // Parse ASCII cartridge title (0x0134..=0x0142 on CGB, 0x0134..=0x0143 on DMG)
        let title_end = if cgb_mode { 0x0142 } else { 0x0143 };
        let mut title = String::new();
        for &b in &rom[0x0134..=title_end] {
            if b == 0 {
                break;
            }
            if b.is_ascii_graphic() || b == b' ' {
                title.push(b as char);
            }
        }
        let title = String::from(title.trim());

        let cart_type = rom[0x0147];
        let (mbc, has_battery) = match cart_type {
            0x00 | 0x08 | 0x09 => (MbcType::RomOnly, cart_type == 0x09),
            0x01 | 0x02 | 0x03 => (MbcType::Mbc1, cart_type == 0x03),
            0x0F | 0x10 | 0x11 | 0x12 | 0x13 => (
                MbcType::Mbc3,
                matches!(cart_type, 0x0F | 0x10 | 0x13),
            ),
            0x19 | 0x1A | 0x1B | 0x1C | 0x1D | 0x1E => (
                MbcType::Mbc5,
                matches!(cart_type, 0x1B | 0x1E),
            ),
            _ => (MbcType::Mbc1, false), // Graceful fallback for exotic mappers
        };

        let rom_banks = (rom.len() / 0x4000).max(2);
        let ram_size = match rom[0x0149] {
            0x01 => 2 * 1024,
            0x02 => 8 * 1024,
            0x03 => 32 * 1024,
            0x04 => 128 * 1024,
            0x05 => 64 * 1024,
            _ => {
                if has_battery {
                    8 * 1024
                } else {
                    0
                }
            }
        };
        let ram_banks = (ram_size / 0x2000).max(if ram_size > 0 { 1 } else { 0 });
        let mut ram = vec![0u8; ram_size];
        if let Some(sav) = saved_ram {
            let n = sav.len().min(ram.len());
            ram[..n].copy_from_slice(&sav[..n]);
        }

        Ok(Self {
            rom,
            ram,
            mbc,
            has_battery,
            cgb_mode,
            title,
            rom_banks,
            ram_banks,
            ram_enabled: false,
            rom_bank: 1,
            ram_bank: 0,
            banking_mode: 0,
            mbc1_high: 0,
            rtc_reg: 0,
            ram_dirty: false,
        })
    }

    #[inline]
    pub fn read_rom(&self, addr: u16) -> u8 {
        let a = addr as usize;
        if a < 0x4000 {
            let bank0 = match self.mbc {
                MbcType::Mbc1 if self.banking_mode == 1 => (self.mbc1_high << 5) % self.rom_banks,
                _ => 0,
            };
            let idx = bank0 * 0x4000 + a;
            self.rom.get(idx).copied().unwrap_or(0xFF)
        } else {
            let bank = match self.mbc {
                MbcType::RomOnly => 1,
                MbcType::Mbc1 => {
                    let b = ((self.mbc1_high << 5) | (self.rom_bank & 0x1F)) % self.rom_banks;
                    if b == 0 { 1 } else { b }
                }
                MbcType::Mbc3 => {
                    let mask = if self.rom_banks > 128 { 0xFF } else { 0x7F };
                    let b = (self.rom_bank & mask) % self.rom_banks;
                    if b == 0 { 1 } else { b }
                }
                MbcType::Mbc5 => self.rom_bank % self.rom_banks,
            };
            let idx = bank * 0x4000 + (a - 0x4000);
            self.rom.get(idx).copied().unwrap_or(0xFF)
        }
    }

    #[inline]
    pub fn write_rom(&mut self, addr: u16, val: u8) {
        match self.mbc {
            MbcType::RomOnly => {}
            MbcType::Mbc1 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = (val & 0x0F) == 0x0A,
                0x2000..=0x3FFF => {
                    let mut b = (val & 0x1F) as usize;
                    if b == 0 {
                        b = 1;
                    }
                    self.rom_bank = b;
                }
                0x4000..=0x5FFF => {
                    self.mbc1_high = (val & 0x03) as usize;
                }
                0x6000..=0x7FFF => {
                    self.banking_mode = val & 0x01;
                }
                _ => {}
            },
            MbcType::Mbc3 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = (val & 0x0F) == 0x0A,
                0x2000..=0x3FFF => {
                    let mask = if self.rom_banks > 128 { 0xFF } else { 0x7F };
                    let mut b = (val & mask) as usize;
                    if b == 0 {
                        b = 1;
                    }
                    self.rom_bank = b;
                }
                0x4000..=0x5FFF => {
                    if val <= 0x07 {
                        self.ram_bank = val as usize;
                        self.rtc_reg = 0;
                    } else if (0x08..=0x0C).contains(&val) {
                        self.rtc_reg = val;
                    }
                }
                0x6000..=0x7FFF => {} // RTC latch (no-op stub)
                _ => {}
            },
            MbcType::Mbc5 => match addr {
                0x0000..=0x1FFF => self.ram_enabled = (val & 0x0F) == 0x0A,
                0x2000..=0x2FFF => {
                    self.rom_bank = (self.rom_bank & 0x100) | (val as usize);
                }
                0x3000..=0x3FFF => {
                    self.rom_bank = (self.rom_bank & 0x0FF) | (((val & 1) as usize) << 8);
                }
                0x4000..=0x5FFF => {
                    self.ram_bank = (val & 0x0F) as usize;
                }
                _ => {}
            },
        }
    }

    #[inline]
    pub fn read_ram(&self, addr: u16) -> u8 {
        if !self.ram_enabled {
            return 0xFF;
        }
        if self.mbc == MbcType::Mbc3 && self.rtc_reg >= 0x08 {
            return 0; // RTC register stub
        }
        if self.ram.is_empty() {
            return 0xFF;
        }
        let bank = match self.mbc {
            MbcType::Mbc1 if self.banking_mode == 1 => self.mbc1_high % self.ram_banks.max(1),
            MbcType::Mbc1 => 0,
            _ => self.ram_bank % self.ram_banks.max(1),
        };
        let idx = (bank * 0x2000 + (addr as usize - 0xA000)) % self.ram.len();
        self.ram[idx]
    }

    #[inline]
    pub fn write_ram(&mut self, addr: u16, val: u8) {
        if !self.ram_enabled || self.ram.is_empty() {
            return;
        }
        if self.mbc == MbcType::Mbc3 && self.rtc_reg >= 0x08 {
            return;
        }
        let bank = match self.mbc {
            MbcType::Mbc1 if self.banking_mode == 1 => self.mbc1_high % self.ram_banks.max(1),
            MbcType::Mbc1 => 0,
            _ => self.ram_bank % self.ram_banks.max(1),
        };
        let idx = (bank * 0x2000 + (addr as usize - 0xA000)) % self.ram.len();
        self.ram[idx] = val;
        self.ram_dirty = true;
    }
}
