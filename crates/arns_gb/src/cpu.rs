//! Sharp SM83 (Game Boy DMG) 8-bit CPU — full 256 primary + 256 CB opcode implementation.

use crate::bus::Bus;

const FLAG_Z: u8 = 0x80;
const FLAG_N: u8 = 0x40;
const FLAG_H: u8 = 0x20;
const FLAG_C: u8 = 0x10;

#[derive(Clone)]
pub struct Cpu {
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub sp: u16,
    pub pc: u16,
    pub ime: bool,
    pub ime_delay: bool,
    pub halted: bool,
}

impl Cpu {
    /// Post-boot DMG or CGB hardware state (starts directly at cartridge entry `0x0100`).
    pub fn new(cgb_mode: bool) -> Self {
        if cgb_mode {
            Self {
                a: 0x11,
                f: 0x80,
                b: 0x00,
                c: 0x00,
                d: 0xFF,
                e: 0x56,
                h: 0x00,
                l: 0x0D,
                sp: 0xFFFE,
                pc: 0x0100,
                ime: false,
                ime_delay: false,
                halted: false,
            }
        } else {
            Self {
                a: 0x01,
                f: 0xB0,
                b: 0x00,
                c: 0x13,
                d: 0x00,
                e: 0xD8,
                h: 0x01,
                l: 0x4D,
                sp: 0xFFFE,
                pc: 0x0100,
                ime: false,
                ime_delay: false,
                halted: false,
            }
        }
    }

    #[inline] fn af(&self) -> u16 { ((self.a as u16) << 8) | (self.f as u16 & 0xF0) }
    #[inline] fn bc(&self) -> u16 { ((self.b as u16) << 8) | (self.c as u16) }
    #[inline] fn de(&self) -> u16 { ((self.d as u16) << 8) | (self.e as u16) }
    #[inline] fn hl(&self) -> u16 { ((self.h as u16) << 8) | (self.l as u16) }
    #[inline] fn set_af(&mut self, v: u16) { self.a = (v >> 8) as u8; self.f = (v as u8) & 0xF0; }
    #[inline] fn set_bc(&mut self, v: u16) { self.b = (v >> 8) as u8; self.c = v as u8; }
    #[inline] fn set_de(&mut self, v: u16) { self.d = (v >> 8) as u8; self.e = v as u8; }
    #[inline] fn set_hl(&mut self, v: u16) { self.h = (v >> 8) as u8; self.l = v as u8; }

    #[inline] fn flag_z(&self) -> bool { (self.f & FLAG_Z) != 0 }
    #[inline] fn flag_n(&self) -> bool { (self.f & FLAG_N) != 0 }
    #[inline] fn flag_h(&self) -> bool { (self.f & FLAG_H) != 0 }
    #[inline] fn flag_c(&self) -> bool { (self.f & FLAG_C) != 0 }
    #[inline] fn set_flags(&mut self, z: bool, n: bool, h: bool, c: bool) {
        self.f = (if z { FLAG_Z } else { 0 })
            | (if n { FLAG_N } else { 0 })
            | (if h { FLAG_H } else { 0 })
            | (if c { FLAG_C } else { 0 });
    }

    #[inline]
    fn fetch8(&mut self, bus: &Bus) -> u8 {
        let v = bus.read8(self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn fetch16(&mut self, bus: &Bus) -> u16 {
        let lo = self.fetch8(bus) as u16;
        let hi = self.fetch8(bus) as u16;
        (hi << 8) | lo
    }

    #[inline]
    fn push16(&mut self, bus: &mut Bus, v: u16) {
        self.sp = self.sp.wrapping_sub(2);
        bus.write16(self.sp, v);
    }

    #[inline]
    fn pop16(&mut self, bus: &Bus) -> u16 {
        let v = bus.read16(self.sp);
        self.sp = self.sp.wrapping_add(2);
        v
    }

    #[inline]
    fn get_r8(&self, bus: &Bus, idx: u8) -> u8 {
        match idx & 7 {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            6 => bus.read8(self.hl()),
            _ => self.a,
        }
    }

    #[inline]
    fn set_r8(&mut self, bus: &mut Bus, idx: u8, val: u8) {
        match idx & 7 {
            0 => self.b = val,
            1 => self.c = val,
            2 => self.d = val,
            3 => self.e = val,
            4 => self.h = val,
            5 => self.l = val,
            6 => bus.write8(self.hl(), val),
            _ => self.a = val,
        }
    }

    #[inline]
    fn alu_add(&mut self, val: u8, carry: bool) {
        let c = if carry && self.flag_c() { 1u8 } else { 0u8 };
        let res = self.a.wrapping_add(val).wrapping_add(c);
        let h = ((self.a & 0x0F) + (val & 0x0F) + c) > 0x0F;
        let cy = (self.a as u16) + (val as u16) + (c as u16) > 0xFF;
        self.a = res;
        self.set_flags(res == 0, false, h, cy);
    }

    #[inline]
    fn alu_sub(&mut self, val: u8, carry: bool) {
        let c = if carry && self.flag_c() { 1u8 } else { 0u8 };
        let res = self.a.wrapping_sub(val).wrapping_sub(c);
        let h = (self.a & 0x0F) < ((val & 0x0F) + c);
        let cy = (self.a as u16) < ((val as u16) + (c as u16));
        self.a = res;
        self.set_flags(res == 0, true, h, cy);
    }

    #[inline]
    fn alu_cp(&mut self, val: u8) {
        let res = self.a.wrapping_sub(val);
        let h = (self.a & 0x0F) < (val & 0x0F);
        let cy = self.a < val;
        self.set_flags(res == 0, true, h, cy);
    }

    #[inline]
    fn alu_inc(&mut self, v: u8) -> u8 {
        let r = v.wrapping_add(1);
        self.set_flags(r == 0, false, (v & 0x0F) == 0x0F, self.flag_c());
        r
    }

    #[inline]
    fn alu_dec(&mut self, v: u8) -> u8 {
        let r = v.wrapping_sub(1);
        self.set_flags(r == 0, true, (v & 0x0F) == 0x00, self.flag_c());
        r
    }

    #[inline]
    fn alu_add_hl(&mut self, val: u16) {
        let hl = self.hl();
        let res = hl.wrapping_add(val);
        let h = ((hl & 0x0FFF) + (val & 0x0FFF)) > 0x0FFF;
        let c = (hl as u32) + (val as u32) > 0xFFFF;
        self.set_hl(res);
        self.set_flags(self.flag_z(), false, h, c);
    }

    #[inline]
    fn add_sp_i8(&mut self, off: i8) -> u16 {
        let u = off as u8 as u16;
        let sp = self.sp;
        let h = ((sp & 0x0F) + (u & 0x0F)) > 0x0F;
        let c = ((sp & 0xFF) + (u & 0xFF)) > 0xFF;
        self.set_flags(false, false, h, c);
        sp.wrapping_add(off as i16 as u16)
    }

    /// Execute one SM83 instruction (or service a pending interrupt) and return T-cycles elapsed.
    pub fn step(&mut self, bus: &mut Bus) -> u32 {
        // Check pending interrupts
        let pending = bus.ie & bus.iflag & 0x1F;
        if pending != 0 {
            self.halted = false;
            if self.ime {
                let bit = pending.trailing_zeros() as u8;
                bus.iflag &= !(1 << bit);
                self.ime = false;
                self.ime_delay = false;
                let pc = self.pc;
                self.push16(bus, pc);
                self.pc = 0x0040 + (bit as u16) * 8;
                return 20;
            }
        }

        if self.halted {
            return 4;
        }

        let enable_ime_after = self.ime_delay;
        self.ime_delay = false;

        let op = self.fetch8(bus);
        let cycles = self.exec_op(bus, op);

        if enable_ime_after {
            self.ime = true;
        }
        cycles
    }

    fn exec_op(&mut self, bus: &mut Bus, op: u8) -> u32 {
        match op {
            0x00 => 4, // NOP
            0x01 => { let v = self.fetch16(bus); self.set_bc(v); 12 }
            0x02 => { bus.write8(self.bc(), self.a); 8 }
            0x03 => { self.set_bc(self.bc().wrapping_add(1)); 8 }
            0x04 => { self.b = self.alu_inc(self.b); 4 }
            0x05 => { self.b = self.alu_dec(self.b); 4 }
            0x06 => { self.b = self.fetch8(bus); 8 }
            0x07 => { // RLCA
                let c = (self.a & 0x80) != 0;
                self.a = self.a.rotate_left(1);
                self.set_flags(false, false, false, c);
                4
            }
            0x08 => { let a = self.fetch16(bus); bus.write16(a, self.sp); 20 }
            0x09 => { self.alu_add_hl(self.bc()); 8 }
            0x0A => { self.a = bus.read8(self.bc()); 8 }
            0x0B => { self.set_bc(self.bc().wrapping_sub(1)); 8 }
            0x0C => { self.c = self.alu_inc(self.c); 4 }
            0x0D => { self.c = self.alu_dec(self.c); 4 }
            0x0E => { self.c = self.fetch8(bus); 8 }
            0x0F => { // RRCA
                let c = (self.a & 0x01) != 0;
                self.a = self.a.rotate_right(1);
                self.set_flags(false, false, false, c);
                4
            }
            0x10 => { // STOP (CGB double-speed switch if KEY1 bit 0 armed)
                let _ = self.fetch8(bus);
                bus.perform_speed_switch();
                4
            }
            0x11 => { let v = self.fetch16(bus); self.set_de(v); 12 }
            0x12 => { bus.write8(self.de(), self.a); 8 }
            0x13 => { self.set_de(self.de().wrapping_add(1)); 8 }
            0x14 => { self.d = self.alu_inc(self.d); 4 }
            0x15 => { self.d = self.alu_dec(self.d); 4 }
            0x16 => { self.d = self.fetch8(bus); 8 }
            0x17 => { // RLA
                let old_c = if self.flag_c() { 1 } else { 0 };
                let c = (self.a & 0x80) != 0;
                self.a = (self.a << 1) | old_c;
                self.set_flags(false, false, false, c);
                4
            }
            0x18 => { let off = self.fetch8(bus) as i8; self.pc = self.pc.wrapping_add(off as i16 as u16); 12 }
            0x19 => { self.alu_add_hl(self.de()); 8 }
            0x1A => { self.a = bus.read8(self.de()); 8 }
            0x1B => { self.set_de(self.de().wrapping_sub(1)); 8 }
            0x1C => { self.e = self.alu_inc(self.e); 4 }
            0x1D => { self.e = self.alu_dec(self.e); 4 }
            0x1E => { self.e = self.fetch8(bus); 8 }
            0x1F => { // RRA
                let old_c = if self.flag_c() { 0x80 } else { 0 };
                let c = (self.a & 0x01) != 0;
                self.a = (self.a >> 1) | old_c;
                self.set_flags(false, false, false, c);
                4
            }
            0x20 => { let off = self.fetch8(bus) as i8; if !self.flag_z() { self.pc = self.pc.wrapping_add(off as i16 as u16); 12 } else { 8 } }
            0x21 => { let v = self.fetch16(bus); self.set_hl(v); 12 }
            0x22 => { let hl = self.hl(); bus.write8(hl, self.a); self.set_hl(hl.wrapping_add(1)); 8 }
            0x23 => { self.set_hl(self.hl().wrapping_add(1)); 8 }
            0x24 => { self.h = self.alu_inc(self.h); 4 }
            0x25 => { self.h = self.alu_dec(self.h); 4 }
            0x26 => { self.h = self.fetch8(bus); 8 }
            0x27 => { // DAA
                let mut a = self.a;
                let mut adj = 0u8;
                let mut c = self.flag_c();
                if !self.flag_n() {
                    if self.flag_h() || (a & 0x0F) > 0x09 { adj |= 0x06; }
                    if c || a > 0x99 { adj |= 0x60; c = true; }
                    a = a.wrapping_add(adj);
                } else {
                    if self.flag_h() { adj |= 0x06; }
                    if c { adj |= 0x60; }
                    a = a.wrapping_sub(adj);
                }
                self.a = a;
                self.set_flags(a == 0, self.flag_n(), false, c);
                4
            }
            0x28 => { let off = self.fetch8(bus) as i8; if self.flag_z() { self.pc = self.pc.wrapping_add(off as i16 as u16); 12 } else { 8 } }
            0x29 => { self.alu_add_hl(self.hl()); 8 }
            0x2A => { let hl = self.hl(); self.a = bus.read8(hl); self.set_hl(hl.wrapping_add(1)); 8 }
            0x2B => { self.set_hl(self.hl().wrapping_sub(1)); 8 }
            0x2C => { self.l = self.alu_inc(self.l); 4 }
            0x2D => { self.l = self.alu_dec(self.l); 4 }
            0x2E => { self.l = self.fetch8(bus); 8 }
            0x2F => { self.a = !self.a; self.set_flags(self.flag_z(), true, true, self.flag_c()); 4 }
            0x30 => { let off = self.fetch8(bus) as i8; if !self.flag_c() { self.pc = self.pc.wrapping_add(off as i16 as u16); 12 } else { 8 } }
            0x31 => { self.sp = self.fetch16(bus); 12 }
            0x32 => { let hl = self.hl(); bus.write8(hl, self.a); self.set_hl(hl.wrapping_sub(1)); 8 }
            0x33 => { self.sp = self.sp.wrapping_add(1); 8 }
            0x34 => { let hl = self.hl(); let v = self.alu_inc(bus.read8(hl)); bus.write8(hl, v); 12 }
            0x35 => { let hl = self.hl(); let v = self.alu_dec(bus.read8(hl)); bus.write8(hl, v); 12 }
            0x36 => { let v = self.fetch8(bus); bus.write8(self.hl(), v); 12 }
            0x37 => { self.set_flags(self.flag_z(), false, false, true); 4 }
            0x38 => { let off = self.fetch8(bus) as i8; if self.flag_c() { self.pc = self.pc.wrapping_add(off as i16 as u16); 12 } else { 8 } }
            0x39 => { self.alu_add_hl(self.sp); 8 }
            0x3A => { let hl = self.hl(); self.a = bus.read8(hl); self.set_hl(hl.wrapping_sub(1)); 8 }
            0x3B => { self.sp = self.sp.wrapping_sub(1); 8 }
            0x3C => { self.a = self.alu_inc(self.a); 4 }
            0x3D => { self.a = self.alu_dec(self.a); 4 }
            0x3E => { self.a = self.fetch8(bus); 8 }
            0x3F => { self.set_flags(self.flag_z(), false, false, !self.flag_c()); 4 }

            // 0x40..=0x7F: LD r8, r8 (except 0x76 = HALT)
            0x76 => { self.halted = true; 4 }
            0x40..=0x7F => {
                let dst = (op >> 3) & 7;
                let src = op & 7;
                let v = self.get_r8(bus, src);
                self.set_r8(bus, dst, v);
                if dst == 6 || src == 6 { 8 } else { 4 }
            }

            // 0x80..=0xBF: ALU A, r8
            0x80..=0xBF => {
                let src = op & 7;
                let v = self.get_r8(bus, src);
                match (op >> 3) & 7 {
                    0 => self.alu_add(v, false),
                    1 => self.alu_add(v, true),
                    2 => self.alu_sub(v, false),
                    3 => self.alu_sub(v, true),
                    4 => { self.a &= v; self.set_flags(self.a == 0, false, true, false); }
                    5 => { self.a ^= v; self.set_flags(self.a == 0, false, false, false); }
                    6 => { self.a |= v; self.set_flags(self.a == 0, false, false, false); }
                    _ => self.alu_cp(v),
                }
                if src == 6 { 8 } else { 4 }
            }

            // 0xC0..=0xFF: Control flow, Stack, Immediate ALU, High RAM
            0xC0 => if !self.flag_z() { self.pc = self.pop16(bus); 20 } else { 8 },
            0xC1 => { let v = self.pop16(bus); self.set_bc(v); 12 }
            0xC2 => { let a = self.fetch16(bus); if !self.flag_z() { self.pc = a; 16 } else { 12 } }
            0xC3 => { self.pc = self.fetch16(bus); 16 }
            0xC4 => { let a = self.fetch16(bus); if !self.flag_z() { let pc = self.pc; self.push16(bus, pc); self.pc = a; 24 } else { 12 } }
            0xC5 => { let v = self.bc(); self.push16(bus, v); 16 }
            0xC6 => { let v = self.fetch8(bus); self.alu_add(v, false); 8 }
            0xC7 => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x00; 16 }
            0xC8 => if self.flag_z() { self.pc = self.pop16(bus); 20 } else { 8 },
            0xC9 => { self.pc = self.pop16(bus); 16 }
            0xCA => { let a = self.fetch16(bus); if self.flag_z() { self.pc = a; 16 } else { 12 } }
            0xCB => { let cb = self.fetch8(bus); self.exec_cb(bus, cb) }
            0xCC => { let a = self.fetch16(bus); if self.flag_z() { let pc = self.pc; self.push16(bus, pc); self.pc = a; 24 } else { 12 } }
            0xCD => { let a = self.fetch16(bus); let pc = self.pc; self.push16(bus, pc); self.pc = a; 24 }
            0xCE => { let v = self.fetch8(bus); self.alu_add(v, true); 8 }
            0xCF => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x08; 16 }

            0xD0 => if !self.flag_c() { self.pc = self.pop16(bus); 20 } else { 8 },
            0xD1 => { let v = self.pop16(bus); self.set_de(v); 12 }
            0xD2 => { let a = self.fetch16(bus); if !self.flag_c() { self.pc = a; 16 } else { 12 } }
            0xD4 => { let a = self.fetch16(bus); if !self.flag_c() { let pc = self.pc; self.push16(bus, pc); self.pc = a; 24 } else { 12 } }
            0xD5 => { let v = self.de(); self.push16(bus, v); 16 }
            0xD6 => { let v = self.fetch8(bus); self.alu_sub(v, false); 8 }
            0xD7 => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x10; 16 }
            0xD8 => if self.flag_c() { self.pc = self.pop16(bus); 20 } else { 8 },
            0xD9 => { self.pc = self.pop16(bus); self.ime = true; 16 } // RETI
            0xDA => { let a = self.fetch16(bus); if self.flag_c() { self.pc = a; 16 } else { 12 } }
            0xDC => { let a = self.fetch16(bus); if self.flag_c() { let pc = self.pc; self.push16(bus, pc); self.pc = a; 24 } else { 12 } }
            0xDE => { let v = self.fetch8(bus); self.alu_sub(v, true); 8 }
            0xDF => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x18; 16 }

            0xE0 => { let n = self.fetch8(bus) as u16; bus.write8(0xFF00 | n, self.a); 12 }
            0xE1 => { let v = self.pop16(bus); self.set_hl(v); 12 }
            0xE2 => { bus.write8(0xFF00 | (self.c as u16), self.a); 8 }
            0xE5 => { let v = self.hl(); self.push16(bus, v); 16 }
            0xE6 => { let v = self.fetch8(bus); self.a &= v; self.set_flags(self.a == 0, false, true, false); 8 }
            0xE7 => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x20; 16 }
            0xE8 => { let off = self.fetch8(bus) as i8; self.sp = self.add_sp_i8(off); 16 }
            0xE9 => { self.pc = self.hl(); 4 }
            0xEA => { let a = self.fetch16(bus); bus.write8(a, self.a); 16 }
            0xEE => { let v = self.fetch8(bus); self.a ^= v; self.set_flags(self.a == 0, false, false, false); 8 }
            0xEF => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x28; 16 }

            0xF0 => { let n = self.fetch8(bus) as u16; self.a = bus.read8(0xFF00 | n); 12 }
            0xF1 => { let v = self.pop16(bus); self.set_af(v); 12 }
            0xF2 => { self.a = bus.read8(0xFF00 | (self.c as u16)); 8 }
            0xF3 => { self.ime = false; self.ime_delay = false; 4 } // DI
            0xF5 => { let v = self.af(); self.push16(bus, v); 16 }
            0xF6 => { let v = self.fetch8(bus); self.a |= v; self.set_flags(self.a == 0, false, false, false); 8 }
            0xF7 => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x30; 16 }
            0xF8 => { let off = self.fetch8(bus) as i8; let r = self.add_sp_i8(off); self.set_hl(r); 12 }
            0xF9 => { self.sp = self.hl(); 8 }
            0xFA => { let a = self.fetch16(bus); self.a = bus.read8(a); 16 }
            0xFB => { self.ime_delay = true; 4 } // EI
            0xFE => { let v = self.fetch8(bus); self.alu_cp(v); 8 }
            0xFF => { let pc = self.pc; self.push16(bus, pc); self.pc = 0x38; 16 }

            // Unused opcodes -> treat as NOP
            _ => 4,
        }
    }

    fn exec_cb(&mut self, bus: &mut Bus, cb: u8) -> u32 {
        let reg = cb & 7;
        let bit = (cb >> 3) & 7;
        let v = self.get_r8(bus, reg);
        let is_hl = reg == 6;

        match cb >> 6 {
            0 => {
                let res = match bit {
                    0 => { // RLC
                        let c = (v & 0x80) != 0;
                        let r = v.rotate_left(1);
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    1 => { // RRC
                        let c = (v & 0x01) != 0;
                        let r = v.rotate_right(1);
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    2 => { // RL
                        let old_c = if self.flag_c() { 1 } else { 0 };
                        let c = (v & 0x80) != 0;
                        let r = (v << 1) | old_c;
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    3 => { // RR
                        let old_c = if self.flag_c() { 0x80 } else { 0 };
                        let c = (v & 0x01) != 0;
                        let r = (v >> 1) | old_c;
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    4 => { // SLA
                        let c = (v & 0x80) != 0;
                        let r = v << 1;
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    5 => { // SRA
                        let c = (v & 0x01) != 0;
                        let r = (v >> 1) | (v & 0x80);
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                    6 => { // SWAP
                        let r = v.rotate_left(4);
                        self.set_flags(r == 0, false, false, false);
                        r
                    }
                    _ => { // SRL
                        let c = (v & 0x01) != 0;
                        let r = v >> 1;
                        self.set_flags(r == 0, false, false, c);
                        r
                    }
                };
                self.set_r8(bus, reg, res);
                if is_hl { 16 } else { 8 }
            }
            1 => { // BIT b, r
                let z = (v & (1 << bit)) == 0;
                self.set_flags(z, false, true, self.flag_c());
                if is_hl { 12 } else { 8 }
            }
            2 => { // RES b, r
                self.set_r8(bus, reg, v & !(1 << bit));
                if is_hl { 16 } else { 8 }
            }
            _ => { // SET b, r
                self.set_r8(bus, reg, v | (1 << bit));
                if is_hl { 16 } else { 8 }
            }
        }
    }
}
