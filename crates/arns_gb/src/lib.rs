//! **ArnsGB** — 100% Pure-Rust `#![no_std]` Game Boy (DMG) Emulator Crate.
//!
//! Includes Sharp SM83 CPU (all 512 opcodes), scanline PPU (BG/Window/40 Sprites),
//! 4-channel 48 kHz Stereo APU, and ROM-Only / MBC1 / MBC3 / MBC5 cartridges with `.sav` SRAM.

#![no_std]

extern crate alloc;

pub mod apu;
pub mod bus;
pub mod cart;
pub mod cpu;
pub mod ppu;

use alloc::vec::Vec;

pub use bus::Button;
pub use cart::{Cartridge, MbcType};
pub use ppu::{PALETTES, Palette, SCREEN_H, SCREEN_W};

#[derive(Clone)]
pub struct SaveState {
    pub cpu: cpu::Cpu,
    pub bus: bus::BusState,
}

pub struct GameBoy {
    pub cpu: cpu::Cpu,
    pub bus: bus::Bus,
}

impl GameBoy {
    pub fn save_state(&self) -> SaveState {
        SaveState {
            cpu: self.cpu.clone(),
            bus: self.bus.snapshot(),
        }
    }

    pub fn load_state(&mut self, st: &SaveState) {
        self.cpu = st.cpu.clone();
        self.bus.restore(&st.bus);
    }

    pub fn rom_bytes_len(&self) -> usize {
        self.bus.cart.rom.len()
    }

    pub fn new(rom: Vec<u8>, saved_ram: Option<&[u8]>) -> Result<Self, &'static str> {
        let cart = Cartridge::new(rom, saved_ram)?;
        Ok(Self {
            cpu: cpu::Cpu::new(),
            bus: bus::Bus::new(cart),
        })
    }

    /// Run one full Game Boy video frame (~70,224 T-cycles, ~59.73 FPS).
    pub fn step_frame(&mut self) {
        self.bus.ppu.frame_ready = false;
        let mut cycles = 0u32;
        while cycles < 70_224 {
            let c = self.cpu.step(&mut self.bus);
            self.bus.tick(c);
            cycles += c;
            if self.bus.ppu.frame_ready {
                break;
            }
        }
    }

    #[inline]
    pub fn set_button(&mut self, btn: Button, pressed: bool) {
        self.bus.set_button(btn, pressed);
    }

    #[inline]
    pub fn framebuffer(&self) -> &[u8; SCREEN_W * SCREEN_H] {
        &self.bus.ppu.fb
    }

    #[inline]
    pub fn take_audio_samples(&mut self) -> Vec<i16> {
        core::mem::take(&mut self.bus.apu.samples)
    }

    #[inline]
    pub fn title(&self) -> &str {
        &self.bus.cart.title
    }

    #[inline]
    pub fn mbc_name(&self) -> &'static str {
        self.bus.cart.mbc.name()
    }

    #[inline]
    pub fn has_battery(&self) -> bool {
        self.bus.cart.has_battery
    }

    #[inline]
    pub fn save_ram(&self) -> &[u8] {
        &self.bus.cart.ram
    }

    #[inline]
    pub fn take_ram_dirty(&mut self) -> bool {
        let d = self.bus.cart.ram_dirty;
        self.bus.cart.ram_dirty = false;
        d
    }
}
