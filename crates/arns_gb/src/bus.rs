//! Game Boy 64 KiB Memory Bus, Timers (DIV/TIMA/TMA/TAC), Joypad Matrix & OAM DMA.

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
    pub wram: [u8; 0x2000],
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
}

#[derive(Clone)]
pub struct BusState {
    pub cart: crate::cart::CartState,
    pub ppu: Ppu,
    pub wram: [u8; 0x2000],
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
}

impl Bus {
    pub fn snapshot(&self) -> BusState {
        BusState {
            cart: self.cart.snapshot(),
            ppu: self.ppu.clone(),
            wram: self.wram,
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
        }
    }

    pub fn restore(&mut self, s: &BusState) {
        self.cart.restore(&s.cart);
        self.ppu = s.ppu.clone();
        self.wram = s.wram;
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
    }

    pub fn new(cart: Cartridge) -> Self {
        Self {
            cart,
            ppu: Ppu::new(),
            apu: Apu::new(),
            wram: [0; 0x2000],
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

    pub fn read8(&self, addr: u16) -> u8 {
        match addr {
            0x0000..=0x7FFF => self.cart.read_rom(addr),
            0x8000..=0x9FFF => self.ppu.vram[(addr - 0x8000) as usize],
            0xA000..=0xBFFF => self.cart.read_ram(addr),
            0xC000..=0xDFFF => self.wram[(addr - 0xC000) as usize],
            0xE000..=0xFDFF => self.wram[(addr - 0xE000) as usize],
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
            0xFF80..=0xFFFE => self.hram[(addr - 0xFF80) as usize],
            0xFFFF => self.ie,
            _ => 0xFF,
        }
    }

    pub fn write8(&mut self, addr: u16, val: u8) {
        match addr {
            0x0000..=0x7FFF => self.cart.write_rom(addr, val),
            0x8000..=0x9FFF => self.ppu.vram[(addr - 0x8000) as usize] = val,
            0xA000..=0xBFFF => self.cart.write_ram(addr, val),
            0xC000..=0xDFFF => self.wram[(addr - 0xC000) as usize] = val,
            0xE000..=0xFDFF => self.wram[(addr - 0xE000) as usize] = val,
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

    /// Advance Timer, PPU, and APU by `cycles` T-cycles.
    pub fn tick(&mut self, cycles: u32) {
        // Timer (falling-edge bit detection on div_counter)
        let tac_en = (self.tac & 0x04) != 0;
        let bit_mask: u16 = match self.tac & 0x03 {
            0 => 1 << 9, // 4096 Hz (1024 T-cycles)
            1 => 1 << 3, // 262144 Hz (16 T-cycles)
            2 => 1 << 5, // 65536 Hz (64 T-cycles)
            _ => 1 << 7, // 16384 Hz (256 T-cycles)
        };
        let old_div = self.div_counter;
        self.div_counter = self.div_counter.wrapping_add(cycles as u16);
        if tac_en {
            let period = (bit_mask as u32) * 2;
            let ticks = ((old_div as u32 & (period - 1)) + cycles) / period;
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

        // PPU
        let ppu_irq = self.ppu.step(cycles);
        if ppu_irq != 0 {
            self.iflag |= ppu_irq;
        }

        // APU
        self.apu.step(cycles);
    }
}
