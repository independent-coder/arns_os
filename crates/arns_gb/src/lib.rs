//! **ArnsGB** — 100% Pure-Rust `#![no_std]` Game Boy / Game Boy Color (DMG/CGB) Emulator Crate.
//!
//! Includes Sharp SM83 CPU (all 512 opcodes + CGB 8.38 MHz double-speed mode),
//! scanline DMG/CGB PPU (16 KiB dual-bank VRAM, 15-bit CGB palettes, BG/Window/40 Sprites),
//! 32 KiB banked WRAM, GDMA/HDMA, 4-channel 48 kHz Stereo APU, and ROM/MBC1/MBC3/MBC5 with `.sav` SRAM.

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
        let cgb_mode = cart.cgb_mode;
        Ok(Self {
            cpu: cpu::Cpu::new(cgb_mode),
            bus: bus::Bus::new(cart),
        })
    }

    /// Run one full Game Boy / GBC video frame (~70,224 base T-cycles, ~59.73 FPS).
    pub fn step_frame(&mut self) {
        self.bus.ppu.frame_ready = false;
        let mut base_cycles = 0u32;
        while base_cycles < 70_224 {
            let c = self.cpu.step(&mut self.bus);
            base_cycles += self.bus.tick(c);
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
    pub fn is_cgb(&self) -> bool {
        self.bus.cgb_mode
    }

    #[inline]
    pub fn is_double_speed(&self) -> bool {
        self.bus.double_speed
    }

    /// DMG 2-bit color index framebuffer (`SCREEN_W * SCREEN_H`).
    #[inline]
    pub fn framebuffer(&self) -> &[u8] {
        &self.bus.ppu.fb
    }

    /// CGB 24-bit RGB framebuffer (`0x00RRGGBB`, `SCREEN_W * SCREEN_H`).
    #[inline]
    pub fn framebuffer_rgb(&self) -> &[u32] {
        &self.bus.ppu.fb_rgb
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

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn gameboy_rejects_truncated_rom() {
        assert!(GameBoy::new(vec![0u8; 64], None).is_err());
    }

    #[test]
    fn gameboy_minimal_rom_runs_frame_and_savestate() {
        let mut rom = vec![0u8; 32 * 1024];
        // Minimal valid DMG ROM header (NOP sled)
        rom[0x0147] = 0x00; // ROM ONLY
        rom[0x0148] = 0x00; // 32 KiB
        rom[0x0149] = 0x00; // No RAM
        let mut gb = GameBoy::new(rom, None).expect("valid 32 KiB ROM");
        assert_eq!(gb.rom_bytes_len(), 32 * 1024);
        let snap = gb.save_state();
        gb.step_frame();
        gb.load_state(&snap);
        assert_eq!(gb.cpu.pc, snap.cpu.pc);
    }
}
