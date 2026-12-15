use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use crate::{memory, pci};

pub const BDL_ENTRIES: usize = 32;
pub const BUF_BYTES: usize = 4096;
pub const BUF_SAMPLES: usize = BUF_BYTES / 2;

/// Intel HDA Format: 48 kHz (base 48k, mult 1, div 1), 16-bit PCM, 2 channels (stereo).
/// Bits: [14]=0 (48kHz), [13:11]=0 (x1), [10:8]=0 (/1), [6:4]=001 (16-bit), [3:0]=0001 (2 ch).
const HDA_FMT_48K_16BIT_STEREO: u16 = 0x0011;
const STREAM_TAG: u8 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct HdaBdlEntry {
    addr: u64,
    length: u32,
    ioc: u32,
}

#[derive(Clone, Copy)]
struct DacNode {
    codec: u8,
    nid: u8,
    max_gain: u8,
}

pub struct HdaDevice {
    mmio: *mut u8,
    out_sd_off: usize,
    corb_virt: *mut u32,
    rirb_virt: *mut u64,
    corb_entries: usize,
    rirb_entries: usize,
    corb_wp: u16,
    rirb_rp: u16,
    bdl_phys: u64,
    buf_virt: [*mut i16; BDL_ENTRIES],
    dacs: Vec<DacNode>,
    pub volume_pct: u8,
}

unsafe impl Send for HdaDevice {}

impl HdaDevice {
    #[inline]
    unsafe fn r8(&self, off: usize) -> u8 {
        unsafe { read_volatile(self.mmio.add(off)) }
    }

    #[inline]
    unsafe fn w8(&self, off: usize, val: u8) {
        unsafe { write_volatile(self.mmio.add(off), val) }
    }

    #[inline]
    unsafe fn r16(&self, off: usize) -> u16 {
        unsafe { read_volatile(self.mmio.add(off) as *const u16) }
    }

    #[inline]
    unsafe fn w16(&self, off: usize, val: u16) {
        unsafe { write_volatile(self.mmio.add(off) as *mut u16, val) }
    }

    #[inline]
    unsafe fn r32(&self, off: usize) -> u32 {
        unsafe { read_volatile(self.mmio.add(off) as *const u32) }
    }

    #[inline]
    unsafe fn w32(&self, off: usize, val: u32) {
        unsafe { write_volatile(self.mmio.add(off) as *mut u32, val) }
    }

    /// Send a 12-bit verb + 8-bit payload (or 4-bit verb + 16-bit payload) over CORB/RIRB.
    fn send_verb(&mut self, codec: u8, nid: u8, verb_payload: u32) -> Option<u32> {
        let cmd = ((codec as u32 & 0x0F) << 28)
            | ((nid as u32 & 0xFF) << 20)
            | (verb_payload & 0x000F_FFFF);

        unsafe {
            let next_wp = ((self.corb_wp as usize + 1) % self.corb_entries) as u16;
            write_volatile(self.corb_virt.add(next_wp as usize), cmd);
            core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
            self.corb_wp = next_wp;
            self.w16(0x48, next_wp); // CORBWP

            for _ in 0..200_000 {
                let rirb_wp = self.r16(0x58) & 0x00FF;
                if rirb_wp != self.rirb_rp {
                    self.rirb_rp = ((self.rirb_rp as usize + 1) % self.rirb_entries) as u16;
                    let resp = read_volatile(self.rirb_virt.add(self.rirb_rp as usize));
                    return Some(resp as u32);
                }
                core::hint::spin_loop();
            }
        }
        None
    }

    fn get_param(&mut self, codec: u8, nid: u8, param: u8) -> Option<u32> {
        self.send_verb(codec, nid, 0xF0000 | (param as u32))
    }

    fn configure_codecs(&mut self, statests: u16) -> bool {
        let mut found_output = false;

        for codec in 0u8..15 {
            if (statests & (1 << codec)) == 0 {
                continue;
            }

            let Some(root_nodes) = self.get_param(codec, 0, 0x04) else {
                continue;
            };
            let fg_start = ((root_nodes >> 16) & 0xFF) as u8;
            let fg_count = (root_nodes & 0xFF) as u8;

            for fg_idx in 0..fg_count {
                let fg_nid = fg_start.wrapping_add(fg_idx);
                let Some(fg_type) = self.get_param(codec, fg_nid, 0x05) else {
                    continue;
                };
                // 0x01 = Audio Function Group
                if (fg_type & 0xFF) != 0x01 {
                    continue;
                }

                // Power on AFG (D0)
                let _ = self.send_verb(codec, fg_nid, 0x70500);
                // AFG output amp caps fallback
                let afg_amp_caps = self.get_param(codec, fg_nid, 0x12).unwrap_or(0);
                let afg_max_gain = ((afg_amp_caps >> 8) & 0x7F) as u8;

                let Some(widgets) = self.get_param(codec, fg_nid, 0x04) else {
                    continue;
                };
                let w_start = ((widgets >> 16) & 0xFF) as u8;
                let w_count = (widgets & 0xFF) as u8;

                // Pass 1: record widget types so Mixers only unmute DAC/Mixer paths
                // and EXPLICITLY MUTE analog Mic/Line-In Pin loopback inputs (kills headphone static!).
                let mut w_types = [0xFFu8; 256];
                for w_idx in 0..w_count {
                    let nid = w_start.wrapping_add(w_idx);
                    if let Some(caps) = self.get_param(codec, nid, 0x09) {
                        w_types[nid as usize] = ((caps >> 20) & 0x0F) as u8;
                    }
                }

                for w_idx in 0..w_count {
                    let nid = w_start.wrapping_add(w_idx);
                    let w_type = w_types[nid as usize];
                    if w_type == 0xFF {
                        continue;
                    }

                    match w_type {
                        // Audio Output (DAC)
                        0x0 => {
                            // Power on D0
                            let _ = self.send_verb(codec, nid, 0x70500);
                            // Stream Tag 1, Channel 0
                            let _ = self.send_verb(codec, nid, 0x70600 | ((STREAM_TAG as u32) << 4));
                            // Format: 48 kHz, 16-bit, stereo
                            let _ = self.send_verb(codec, nid, 0x20000 | (HDA_FMT_48K_16BIT_STEREO as u32));

                            let amp_caps = self.get_param(codec, nid, 0x12).unwrap_or(0);
                            // Prefer 0 dB unity offset (bits 6:0) so 100% volume never clips!
                            let mut max_gain = (amp_caps & 0x7F) as u8;
                            if max_gain == 0 {
                                max_gain = ((amp_caps >> 8) & 0x7F) as u8;
                            }
                            if max_gain == 0 {
                                max_gain = afg_max_gain;
                            }
                            if max_gain == 0 {
                                max_gain = 0x3F;
                            }

                            // Unmute output amp at unity (0 dB)
                            let _ = self.send_verb(codec, nid, 0x3B000 | (max_gain as u32));

                            self.dacs.push(DacNode {
                                codec,
                                nid,
                                max_gain,
                            });
                            found_output = true;
                        }
                        // Audio Mixer (0x2) or Audio Selector (0x3)
                        0x2 | 0x3 => {
                            let _ = self.send_verb(codec, nid, 0x70500);
                            // Unmute output amp at 0 dB unity offset
                            let out_caps = self.get_param(codec, nid, 0x12).unwrap_or(0);
                            let out_off = (out_caps & 0x7F) as u32;
                            let out_gain = if out_off > 0 { out_off } else { ((out_caps >> 8) & 0x7F) as u32 };
                            let _ = self.send_verb(codec, nid, 0x3B000 | out_gain);

                            let in_caps = self.get_param(codec, nid, 0x0D).unwrap_or(0);
                            let in_offset = (in_caps & 0x7F) as u32;
                            let conn_param = self.get_param(codec, nid, 0x0E).unwrap_or(0);
                            let long_form = (conn_param & 0x80) != 0;
                            let conn_len = (conn_param & 0x7F).min(16);
                            for idx in 0..conn_len {
                                // Query connected source NID via Get Connection List Entry (0xF02)
                                let src_nid = if long_form {
                                    let entry = self.send_verb(codec, nid, 0xF0200 | (idx & !1)).unwrap_or(0);
                                    ((entry >> ((idx & 1) * 16)) & 0xFF) as usize
                                } else {
                                    let entry = self.send_verb(codec, nid, 0xF0200 | (idx & !3)).unwrap_or(0);
                                    ((entry >> ((idx & 3) * 8)) & 0xFF) as usize
                                };
                                let src_type = w_types[src_nid];
                                if matches!(src_type, 0x0 | 0x2 | 0x3) {
                                    // DAC / Mixer / Selector -> unmute at 0 dB unity
                                    let _ = self.send_verb(codec, nid, 0x37000 | (idx << 8) | in_offset);
                                } else {
                                    // Mic / Line-In / Pin loopback -> MUTE (bit 7 = 0x80)!
                                    let _ = self.send_verb(codec, nid, 0x37080 | (idx << 8));
                                }
                            }
                        }
                        // Pin Complex (0x4)
                        0x4 => {
                            let cfg = self.send_verb(codec, nid, 0xF1C00).unwrap_or(0);
                            let connectivity = (cfg >> 30) & 0x03;
                            let def_dev = (cfg >> 20) & 0x0F;
                            // 0x0 = Line Out, 0x1 = Speaker, 0x2 = HP Out
                            if connectivity != 0x01 && matches!(def_dev, 0x0 | 0x1 | 0x2) {
                                let _ = self.send_verb(codec, nid, 0x70500);
                                // Enable Out (bit 6); also enable HP Amp (bit 7) for HP Out
                                let pin_ctrl = if def_dev == 0x2 { 0xC0 } else { 0x40 };
                                let _ = self.send_verb(codec, nid, 0x70700 | pin_ctrl);
                                // Enable EAPD (bit 1) — essential for internal laptop speakers & HP amps!
                                let _ = self.send_verb(codec, nid, 0x70C02);
                                // Unmute pin output amp at 0 dB unity offset (avoid clipping!)
                                let out_caps = self.get_param(codec, nid, 0x12).unwrap_or(0);
                                let out_off = (out_caps & 0x7F) as u32;
                                let out_gain = if out_off > 0 { out_off } else { ((out_caps >> 8) & 0x7F) as u32 };
                                let _ = self.send_verb(codec, nid, 0x3B000 | out_gain);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        found_output
    }

    pub fn apply_volume(&mut self, pct: u8) {
        let pct = pct.min(100);
        self.volume_pct = pct;
        let dacs = self.dacs.clone();
        for dac in dacs {
            if pct == 0 {
                // Bit 7 = Mute (0x80)
                let _ = self.send_verb(dac.codec, dac.nid, 0x3B080);
            } else {
                let gain = ((pct as u32 * dac.max_gain as u32) / 100) & 0x7F;
                let _ = self.send_verb(dac.codec, dac.nid, 0x3B000 | gain);
            }
        }
    }

    pub fn reset_pcm_out(&mut self) {
        let sd = self.out_sd_off;
        unsafe {
            // Stop stream (clear RUN bit 1)
            let ctl = self.r8(sd);
            self.w8(sd, ctl & !0x02);
            for _ in 0..50_000 {
                if (self.r8(sd) & 0x02) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            // Assert stream reset (SRST bit 0)
            self.w8(sd, 0x01);
            for _ in 0..50_000 {
                if (self.r8(sd) & 0x01) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            // Deassert stream reset
            self.w8(sd, 0x00);
            for _ in 0..50_000 {
                if (self.r8(sd) & 0x01) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            // Clear stream status bits (FIFOE | DESE | BCIS)
            self.w8(sd + 0x03, 0x1C);

            // Program Cyclic Buffer Length, Last Valid Index, Format, and BDL address
            self.w32(sd + 0x08, (BDL_ENTRIES * BUF_BYTES) as u32);
            self.w16(sd + 0x0C, (BDL_ENTRIES - 1) as u16);
            self.w16(sd + 0x12, HDA_FMT_48K_16BIT_STEREO);
            self.w32(sd + 0x18, self.bdl_phys as u32);
            self.w32(sd + 0x1C, (self.bdl_phys >> 32) as u32);

            // Set Stream Tag in SDnCTL[23:20] (byte at sd + 2)
            self.w8(sd + 0x02, STREAM_TAG << 4);
        }

        // Zero all ring buffers so silence plays until filled
        for i in 0..BDL_ENTRIES {
            unsafe {
                core::slice::from_raw_parts_mut(self.buf_virt[i], BUF_SAMPLES).fill(0);
            }
        }
    }

    pub fn start_dma(&mut self) {
        let sd = self.out_sd_off;
        unsafe {
            self.w8(sd + 0x02, STREAM_TAG << 4);
            self.w8(sd, 0x02); // RUN = 1
        }
    }

    pub fn stop_dma(&mut self) {
        let sd = self.out_sd_off;
        unsafe {
            let ctl = self.r8(sd);
            self.w8(sd, ctl & !0x02); // RUN = 0
        }
    }

    pub fn current_index(&self) -> usize {
        let lpib = unsafe { self.r32(self.out_sd_off + 0x04) } as usize;
        (lpib / BUF_BYTES) % BDL_ENTRIES
    }

    pub fn buf_slice_mut(&mut self, idx: usize) -> &mut [i16] {
        unsafe { core::slice::from_raw_parts_mut(self.buf_virt[idx % BDL_ENTRIES], BUF_SAMPLES) }
    }
}

/// Probe PCI for an Intel HD Audio Controller (class 04:03), preferring analog bus-0 controllers over GPU HDMI audio.
pub fn probe() -> Option<HdaDevice> {
    let mut candidates: Vec<pci::PciDevice> = pci::scan()
        .into_iter()
        .filter(|d| d.class_code == 0x04 && d.subclass == 0x03)
        .collect();

    if candidates.is_empty() {
        return None;
    }

    // Prefer onboard motherboard analog HDA (Intel 0x8086 / AMD chipset 0x1022) over
    // GPU HDMI/DisplayPort audio (AMD/ATI GPU 0x1002, NVIDIA GPU 0x10DE — e.g. 01:00.1)!
    candidates.sort_by_key(|d| {
        let tier: u8 = match d.vendor_id {
            0x8086 | 0x1022 => 0, // Onboard Intel PCH / AMD Ryzen Family 17h/19h Azalia (Realtek ALC)
            0x1002 | 0x10DE => 2, // Discrete/iGPU HDMI/DP audio (fallback only)
            _ => 1,
        };
        (tier, d.bus, d.device, d.function)
    });

    for dev in candidates {
        if let Some(hda) = init_controller(dev) {
            return Some(hda);
        }
    }
    None
}

fn init_controller(dev: pci::PciDevice) -> Option<HdaDevice> {
    dev.enable_bus_master_and_mmio();
    // Clear TCSEL (offset 0x44) bits [2:0] to TC0 for clean DMA snooping on Intel/AMD HDA
    let tcsel = pci::read_u32(dev.bus, dev.device, dev.function, 0x44);
    pci::write_u32(dev.bus, dev.device, dev.function, 0x44, tcsel & !0x07);

    let bar0 = dev.read_bar_mmio(0)?;
    let mmio = memory::map_mmio(bar0, 0x4000)?;

    let (corb_phys, corb_virt) = memory::alloc_dma_page()?;
    let (rirb_phys, rirb_virt) = memory::alloc_dma_page()?;
    let (bdl_phys, bdl_virt) = memory::alloc_dma_page()?;

    let mut buf_virt = [core::ptr::null_mut::<i16>(); BDL_ENTRIES];
    let bdl_ptr = bdl_virt as *mut HdaBdlEntry;
    for i in 0..BDL_ENTRIES {
        let (p, v) = memory::alloc_dma_page()?;
        buf_virt[i] = v as *mut i16;
        unsafe {
            write_volatile(
                bdl_ptr.add(i),
                HdaBdlEntry {
                    addr: p,
                    length: BUF_BYTES as u32,
                    ioc: 0,
                },
            );
        }
    }

    // Read GCAP to find Output Stream Descriptor offset
    let gcap = unsafe { read_volatile(mmio as *const u16) };
    let iss = ((gcap >> 8) & 0x0F) as usize;
    let oss = ((gcap >> 12) & 0x0F) as usize;
    if oss == 0 {
        return None;
    }
    let out_sd_off = 0x80 + iss * 0x20;

    let mut hda = HdaDevice {
        mmio,
        out_sd_off,
        corb_virt: corb_virt as *mut u32,
        rirb_virt: rirb_virt as *mut u64,
        corb_entries: 256,
        rirb_entries: 256,
        corb_wp: 0,
        rirb_rp: 0,
        bdl_phys,
        buf_virt,
        dacs: Vec::new(),
        volume_pct: 85,
    };

    unsafe {
        // Controller reset: clear CRST, wait, set CRST, wait
        let gctl = hda.r32(0x08);
        hda.w32(0x08, gctl & !0x01);
        for _ in 0..100_000 {
            if (hda.r32(0x08) & 0x01) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        hda.w32(0x08, gctl | 0x01);
        for _ in 0..100_000 {
            if (hda.r32(0x08) & 0x01) != 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Wait ~20 ms using PIT ticks for Realtek/AMD codecs to assert STATESTS
        // (HDA spec requires >= 521 us; raw spin loops finish too fast on 5 GHz CPUs!).
        let t_wait = crate::interrupts::ticks();
        let wait_lim = ((20 * crate::interrupts::TIMER_HZ) / 1000).max(2);
        while crate::interrupts::ticks().wrapping_sub(t_wait) < wait_lim {
            if (hda.r16(0x0E) & 0x7FFF) != 0 {
                break;
            }
            x86_64::instructions::hlt();
        }
        // Extra 5 ms settle after first STATESTS bit appears
        let t_settle = crate::interrupts::ticks();
        while crate::interrupts::ticks().wrapping_sub(t_settle) < 1 {
            x86_64::instructions::hlt();
        }

        let statests = hda.r16(0x0E) & 0x7FFF;
        if statests == 0 {
            return None;
        }

        // Disable interrupts (polling mode)
        hda.w32(0x20, 0);

        // Stop CORB & RIRB
        hda.w8(0x4C, 0);
        hda.w8(0x5C, 0);
        for _ in 0..50_000 {
            if (hda.r8(0x4C) & 0x02) == 0 && (hda.r8(0x5C) & 0x02) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Configure CORB size (prefer 256 -> 0x02, fallback 16 -> 0x01, else 2 -> 0x00)
        let corb_cap = hda.r8(0x4E) >> 4;
        let (corb_sz_val, corb_entries) = if (corb_cap & 0x04) != 0 {
            (0x02u8, 256usize)
        } else if (corb_cap & 0x02) != 0 {
            (0x01u8, 16usize)
        } else {
            (0x00u8, 2usize)
        };
        hda.corb_entries = corb_entries;
        hda.w8(0x4E, corb_sz_val);
        hda.w32(0x40, corb_phys as u32);
        hda.w32(0x44, (corb_phys >> 32) as u32);
        // Reset CORB Read Pointer
        hda.w16(0x4A, 0x8000);
        for _ in 0..50_000 {
            if (hda.r16(0x4A) & 0x8000) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        hda.w16(0x4A, 0x0000);
        for _ in 0..50_000 {
            if (hda.r16(0x4A) & 0x8000) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        hda.w16(0x48, 0); // CORBWP = 0
        hda.corb_wp = 0;

        // Configure RIRB size
        let rirb_cap = hda.r8(0x5E) >> 4;
        let (rirb_sz_val, rirb_entries) = if (rirb_cap & 0x04) != 0 {
            (0x02u8, 256usize)
        } else if (rirb_cap & 0x02) != 0 {
            (0x01u8, 16usize)
        } else {
            (0x00u8, 2usize)
        };
        hda.rirb_entries = rirb_entries;
        hda.w8(0x5E, rirb_sz_val);
        hda.w32(0x50, rirb_phys as u32);
        hda.w32(0x54, (rirb_phys >> 32) as u32);
        // Reset RIRB Write Pointer
        hda.w16(0x58, 0x8000);
        hda.rirb_rp = 0;
        hda.w16(0x5A, 1); // RINTCNT = 1

        // Start CORB & RIRB DMA
        hda.w8(0x4C, 0x02);
        hda.w8(0x5C, 0x02);

        if !hda.configure_codecs(statests) {
            return None;
        }
    }

    hda.apply_volume(85);
    hda.reset_pcm_out();
    Some(hda)
}
