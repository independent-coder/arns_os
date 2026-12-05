use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};
use spin::Mutex;

use crate::{memory, pci};

const QH_TERMINATE: u32 = 1;
const QH_TYPE_QH: u32 = 0x02;

#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct EhciQtd {
    next_qtd: u32,
    alt_next_qtd: u32,
    token: u32,
    buf_ptr: [u32; 5],
}

#[repr(C, align(32))]
#[derive(Clone, Copy)]
struct EhciQh {
    horiz_link: u32,
    ep_char: u32,
    ep_cap: u32,
    cur_qtd: u32,
    next_qtd: u32,
    alt_next_qtd: u32,
    token: u32,
    buf_ptr: [u32; 5],
}

#[repr(C, packed)]
struct SetupPacket {
    bm_request_type: u8,
    b_request: u8,
    w_value: u16,
    w_index: u16,
    w_length: u16,
}

#[derive(Clone, Debug)]
pub struct UsbDriveInfo {
    pub index: usize,
    pub model: String,
    pub sectors: u64,
    pub block_size: u32,
    pub vid: u16,
    pub pid: u16,
    pub addr: u8,
}

struct EhciController {
    op: *mut u8,
    head_qh_phys: u32,
    head_qh_virt: *mut EhciQh,
    work_qh_phys: u32,
    work_qh_virt: *mut EhciQh,
    qtd_phys: [u32; 4],
    qtd_virt: [*mut EhciQtd; 4],
    data_phys: u32,
    data_virt: *mut u8,
    setup_phys: u32,
    setup_virt: *mut u8,
    cbw_phys: u32,
    cbw_virt: *mut u8,
    csw_phys: u32,
    csw_virt: *mut u8,
}

unsafe impl Send for EhciController {}

struct UsbDrive {
    ctrl_idx: usize,
    addr: u8,
    vid: u16,
    pid: u16,
    bulk_in_ep: u8,
    bulk_out_ep: u8,
    bulk_max_pkt: u16,
    toggle_in: u8,
    toggle_out: u8,
    cbw_tag: u32,
    model: String,
    sectors: u64,
    block_size: u32,
}

struct UsbState {
    controllers: Vec<EhciController>,
    drives: Vec<UsbDrive>,
    diag: Vec<String>,
}

static USB: Mutex<UsbState> = Mutex::new(UsbState {
    controllers: Vec::new(),
    drives: Vec::new(),
    diag: Vec::new(),
});

fn delay_ms(ms: u64) {
    if x86_64::instructions::interrupts::are_enabled() {
        let ticks = ((ms * crate::interrupts::TIMER_HZ) + 999) / 1000;
        let start = crate::interrupts::ticks();
        while crate::interrupts::ticks().wrapping_sub(start) < ticks.max(1) {
            x86_64::instructions::hlt();
        }
    } else {
        // Fallback before PIT is enabled (~2.5M RDTSC cycles per ms on ~2.5 GHz CPU)
        let target = ms.saturating_mul(2_500_000);
        let start = unsafe { core::arch::x86_64::_rdtsc() };
        while unsafe { core::arch::x86_64::_rdtsc() }.wrapping_sub(start) < target {
            core::hint::spin_loop();
        }
    }
}

impl EhciController {
    #[inline]
    unsafe fn r32(&self, off: usize) -> u32 {
        unsafe { read_volatile(self.op.add(off) as *const u32) }
    }

    #[inline]
    unsafe fn w32(&self, off: usize, val: u32) {
        unsafe { write_volatile(self.op.add(off) as *mut u32, val) }
    }

    fn init_qtd_alt(qtd: *mut EhciQtd, next: u32, alt_next: u32, token: u32, buf_phys: u32, len: usize) {
        let mut q = EhciQtd {
            next_qtd: next,
            alt_next_qtd: alt_next,
            token,
            buf_ptr: [0; 5],
        };
        if len > 0 && buf_phys != 0 {
            q.buf_ptr[0] = buf_phys;
            let mut page = (buf_phys & !0xFFF) + 0x1000;
            for i in 1..5 {
                q.buf_ptr[i] = page;
                page += 0x1000;
            }
        }
        unsafe {
            write_volatile(qtd, q);
        }
    }

    fn init_qtd(qtd: *mut EhciQtd, next: u32, token: u32, buf_phys: u32, len: usize) {
        Self::init_qtd_alt(qtd, next, QH_TERMINATE, token, buf_phys, len);
    }

    /// Execute a chain of qTDs (starting at `first_qtd_phys`, ending at `last_qtd_virt`)
    /// using `work_qh` temporarily linked into the Async Schedule after `head_qh`.
    fn run_qh(&mut self, ep_char: u32, first_qtd_phys: u32, last_qtd_virt: *mut EhciQtd) -> Result<u32, &'static str> {
        unsafe {
            let work = EhciQh {
                horiz_link: self.head_qh_phys | QH_TYPE_QH,
                ep_char,
                ep_cap: 1 << 30, // Mult = 1
                cur_qtd: 0,
                next_qtd: first_qtd_phys,
                alt_next_qtd: QH_TERMINATE,
                token: 0,
                buf_ptr: [0; 5],
            };
            write_volatile(self.work_qh_virt, work);
            fence(Ordering::SeqCst);

            // Link work_qh after head_qh
            let head_link_ptr = &mut (*self.head_qh_virt).horiz_link as *mut u32;
            write_volatile(head_link_ptr, self.work_qh_phys | QH_TYPE_QH);
            fence(Ordering::SeqCst);

            // Poll up to ~500ms until last qTD is no longer Active (bit 7) or Halted (bit 6)
            let mut result = Err("EHCI transfer timeout");
            let t0 = core::arch::x86_64::_rdtsc();
            let timeout_cycles: u64 = 1_500_000_000; // ~500-650ms on 2.3-3.0 GHz CPU
            while core::arch::x86_64::_rdtsc().wrapping_sub(t0) < timeout_cycles {
                let tok = read_volatile(&(*last_qtd_virt).token);
                let qh_tok = read_volatile(&(*self.work_qh_virt).token);
                if (qh_tok & 0x40) != 0 || (tok & 0x40) != 0 {
                    result = Err("EHCI endpoint halted");
                    break;
                }
                if (tok & 0x80) == 0 {
                    result = Ok(tok);
                    break;
                }
                core::hint::spin_loop();
            }

            // Unlink work_qh from async schedule
            write_volatile(head_link_ptr, self.head_qh_phys | QH_TYPE_QH);
            fence(Ordering::SeqCst);

            // Doorbell handshake so hardware drops any cached pointer to work_qh
            let cmd = self.r32(0x00);
            self.w32(0x00, cmd | (1 << 6)); // Interrupt on Async Advance Doorbell
            for _ in 0..200_000 {
                if (self.r32(0x04) & (1 << 5)) != 0 {
                    self.w32(0x04, 1 << 5);
                    break;
                }
                core::hint::spin_loop();
            }

            result
        }
    }

    fn control_transfer(
        &mut self,
        addr: u8,
        max_pkt: u16,
        setup: SetupPacket,
        data: Option<&mut [u8]>,
        dir_in: bool,
    ) -> Result<usize, &'static str> {
        unsafe {
            core::ptr::write_unaligned(self.setup_virt as *mut SetupPacket, setup);
        }

        let data_len = data.as_ref().map(|d| d.len()).unwrap_or(0);
        if data_len > 4096 {
            return Err("Control transfer > 4 KiB");
        }
        if !dir_in {
            if let Some(ref d) = data {
                unsafe {
                    core::ptr::copy_nonoverlapping(d.as_ptr(), self.data_virt, d.len());
                }
            }
        }

        // qTD 0: SETUP (PID = 2, DT = 0, CERR = 3, Active = 1, 8 bytes)
        let setup_tok = (0u32 << 31) | (8u32 << 16) | (3u32 << 10) | (2u32 << 8) | 0x80;
        let last_qtd = if data_len > 0 {
            Self::init_qtd(self.qtd_virt[0], self.qtd_phys[1], setup_tok, self.setup_phys, 8);
            // qTD 1: DATA (PID = 1 IN or 0 OUT, DT = 1); alt_next points to STATUS qTD for short packets!
            let data_pid = if dir_in { 1u32 } else { 0u32 };
            let data_tok =
                (1u32 << 31) | ((data_len as u32) << 16) | (3u32 << 10) | (data_pid << 8) | 0x80;
            Self::init_qtd_alt(
                self.qtd_virt[1],
                self.qtd_phys[2],
                self.qtd_phys[2],
                data_tok,
                self.data_phys,
                data_len,
            );
            // qTD 2: STATUS (opposite PID, DT = 1, 0 bytes)
            let status_pid = if dir_in { 0u32 } else { 1u32 };
            let status_tok = (1u32 << 31) | (3u32 << 10) | (status_pid << 8) | 0x80;
            Self::init_qtd(self.qtd_virt[2], QH_TERMINATE, status_tok, 0, 0);
            self.qtd_virt[2]
        } else {
            Self::init_qtd(self.qtd_virt[0], self.qtd_phys[1], setup_tok, self.setup_phys, 8);
            // qTD 1: STATUS IN (PID = 1, DT = 1, 0 bytes)
            let status_tok = (1u32 << 31) | (3u32 << 10) | (1u32 << 8) | 0x80;
            Self::init_qtd(self.qtd_virt[1], QH_TERMINATE, status_tok, 0, 0);
            self.qtd_virt[1]
        };

        // ep_char: RL=0, MaxPkt, DTC=1 (use qTD toggle), EPS=2 (High-Speed), EP=0, Addr
        let ep_char = ((max_pkt as u32 & 0x7FF) << 16)
            | (1 << 14) // DTC = 1
            | (2 << 12) // High-Speed
            | (addr as u32 & 0x7F);

        self.run_qh(ep_char, self.qtd_phys[0], last_qtd)?;

        if dir_in {
            if let Some(d) = data {
                unsafe {
                    core::ptr::copy_nonoverlapping(self.data_virt, d.as_mut_ptr(), d.len());
                }
            }
        }
        Ok(data_len)
    }

    fn bulk_transfer(
        &mut self,
        addr: u8,
        ep: u8,
        max_pkt: u16,
        dir_in: bool,
        toggle: &mut u8,
        buf_phys: u32,
        len: usize,
    ) -> Result<usize, &'static str> {
        let pid = if dir_in { 1u32 } else { 0u32 };
        let dt = (*toggle as u32) & 1;
        let tok = (dt << 31) | ((len as u32) << 16) | (3u32 << 10) | (pid << 8) | 0x80;
        Self::init_qtd(self.qtd_virt[0], QH_TERMINATE, tok, buf_phys, len);

        let ep_char = ((max_pkt as u32 & 0x7FF) << 16)
            | (1 << 14) // DTC = 1
            | (2 << 12) // High-Speed
            | (((ep & 0x0F) as u32) << 8)
            | (addr as u32 & 0x7F);

        let final_tok = self.run_qh(ep_char, self.qtd_phys[0], self.qtd_virt[0])?;
        *toggle = ((final_tok >> 31) & 1) as u8;
        let remaining = ((final_tok >> 16) & 0x7FFF) as usize;
        Ok(len.saturating_sub(remaining))
    }
}

fn scsi_command(
    ctrl: &mut EhciController,
    drv: &mut UsbDrive,
    cdb: &[u8],
    data_len: usize,
    dir_in: bool,
    data_buf: Option<&mut [u8]>,
) -> Result<usize, &'static str> {
    if data_len > 4096 {
        return Err("SCSI transfer > 4 KiB");
    }
    drv.cbw_tag = drv.cbw_tag.wrapping_add(1);

    // Build 31-byte USB Mass Storage CBW
    let mut cbw = [0u8; 31];
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes()); // "USBC"
    cbw[4..8].copy_from_slice(&drv.cbw_tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(data_len as u32).to_le_bytes());
    cbw[12] = if dir_in { 0x80 } else { 0x00 };
    cbw[13] = 0; // LUN 0
    cbw[14] = cdb.len().min(16) as u8;
    cbw[15..15 + cdb.len().min(16)].copy_from_slice(&cdb[..cdb.len().min(16)]);

    unsafe {
        core::ptr::copy_nonoverlapping(cbw.as_ptr(), ctrl.cbw_virt, 31);
    }

    // 1. Send CBW on Bulk-OUT
    ctrl.bulk_transfer(
        drv.addr,
        drv.bulk_out_ep,
        drv.bulk_max_pkt,
        false,
        &mut drv.toggle_out,
        ctrl.cbw_phys,
        31,
    )?;

    // 2. Optional Data phase
    let mut xferred = 0usize;
    if data_len > 0 {
        if !dir_in {
            if let Some(ref b) = data_buf {
                unsafe {
                    core::ptr::copy_nonoverlapping(b.as_ptr(), ctrl.data_virt, data_len.min(b.len()));
                }
            }
        }
        let ep = if dir_in { drv.bulk_in_ep } else { drv.bulk_out_ep };
        let toggle = if dir_in {
            &mut drv.toggle_in
        } else {
            &mut drv.toggle_out
        };
        xferred = ctrl.bulk_transfer(
            drv.addr,
            ep,
            drv.bulk_max_pkt,
            dir_in,
            toggle,
            ctrl.data_phys,
            data_len,
        )?;
        if dir_in {
            if let Some(b) = data_buf {
                let n = xferred.min(b.len());
                unsafe {
                    core::ptr::copy_nonoverlapping(ctrl.data_virt, b.as_mut_ptr(), n);
                }
            }
        }
    }

    // 3. Receive 13-byte CSW on Bulk-IN
    ctrl.bulk_transfer(
        drv.addr,
        drv.bulk_in_ep,
        drv.bulk_max_pkt,
        true,
        &mut drv.toggle_in,
        ctrl.csw_phys,
        13,
    )?;

    let mut csw = [0u8; 13];
    unsafe {
        core::ptr::copy_nonoverlapping(ctrl.csw_virt, csw.as_mut_ptr(), 13);
    }
    let sig = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
    if sig != 0x5342_5355 {
        return Err("Invalid USB CSW signature");
    }
    if csw[12] != 0 {
        return Err("SCSI command status failed");
    }
    Ok(xferred)
}

fn bios_handoff(dev: &pci::PciDevice, hccparams: u32) {
    let eecp = ((hccparams >> 8) & 0xFF) as u8;
    if eecp < 0x40 {
        return;
    }
    let legsup = pci::read_u32(dev.bus, dev.device, dev.function, eecp);
    if (legsup & 0xFF) == 1 && (legsup & (1 << 16)) != 0 {
        // Request OS ownership (bit 24)
        pci::write_u32(dev.bus, dev.device, dev.function, eecp, legsup | (1 << 24));
        for _ in 0..500_000 {
            let cur = pci::read_u32(dev.bus, dev.device, dev.function, eecp);
            if (cur & (1 << 16)) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        // Disable legacy SMI interrupts in USBLEGCTLSTS (eecp + 4)
        pci::write_u32(dev.bus, dev.device, dev.function, eecp + 4, 0);
    }
}

fn parse_msc_endpoints(cfg: &[u8]) -> Option<(u8, u8, u8, u16)> {
    if cfg.len() < 9 {
        return None;
    }
    let config_val = cfg[5];
    let mut pos = 0usize;
    let mut in_msc_iface = false;
    let mut bulk_in = 0u8;
    let mut bulk_out = 0u8;
    let mut max_pkt = 512u16;

    while pos + 2 <= cfg.len() {
        let len = cfg[pos] as usize;
        let dtype = cfg[pos + 1];
        if len < 2 || pos + len > cfg.len() {
            break;
        }
        if dtype == 4 && len >= 9 {
            // Interface Descriptor: Class 0x08 (Mass Storage), SubClass 0x06 (SCSI), Proto 0x50 (BOT)
            let cls = cfg[pos + 5];
            let sub = cfg[pos + 6];
            let proto = cfg[pos + 7];
            in_msc_iface = cls == 0x08 && (sub == 0x06 || sub == 0x05) && proto == 0x50;
        } else if dtype == 5 && len >= 7 && in_msc_iface {
            // Endpoint Descriptor
            let ep_addr = cfg[pos + 2];
            let attrs = cfg[pos + 3];
            let pkt = u16::from_le_bytes([cfg[pos + 4], cfg[pos + 5]]) & 0x7FF;
            if (attrs & 0x03) == 2 {
                // Bulk endpoint
                if (ep_addr & 0x80) != 0 {
                    bulk_in = ep_addr & 0x0F;
                } else {
                    bulk_out = ep_addr & 0x0F;
                }
                if pkt >= 64 {
                    max_pkt = pkt;
                }
            }
        }
        pos += len;
    }

    if bulk_in != 0 && bulk_out != 0 {
        Some((config_val, bulk_in, bulk_out, max_pkt))
    } else {
        None
    }
}

/// Probe all PCI USB 2.0 EHCI host controllers and enumerate High-Speed USB Mass Storage drives.
pub fn init() {
    let devices = pci::scan();
    let mut state = USB.lock();
    state.controllers.clear();
    state.drives.clear();
    state.diag.clear();

    let mut next_addr: u8 = 1;

    for dev in devices {
        // Class 0x0C (Serial Bus), Subclass 0x03 (USB), ProgIF 0x20 (EHCI)
        if dev.class_code != 0x0C || dev.subclass != 0x03 || dev.prog_if != 0x20 {
            continue;
        }
        dev.enable_bus_master_and_mmio();
        let Some(bar0) = dev.read_bar_mmio(0) else {
            continue;
        };
        let Some(mmio) = memory::map_mmio(bar0, 0x4000) else {
            continue;
        };

        let cap_len = unsafe { read_volatile(mmio) } as usize;
        let hcsparams = unsafe { read_volatile(mmio.add(0x04) as *const u32) };
        let hccparams = unsafe { read_volatile(mmio.add(0x08) as *const u32) };
        let n_ports = (hcsparams & 0x0F) as usize;
        let has_ppc = (hcsparams & (1 << 4)) != 0;

        bios_handoff(&dev, hccparams);

        let op = unsafe { mmio.add(cap_len) };

        // Allocate DMA pages: 1 for QH+qTD+setup/CBW/CSW, 1 for 4 KiB data buffer
        let Some((meta_phys, meta_virt)) = memory::alloc_dma_page() else {
            continue;
        };
        let Some((data_phys, data_virt)) = memory::alloc_dma_page() else {
            continue;
        };
        if meta_phys > u32::MAX as u64 || data_phys > u32::MAX as u64 {
            continue;
        }
        let mp = meta_phys as u32;
        let mv = meta_virt;

        let head_qh_phys = mp;
        let head_qh_virt = mv as *mut EhciQh;
        let work_qh_phys = mp + 64;
        let work_qh_virt = unsafe { mv.add(64) as *mut EhciQh };
        let mut qtd_phys = [0u32; 4];
        let mut qtd_virt = [core::ptr::null_mut::<EhciQtd>(); 4];
        for i in 0..4 {
            qtd_phys[i] = mp + 128 + (i as u32) * 64;
            qtd_virt[i] = unsafe { mv.add(128 + i * 64) as *mut EhciQtd };
        }
        let setup_phys = mp + 512;
        let setup_virt = unsafe { mv.add(512) };
        let cbw_phys = mp + 576;
        let cbw_virt = unsafe { mv.add(576) };
        let csw_phys = mp + 640;
        let csw_virt = unsafe { mv.add(640) };

        let mut ctrl = EhciController {
            op,
            head_qh_phys,
            head_qh_virt,
            work_qh_phys,
            work_qh_virt,
            qtd_phys,
            qtd_virt,
            data_phys: data_phys as u32,
            data_virt,
            setup_phys,
            setup_virt,
            cbw_phys,
            cbw_virt,
            csw_phys,
            csw_virt,
        };

        unsafe {
            // 1. Halt controller
            let cmd = ctrl.r32(0x00);
            ctrl.w32(0x00, cmd & !1);
            for _ in 0..200_000 {
                if (ctrl.r32(0x04) & (1 << 12)) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            // 2. Host Controller Reset
            ctrl.w32(0x00, 1 << 1);
            for _ in 0..500_000 {
                if (ctrl.r32(0x00) & (1 << 1)) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            // 3. Configure 32-bit DMA segment + dummy Head QH (H=1)
            ctrl.w32(0x10, 0); // CTRLDSSEGMENT = 0
            ctrl.w32(0x08, 0); // USBINTR = 0 (polling mode)
            ctrl.w32(0x04, 0x3F); // Clear status bits

            let head = EhciQh {
                horiz_link: head_qh_phys | QH_TYPE_QH,
                ep_char: 1 << 15, // H = 1 (Head of Reclamation List)
                ep_cap: 1 << 30,
                cur_qtd: 0,
                next_qtd: QH_TERMINATE,
                alt_next_qtd: QH_TERMINATE,
                token: 0x40, // Halted (dummy)
                buf_ptr: [0; 5],
            };
            write_volatile(head_qh_virt, head);
            fence(Ordering::SeqCst);

            ctrl.w32(0x18, head_qh_phys); // ASYNCLISTADDR
            // Start controller with Async Schedule enabled
            ctrl.w32(0x00, (8 << 16) | (1 << 5) | 1);
            // Wait for Async Schedule Status (USBSTS bit 15) to become active
            for _ in 0..500_000 {
                if (ctrl.r32(0x04) & (1 << 15)) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            // Route all ports to EHCI
            ctrl.w32(0x40, 1); // CONFIGFLAG = 1
        }
        delay_ms(100);

        let ctrl_idx = state.controllers.len();

        // Power on all ports first, then wait 100ms for devices to stabilize
        if has_ppc {
            for p in 0..n_ports.min(15) {
                let port_off = 0x44 + p * 4;
                let sc = unsafe { ctrl.r32(port_off) };
                if (sc & (1 << 12)) == 0 {
                    unsafe { ctrl.w32(port_off, sc | (1 << 12)) };
                }
            }
            delay_ms(100);
        }

        // 4. Probe each root hub port
        for p in 0..n_ports.min(15) {
            let port_off = 0x44 + p * 4;
            let sc = unsafe { ctrl.r32(port_off) };
            // Bit 0 = Current Connect Status
            if (sc & 1) == 0 {
                continue;
            }
            // If Line Status == K-state (bits 11:10 == 0x1), it's a Low-Speed device -> hand to companion
            if ((sc >> 10) & 3) == 1 {
                state.diag.push(format!("ehci{}.p{}: Low-Speed (handed to companion)", ctrl_idx, p));
                unsafe { ctrl.w32(port_off, sc | (1 << 13)) };
                continue;
            }

            // Reset port (set bit 8, clear bit 2) for >= 60ms per USB 2.0 spec
            unsafe { ctrl.w32(port_off, (sc & !(1 << 2)) | (1 << 8)) };
            delay_ms(60);
            let sc_after = unsafe { ctrl.r32(port_off) };
            unsafe { ctrl.w32(port_off, sc_after & !(1 << 8)) };
            for _ in 0..500_000 {
                if (unsafe { ctrl.r32(port_off) } & (1 << 8)) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            delay_ms(20);

            let sc_en = unsafe { ctrl.r32(port_off) };
            let enabled = (sc_en & (1 << 2)) != 0;
            if !enabled {
                state.diag.push(format!("ehci{}.p{}: Full-Speed/not-enabled (sc=0x{:08x})", ctrl_idx, p, sc_en));
                // Full-speed device -> release to companion controller
                unsafe { ctrl.w32(port_off, sc_en | (1 << 13)) };
                continue;
            }

            // Enumerate High-Speed USB device at address 0 (retry up to 3 times for slow flash drives)
            let mut dev_desc = [0u8; 18];
            let mut ok_d8 = Err("not tried");
            for _ in 0..3 {
                ok_d8 = ctrl.control_transfer(
                    0,
                    64,
                    SetupPacket {
                        bm_request_type: 0x80,
                        b_request: 6, // GET_DESCRIPTOR
                        w_value: 0x0100, // Device
                        w_index: 0,
                        w_length: 8,
                    },
                    Some(&mut dev_desc[..8]),
                    true,
                );
                if ok_d8.is_ok() {
                    break;
                }
                delay_ms(40);
            }
            if let Err(e) = ok_d8 {
                state.diag.push(format!("ehci{}.p{}: GET_DESC8 failed ({})", ctrl_idx, p, e));
                continue;
            }
            let max_pkt0 = (dev_desc[7] as u16).max(8);

            let addr = next_addr;
            next_addr = next_addr.saturating_add(1);
            if let Err(e) = ctrl.control_transfer(
                0,
                max_pkt0,
                SetupPacket {
                    bm_request_type: 0x00,
                    b_request: 5, // SET_ADDRESS
                    w_value: addr as u16,
                    w_index: 0,
                    w_length: 0,
                },
                None,
                false,
            ) {
                state.diag.push(format!("ehci{}.p{}: SET_ADDR failed ({})", ctrl_idx, p, e));
                continue;
            }
            delay_ms(15);

            // Read full 18-byte Device Descriptor
            if let Err(e) = ctrl.control_transfer(
                addr,
                max_pkt0,
                SetupPacket {
                    bm_request_type: 0x80,
                    b_request: 6,
                    w_value: 0x0100,
                    w_index: 0,
                    w_length: 18,
                },
                Some(&mut dev_desc),
                true,
            ) {
                state.diag.push(format!("ehci{}.p{}: GET_DESC18 failed ({})", ctrl_idx, p, e));
                continue;
            }
            let vid = u16::from_le_bytes([dev_desc[8], dev_desc[9]]);
            let pid = u16::from_le_bytes([dev_desc[10], dev_desc[11]]);
            let dev_cls = dev_desc[4];

            // Read Configuration Descriptor header (9 bytes) then full config
            let mut cfg_hdr = [0u8; 9];
            if let Err(e) = ctrl.control_transfer(
                addr,
                max_pkt0,
                SetupPacket {
                    bm_request_type: 0x80,
                    b_request: 6,
                    w_value: 0x0200, // Configuration 0
                    w_index: 0,
                    w_length: 9,
                },
                Some(&mut cfg_hdr),
                true,
            ) {
                state.diag.push(format!("ehci{}.p{}: [{:04x}:{:04x}] GET_CFG9 failed ({})", ctrl_idx, p, vid, pid, e));
                continue;
            }
            let total_len = (u16::from_le_bytes([cfg_hdr[2], cfg_hdr[3]]) as usize).min(256);
            let mut cfg_buf = alloc::vec![0u8; total_len];
            if let Err(e) = ctrl.control_transfer(
                addr,
                max_pkt0,
                SetupPacket {
                    bm_request_type: 0x80,
                    b_request: 6,
                    w_value: 0x0200,
                    w_index: 0,
                    w_length: total_len as u16,
                },
                Some(&mut cfg_buf),
                true,
            ) {
                state.diag.push(format!("ehci{}.p{}: [{:04x}:{:04x}] GET_CFG failed ({})", ctrl_idx, p, vid, pid, e));
                continue;
            }

            let Some((cfg_val, bulk_in_ep, bulk_out_ep, bulk_max_pkt)) =
                parse_msc_endpoints(&cfg_buf)
            else {
                state.diag.push(format!(
                    "ehci{}.p{}: [{:04x}:{:04x}] class=0x{:02x} (not Mass Storage)",
                    ctrl_idx, p, vid, pid, dev_cls
                ));
                continue;
            };

            // SET_CONFIGURATION
            if let Err(e) = ctrl.control_transfer(
                addr,
                max_pkt0,
                SetupPacket {
                    bm_request_type: 0x00,
                    b_request: 9, // SET_CONFIGURATION
                    w_value: cfg_val as u16,
                    w_index: 0,
                    w_length: 0,
                },
                None,
                false,
            ) {
                state.diag.push(format!("ehci{}.p{}: [{:04x}:{:04x}] SET_CFG failed ({})", ctrl_idx, p, vid, pid, e));
                continue;
            }
            delay_ms(20);

            let mut drv = UsbDrive {
                ctrl_idx,
                addr,
                vid,
                pid,
                bulk_in_ep,
                bulk_out_ep,
                bulk_max_pkt,
                toggle_in: 0,
                toggle_out: 0,
                cbw_tag: 0x5553_4200,
                model: format!("USB Mass Storage {:04X}:{:04X}", vid, pid),
                sectors: 0,
                block_size: 512,
            };

            // SCSI INQUIRY (0x12)
            let mut inq = [0u8; 36];
            let inq_cdb = [0x12, 0, 0, 0, 36, 0];
            if scsi_command(&mut ctrl, &mut drv, &inq_cdb, 36, true, Some(&mut inq)).is_ok() {
                let vendor = core::str::from_utf8(&inq[8..16]).unwrap_or("").trim();
                let product = core::str::from_utf8(&inq[16..32]).unwrap_or("").trim();
                let name = format!("{} {}", vendor, product).trim().into();
                if !String::is_empty(&name) {
                    drv.model = name;
                }
            }

            // SCSI TEST UNIT READY (0x00) — retry up to 5 times for real USB flash drives
            let tur_cdb = [0x00, 0, 0, 0, 0, 0];
            for _ in 0..5 {
                if scsi_command(&mut ctrl, &mut drv, &tur_cdb, 0, true, None).is_ok() {
                    break;
                }
                delay_ms(50);
            }

            // SCSI READ CAPACITY (10) (0x25)
            let mut cap = [0u8; 8];
            let cap_cdb = [0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            match scsi_command(&mut ctrl, &mut drv, &cap_cdb, 8, true, Some(&mut cap)) {
                Ok(_) => {
                    let max_lba = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
                    let blk_sz = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
                    drv.sectors = max_lba + 1;
                    drv.block_size = if blk_sz == 0 { 512 } else { blk_sz };
                    state.diag.push(format!(
                        "ehci{}.p{}: [{:04x}:{:04x}] OK '{}' ({} MiB)",
                        ctrl_idx,
                        p,
                        vid,
                        pid,
                        drv.model,
                        (drv.sectors * drv.block_size as u64) / (1024 * 1024)
                    ));
                }
                Err(e) => {
                    state.diag.push(format!("ehci{}.p{}: [{:04x}:{:04x}] READ_CAP failed ({})", ctrl_idx, p, vid, pid, e));
                }
            }

            if drv.sectors > 0 && drv.block_size == 512 {
                state.drives.push(drv);
            }
        }

        state.controllers.push(ctrl);
    }
}

pub fn controller_count() -> usize {
    USB.lock().controllers.len()
}

pub fn diagnostics() -> Vec<String> {
    USB.lock().diag.clone()
}

pub fn list_drives() -> Vec<UsbDriveInfo> {
    USB.lock()
        .drives
        .iter()
        .enumerate()
        .map(|(i, d)| UsbDriveInfo {
            index: i,
            model: d.model.clone(),
            sectors: d.sectors,
            block_size: d.block_size,
            vid: d.vid,
            pid: d.pid,
            addr: d.addr,
        })
        .collect()
}

pub fn read_sectors(drive_idx: usize, lba: u64, count: usize, buf: &mut [u8]) -> bool {
    if count == 0 || count > 8 || lba > u32::MAX as u64 || buf.len() < count * 512 {
        return false;
    }
    let mut state = USB.lock();
    let Some(ctrl_idx) = state.drives.get(drive_idx).map(|d| d.ctrl_idx) else {
        return false;
    };
    let s = &mut *state;
    let ctrl = &mut s.controllers[ctrl_idx];
    let drv = &mut s.drives[drive_idx];

    let lba32 = lba as u32;
    let b = lba32.to_be_bytes();
    let cnt = (count as u16).to_be_bytes();
    let cdb = [0x28, 0, b[0], b[1], b[2], b[3], 0, cnt[0], cnt[1], 0]; // SCSI READ(10)
    scsi_command(
        ctrl,
        drv,
        &cdb,
        count * 512,
        true,
        Some(&mut buf[..count * 512]),
    )
    .is_ok()
}

pub fn write_sectors(drive_idx: usize, lba: u64, count: usize, buf: &[u8]) -> bool {
    if count == 0 || count > 8 || lba > u32::MAX as u64 || buf.len() < count * 512 {
        return false;
    }
    let mut state = USB.lock();
    let Some(ctrl_idx) = state.drives.get(drive_idx).map(|d| d.ctrl_idx) else {
        return false;
    };
    let s = &mut *state;
    let ctrl = &mut s.controllers[ctrl_idx];
    let drv = &mut s.drives[drive_idx];

    let mut tmp = alloc::vec![0u8; count * 512];
    tmp.copy_from_slice(&buf[..count * 512]);
    let lba32 = lba as u32;
    let b = lba32.to_be_bytes();
    let cnt = (count as u16).to_be_bytes();
    let cdb = [0x2A, 0, b[0], b[1], b[2], b[3], 0, cnt[0], cnt[1], 0]; // SCSI WRITE(10)
    scsi_command(ctrl, drv, &cdb, count * 512, false, Some(&mut tmp)).is_ok()
}

pub fn read_sector(drive_idx: usize, lba: u64, buf: &mut [u8; 512]) -> bool {
    read_sectors(drive_idx, lba, 1, buf)
}

pub fn write_sector(drive_idx: usize, lba: u64, buf: &[u8; 512]) -> bool {
    write_sectors(drive_idx, lba, 1, buf)
}
