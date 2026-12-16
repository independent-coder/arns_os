//! 4-Channel Game Boy APU (CH1 Pulse+Sweep, CH2 Pulse, CH3 Wave, CH4 LFSR Noise) -> 48 kHz Stereo i16.

use alloc::vec::Vec;

const DUTY_TABLE: [[u8; 8]; 4] = [
    [0, 0, 0, 0, 0, 0, 0, 1], // 12.5%
    [1, 0, 0, 0, 0, 0, 0, 1], // 25%
    [1, 0, 0, 0, 0, 1, 1, 1], // 50%
    [0, 1, 1, 1, 1, 1, 1, 0], // 75%
];

const CPU_HZ: u64 = 4_194_304;
const SAMPLE_RATE: u64 = 48_000;

struct PulseChannel {
    enabled: bool,
    dac: bool,
    duty: u8,
    duty_pos: usize,
    freq: u16,
    timer: i32,
    length: u16,
    length_en: bool,
    vol: u8,
    env_init: u8,
    env_add: bool,
    env_period: u8,
    env_timer: u8,
    // Sweep (CH1 only)
    sweep_period: u8,
    sweep_neg: bool,
    sweep_shift: u8,
    sweep_timer: u8,
    sweep_shadow: u16,
    sweep_en: bool,
}

impl PulseChannel {
    const fn new() -> Self {
        Self {
            enabled: false,
            dac: false,
            duty: 0,
            duty_pos: 0,
            freq: 0,
            timer: 0,
            length: 0,
            length_en: false,
            vol: 0,
            env_init: 0,
            env_add: false,
            env_period: 0,
            env_timer: 0,
            sweep_period: 0,
            sweep_neg: false,
            sweep_shift: 0,
            sweep_timer: 0,
            sweep_shadow: 0,
            sweep_en: false,
        }
    }

    fn trigger(&mut self, with_sweep: bool) {
        self.enabled = self.dac;
        if self.length == 0 {
            self.length = 64;
        }
        self.timer = ((2048 - self.freq as i32) * 4).max(4);
        self.vol = self.env_init;
        self.env_timer = if self.env_period == 0 { 8 } else { self.env_period };
        if with_sweep {
            self.sweep_shadow = self.freq;
            self.sweep_timer = if self.sweep_period == 0 { 8 } else { self.sweep_period };
            self.sweep_en = self.sweep_period > 0 || self.sweep_shift > 0;
            if self.sweep_shift > 0 && self.calc_sweep_freq() > 2047 {
                self.enabled = false;
            }
        }
    }

    fn calc_sweep_freq(&self) -> u16 {
        let delta = self.sweep_shadow >> self.sweep_shift;
        if self.sweep_neg {
            self.sweep_shadow.wrapping_sub(delta)
        } else {
            self.sweep_shadow.wrapping_add(delta)
        }
    }

    fn tick_sweep(&mut self) {
        if self.sweep_timer > 0 {
            self.sweep_timer -= 1;
        }
        if self.sweep_timer == 0 {
            self.sweep_timer = if self.sweep_period == 0 { 8 } else { self.sweep_period };
            if self.sweep_en && self.sweep_period > 0 {
                let nf = self.calc_sweep_freq();
                if nf > 2047 {
                    self.enabled = false;
                } else if self.sweep_shift > 0 {
                    self.freq = nf;
                    self.sweep_shadow = nf;
                    if self.calc_sweep_freq() > 2047 {
                        self.enabled = false;
                    }
                }
            }
        }
    }

    fn tick_length(&mut self) {
        if self.length_en && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }

    fn tick_envelope(&mut self) {
        if self.env_period == 0 {
            return;
        }
        if self.env_timer > 0 {
            self.env_timer -= 1;
        }
        if self.env_timer == 0 {
            self.env_timer = self.env_period;
            if self.env_add && self.vol < 15 {
                self.vol += 1;
            } else if !self.env_add && self.vol > 0 {
                self.vol -= 1;
            }
        }
    }

    #[inline]
    fn tick(&mut self, cycles: i32) {
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += ((2048 - self.freq as i32) * 4).max(4);
            self.duty_pos = (self.duty_pos + 1) & 7;
        }
    }

    #[inline]
    fn sample(&self) -> i32 {
        if !self.enabled || !self.dac {
            return 0;
        }
        let bit = DUTY_TABLE[(self.duty & 3) as usize][self.duty_pos];
        if bit != 0 { self.vol as i32 } else { -(self.vol as i32) }
    }
}

struct WaveChannel {
    enabled: bool,
    dac: bool,
    freq: u16,
    timer: i32,
    pos: usize,
    length: u16,
    length_en: bool,
    vol_code: u8,
    ram: [u8; 16],
}

impl WaveChannel {
    const fn new() -> Self {
        Self {
            enabled: false,
            dac: false,
            freq: 0,
            timer: 0,
            pos: 0,
            length: 0,
            length_en: false,
            vol_code: 0,
            ram: [0; 16],
        }
    }

    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length == 0 {
            self.length = 256;
        }
        self.pos = 0;
        self.timer = ((2048 - self.freq as i32) * 2).max(2);
    }

    fn tick_length(&mut self) {
        if self.length_en && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }

    #[inline]
    fn tick(&mut self, cycles: i32) {
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += ((2048 - self.freq as i32) * 2).max(2);
            self.pos = (self.pos + 1) & 31;
        }
    }

    #[inline]
    fn sample(&self) -> i32 {
        if !self.enabled || !self.dac || self.vol_code == 0 {
            return 0;
        }
        let byte = self.ram[self.pos >> 1];
        let nib = if (self.pos & 1) == 0 { byte >> 4 } else { byte & 0x0F };
        let shifted = match self.vol_code {
            1 => nib,
            2 => nib >> 1,
            3 => nib >> 2,
            _ => 0,
        };
        (shifted as i32) * 2 - 15
    }
}

struct NoiseChannel {
    enabled: bool,
    dac: bool,
    length: u16,
    length_en: bool,
    vol: u8,
    env_init: u8,
    env_add: bool,
    env_period: u8,
    env_timer: u8,
    clock_shift: u8,
    width_7bit: bool,
    divisor_code: u8,
    timer: i32,
    lfsr: u16,
}

impl NoiseChannel {
    const fn new() -> Self {
        Self {
            enabled: false,
            dac: false,
            length: 0,
            length_en: false,
            vol: 0,
            env_init: 0,
            env_add: false,
            env_period: 0,
            env_timer: 0,
            clock_shift: 0,
            width_7bit: false,
            divisor_code: 0,
            timer: 0,
            lfsr: 0x7FFF,
        }
    }

    #[inline]
    fn period(&self) -> i32 {
        let base = match self.divisor_code {
            0 => 8,
            d => (d as i32) * 16,
        };
        (base << (self.clock_shift.min(13) as i32)).max(8)
    }

    fn trigger(&mut self) {
        self.enabled = self.dac;
        if self.length == 0 {
            self.length = 64;
        }
        self.vol = self.env_init;
        self.env_timer = if self.env_period == 0 { 8 } else { self.env_period };
        self.lfsr = 0x7FFF;
        self.timer = self.period();
    }

    fn tick_length(&mut self) {
        if self.length_en && self.length > 0 {
            self.length -= 1;
            if self.length == 0 {
                self.enabled = false;
            }
        }
    }

    fn tick_envelope(&mut self) {
        if self.env_period == 0 {
            return;
        }
        if self.env_timer > 0 {
            self.env_timer -= 1;
        }
        if self.env_timer == 0 {
            self.env_timer = self.env_period;
            if self.env_add && self.vol < 15 {
                self.vol += 1;
            } else if !self.env_add && self.vol > 0 {
                self.vol -= 1;
            }
        }
    }

    #[inline]
    fn tick(&mut self, cycles: i32) {
        self.timer -= cycles;
        while self.timer <= 0 {
            self.timer += self.period();
            let xor_bit = (self.lfsr & 1) ^ ((self.lfsr >> 1) & 1);
            self.lfsr = (self.lfsr >> 1) | (xor_bit << 14);
            if self.width_7bit {
                self.lfsr = (self.lfsr & !(1 << 6)) | (xor_bit << 6);
            }
        }
    }

    #[inline]
    fn sample(&self) -> i32 {
        if !self.enabled || !self.dac {
            return 0;
        }
        if (self.lfsr & 1) == 0 { self.vol as i32 } else { -(self.vol as i32) }
    }
}

pub struct Apu {
    pub master_en: bool,
    nr50: u8,
    nr51: u8,
    regs: [u8; 0x30],
    ch1: PulseChannel,
    ch2: PulseChannel,
    ch3: WaveChannel,
    ch4: NoiseChannel,
    frame_seq_cycles: u32,
    frame_seq_step: u8,
    sample_accum: u64,
    pub samples: Vec<i16>,
}

impl Apu {
    pub fn new() -> Self {
        Self {
            master_en: true,
            nr50: 0x77,
            nr51: 0xF3,
            regs: [0; 0x30],
            ch1: PulseChannel::new(),
            ch2: PulseChannel::new(),
            ch3: WaveChannel::new(),
            ch4: NoiseChannel::new(),
            frame_seq_cycles: 0,
            frame_seq_step: 0,
            sample_accum: 0,
            samples: Vec::with_capacity(2048),
        }
    }

    pub fn read(&self, addr: u16) -> u8 {
        match addr {
            0xFF24 => self.nr50,
            0xFF25 => self.nr51,
            0xFF26 => {
                let mut v = if self.master_en { 0x80 } else { 0x00 } | 0x70;
                if self.ch1.enabled { v |= 1; }
                if self.ch2.enabled { v |= 2; }
                if self.ch3.enabled { v |= 4; }
                if self.ch4.enabled { v |= 8; }
                v
            }
            0xFF30..=0xFF3F => self.ch3.ram[(addr - 0xFF30) as usize],
            0xFF10..=0xFF2F => self.regs[(addr - 0xFF10) as usize],
            _ => 0xFF,
        }
    }

    pub fn write(&mut self, addr: u16, val: u8) {
        if addr >= 0xFF30 && addr <= 0xFF3F {
            self.ch3.ram[(addr - 0xFF30) as usize] = val;
            return;
        }
        if addr == 0xFF26 {
            let en = (val & 0x80) != 0;
            if !en {
                self.master_en = false;
                self.ch1 = PulseChannel::new();
                self.ch2 = PulseChannel::new();
                self.ch3.enabled = false;
                self.ch4 = NoiseChannel::new();
                self.nr50 = 0;
                self.nr51 = 0;
            } else if !self.master_en {
                self.master_en = true;
                self.frame_seq_step = 0;
            }
            return;
        }
        if !self.master_en {
            return;
        }
        if (0xFF10..=0xFF2F).contains(&addr) {
            self.regs[(addr - 0xFF10) as usize] = val;
        }
        match addr {
            // CH1
            0xFF10 => {
                self.ch1.sweep_period = (val >> 4) & 7;
                self.ch1.sweep_neg = (val & 8) != 0;
                self.ch1.sweep_shift = val & 7;
            }
            0xFF11 => {
                self.ch1.duty = val >> 6;
                self.ch1.length = 64 - (val & 0x3F) as u16;
            }
            0xFF12 => {
                self.ch1.env_init = val >> 4;
                self.ch1.env_add = (val & 8) != 0;
                self.ch1.env_period = val & 7;
                self.ch1.dac = (val & 0xF8) != 0;
                if !self.ch1.dac { self.ch1.enabled = false; }
            }
            0xFF13 => self.ch1.freq = (self.ch1.freq & 0x700) | (val as u16),
            0xFF14 => {
                self.ch1.freq = (self.ch1.freq & 0x0FF) | (((val & 7) as u16) << 8);
                self.ch1.length_en = (val & 0x40) != 0;
                if (val & 0x80) != 0 { self.ch1.trigger(true); }
            }
            // CH2
            0xFF16 => {
                self.ch2.duty = val >> 6;
                self.ch2.length = 64 - (val & 0x3F) as u16;
            }
            0xFF17 => {
                self.ch2.env_init = val >> 4;
                self.ch2.env_add = (val & 8) != 0;
                self.ch2.env_period = val & 7;
                self.ch2.dac = (val & 0xF8) != 0;
                if !self.ch2.dac { self.ch2.enabled = false; }
            }
            0xFF18 => self.ch2.freq = (self.ch2.freq & 0x700) | (val as u16),
            0xFF19 => {
                self.ch2.freq = (self.ch2.freq & 0x0FF) | (((val & 7) as u16) << 8);
                self.ch2.length_en = (val & 0x40) != 0;
                if (val & 0x80) != 0 { self.ch2.trigger(false); }
            }
            // CH3
            0xFF1A => {
                self.ch3.dac = (val & 0x80) != 0;
                if !self.ch3.dac { self.ch3.enabled = false; }
            }
            0xFF1B => self.ch3.length = 256 - (val as u16),
            0xFF1C => self.ch3.vol_code = (val >> 5) & 3,
            0xFF1D => self.ch3.freq = (self.ch3.freq & 0x700) | (val as u16),
            0xFF1E => {
                self.ch3.freq = (self.ch3.freq & 0x0FF) | (((val & 7) as u16) << 8);
                self.ch3.length_en = (val & 0x40) != 0;
                if (val & 0x80) != 0 { self.ch3.trigger(); }
            }
            // CH4
            0xFF20 => self.ch4.length = 64 - (val & 0x3F) as u16,
            0xFF21 => {
                self.ch4.env_init = val >> 4;
                self.ch4.env_add = (val & 8) != 0;
                self.ch4.env_period = val & 7;
                self.ch4.dac = (val & 0xF8) != 0;
                if !self.ch4.dac { self.ch4.enabled = false; }
            }
            0xFF22 => {
                self.ch4.clock_shift = val >> 4;
                self.ch4.width_7bit = (val & 8) != 0;
                self.ch4.divisor_code = val & 7;
            }
            0xFF23 => {
                self.ch4.length_en = (val & 0x40) != 0;
                if (val & 0x80) != 0 { self.ch4.trigger(); }
            }
            // Control
            0xFF24 => self.nr50 = val,
            0xFF25 => self.nr51 = val,
            _ => {}
        }
    }

    pub fn step(&mut self, cycles: u32) {
        if self.master_en {
            let c = cycles as i32;
            self.ch1.tick(c);
            self.ch2.tick(c);
            self.ch3.tick(c);
            self.ch4.tick(c);

            // 512 Hz Frame Sequencer (every 8192 T-cycles)
            self.frame_seq_cycles += cycles;
            while self.frame_seq_cycles >= 8192 {
                self.frame_seq_cycles -= 8192;
                match self.frame_seq_step {
                    0 | 4 => {
                        self.ch1.tick_length();
                        self.ch2.tick_length();
                        self.ch3.tick_length();
                        self.ch4.tick_length();
                    }
                    2 | 6 => {
                        self.ch1.tick_length();
                        self.ch2.tick_length();
                        self.ch3.tick_length();
                        self.ch4.tick_length();
                        self.ch1.tick_sweep();
                    }
                    7 => {
                        self.ch1.tick_envelope();
                        self.ch2.tick_envelope();
                        self.ch4.tick_envelope();
                    }
                    _ => {}
                }
                self.frame_seq_step = (self.frame_seq_step + 1) & 7;
            }
        }

        // Downsample to 48 kHz stereo
        self.sample_accum += (cycles as u64) * SAMPLE_RATE;
        while self.sample_accum >= CPU_HZ {
            self.sample_accum -= CPU_HZ;
            if !self.master_en {
                self.samples.push(0);
                self.samples.push(0);
                continue;
            }
            let s1 = self.ch1.sample();
            let s2 = self.ch2.sample();
            let s3 = self.ch3.sample();
            let s4 = self.ch4.sample();

            let mut left = 0i32;
            let mut right = 0i32;
            if (self.nr51 & 0x10) != 0 { left += s1; }
            if (self.nr51 & 0x20) != 0 { left += s2; }
            if (self.nr51 & 0x40) != 0 { left += s3; }
            if (self.nr51 & 0x80) != 0 { left += s4; }
            if (self.nr51 & 0x01) != 0 { right += s1; }
            if (self.nr51 & 0x02) != 0 { right += s2; }
            if (self.nr51 & 0x04) != 0 { right += s3; }
            if (self.nr51 & 0x08) != 0 { right += s4; }

            let lvol = (((self.nr50 >> 4) & 7) + 1) as i32;
            let rvol = ((self.nr50 & 7) + 1) as i32;
            let l = (left * lvol * 40).clamp(-32767, 32767) as i16;
            let r = (right * rvol * 40).clamp(-32767, 32767) as i16;
            self.samples.push(l);
            self.samples.push(r);
        }
    }
}
