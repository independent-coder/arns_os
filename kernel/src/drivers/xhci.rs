//! PCIe USB 3.x xHCI Host Controller + Native USB HID Keyboard & Mouse (Boot Protocol) Driver.
//!
//! Features:
//! - Full xHCI 1.0–1.2 initialization: `USBLEGSUP` BIOS-to-OS handoff, `HCRST`, `CSZ` (32/64B contexts),
//!   Scratchpad Buffer Array (`DCBAA[0]`), Command Ring, Event Ring (`ERST`), and Run/Stop.
//! - Automatic USB enumeration on all connected root-hub ports (`Enable Slot` -> `Address Device` ->
//!   `GET_DESCRIPTOR(Config)` -> `SET_CONFIGURATION` -> `SET_PROTOCOL(Boot)` -> `Configure Endpoint`).
//! - Composite device support (detects Boot Keyboard & Boot Mouse interfaces on gaming gear such as
//!   SteelSeries Apex 5, Logitech G502 X, and QEMU `usb-kbd`/`usb-mouse`).
//! - Lock-safe `poll_hid()` converts USB HID reports directly into PS/2 Set 1 scancodes & HD mouse deltas.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, fence};
use spin::Mutex;

use crate::{interrupts, memory, mouse, pci};

fn delay_ms(ms: u64) {
    let ticks = ((ms * interrupts::TIMER_HZ) + 999) / 1000;
    let start = interrupts::ticks();
    while interrupts::ticks().wrapping_sub(start) < ticks.max(1) {
        x86_64::instructions::hlt();
    }
}

const RING_TRBS: usize = 64;
const USABLE_TRBS: usize = RING_TRBS - 1; // Slot 63 is the Link TRB

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Trb {
    param: u64,
    status: u32,
    control: u32,
}

impl Trb {
    #[allow(dead_code)]
    const fn zeroed() -> Self {
        Self {
            param: 0,
            status: 0,
            control: 0,
        }
    }
}

struct Ring {
    phys: u64,
    virt: usize,
    enq: usize,
    cycle: u32,
}

impl Ring {
    fn new() -> Option<Self> {
        let (phys, virt) = memory::alloc_dma_page()?;
        let mut r = Self {
            phys,
            virt: virt as usize,
            enq: 0,
            cycle: 1,
        };
        // Install Link TRB at index 63 pointing back to ring base with Toggle Cycle (TC=1)
        let link = Trb {
            param: phys,
            status: 0,
            control: (6 << 10) | (1 << 1) | 1,
        };
        unsafe {
            write_volatile((r.virt as *mut Trb).add(USABLE_TRBS), link);
        }
        r.enq = 0;
        Some(r)
    }

    fn push(&mut self, mut trb: Trb) {
        trb.control = (trb.control & !1) | (self.cycle & 1);
        unsafe {
            write_volatile((self.virt as *mut Trb).add(self.enq), trb);
        }
        self.enq += 1;
        if self.enq >= USABLE_TRBS {
            let link = Trb {
                param: self.phys,
                status: 0,
                control: (6 << 10) | (1 << 1) | (self.cycle & 1),
            };
            unsafe {
                write_volatile((self.virt as *mut Trb).add(USABLE_TRBS), link);
            }
            self.enq = 0;
            self.cycle ^= 1;
        }
        fence(Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HidKind {
    Keyboard,
    Mouse,
}

struct HidEndpoint {
    slot_id: u8,
    dci: u8,
    kind: HidKind,
    max_pkt: u16,
    ring: Ring,
    buf_phys: u64,
    buf_virt: usize,
    prev_kbd: [u8; 8],
    repeat_key: u8,
    repeat_next_tick: u64,
}

#[derive(Clone)]
pub struct XhciPortInfo {
    pub port_num: u8,
    pub connected: bool,
    pub enabled: bool,
    pub speed: &'static str,
}

#[derive(Clone)]
pub struct XhciControllerInfo {
    pub index: usize,
    pub vendor_id: u16,
    pub device_id: u16,
    pub hci_version: u16,
    pub max_slots: u8,
    pub max_ports: u8,
    pub os_owned: bool,
    pub running: bool,
    pub hid_keyboards: usize,
    pub hid_mice: usize,
    pub ports: Vec<XhciPortInfo>,
}

struct XhciController {
    vendor_id: u16,
    device_id: u16,
    mmio: usize,
    cap_len: usize,
    db_off: usize,
    rt_off: usize,
    hci_version: u16,
    max_slots: u8,
    max_ports: u8,
    ctx_size: usize,
    #[allow(dead_code)]
    xecp_off: usize,
    os_owned: bool,
    running: bool,
    dcbaa_virt: usize,
    cmd_ring: Ring,
    evt_phys: u64,
    evt_virt: usize,
    evt_deq: usize,
    evt_cycle: u32,
    hids: Vec<HidEndpoint>,
    hubs_found: usize,
    diag: Vec<String>,
}

static XHCI_CTRLS: Mutex<Vec<XhciController>> = Mutex::new(Vec::new());

#[allow(dead_code)]
#[inline]
unsafe fn r8(base: usize, off: usize) -> u8 {
    unsafe { read_volatile((base + off) as *const u8) }
}
#[allow(dead_code)]
#[inline]
unsafe fn r16(base: usize, off: usize) -> u16 {
    unsafe { read_volatile((base + off) as *const u16) }
}
#[inline]
unsafe fn r32(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}
#[inline]
unsafe fn w32(base: usize, off: usize, v: u32) {
    unsafe { write_volatile((base + off) as *mut u32, v) }
}
#[inline]
unsafe fn w64(base: usize, off: usize, v: u64) {
    unsafe {
        w32(base, off, v as u32);
        w32(base, off + 4, (v >> 32) as u32);
    }
}

fn speed_name(code: u8) -> &'static str {
    match code {
        1 => "Full-Speed (12 Mbps)",
        2 => "Low-Speed (1.5 Mbps)",
        3 => "High-Speed (480 Mbps)",
        4 => "SuperSpeed (5 Gbps)",
        5 => "SuperSpeed+ (10 Gbps)",
        _ => "Unknown",
    }
}

impl XhciController {
    fn ring_doorbell(&self, slot: u8, target: u32) {
        fence(Ordering::SeqCst);
        unsafe {
            w32(self.mmio + self.db_off, (slot as usize) * 4, target);
        }
    }

    fn pop_event(&mut self) -> Option<Trb> {
        let ptr = unsafe { (self.evt_virt as *const Trb).add(self.evt_deq) };
        fence(Ordering::SeqCst);
        let trb = unsafe { read_volatile(ptr) };
        if (trb.control & 1) != (self.evt_cycle & 1) {
            return None;
        }
        self.evt_deq += 1;
        if self.evt_deq >= RING_TRBS {
            self.evt_deq = 0;
            self.evt_cycle ^= 1;
        }
        let erdp = (self.evt_phys + (self.evt_deq as u64) * 16) | (1 << 3); // Clear EHB
        unsafe {
            w64(self.mmio + self.rt_off + 0x20, 0x18, erdp);
        }
        Some(trb)
    }

    /// Submit a command TRB and wait for its Command Completion Event (`type == 33`).
    fn send_cmd(&mut self, trb: Trb) -> Option<(u8, u8)> {
        self.cmd_ring.push(trb);
        self.ring_doorbell(0, 0);
        let start = interrupts::ticks();
        let timeout = ((300 * interrupts::TIMER_HZ) / 1000).max(18);
        while interrupts::ticks().wrapping_sub(start) < timeout {
            if let Some(ev) = self.pop_event() {
                let etype = (ev.control >> 10) & 0x3F;
                if etype == 33 {
                    let comp = ((ev.status >> 24) & 0xFF) as u8;
                    let slot = ((ev.control >> 24) & 0xFF) as u8;
                    return Some((comp, slot));
                }
            }
            core::hint::spin_loop();
        }
        None
    }

    /// Perform a synchronous USB Control Transfer on EP0 (DCI = 1).
    fn control_transfer(
        &mut self,
        slot_id: u8,
        ep0: &mut Ring,
        setup_pkt: [u8; 8],
        data_in_phys: Option<(u64, u16)>,
    ) -> bool {
        let setup_val = u64::from_le_bytes(setup_pkt);
        let trt: u32 = if data_in_phys.is_some() { 3 } else { 0 }; // 3 = IN Data Stage, 0 = No Data
        // Setup Stage TRB (type 2, IDT=1 bit 6, len=8)
        ep0.push(Trb {
            param: setup_val,
            status: 8,
            control: (2 << 10) | (trt << 16) | (1 << 6),
        });
        if let Some((buf_p, len)) = data_in_phys {
            // Data Stage TRB (type 3, DIR=1 IN bit 16)
            ep0.push(Trb {
                param: buf_p,
                status: len as u32,
                control: (3 << 10) | (1 << 16),
            });
            // Status Stage TRB (type 4, DIR=0 OUT, IOC=1 bit 5)
            ep0.push(Trb {
                param: 0,
                status: 0,
                control: (4 << 10) | (1 << 5),
            });
        } else {
            // Status Stage TRB (type 4, DIR=1 IN bit 16, IOC=1 bit 5)
            ep0.push(Trb {
                param: 0,
                status: 0,
                control: (4 << 10) | (1 << 16) | (1 << 5),
            });
        }

        self.ring_doorbell(slot_id, 1); // Target DCI 1 = EP0

        let start = interrupts::ticks();
        let timeout = ((300 * interrupts::TIMER_HZ) / 1000).max(18);
        while interrupts::ticks().wrapping_sub(start) < timeout {
            if let Some(ev) = self.pop_event() {
                let etype = (ev.control >> 10) & 0x3F;
                if etype == 32 && ((ev.control >> 24) & 0xFF) as u8 == slot_id {
                    let comp = ((ev.status >> 24) & 0xFF) as u8;
                    // 1 = Success, 13 = Short Packet (normal for GET_DESCRIPTOR)
                    return comp == 1 || comp == 13;
                }
            }
            core::hint::spin_loop();
        }
        false
    }

    fn queue_hid_trb(&mut self, hid_idx: usize) {
        let (slot_id, dci) = {
            let h = &mut self.hids[hid_idx];
            let len = (h.max_pkt as u32).clamp(4, 64);
            // Normal TRB (type 1, ISP=1 bit 2, IOC=1 bit 5)
            h.ring.push(Trb {
                param: h.buf_phys,
                status: len,
                control: (1 << 10) | (1 << 5) | (1 << 2),
            });
            (h.slot_id, h.dci)
        };
        self.ring_doorbell(slot_id, dci as u32);
    }

    fn enumerate_port(&mut self, port_num: u8) {
        let op = self.mmio + self.cap_len;
        let port_off = 0x400 + ((port_num - 1) as usize) * 0x10;
        let mut portsc = unsafe { r32(op, port_off) };
        if (portsc & 1) == 0 {
            return; // Not connected
        }

        // Reset USB 2.0 / unenabled port so device enters Default state
        if (portsc & 2) == 0 {
            let base = (portsc & 0x0E01_C3E0) | (1 << 9) | (1 << 4); // PP | PR
            unsafe {
                w32(op, port_off, base);
            }
            // Wait up to 200 ms using PIT ticks (USB 2.0 port reset takes ~50 ms;
            // raw spin loops time out too early on fast 4-5 GHz desktop CPUs!).
            let start = interrupts::ticks();
            let timeout = ((200 * interrupts::TIMER_HZ) / 1000).max(12);
            while interrupts::ticks().wrapping_sub(start) < timeout {
                portsc = unsafe { r32(op, port_off) };
                if (portsc & (1 << 4)) == 0 && (portsc & 2) != 0 {
                    break;
                }
                x86_64::instructions::hlt();
            }
            let clear = (portsc & 0x0E01_C3E0) | (1 << 9) | (1 << 21) | (1 << 17);
            unsafe {
                w32(op, port_off, clear);
            }
            delay_ms(30);
            portsc = unsafe { r32(op, port_off) };
        }
        if (portsc & 2) == 0 {
            self.diag.push(format!("p{}:dis", port_num));
            return;
        }

        let speed = ((portsc >> 10) & 0xF) as u8;
        self.enumerate_device(port_num, 0, 0, 0, speed, 0);
    }

    fn enumerate_device(
        &mut self,
        root_port: u8,
        route_string: u32,
        parent_hub_slot: u8,
        parent_port: u8,
        speed: u8,
        depth: u8,
    ) {
        let tag = if parent_hub_slot == 0 {
            format!("p{}", root_port)
        } else {
            format!("p{}.{}", root_port, parent_port)
        };
        let ep0_mps: u32 = match speed {
            2 => 8,   // Low-Speed
            1 => 8,   // Full-Speed initial
            3 => 64,  // High-Speed
            4 | 5 => 512,
            _ => 8,
        };

        // 1. Enable Slot (TRB type 9)
        let Some((comp, slot_id)) = self.send_cmd(Trb {
            param: 0,
            status: 0,
            control: 9 << 10,
        }) else {
            self.diag.push(format!("{}:slot_to", tag));
            return;
        };
        if comp != 1 || slot_id == 0 || slot_id > self.max_slots {
            self.diag.push(format!("{}:slot={}", tag, comp));
            return;
        }

        // 2. Allocate Device Context, Input Context, EP0 Ring, and Descriptor DMA buffer
        let (Some((dev_p, dev_v)), Some((in_p, in_v)), Some(mut ep0), Some((desc_p, desc_v))) = (
            memory::alloc_dma_page(),
            memory::alloc_dma_page(),
            Ring::new(),
            memory::alloc_dma_page(),
        ) else {
            return;
        };

        unsafe {
            write_volatile((self.dcbaa_virt as *mut u64).add(slot_id as usize), dev_p);

            // Input Control Context (index 0): Add Flags = Slot (bit 0) | EP0 (bit 1)
            let icc = in_v as *mut u32;
            write_volatile(icc.add(1), (1 << 0) | (1 << 1));

            // Slot Context (index 1 * ctx_size): RouteString | Speed | ContextEntries = 1
            let slot_ctx = (in_v as usize + self.ctx_size) as *mut u32;
            write_volatile(
                slot_ctx.add(0),
                (route_string & 0xFFFFF) | ((speed as u32) << 20) | (1 << 27),
            );
            write_volatile(slot_ctx.add(1), (root_port as u32) << 16);
            // If FS/LS device behind a High-Speed hub, set TT Hub Slot ID & TT Port Number
            if parent_hub_slot != 0 && (speed == 1 || speed == 2) {
                write_volatile(
                    slot_ctx.add(2),
                    (parent_hub_slot as u32) | ((parent_port as u32) << 8),
                );
            }

            // EP0 Context (index 2 * ctx_size): CErr=3 | EPType=4 (Control) | MaxPacketSize
            let ep0_ctx = (in_v as usize + 2 * self.ctx_size) as *mut u32;
            write_volatile(ep0_ctx.add(1), (3 << 1) | (4 << 3) | (ep0_mps << 16));
            write_volatile(ep0_ctx.add(2), (ep0.phys as u32) | 1);
            write_volatile(ep0_ctx.add(3), (ep0.phys >> 32) as u32);
            write_volatile(ep0_ctx.add(4), 8);
        }
        fence(Ordering::SeqCst);

        // 3. Address Device (TRB type 11)
        let Some((acomp, _)) = self.send_cmd(Trb {
            param: in_p,
            status: 0,
            control: (11 << 10) | ((slot_id as u32) << 24),
        }) else {
            self.diag.push(format!("{}:addr_to", tag));
            return;
        };
        if acomp != 1 {
            self.diag.push(format!("{}:addr={}", tag, acomp));
            return;
        }

        // 4. GET_DESCRIPTOR (Device): for Full-Speed devices, read 8 bytes first to learn
        // bMaxPacketSize0 and update EP0 Context via Evaluate Context (needed by many gaming mice/hubs).
        if speed == 1 {
            let get_dev8 = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 8, 0x00];
            if self.control_transfer(slot_id, &mut ep0, get_dev8, Some((desc_p, 8))) {
                let b_mps0 = unsafe { read_volatile((desc_v as *const u8).add(7)) } as u32;
                if (b_mps0 == 16 || b_mps0 == 32 || b_mps0 == 64) && b_mps0 != ep0_mps {
                    unsafe {
                        core::ptr::write_bytes(in_v, 0, 4096);
                        let icc = in_v as *mut u32;
                        write_volatile(icc.add(1), 1 << 1); // Add EP0 Context
                        let out_ep0 = (dev_v as usize + self.ctx_size) as *const u32;
                        let in_ep0 = (in_v as usize + 2 * self.ctx_size) as *mut u32;
                        for w in 0..8 {
                            write_volatile(in_ep0.add(w), read_volatile(out_ep0.add(w)));
                        }
                        let dw1 = (read_volatile(in_ep0.add(1)) & 0x0000_FFFF) | (b_mps0 << 16);
                        write_volatile(in_ep0.add(1), dw1);
                    }
                    fence(Ordering::SeqCst);
                    let _ = self.send_cmd(Trb {
                        param: in_p,
                        status: 0,
                        control: (13 << 10) | ((slot_id as u32) << 24), // Evaluate Context
                    });
                }
            }
        }
        let get_dev = [0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 18, 0x00];
        let mut dev_class = 0u8;
        let mut vid = 0u16;
        let mut pid = 0u16;
        if self.control_transfer(slot_id, &mut ep0, get_dev, Some((desc_p, 18))) {
            let d = unsafe { core::slice::from_raw_parts(desc_v as *const u8, 18) };
            dev_class = d[4];
            vid = u16::from_le_bytes([d[8], d[9]]);
            pid = u16::from_le_bytes([d[10], d[11]]);
        }

        // 5. GET_DESCRIPTOR (Configuration 0): read 9-byte header first to get full wTotalLength
        // (composite gaming dongles like Logitech LIGHTSPEED often exceed 255 bytes!).
        let get_cfg9 = [0x80, 0x06, 0x00, 0x02, 0x00, 0x00, 9, 0x00];
        if !self.control_transfer(slot_id, &mut ep0, get_cfg9, Some((desc_p, 9))) {
            self.diag.push(format!("{}:{:04x}:{:04x}:cfg_err", tag, vid, pid));
            return;
        }
        let hdr9 = unsafe { core::slice::from_raw_parts(desc_v as *const u8, 9) };
        if hdr9[0] < 9 || hdr9[1] != 2 {
            return;
        }
        let full_len = (u16::from_le_bytes([hdr9[2], hdr9[3]]) as usize).clamp(9, 1024);
        let get_cfg = [
            0x80,
            0x06,
            0x00,
            0x02,
            0x00,
            0x00,
            (full_len & 0xFF) as u8,
            ((full_len >> 8) & 0xFF) as u8,
        ];
        if !self.control_transfer(slot_id, &mut ep0, get_cfg, Some((desc_p, full_len as u16))) {
            self.diag.push(format!("{}:{:04x}:{:04x}:cfg_err", tag, vid, pid));
            return;
        }

        let desc = unsafe { core::slice::from_raw_parts(desc_v as *const u8, full_len) };
        if desc[0] < 9 || desc[1] != 2 {
            return;
        }
        let total_len = full_len;
        let cfg_val = desc[5];

        // 5b. USB Hub support (class 0x09, up to 3 levels deep — USB 2.0 & USB 3.0 SuperSpeed hubs!)
        if dev_class == 0x09 && depth < 3 {
            self.hubs_found += 1;
            // Find the Hub's Interrupt IN status-change endpoint from its Config Descriptor
            // (strict AMD/Intel xHCI 1.1/1.2 requires a valid endpoint when sending Configure Endpoint!).
            let mut hub_ep: Option<(u8, u16, u8)> = None;
            let mut hpos = 0usize;
            while hpos + 2 <= total_len {
                let blen = desc[hpos] as usize;
                let btype = desc[hpos + 1];
                if blen < 2 || hpos + blen > total_len {
                    break;
                }
                if btype == 5 && blen >= 7 {
                    let ep_addr = desc[hpos + 2];
                    let bm_attr = desc[hpos + 3];
                    let mps = u16::from_le_bytes([desc[hpos + 4], desc[hpos + 5]]) & 0x7FF;
                    let intv = desc[hpos + 6];
                    if (ep_addr & 0x80) != 0 && (bm_attr & 3) == 3 {
                        let ep_num = ep_addr & 0x0F;
                        if ep_num >= 1 && ep_num <= 15 {
                            hub_ep = Some((ep_num, mps.clamp(1, 64), intv));
                            break;
                        }
                    }
                }
                hpos += blen;
            }

            let set_cfg = [0x00, 0x09, cfg_val, 0x00, 0x00, 0x00, 0x00, 0x00];
            if !self.control_transfer(slot_id, &mut ep0, set_cfg, None) {
                self.diag.push(format!("{}:hub_scfg", tag));
                return;
            }
            // USB 3.0 Spec §10.14.2.9: SuperSpeed hubs MUST receive SET_HUB_DEPTH before port ops!
            if speed >= 4 {
                let set_depth = [0x20, 0x0C, depth, 0x00, 0x00, 0x00, 0x00, 0x00];
                let _ = self.control_transfer(slot_id, &mut ep0, set_depth, None);
            }
            // Read USB 2.0 (0x29, 16B) or USB 3.0 (0x2A, 12B) Hub Descriptor
            let (hub_desc_type, hub_desc_len) = if speed >= 4 { (0x2A, 12u16) } else { (0x29, 16u16) };
            let get_hub = [0xA0, 0x06, 0x00, hub_desc_type, 0x00, 0x00, hub_desc_len as u8, 0x00];
            let mut n_ports = 4u8;
            let mut pwr_good_ms = 100u64;
            let mut ttt = 0u32;
            if self.control_transfer(slot_id, &mut ep0, get_hub, Some((desc_p, hub_desc_len))) {
                let hd = unsafe { core::slice::from_raw_parts(desc_v as *const u8, hub_desc_len as usize) };
                if hd[2] > 0 {
                    n_ports = hd[2].min(15);
                }
                if speed == 3 {
                    // wHubCharacteristics bits 6:5 = TT Think Time (0..=3)
                    ttt = ((hd[3] >> 5) & 0x3) as u32;
                }
                if hd[5] > 0 {
                    pwr_good_ms = ((hd[5] as u64) * 2).clamp(100, 300);
                }
            }
            // xHCI 1.1/1.2 §6.2.2.3: Hub=1 (bit 26), NumberOfPorts (DW1 bits 31:24) & TTT (DW2 bits 17:16)
            // MUST be committed via Configure Endpoint (TRB Type 12) alongside the Hub's Interrupt IN EP!
            let _hub_ep_ring = hub_ep.and_then(|(ep_num, mps, intv)| {
                let ring = Ring::new()?;
                Some((ep_num, mps, intv, ring))
            });
            unsafe {
                core::ptr::write_bytes(in_v, 0, 4096);
                let icc = in_v as *mut u32;
                let mut add_flags: u32 = 1 << 0; // Add Slot Context
                let out_slot = dev_v as *const u32;
                let in_slot = (in_v as usize + self.ctx_size) as *mut u32;
                for w in 0..8 {
                    write_volatile(in_slot.add(w), read_volatile(out_slot.add(w)));
                }
                let mut dw0 = read_volatile(in_slot.add(0)) | (1 << 26); // Hub = 1
                if let Some((ep_num, mps, intv, ref ring)) = _hub_ep_ring {
                    let dci = (ep_num * 2 + 1) as u32;
                    add_flags |= 1 << dci;
                    let old_ent = (dw0 >> 27) & 0x1F;
                    let new_ent = old_ent.max(dci);
                    dw0 = (dw0 & !(0x1F << 27)) | (new_ent << 27);
                    let xhci_intv: u32 = if speed >= 3 {
                        (intv as u32).saturating_sub(1).clamp(3, 15)
                    } else {
                        7
                    };
                    let ep_ctx = (in_v as usize + (1 + dci as usize) * self.ctx_size) as *mut u32;
                    write_volatile(ep_ctx.add(0), xhci_intv << 16);
                    write_volatile(ep_ctx.add(1), (3 << 1) | (7 << 3) | ((mps as u32) << 16));
                    write_volatile(ep_ctx.add(2), (ring.phys as u32) | 1);
                    write_volatile(ep_ctx.add(3), (ring.phys >> 32) as u32);
                    write_volatile(ep_ctx.add(4), (mps as u32) | ((mps as u32) << 16));
                }
                let dw1 = (read_volatile(in_slot.add(1)) & 0x00FF_FFFF) | ((n_ports as u32) << 24);
                let dw2 = (read_volatile(in_slot.add(2)) & !(0x3 << 16)) | (ttt << 16);
                write_volatile(icc.add(1), add_flags);
                write_volatile(in_slot.add(0), dw0);
                write_volatile(in_slot.add(1), dw1);
                write_volatile(in_slot.add(2), dw2);
            }
            fence(Ordering::SeqCst);
            if let Some((hcomp, _)) = self.send_cmd(Trb {
                param: in_p,
                status: 0,
                control: (12 << 10) | ((slot_id as u32) << 24), // Configure Endpoint
            }) {
                if hcomp != 1 {
                    self.diag.push(format!("{}:hcfg={}", tag, hcomp));
                }
            }

            // Power ON all downstream hub ports (SET_FEATURE PORT_POWER = 8)
            for hp in 1..=n_ports {
                let pwr = [0x23, 0x03, 8, 0x00, hp, 0x00, 0x00, 0x00];
                let _ = self.control_transfer(slot_id, &mut ep0, pwr, None);
            }
            // Wait bPwrOn2PwrGood + connect debounce for external USB 3.0 hubs & wireless dongles
            delay_ms(pwr_good_ms + 200);

            // CRITICAL USB 2.0 SPEC (§9.1.1.3): Reset and address ONE downstream port at a time!
            // Resetting multiple ports before calling Address Device leaves multiple devices at
            // USB address 0 simultaneously, causing electrical bus collisions (addr=4 Transaction Error)!
            for hp in 1..=n_ports {
                let get_ps = [0xA3, 0x00, 0x00, 0x00, hp, 0x00, 4, 0x00];
                if self.control_transfer(slot_id, &mut ep0, get_ps, Some((desc_p, 4))) {
                    let ps = unsafe { core::slice::from_raw_parts(desc_v as *const u8, 4) };
                    let st = u16::from_le_bytes([ps[0], ps[1]]);
                    if (st & 1) != 0 {
                        // SuperSpeed (USB 3.0) ports auto-enable via link training; only reset if not enabled yet!
                        let mut st2 = st;
                        if speed < 4 || (st & 2) == 0 {
                            // PORT_RESET = 4
                            let rst = [0x23, 0x03, 4, 0x00, hp, 0x00, 0x00, 0x00];
                            let _ = self.control_transfer(slot_id, &mut ep0, rst, None);
                            delay_ms(70);
                            // Clear C_PORT_RESET = 20
                            let clr = [0x23, 0x01, 20, 0x00, hp, 0x00, 0x00, 0x00];
                            let _ = self.control_transfer(slot_id, &mut ep0, clr, None);
                            delay_ms(20);
                            if self.control_transfer(slot_id, &mut ep0, get_ps, Some((desc_p, 4))) {
                                let ps2 = unsafe { core::slice::from_raw_parts(desc_v as *const u8, 4) };
                                st2 = u16::from_le_bytes([ps2[0], ps2[1]]);
                            } else {
                                st2 = 0;
                            }
                        }
                        if (st2 & 2) != 0 {
                            let cspd = if speed >= 4 {
                                4
                            } else if (st2 & (1 << 9)) != 0 {
                                2 // Low-Speed
                            } else if (st2 & (1 << 10)) != 0 {
                                3 // High-Speed
                            } else {
                                1 // Full-Speed
                            };
                            let child_route = route_string | (((hp as u32) & 0xF) << ((depth as u32) * 4));
                            self.enumerate_device(root_port, child_route, slot_id, hp, cspd, depth + 1);
                        }
                    }
                }
            }
            return;
        }

        // Walk interfaces to find all HID Boot Keyboards (class 3, proto 1) & Mice (class 3, proto 2)
        struct FoundHid {
            iface_num: u8,
            kind: HidKind,
            ep_num: u8,
            max_pkt: u16,
            interval: u8,
        }
        let mut found_hids: Vec<FoundHid> = Vec::new();
        let mut cur_iface: Option<(u8, HidKind)> = None;
        let mut pos = 0usize;
        while pos + 2 <= total_len {
            let blen = desc[pos] as usize;
            let btype = desc[pos + 1];
            if blen < 2 || pos + blen > total_len {
                break;
            }
            if btype == 4 && blen >= 9 {
                let inum = desc[pos + 2];
                let iclass = desc[pos + 5];
                let iproto = desc[pos + 7];
                cur_iface = if iclass == 0x03 && iproto == 1 {
                    Some((inum, HidKind::Keyboard))
                } else if iclass == 0x03 && iproto == 2 {
                    Some((inum, HidKind::Mouse))
                } else {
                    None
                };
            } else if btype == 5 && blen >= 7 {
                if let Some((inum, kind)) = cur_iface {
                    let ep_addr = desc[pos + 2];
                    let bm_attr = desc[pos + 3];
                    let max_pkt = u16::from_le_bytes([desc[pos + 4], desc[pos + 5]]) & 0x7FF;
                    let interval = desc[pos + 6];
                    // Interrupt IN endpoint (bit 7 = IN, bmAttributes & 3 = Interrupt)
                    if (ep_addr & 0x80) != 0 && (bm_attr & 3) == 3 {
                        let ep_num = ep_addr & 0x0F;
                        if ep_num >= 1 && ep_num <= 15 {
                            found_hids.push(FoundHid {
                                iface_num: inum,
                                kind,
                                ep_num,
                                max_pkt: max_pkt.clamp(4, 64),
                                interval,
                            });
                            cur_iface = None; // Take first Interrupt IN per HID interface
                        }
                    }
                }
            }
            pos += blen;
        }

        if found_hids.is_empty() {
            return;
        }

        // 5. SET_CONFIGURATION(cfg_val)
        let set_cfg = [0x00, 0x09, cfg_val, 0x00, 0x00, 0x00, 0x00, 0x00];
        if !self.control_transfer(slot_id, &mut ep0, set_cfg, None) {
            return;
        }

        // 6. Configure each HID Boot Keyboard / Mouse interface
        for fh in found_hids {
            // SET_PROTOCOL(0 = Boot Protocol) on this interface
            let set_proto = [0x21, 0x0B, 0x00, 0x00, fh.iface_num, 0x00, 0x00, 0x00];
            let _ = self.control_transfer(slot_id, &mut ep0, set_proto, None);
            // SET_IDLE(0 = report only on change)
            let set_idle = [0x21, 0x0A, 0x00, 0x00, fh.iface_num, 0x00, 0x00, 0x00];
            let _ = self.control_transfer(slot_id, &mut ep0, set_idle, None);

            let (Some(ep_ring), Some((rbuf_p, rbuf_v))) = (Ring::new(), memory::alloc_dma_page()) else {
                continue;
            };
            let dci = fh.ep_num * 2 + 1; // IN endpoint DCI

            // Compute xHCI Interval encoding (125us frames: 2^interval)
            let xhci_interval: u32 = if speed == 1 || speed == 2 {
                // FS/LS: bInterval is in ms (1..255) -> convert to 125us exponent (3..10)
                let ms = (fh.interval as u32).max(1);
                let mut exp = 3u32;
                while exp < 10 && (1u32 << (exp - 3)) < ms {
                    exp += 1;
                }
                exp
            } else {
                // HS/SS: bInterval is 1..16 -> xHCI interval = bInterval - 1
                (fh.interval as u32).saturating_sub(1).clamp(3, 15)
            };

            unsafe {
                core::ptr::write_bytes(in_v, 0, 4096);
                let icc = in_v as *mut u32;
                write_volatile(icc.add(1), (1 << 0) | (1 << (dci as u32)));

                // Copy current Slot Context from Output Device Context and update ContextEntries
                let out_slot = dev_v as *const u32;
                let in_slot = (in_v as usize + self.ctx_size) as *mut u32;
                for w in 0..8 {
                    write_volatile(in_slot.add(w), read_volatile(out_slot.add(w)));
                }
                let dw0 = read_volatile(in_slot.add(0));
                let old_ent = (dw0 >> 27) & 0x1F;
                let new_ent = old_ent.max(dci as u32);
                write_volatile(in_slot.add(0), (dw0 & !(0x1F << 27)) | (new_ent << 27));

                // Interrupt IN Endpoint Context at (1 + dci) * ctx_size
                let ep_ctx = (in_v as usize + (1 + dci as usize) * self.ctx_size) as *mut u32;
                write_volatile(ep_ctx.add(0), xhci_interval << 16);
                // CErr=3 | EPType=7 (Interrupt IN) | MaxPacketSize
                write_volatile(ep_ctx.add(1), (3 << 1) | (7 << 3) | ((fh.max_pkt as u32) << 16));
                write_volatile(ep_ctx.add(2), (ep_ring.phys as u32) | 1);
                write_volatile(ep_ctx.add(3), (ep_ring.phys >> 32) as u32);
                // AvgTRBLen=8 | MaxESITPayload
                write_volatile(ep_ctx.add(4), 8 | ((fh.max_pkt as u32) << 16));
            }
            fence(Ordering::SeqCst);

            // Configure Endpoint (TRB type 12)
            let Some((ccomp, _)) = self.send_cmd(Trb {
                param: in_p,
                status: 0,
                control: (12 << 10) | ((slot_id as u32) << 24),
            }) else {
                continue;
            };
            if ccomp != 1 {
                continue;
            }

            let hid_idx = self.hids.len();
            self.hids.push(HidEndpoint {
                slot_id,
                dci,
                kind: fh.kind,
                max_pkt: fh.max_pkt,
                ring: ep_ring,
                buf_phys: rbuf_p,
                buf_virt: rbuf_v as usize,
                prev_kbd: [0u8; 8],
                repeat_key: 0,
                repeat_next_tick: 0,
            });
            self.queue_hid_trb(hid_idx);
        }
    }
}

/// Convert a USB HID Usage ID (Boot Keyboard) to a PS/2 Set 1 scancode `(extended_e0, code)`.
fn hid_usage_to_ps2(usage: u8) -> Option<(bool, u8)> {
    let sc = match usage {
        0x04 => (false, 0x1E), // A
        0x05 => (false, 0x30), // B
        0x06 => (false, 0x2E), // C
        0x07 => (false, 0x20), // D
        0x08 => (false, 0x12), // E
        0x09 => (false, 0x21), // F
        0x0A => (false, 0x22), // G
        0x0B => (false, 0x23), // H
        0x0C => (false, 0x17), // I
        0x0D => (false, 0x24), // J
        0x0E => (false, 0x25), // K
        0x0F => (false, 0x26), // L
        0x10 => (false, 0x32), // M
        0x11 => (false, 0x31), // N
        0x12 => (false, 0x18), // O
        0x13 => (false, 0x19), // P
        0x14 => (false, 0x10), // Q
        0x15 => (false, 0x13), // R
        0x16 => (false, 0x1F), // S
        0x17 => (false, 0x14), // T
        0x18 => (false, 0x16), // U
        0x19 => (false, 0x2F), // V
        0x1A => (false, 0x11), // W
        0x1B => (false, 0x2D), // X
        0x1C => (false, 0x15), // Y
        0x1D => (false, 0x2C), // Z
        0x1E => (false, 0x02), // 1
        0x1F => (false, 0x03), // 2
        0x20 => (false, 0x04), // 3
        0x21 => (false, 0x05), // 4
        0x22 => (false, 0x06), // 5
        0x23 => (false, 0x07), // 6
        0x24 => (false, 0x08), // 7
        0x25 => (false, 0x09), // 8
        0x26 => (false, 0x0A), // 9
        0x27 => (false, 0x0B), // 0
        0x28 => (false, 0x1C), // Enter
        0x29 => (false, 0x01), // Escape
        0x2A => (false, 0x0E), // Backspace
        0x2B => (false, 0x0F), // Tab
        0x2C => (false, 0x39), // Space
        0x2D => (false, 0x0C), // -
        0x2E => (false, 0x0D), // =
        0x2F => (false, 0x1A), // [
        0x30 => (false, 0x1B), // ]
        0x31 => (false, 0x2B), // \
        0x33 => (false, 0x27), // ;
        0x34 => (false, 0x28), // '
        0x35 => (false, 0x29), // `
        0x36 => (false, 0x33), // ,
        0x37 => (false, 0x34), // .
        0x38 => (false, 0x35), // /
        0x39 => (false, 0x3A), // CapsLock
        0x3A => (false, 0x3B), // F1
        0x3B => (false, 0x3C), // F2
        0x3C => (false, 0x3D), // F3
        0x3D => (false, 0x3E), // F4
        0x3E => (false, 0x3F), // F5
        0x3F => (false, 0x40), // F6
        0x40 => (false, 0x41), // F7
        0x41 => (false, 0x42), // F8
        0x42 => (false, 0x43), // F9
        0x43 => (false, 0x44), // F10
        0x44 => (false, 0x57), // F11
        0x45 => (false, 0x58), // F12
        0x4A => (true, 0x47),  // Home
        0x4B => (true, 0x49),  // PageUp
        0x4C => (true, 0x53),  // Delete
        0x4D => (true, 0x4F),  // End
        0x4E => (true, 0x51),  // PageDown
        0x7F => (true, 0x20),  // Keyboard Mute (E0 20)
        0x80 => (true, 0x30),  // Keyboard Volume Up (E0 30)
        0x81 => (true, 0x2E),  // Keyboard Volume Down (E0 2E)
        0x4F => (true, 0x4D),  // Right
        0x50 => (true, 0x4B),  // Left
        0x51 => (true, 0x50),  // Down
        0x52 => (true, 0x48),  // Up
        _ => return None,
    };
    Some(sc)
}

fn emit_ps2(ext: bool, code: u8, pressed: bool) {
    if ext {
        interrupts::inject_scancode(0xE0);
    }
    interrupts::inject_scancode(if pressed { code } else { code | 0x80 });
}

fn process_kbd_report(h: &mut HidEndpoint, cur: &[u8; 8]) {
    // Modifier bits: 0=LCtrl, 1=LShift, 2=LAlt, 4=RCtrl, 5=RShift, 6=RAlt
    const MODS: [(u8, bool, u8); 6] = [
        (0, false, 0x1D), // LCtrl
        (1, false, 0x2A), // LShift
        (2, false, 0x38), // LAlt
        (4, true, 0x1D),  // RCtrl
        (5, false, 0x36), // RShift
        (6, true, 0x38),  // RAlt
    ];
    let diff = h.prev_kbd[0] ^ cur[0];
    for &(bit, ext, sc) in &MODS {
        if (diff & (1 << bit)) != 0 {
            let pressed = (cur[0] & (1 << bit)) != 0;
            emit_ps2(ext, sc, pressed);
        }
    }

    // Released keys
    for &k in &h.prev_kbd[2..8] {
        if k >= 4 && !cur[2..8].contains(&k) {
            if let Some((ext, sc)) = hid_usage_to_ps2(k) {
                emit_ps2(ext, sc, false);
            }
            if h.repeat_key == k {
                h.repeat_key = 0;
            }
        }
    }
    // Newly pressed keys (start software typematic repeat after ~350 ms)
    let now = interrupts::ticks();
    for &k in &cur[2..8] {
        if k >= 4 && !h.prev_kbd[2..8].contains(&k) {
            if let Some((ext, sc)) = hid_usage_to_ps2(k) {
                emit_ps2(ext, sc, true);
                h.repeat_key = k;
                h.repeat_next_tick = now.wrapping_add(21); // ~350 ms initial delay @ 60 Hz
            }
        }
    }
    h.prev_kbd = *cur;
}

/// Initialize all PCIe xHCI controllers, perform BIOS handoff, and enumerate USB HID Keyboards & Mice.
pub fn init() {
    let devices = pci::scan();
    let mut found = Vec::new();

    for dev in devices {
        if dev.class_code != 0x0C || dev.subclass != 0x03 || dev.prog_if != 0x30 {
            continue;
        }
        let Some(bar0) = dev.read_bar_mmio(0) else {
            continue;
        };
        if bar0 == 0 {
            continue;
        }
        dev.enable_bus_master_and_mmio();

        let Some(mmio_ptr) = memory::map_mmio(bar0, 0x10000) else {
            continue;
        };
        let mmio = mmio_ptr as usize;

        unsafe {
            let cap0 = r32(mmio, 0x00);
            let cap_len = (cap0 & 0xFF) as usize;
            let hci_version = (cap0 >> 16) as u16;
            let hcsparams1 = r32(mmio, 0x04);
            let hcsparams2 = r32(mmio, 0x08);
            let hccparams1 = r32(mmio, 0x10);
            let db_off = (r32(mmio, 0x14) & !0x3) as usize;
            let rt_off = (r32(mmio, 0x18) & !0x1F) as usize;
            let max_slots = ((hcsparams1 & 0xFF) as u8).min(64);
            let max_ports = ((hcsparams1 >> 24) & 0xFF) as u8;
            let ctx_size = if (hccparams1 & (1 << 2)) != 0 { 64 } else { 32 };
            let xecp_off = (((hccparams1 >> 16) & 0xFFFF) as usize) * 4;
            let max_scratch = (((hcsparams2 >> 21) & 0x1F) << 5) | ((hcsparams2 >> 27) & 0x1F);

            if cap_len < 0x20 || cap_len > 0x200 || max_ports == 0 || max_slots == 0 {
                continue;
            }

            // 1. BIOS-to-OS Ownership Handoff (USBLEGSUP, Cap ID == 1)
            let mut os_owned = false;
            if xecp_off != 0 && xecp_off < 0xF000 {
                let mut off = xecp_off;
                for _ in 0..32 {
                    if off + 4 > 0x10000 {
                        break;
                    }
                    let cap = r32(mmio, off);
                    let id = (cap & 0xFF) as u8;
                    let next = ((cap >> 8) & 0xFF) as usize;
                    if id == 1 {
                        w32(mmio, off, cap | (1 << 24));
                        let t0 = interrupts::ticks();
                        let lim = ((500 * interrupts::TIMER_HZ) / 1000).max(30);
                        while interrupts::ticks().wrapping_sub(t0) < lim {
                            if (r32(mmio, off) & (1 << 16)) == 0 {
                                break;
                            }
                            core::hint::spin_loop();
                        }
                        os_owned = true;
                        break;
                    }
                    if next == 0 {
                        break;
                    }
                    off += next * 4;
                }
            }

            let op = mmio + cap_len;

            // 2. Halt & Reset controller (HCRST)
            let cmd = r32(op, 0x00);
            w32(op, 0x00, cmd & !1);
            let t_halt = interrupts::ticks();
            let lim_halt = ((300 * interrupts::TIMER_HZ) / 1000).max(18);
            while interrupts::ticks().wrapping_sub(t_halt) < lim_halt {
                if (r32(op, 0x04) & 1) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            w32(op, 0x00, 1 << 1);
            let t_rst = interrupts::ticks();
            let lim_rst = ((500 * interrupts::TIMER_HZ) / 1000).max(30);
            while interrupts::ticks().wrapping_sub(t_rst) < lim_rst {
                if (r32(op, 0x00) & (1 << 1)) == 0 && (r32(op, 0x04) & (1 << 11)) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }

            // 3. Allocate DCBAA, Scratchpad Buffers, Command Ring, Event Ring & ERST
            let (Some((dcbaa_p, dcbaa_v)), Some(cmd_ring), Some((evt_p, evt_v)), Some((erst_p, erst_v))) = (
                memory::alloc_dma_page(),
                Ring::new(),
                memory::alloc_dma_page(),
                memory::alloc_dma_page(),
            ) else {
                continue;
            };

            // Required on Intel/AMD desktop xHCI: Scratchpad Buffer Array at DCBAA[0]
            let sp_cnt = (max_scratch as usize).min(64);
            if sp_cnt > 0 {
                if let Some((sp_arr_p, sp_arr_v)) = memory::alloc_dma_page() {
                    let arr = sp_arr_v as *mut u64;
                    for i in 0..sp_cnt {
                        if let Some((pg_p, _)) = memory::alloc_dma_page() {
                            write_volatile(arr.add(i), pg_p);
                        }
                    }
                    write_volatile(dcbaa_v as *mut u64, sp_arr_p);
                }
            }

            w32(op, 0x38, max_slots as u32); // CONFIG.MaxSlotsEn
            w64(op, 0x30, dcbaa_p);          // DCBAAP
            w64(op, 0x18, cmd_ring.phys | 1); // CRCR (RCS=1)

            let erst_entry = erst_v as *mut u64;
            write_volatile(erst_entry, evt_p);
            write_volatile(erst_entry.add(1), RING_TRBS as u64);
            fence(Ordering::SeqCst);

            let ir0 = mmio + rt_off + 0x20;
            w32(ir0, 0x00, 0);        // IMAN = 0 (disable xHCI PCI/MSI interrupts — polling mode!)
            w32(ir0, 0x04, 0);        // IMOD = 0
            w32(ir0, 0x08, 1);        // ERSTSZ
            w64(ir0, 0x18, evt_p);    // ERDP
            w64(ir0, 0x10, erst_p);   // ERSTBA
            w32(op, 0x04, 0xFFFF_FFFF); // Clear any pending USBSTS bits

            // 4. Start controller (Run/Stop = 1)
            w32(op, 0x00, 1);
            let mut running = false;
            let t_run = interrupts::ticks();
            let lim_run = ((300 * interrupts::TIMER_HZ) / 1000).max(18);
            while interrupts::ticks().wrapping_sub(t_run) < lim_run {
                if (r32(op, 0x04) & 1) == 0 {
                    running = true;
                    break;
                }
                core::hint::spin_loop();
            }

            let mut ctrl = XhciController {
                vendor_id: dev.vendor_id,
                device_id: dev.device_id,
                mmio,
                cap_len,
                db_off,
                rt_off,
                hci_version,
                max_slots,
                max_ports,
                ctx_size,
                xecp_off,
                os_owned,
                running,
                dcbaa_virt: dcbaa_v as usize,
                cmd_ring,
                evt_phys: evt_p,
                evt_virt: evt_v as usize,
                evt_deq: 0,
                evt_cycle: 1,
                hids: Vec::new(),
                hubs_found: 0,
                diag: Vec::new(),
            };

            // 5. Ensure Port Power (PP = bit 9) is ON on all root ports & wait 250 ms for real desktop hardware!
            if ctrl.running {
                let op = ctrl.mmio + ctrl.cap_len;
                for p in 0..ctrl.max_ports {
                    let off = 0x400 + (p as usize) * 0x10;
                    let ps = r32(op, off);
                    if (ps & (1 << 9)) == 0 {
                        w32(op, off, (ps & 0x0E01_C3E0) | (1 << 9));
                    }
                }
                delay_ms(250);
                for p in 1..=ctrl.max_ports {
                    ctrl.enumerate_port(p);
                }
            }

            found.push(ctrl);
        }
    }

    *XHCI_CTRLS.lock() = found;
}

/// Non-blocking poll of all xHCI Event Rings for USB HID Keyboard & Mouse reports.
pub fn poll_hid() {
    let Some(mut guard) = XHCI_CTRLS.try_lock() else {
        return;
    };
    for c in guard.iter_mut() {
        if !c.running || c.hids.is_empty() {
            continue;
        }
        for _ in 0..16 {
            let Some(ev) = c.pop_event() else {
                break;
            };
            let etype = (ev.control >> 10) & 0x3F;
            if etype != 32 {
                continue;
            }
            let slot_id = ((ev.control >> 24) & 0xFF) as u8;
            let ep_id = ((ev.control >> 16) & 0x1F) as u8;
            let comp = ((ev.status >> 24) & 0xFF) as u8;
            if let Some(hidx) = c.hids.iter().position(|h| h.slot_id == slot_id && h.dci == ep_id) {
                if comp == 1 || comp == 13 {
                    let h = &mut c.hids[hidx];
                    match h.kind {
                        HidKind::Keyboard => {
                            let mut rep = [0u8; 8];
                            unsafe {
                                core::ptr::copy_nonoverlapping(h.buf_virt as *const u8, rep.as_mut_ptr(), 8);
                            }
                            process_kbd_report(h, &rep);
                        }
                        HidKind::Mouse => {
                            let mut rep = [0u8; 4];
                            unsafe {
                                core::ptr::copy_nonoverlapping(h.buf_virt as *const u8, rep.as_mut_ptr(), 4);
                            }
                            let buttons = rep[0] & 0x07;
                            let dx = rep[1] as i8 as i32;
                            let dy = rep[2] as i8 as i32;
                            let wheel = if h.max_pkt >= 4 { -(rep[3] as i8 as i32) } else { 0 };
                            mouse::inject_hid_event(dx, dy, buttons, wheel);
                        }
                    }
                    c.queue_hid_trb(hidx);
                } else if comp != 6 && comp != 22 {
                    // Re-arm on transient wireless RF / transaction glitches (keep polling alive!)
                    c.queue_hid_trb(hidx);
                }
            }
        }
        // Software typematic auto-repeat for held USB HID keys (Backspace, Arrows, letters, etc.)
        let now = interrupts::ticks();
        for h in c.hids.iter_mut() {
            if h.kind == HidKind::Keyboard && h.repeat_key >= 4 && now >= h.repeat_next_tick {
                if let Some((ext, sc)) = hid_usage_to_ps2(h.repeat_key) {
                    emit_ps2(ext, sc, true);
                }
                h.repeat_next_tick = now.wrapping_add(2); // ~30 keys/sec repeat rate
            }
        }
    }
}

pub fn takeover_and_init() -> usize {
    init();
    XHCI_CTRLS.lock().iter().filter(|c| c.running).count()
}

pub fn controller_count() -> usize {
    XHCI_CTRLS.lock().len()
}

/// Concise 1-line boot diagnostic printed on the welcome screen (invaluable on UEFI bare-metal!).
pub fn boot_summary() -> Option<String> {
    let guard = XHCI_CTRLS.lock();
    if guard.is_empty() {
        return None;
    }
    let ctrls = guard.len();
    let mut ports_conn = 0usize;
    let mut hubs = 0usize;
    let mut kbds = 0usize;
    let mut mice = 0usize;
    let mut diags: Vec<String> = Vec::new();
    for (ci, c) in guard.iter().enumerate() {
        hubs += c.hubs_found;
        kbds += c.hids.iter().filter(|h| h.kind == HidKind::Keyboard).count();
        mice += c.hids.iter().filter(|h| h.kind == HidKind::Mouse).count();
        let op = c.mmio + c.cap_len;
        for p in 0..c.max_ports {
            let ps = unsafe { r32(op, 0x400 + (p as usize) * 0x10) };
            if (ps & 1) != 0 {
                ports_conn += 1;
            }
        }
        for d in c.diag.iter().take(4) {
            diags.push(format!("c{}.{}", ci, d));
        }
    }
    let mut s = format!(
        "USB xHCI: {} ctrl(s) | {} port(s) | {} hub(s) | HID: {} kbd, {} mouse",
        ctrls, ports_conn, hubs, kbds, mice
    );
    if kbds == 0 && !diags.is_empty() {
        s.push_str(" [");
        s.push_str(&diags.join(" "));
        s.push(']');
    }
    Some(s)
}

pub fn list_controllers() -> Vec<XhciControllerInfo> {
    let guard = XHCI_CTRLS.lock();
    let mut out = Vec::new();
    for (idx, c) in guard.iter().enumerate() {
        let mut ports = Vec::new();
        let op = c.mmio + c.cap_len;
        for p in 0..c.max_ports {
            let portsc = unsafe { r32(op, 0x400 + (p as usize) * 0x10) };
            let connected = (portsc & 1) != 0;
            let enabled = (portsc & 2) != 0;
            let speed_code = ((portsc >> 10) & 0xF) as u8;
            if connected {
                ports.push(XhciPortInfo {
                    port_num: p + 1,
                    connected,
                    enabled,
                    speed: speed_name(speed_code),
                });
            }
        }
        let hid_keyboards = c.hids.iter().filter(|h| h.kind == HidKind::Keyboard).count();
        let hid_mice = c.hids.iter().filter(|h| h.kind == HidKind::Mouse).count();
        out.push(XhciControllerInfo {
            index: idx,
            vendor_id: c.vendor_id,
            device_id: c.device_id,
            hci_version: c.hci_version,
            max_slots: c.max_slots,
            max_ports: c.max_ports,
            os_owned: c.os_owned,
            running: c.running,
            hid_keyboards,
            hid_mice,
            ports,
        });
    }
    out
}
