//! System shell commands (`date`, `time`, `tz`/`timezone`, `mem`, `reboot`).

use x86_64::instructions::port::Port;

use crate::println;
use crate::vga_buffer::{self, Color};

pub(super) fn cmd_date() {
    let dt = crate::rtc::read_datetime();
    println!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {} ({})",
        dt.year,
        dt.month,
        dt.day,
        dt.hour,
        dt.minute,
        dt.second,
        crate::rtc::tz_label(),
        crate::rtc::tz_offset_str()
    );
}

pub(super) fn cmd_time() {
    let dt = crate::rtc::read_datetime();
    println!(
        "{:02}:{:02}:{:02} {}",
        dt.hour,
        dt.minute,
        dt.second,
        crate::rtc::tz_label()
    );
}

pub(super) fn cmd_tz(arg: &str) {
    let spec = arg.trim();
    if spec.is_empty() {
        let dt = crate::rtc::read_datetime();
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!(
            "Timezone: {} ({})  |  Local: {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            crate::rtc::tz_label(),
            crate::rtc::tz_offset_str(),
            dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
        );
        vga_buffer::clear_color();
        println!("Usage: tz <EST|EDT|CET|PST|UTC|Montreal|Paris|-5|+1|+5:30|list>");
    } else if spec.eq_ignore_ascii_case("list") || spec == "-l" || spec == "help" {
        vga_buffer::set_color(Color::LightCyan, Color::Black);
        println!("=== ArnsOS Timezones (also accepts cities & offsets like -5, +5:30) ===");
        vga_buffer::clear_color();
        for &(code, off, desc) in crate::rtc::TZ_PRESETS {
            let sign = if off < 0 { '-' } else { '+' };
            let a = off.unsigned_abs();
            println!("  {:<5}  UTC{}{:02}:{:02}  {}", code, sign, a / 60, a % 60, desc);
        }
    } else {
        match crate::rtc::set_timezone(spec, true) {
            Ok((label, _)) => {
                let dt = crate::rtc::read_datetime();
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!(
                    "Timezone saved: {} ({})  ->  {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    label,
                    crate::rtc::tz_offset_str(),
                    dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
                );
                vga_buffer::clear_color();
            }
            Err(e) => {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("tz: {}", e);
                vga_buffer::clear_color();
            }
        }
    }
}

pub(super) fn cmd_mem() {
    let (used, free, total) = crate::allocator::stats();
    let phys_mib = crate::allocator::phys_ram_bytes() / (1024 * 1024);
    println!(
        "Heap: {} MiB ({} KiB) used | {} MiB ({} KiB) free | {} MiB total | Phys RAM: {} MiB",
        used / (1024 * 1024),
        used / 1024,
        free / (1024 * 1024),
        free / 1024,
        total / (1024 * 1024),
        phys_mib
    );
}

pub(super) fn cmd_reboot() {
    if crate::ramfs::is_dirty() {
        println!("Syncing ArnsFS before reboot...");
        crate::ramfs::sync_if_dirty();
    }
    println!("Rebooting...");
    unsafe {
        let mut port = Port::<u8>::new(0x64);
        port.write(0xFE);
    }
}

pub(super) fn cmd_gpu(arg: &str) {
    let mut parts = arg.split_whitespace();
    let sub = parts.next().unwrap_or("info");
    let rest = parts.next().unwrap_or("");

    match sub {
        "isa" | "asm" | "shader" => {
            let code = crate::amdgpu::build_demo_compute_shader();
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!(
                "=== AMD GCN 4 (Polaris / GFX8.0) Built-in 64-Lane Compute Shader ({} bytes) ===",
                code.len() * 4
            );
            vga_buffer::clear_color();
            let mnemonics = [
                "v_lshlrev_b32   v1, 2, v0              ; byte_off = tid * 4",
                "v_add_u32       v2, vcc, s0, v1        ; addr_lo = out_ptr_lo + byte_off",
                "v_mov_b32       v3, s1                 ; addr_hi = out_ptr_hi",
                "v_mov_b32       v4, 0xCAFE0000         ; literal tag (word 0)",
                "  .literal      0xCAFE0000             ; literal payload (word 1)",
                "v_add_u32       v4, vcc, v0, v4        ; v4 = 0xCAFE0000 + tid",
                "flat_store_dw   v[2:3], v4 glc         ; store dword (word 0)",
                "  .flat_op2                            ; flat operands (word 1)",
                "s_waitcnt       vmcnt(0) lgkmcnt(0)    ; flush global store",
                "s_endpgm                               ; exit 64-thread wavefront",
            ];
            for (i, &dw) in code.iter().enumerate() {
                let desc = mnemonics.get(i).copied().unwrap_or("");
                println!("  +{:02X}:  0x{:08X}   {}", i * 4, dw, desc);
            }
            let mut pm4 = crate::amdgpu::Pm4Builder::new();
            pm4.acquire_mem_all();
            pm4.set_sh_reg(crate::amdgpu::MM_COMPUTE_NUM_THREAD_X, &[64, 1, 1]);
            pm4.dispatch_direct(1, 1, 1);
            pm4.release_mem_fence(0x0010_0000, 0xDEAD_BEEF);
            vga_buffer::set_color(Color::DarkGray, Color::Black);
            println!(
                "PM4 Type-3 Compute Ring Preview ({} dwords): hdr0=0x{:08X} dispatch=0x{:08X}",
                pm4.dwords.len(),
                pm4.dwords[0],
                pm4.dwords[11]
            );
            vga_buffer::clear_color();
        }
        "bench" | "vram" => match crate::amdgpu::bench_vram() {
            Ok(res) => {
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!(
                    "[amdgpu] BAR0 VRAM Scratch Test (+{} MiB, {} KiB, PAT-WC):",
                    res.scratch_offset_mb,
                    res.bytes_tested / 1024
                );
                vga_buffer::clear_color();
                println!("  CPU -> VRAM Write : {} MiB/s", res.write_mbs);
                println!("  VRAM -> CPU Read  : {} MiB/s", res.read_mbs);
                println!(
                    "  Data Integrity    : {}",
                    if res.verified_ok { "PASS (100% bit-exact)" } else { "FAIL (mismatch)" }
                );
            }
            Err(e) => {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("gpu bench: {}", e);
                vga_buffer::clear_color();
            }
        },
        "load" => {
            if rest.is_empty() {
                println!("Usage: gpu load <polaris10_mec.bin>");
                println!("  (Reads from ArnsFS, /fat/ USB, or /ntfs/ and uploads to Polaris MEC1)");
                return;
            }
            let data_opt = crate::ramfs::read(rest)
                .or_else(|| crate::fat32::read_file(rest).ok())
                .or_else(|| {
                    let stripped = rest.strip_prefix("/fat/").or_else(|| rest.strip_prefix("/usb/")).unwrap_or(rest);
                    crate::fat32::read_file(stripped).ok()
                })
                .or_else(|| {
                    let stripped = rest.strip_prefix("/ntfs/").unwrap_or(rest);
                    crate::ntfs::read_file(stripped).ok()
                });
            let Some(bytes) = data_opt else {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("gpu load: file not found '{}'", rest);
                vga_buffer::clear_color();
                return;
            };
            match crate::amdgpu::load_mec_firmware(&bytes) {
                Ok(hdr) => {
                    vga_buffer::set_color(Color::LightGreen, Color::Black);
                    println!(
                        "[amdgpu] MEC1 firmware loaded! ver=0x{:08X} ({} KiB, {} dwords, jt_off={}, jt_sz={})",
                        hdr.ucode_version,
                        hdr.ucode_size_bytes / 1024,
                        hdr.ucode_size_bytes / 4,
                        hdr.jt_offset,
                        hdr.jt_size
                    );
                    println!("[amdgpu] Compute HQD 0 (MEC1 Pipe 0 Queue 0) ACTIVE — ready for 'gpu dispatch'.");
                    vga_buffer::clear_color();
                }
                Err(e) => {
                    vga_buffer::set_color(Color::LightRed, Color::Black);
                    println!("gpu load error: {}", e);
                    vga_buffer::clear_color();
                }
            }
        }
        "dispatch" | "run" => match crate::amdgpu::dispatch_demo_shader() {
            Ok(msg) => {
                vga_buffer::set_color(Color::LightGreen, Color::Black);
                println!("[amdgpu] {}", msg);
                vga_buffer::clear_color();
            }
            Err(e) => {
                vga_buffer::set_color(Color::LightRed, Color::Black);
                println!("gpu dispatch: {}", e);
                vga_buffer::clear_color();
            }
        },
        "info" | "status" => {
            if let Some(t) = crate::amdgpu::telemetry() {
                vga_buffer::set_color(Color::LightCyan, Color::Black);
                println!("=== AMD Radeon Bare-Metal Compute Driver ===");
                vga_buffer::clear_color();
                println!(
                    "  Device      : {} (PCI {:02X}:{:02X}.{} | {:04X}:{:04X} rev 0x{:02X})",
                    t.model_name, t.bus, t.device, t.function, t.vendor_id, t.device_id, t.rev_id
                );
                println!(
                    "  Architecture: {} | {} CUs ({} Stream Processors)",
                    t.arch.name(),
                    t.compute_units,
                    t.compute_units * 64
                );
                println!(
                    "  VRAM (MMIO) : {} MiB  (BAR0=0x{:012X} [{} MiB aperture], FB_LOC=0x{:08X})",
                    t.vram_mb, t.bar0_phys, t.bar0_size_mb, t.fb_location
                );
                println!("  MMIO (BAR5) : 0x{:012X} (256 KiB mapped)", t.bar5_phys);
                match t.temp_c {
                    Some(c) => {
                        vga_buffer::set_color(Color::LightGreen, Color::Black);
                        println!("  SMU Temp    : {} C (live ixCG_MULT_THERMAL_STATUS)", c);
                        vga_buffer::clear_color();
                    }
                    None => println!("  SMU Temp    : N/A"),
                }
                println!(
                    "  Engine Regs : GRBM=0x{:08X} GRBM2=0x{:08X} SRBM=0x{:08X}",
                    t.grbm_status, t.grbm_status2, t.srbm_status
                );
                println!(
                    "  Compute MEC : {} | HQD0: {}",
                    if t.mec_loaded {
                        alloc::format!("LOADED (ver 0x{:08X}, {} dwords)", t.mec_version, t.mec_dwords)
                    } else {
                        alloc::string::String::from("NOT LOADED (run 'gpu load polaris10_mec.bin')")
                    },
                    if t.hqd_active { "ACTIVE" } else { "INACTIVE" }
                );
            } else {
                vga_buffer::set_color(Color::Yellow, Color::Black);
                println!("[amdgpu] No AMD Radeon PCIe GPU detected (vendor 0x1002).");
                vga_buffer::clear_color();
                let devs = crate::pci::scan();
                for d in devs.iter().filter(|d| d.class_code == 0x03) {
                    println!(
                        "  Display PCI : {:02X}:{:02X}.{} | {:04X}:{:04X} ({})",
                        d.bus, d.device, d.function, d.vendor_id, d.device_id, d.class_name()
                    );
                }
                vga_buffer::set_color(Color::DarkGray, Color::Black);
                println!("  Tip: Boot on bare-metal with your RX 570 for live MMIO/SMU/VRAM/MEC,");
                println!("       or run 'gpu isa' to inspect the built-in GCN 4 compute shader.");
                vga_buffer::clear_color();
            }
        }
        _ => {
            vga_buffer::set_color(Color::LightCyan, Color::Black);
            println!("Usage: gpu <info|bench|load <polaris10_mec.bin>|dispatch|isa>");
            vga_buffer::clear_color();
        }
    }
}
