//! Game Boy / Game Boy Color (DMG/CGB) Memory Bus, 32 KiB Banked WRAM,
//! Timers (DIV/TIMA/TMA/TAC), Joypad Matrix, OAM DMA, GDMA/HDMA & Double-Speed Switch.

use alloc::vec;
use alloc::vec::Vec;

use crate::apu::Apu;
use crate::cart::Cartridge;
use crate::ppu::Ppu;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Right,
    Left,
    Up,
    Down,
    A,
    B,
    Select,
    Start,
}

pub struct Bus {
    pub cart: Cartridge,
    pub ppu: Ppu,
    pub apu: Apu,
    pub cgb_mode: bool,
    /// 32 KiB WRAM (8 banks of 4 KiB on CGB; banks 0..=1 used on DMG).
    pub wram: Vec<u8>,
    pub wram_bank: u8, // SVBK (0xFF70): 1..=7
    pub hram: [u8; 0x7F],
    pub ie: u8,
    pub iflag: u8,
    // Joypad: active-low bits (0 = pressed, 1 = released)
    joyp_sel: u8,
    dpad_bits: u8,   // bit0=Right, 1=Left, 2=Up, 3=Down
    action_bits: u8, // bit0=A, 1=B, 2=Select, 3=Start
    // Timer
    div_counter: u16,
    tima: u8,
    tma: u8,
    tac: u8,
    // Serial stub
    sb: u8,
    sc: u8,
    // CGB Double-Speed (KEY1, 0xFF4D)
    pub double_speed: bool,
    speed_prepare: bool,
    // CGB VRAM DMA (HDMA1..HDMA5, 0xFF51..=0xFF55)
    hdma_src: u16,
    hdma_dst: u16,
    hdma_blocks: u8, // remaining 16-byte blocks (1..=128)
    hdma_active: bool,
    // CGB IR & undocumented R/W registers
    rp: u8,
    undoc_ff72: u8,
    undoc_ff73: u8,
    undoc_ff74: u8,
    undoc_ff75: u8,
}

#[derive(Clone)]
pub struct BusState {
    pub cart: crate::cart::CartState,
    pub ppu: Ppu,
    pub wram: Vec<u8>,
    pub wram_bank: u8,
    pub hram: [u8; 0x7F],
    pub ie: u8,
    pub iflag: u8,
    pub joyp_sel: u8,
    pub div_counter: u16,
    pub tima: u8,
    pub tma: u8,
    pub tac: u8,
    pub sb: u8,
    pub sc: u8,
    pub double_speed: bool,
    pub speed_prepare: bool,
    pub hdma_src: u16,
    pub hdma_dst: u16,
    pub hdma_blocks: u8,
    pub hdma_active: bool,
    pub rp: u8,
    pub undoc_ff72: u8,
    pub undoc_ff73: u8,
    pub undoc_ff74: u8,
    pub undoc_ff75: u8,
}

impl Bus {
    pub fn snapshot(&self) -> BusState {
        BusState {
            cart: self.cart.snapshot(),
            ppu: self.ppu.clone(),
            wram: self.wram.clone(),
            wram_bank: self.wram_bank,
            hram: self.hram,
            ie: self.ie,
            iflag: self.iflag,
            joyp_sel: self.joyp_sel,
            div_counter: self.div_counter,
            tima: self.tima,
            tma: self.tma,
            tac: self.tac,
            sb: self.sb,
            sc: self.sc,
            double_speed: self.double_speed,
            speed_prepare: self.speed_prepare,
            hdma_src: self.hdma_src,
            hdma_dst: self.hdma_dst,
            hdma_blocks: self.hdma_blocks,
            hdma_active: self.hdma_active,
            rp: self.rp,
            undoc_ff72: self.undoc_ff72,
            undoc_ff73: self.undoc_ff73,
            undoc_ff74: self.undoc_ff74,
            undoc_ff75: self.undoc_ff75,
        }
    }

    pub fn restore(&mut self, s: &BusState) {
        self.cart.restore(&s.cart);
        self.ppu = s.ppu.clone();
        if self.wram.len() == s.wram.len() {
            self.wram.copy_from_slice(&s.wram);
        }
        self.wram_bank = s.wram_bank;
        self.hram = s.hram;
        self.ie = s.ie;
        self.iflag = s.iflag;
        self.joyp_sel = s.joyp_sel;
        self.div_counter = s.div_counter;
        self.tima = s.tima;
        self.tma = s.tma;
        self.tac = s.tac;
        self.sb = s.sb;
        self.sc = s.sc;
        self.double_speed = s.double_speed;
        self.speed_prepare = s.speed_prepare;
        self.hdma_src = s.hdma_src;
        self.hdma_dst = s.hdma_dst;
        self.hdma_blocks = s.hdma_blocks;
        self.hdma_active = s.hdma_active;
        self.rp = s.rp;
        self.undoc_ff72 = s.undoc_ff72;
        self.undoc_ff73 = s.undoc_ff73;
        self.undoc_ff74 = s.undoc_ff74;
        self.undoc_ff75 = s.undoc_ff75;
    }

    pub fn new(cart: Cartridge) -> Self {
        let cgb_mode = cart.cgb_mode;
        Self {
            cart,
            ppu: Ppu::new(cgb_mode),
            apu: Apu::new(),
            cgb_mode,
            wram: vec![0u8; 0x8000],
            wram_bank: 1,
            hram: [0; 0x7F],
            ie: 0,
            iflag: 0xE1,
            joyp_sel: 0x30,
            dpad_bits: 0x0F,
            action_bits: 0x0F,
            div_counter: 0xABCC,
            tima: 0,
            tma: 0,
            tac: 0,
            sb: 0,
            sc: 0,
            double_speed: false,
            speed_prepare: false,
            hdma_src: 0,
            hdma_dst: 0x8000,
            hdma_blocks: 0,
            hdma_active: false,
            rp: 0x02,
            undoc_ff72: 0,
            undoc_ff73: 0,
            undoc_ff74: 0,
            undoc_ff75: 0,
        }
    }

    /// Execute CGB double-speed switch when `STOP` is executed with KEY1 bit 0 set.
    pub fn perform_speed_switch(&mut self) {
        if self.cgb_mode && self.speed_prepare {
            self.double_speed = !self.double_speed;
            self.speed_prepare = false;
            self.div_counter = 0;
        }
    }

    pub fn set_button(&mut self, btn: Button, pressed: bool) {
        let (target, bit) = match btn {
            Button::Right => (&mut self.dpad_bits, 0),
            Button::Left => (&mut self.dpad_bits, 1),
            Button::Up => (&mut self.dpad_bits, 2),
            Button::Down => (&mut self.dpad_bits, 3),
            Button::A => (&mut self.action_bits, 0),
            Button::B => (&mut self.action_bits, 1),
            Button::Select => (&mut self.action_bits, 2),
            Button::Start => (&mut self.action_bits, 3),
        };
        let was_released = (*target & (1 << bit)) != 0;
        if pressed {
            *target &= !(1 << bit);
            if was_released {
                self.iflag |= 0x10; // Joypad IRQ
            }
        } else {
            *target |= 1 << bit;
        }
    }

    #[inline]
    fn read_joyp(&self) -> u8 {
        let mut lo = 0x0Fu8;
        if (self.joyp_sel & 0x10) == 0 {
            lo &= self.dpad_bits;
        }
        if (self.joyp_sel & 0x20) == 0 {
            lo &= self.action_bits;
        }
        0xC0 | (self.joyp_sel & 0x30) | lo
    }

    #[inline]
    fn active_wram_bank(&self) -> usize {
        if self.cgb_mode {
            let b = (self.wram_bank & 0x07) as usize;
            if b == 0 { 1 } else { b }
        } else {
            1
        }
    }

    #[inline]
    fn copy_hdma_block(&mut self) {
        let src = self.hdma_src & 0xFFF0;
        let dst = 0x8000 | (self.hdma_dst & 0x1FF0);
        for i in 0..16u16 {
            let b = self.read8(src.wrapping_add(i));
            self.ppu.write_vram(dst.wrapping_add(i), b);
        }
        self.hdma_src = src.wrapping_add(16);
        self.hdma_dst = 0x8000 | (dst.wrapping_add(16) & 0x1FFF);
    }

    pub fn read8(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.cart.read_rom(addr),
            0x8000..=0x9FFF => self.ppu.read_vram(addr),
            0xA000..=0xBFFF => self.cart.read_ram(addr),
            0xC000..=0xCFFF => self.wram[(addr - 0xC000) as usize],
            0xD000..=0xDFFF => {
                let bank = self.active_wram_bank();
                self.wram[bank * 0x1000 + (addr - 0xD000) as usize]
            }
            0xE000..=0xEFFF => self.wram[(addr - 0xE000) as usize],
            0xF000..=0xFDFF => {
                let bank = self.active_wram_bank();
                self.wram[bank * 0x1000 + (addr - 0xF000) as usize]
            }
            0xFE00..=0xFE9F => self.ppu.oam[(addr - 0xFE00) as usize],
            0xFEA0..=0xFEFF => 0xFF,
            0xFF00 => self.read_joyp(),
            0xFF01 => self.sb,
            0xFF02 => self.sc | 0x7E,
            0xFF04 => (self.div_counter >> 8) as u8,
            0xFF05 => self.tima,
            0xFF06 => self.tma,
            0xFF07 => self.tac | 0xF8,
            0xFF0F => self.iflag | 0xE0,
            0xFF10..=0xFF3F => self.apu.read(addr),
            0xFF40 => self.ppu.lcdc,
            0xFF41 => self.ppu.stat | 0x80,
            0xFF42 => self.ppu.scy,
            0xFF43 => self.ppu.scx,
            0xFF44 => self.ppu.ly,
            0xFF45 => self.ppu.lyc,
            0xFF46 => 0xFF,
            0xFF47 => self.ppu.bgp,
            0xFF48 => self.ppu.obp0,
            0xFF49 => self.ppu.obp1,
            0xFF4A => self.ppu.wy,
            0xFF4B => self.ppu.wx,
            // CGB registers
            0xFF4D if self.cgb_mode => {
                0x7E | (if self.double_speed { 0x80 } else { 0 }) | (if self.speed_prepare { 0x01 } else { 0 })
            }
            0xFF4F if self.cgb_mode => (self.ppu.vram_bank & 1) | 0xFE,
            0xFF55 if self.cgb_mode => {
                if self.hdma_active {
                    self.hdma_blocks.saturating_sub(1) & 0x7F
                } else {
                    0xFF
                }
            }
            0xFF56 if self.cgb_mode => (self.rp & 0xC1) | 0x3E,
            0xFF68 if self.cgb_mode => self.ppu.bcps | 0x40,
            0xFF69 if self.cgb_mode => self.ppu.read_bcpd(),
            0xFF6A if self.cgb_mode => self.ppu.ocps | 0x40,
            0xFF6B if self.cgb_mode => self.ppu.read_ocpd(),
            0xFF6C if self.cgb_mode => (self.ppu.opri & 1) | 0xFE,
            0xFF70 if self.cgb_mode => (self.wram_bank & 0x07) | 0xF8,
            0xFF72 if self.cgb_mode => self.undoc_ff72,
            0xFF73 if self.cgb_mode => self.undoc_ff73,
            0xFF74 if self.cgb_mode => self.undoc_ff74,
            0xFF75 if self.cgb_mode => (self.undoc_ff75 & 0x70) | 0x8F,
            0xFF76 | 0xFF77 if self.cgb_mode => 0x00,
            0xFF80..=0xFFFE => self.hram[(addr - 0xFF80) as usize],
            0xFFFF => self.ie,
            _ => 0xFF,
        }
    }

    pub fn write8(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x7FFF => self.cart.write_rom(addr, val),
            0x8000..=0x9FFF => self.ppu.write_vram(addr, val),
            0xA000..=0xBFFF => self.cart.write_ram(addr, val),
            0xC000..=0xCFFF => self.wram[(addr - 0xC000) as usize] = val,
            0xD000..=0xDFFF => {
                let bank = self.active_wram_bank();
                self.wram[bank * 0x1000 + (addr - 0xD000) as usize] = val;
            }
            0xE000..=0xEFFF => self.wram[(addr - 0xE000) as usize] = val,
            0xF000..=0xFDFF => {
                let bank = self.active_wram_bank();
                self.wram[bank * 0x1000 + (addr - 0xF000) as usize] = val;
            }
            0xFE00..=0xFE9F => self.ppu.oam[(addr - 0xFE00) as usize] = val,
            0xFEA0..=0xFEFF => {}
            0xFF00 => self.joyp_sel = val & 0x30,
            0xFF01 => self.sb = val,
            0xFF02 => {
                self.sc = val;
                if (val & 0x81) == 0x81 {
                    // Instant serial disconnect complete
                    self.sc &= 0x7F;
                    self.sb = 0xFF;
                    self.iflag |= 0x08;
                }
            }
            0xFF04 => self.div_counter = 0,
            0xFF05 => self.tima = val,
            0xFF06 => self.tma = val,
            0xFF07 => self.tac = val & 0x07,
            0xFF0F => self.iflag = (val & 0x1F) | 0xE0,
            0xFF10..=0xFF3F => self.apu.write(addr, val),
            0xFF40 => self.ppu.lcdc = val,
            0xFF41 => self.ppu.stat = (self.ppu.stat & 0x07) | (val & 0x78) | 0x80,
            0xFF42 => self.ppu.scy = val,
            0xFF43 => self.ppu.scx = val,
            0xFF44 => {}
            0xFF45 => self.ppu.lyc = val,
            0xFF46 => {
                // OAM DMA transfer (160 bytes from `val << 8`)
                let base = (val as u16) << 8;
                for i in 0..0xA0u16 {
                    let b = self.read8(base.wrapping_add(i));
                    self.ppu.oam[i as usize] = b;
                }
            }
            0xFF47 => self.ppu.bgp = val,
            0xFF48 => self.ppu.obp0 = val,
            0xFF49 => self.ppu.obp1 = val,
            0xFF4A => self.ppu.wy = val,
            0xFF4B => self.ppu.wx = val,
            // CGB registers
            0xFF4D if self.cgb_mode => {
                self.speed_prepare = (val & 0x01) != 0;
            }
            0xFF4F if self.cgb_mode => {
                self.ppu.vram_bank = val & 0x01;
            }
            0xFF51 if self.cgb_mode => {
                self.hdma_src = (self.hdma_src & 0x00F0) | ((val as u16) << 8);
            }
            0xFF52 if self.cgb_mode => {
                self.hdma_src = (self.hdma_src & 0xFF00) | ((val as u16) & 0x00F0);
            }
            0xFF53 if self.cgb_mode => {
                self.hdma_dst = 0x8000 | (self.hdma_dst & 0x00F0) | (((val as u16) & 0x1F) << 8);
            }
            0xFF54 if self.cgb_mode => {
                self.hdma_dst = 0x8000 | (self.hdma_dst & 0x1F00) | ((val as u16) & 0x00F0);
            }
            0xFF55 if self.cgb_mode => {
                let is_hblank_mode = (val & 0x80) != 0;
                if self.hdma_active && !is_hblank_mode {
                    // Cancel active HBlank DMA
                    self.hdma_active = false;
                } else {
                    let blocks = (val & 0x7F) + 1;
                    if is_hblank_mode {
                        self.hdma_blocks = blocks;
                        self.hdma_active = true;
                    } else {
                        // General-Purpose DMA: transfer all blocks immediately
                        for _ in 0..blocks {
                            self.copy_hdma_block();
                        }
                        self.hdma_blocks = 0;
                        self.hdma_active = false;
                    }
                }
            }
            0xFF56 if self.cgb_mode => {
                self.rp = (val & 0xC1) | 0x02;
            }
            0xFF68 if self.cgb_mode => self.ppu.bcps = val & 0xBF,
            0xFF69 if self.cgb_mode => self.ppu.write_bcpd(val),
            0xFF6A if self.cgb_mode => self.ppu.ocps = val & 0xBF,
            0xFF6B if self.cgb_mode => self.ppu.write_ocpd(val),
            0xFF6C if self.cgb_mode => self.ppu.opri = val & 0x01,
            0xFF70 if self.cgb_mode => {
                let b = val & 0x07;
                self.wram_bank = if b == 0 { 1 } else { b };
            }
            0xFF72 if self.cgb_mode => self.undoc_ff72 = val,
            0xFF73 if self.cgb_mode => self.undoc_ff73 = val,
            0xFF74 if self.cgb_mode => self.undoc_ff74 = val,
            0xFF75 if self.cgb_mode => self.undoc_ff75 = val & 0x70,
            0xFF80..=0xFFFE => self.hram[(addr - 0xFF80) as usize] = val,
            0xFFFF => self.ie = val,
            _ => {}
        }
    }

    pub fn read16(&self, addr: u16) -> u16 {
        let lo = self.read8(addr) as u16;
        let hi = self.read8(addr.wrapping_add(1)) as u16;
        (hi << 8) | lo
    }

    pub fn write16(&mut self, addr: u16, val: u16) {
        self.write8(addr, (val & 0xFF) as u8);
        self.write8(addr.wrapping_add(1), (val >> 8) as u8);
    }

    /// Advance Timer (at CPU clock), PPU & APU (at base 4.19 MHz clock).
    /// Returns base (4.19 MHz) T-cycles elapsed.
    pub fn tick(&mut self, cpu_cycles: u32) -> u32 {
        // Timer runs at CPU speed (doubles in CGB double-speed mode)
        let tac_en = (self.tac & 0x04) != 0;
        let bit_mask: u16 = match self.tac & 0x03 {
            0 => 1 << 9, // 4096 Hz (1024 T-cycles)
            1 => 1 << 3, // 262144 Hz (16 T-cycles)
            2 => 1 << 5, // 65536 Hz (64 T-cycles)
            _ => 1 << 7, // 16384 Hz (256 T-cycles)
        };
        let old_div = self.div_counter;
        self.div_counter = self.div_counter.wrapping_add(cpu_cycles as u16);
        if tac_en {
            let period = (bit_mask as u32) * 2;
            let ticks = ((old_div as u32 & (period - 1)) + cpu_cycles) / period;
            for _ in 0..ticks {
                let (next, ov) = self.tima.overflowing_add(1);
                if ov {
                    self.tima = self.tma;
                    self.iflag |= 0x04; // Timer IRQ
                } else {
                    self.tima = next;
                }
            }
        }

        // PPU and APU always run at base 4.19 MHz speed
        let base_cycles = if self.double_speed { cpu_cycles >> 1 } else { cpu_cycles };

        let ppu_irq = self.ppu.step(base_cycles);
        if ppu_irq != 0 {
            self.iflag |= ppu_irq;
        }

        // Trigger 16-byte HBlank DMA block when entering HBlank on a visible scanline
        if self.hdma_active && self.ppu.entered_hblank {
            self.copy_hdma_block();
            self.hdma_blocks = self.hdma_blocks.saturating_sub(1);
            if self.hdma_blocks == 0 {
                self.hdma_active = false;
            }
        }

        self.apu.step(base_cycles);
        base_cycles
    }
}
