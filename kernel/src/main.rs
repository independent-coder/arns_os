#![no_std]
#![no_main]
#![feature(abi_x86_interrupt)]
extern crate alloc;

use bootloader_api::{BootInfo, BootloaderConfig, entry_point};

mod allocator;
mod apps;
mod codecs;
mod drivers;
mod font;
mod fs;
mod interrupts;
mod memory;
mod net;
mod perf_hud;
mod sched;
mod script;
#[cfg(feature = "selftest")]
mod selftest;
mod services;
mod shell;
mod smp;
mod sysinfo;
mod user;
pub use arns_ui as ui;
mod vga_buffer;

pub use apps::{
    ai, arnsmpeg, blackhole, breakout, browser, bytebeat, crunch, dirstat, dither, editor, exif, explorer, fire, fluid, fonted, galaxy, gb, gfx_demo, grapher, hasher, hex, htop, mandel, mandelbulb, matrix, miner, paint, pathtrace, piano, player, raster, raycast, sand,
    seigneurie, sheet, snake, sortviz, speak, video, viewer, wm,
};
pub use codecs::{archive, arnsaaz, arnszip};
pub use drivers::{ac97, ahci, ata, e1000, fb, hda, mouse, nvme, pci, rtc, rtl8125, rtl8168, sound, usb, xhci};
pub use fs::{fat32, ntfs, ramfs};
pub use net::{ftpd, http, httpd, sshd};

use core::panic::PanicInfo;
use vga_buffer::Color;

use x86_64::registers::control::{Cr0, Cr0Flags, Cr4, Cr4Flags};

pub fn enable_fpu_sse() {
    unsafe {
        // CR0 : désactiver l'émulation FPU (EM) et activer Monitor Coprocessor (MP)
        let mut cr0 = Cr0::read();
        cr0.remove(Cr0Flags::EMULATE_COPROCESSOR);
        cr0.insert(Cr0Flags::MONITOR_COPROCESSOR);
        Cr0::write(cr0);

        // CR4 : activer OSFXSR (SSE + FXSAVE/FXRSTOR) et les exceptions SIMD
        let mut cr4 = Cr4::read();
        cr4.insert(Cr4Flags::OSFXSR | Cr4Flags::OSXMMEXCPT_ENABLE);

        // Si le CPU supporte XSAVE + AVX, activer CR4.OSXSAVE et XCR0 (x87 | SSE | AVX)
        let leaf1 = core::arch::x86_64::__cpuid(1);
        let has_xsave = (leaf1.ecx & (1 << 26)) != 0;
        let has_avx = (leaf1.ecx & (1 << 28)) != 0;
        if has_xsave && has_avx {
            cr4.insert(Cr4Flags::OSXSAVE);
            Cr4::write(cr4);
            let mut xcr0_lo: u32;
            let xcr0_hi: u32;
            core::arch::asm!(
                "xgetbv",
                in("ecx") 0u32,
                lateout("eax") xcr0_lo,
                lateout("edx") xcr0_hi,
                options(nomem, nostack, preserves_flags),
            );
            xcr0_lo |= 0x7; // bit 0 = x87, bit 1 = SSE, bit 2 = AVX
            // Activer AVX-512F (XCR0 bits 5..7 = 0xE0) uniquement sur vrai matériel bare-metal :
            // Windows QEMU WHPX ne supporte pas l'état XSAVE étendu AVX-512 (`failed to get xsave state`).
            let is_hypervisor = (leaf1.ecx & (1 << 31)) != 0;
            let max_leaf = core::arch::x86_64::__cpuid(0).eax;
            if !is_hypervisor && max_leaf >= 7 {
                let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
                if (leaf7.ebx & (1 << 16)) != 0 {
                    xcr0_lo |= 0xE0; // 0xE7 total = x87 | SSE | AVX | AVX-512
                }
            }
            core::arch::asm!(
                "xsetbv",
                in("ecx") 0u32,
                in("eax") xcr0_lo,
                in("edx") xcr0_hi,
                options(nomem, nostack, preserves_flags),
            );
        } else {
            Cr4::write(cr4);
        }

        // Initialiser le FPU x87
        core::arch::asm!("fninit", options(nomem, nostack));
    }
}

fn wait_ticks(ticks: u64) {
    let start = interrupts::ticks();
    let mut last = start;
    while interrupts::ticks().wrapping_sub(start) < ticks {
        x86_64::instructions::hlt();
        let now = interrupts::ticks();
        if now != last {
            last = now;
            sound::tick();
            perf_hud::tick();
        }
    }
}

const LOGO_LINES: [&str; 5] = [
    r"    ___                    ____  _____",
    r"   /   |  _________  _____/ __ \/ ___/",
    r"  / /| | / ___/ __ \/ ___/ / / /\__ \ ",
    r" / ___ |/ /  / / / (__  ) /_/ /___/ / ",
    r"/_/  |_/_/  /_/ /_/____/\____//____/  ",
];

fn draw_boot_progress(pct: usize, label: &str) {
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w < 320 || fb_h < 200 {
        return;
    }
    let bar_w = 340usize.min(fb_w.saturating_sub(80));
    let bar_h = 10usize;
    let bx = (fb_w - bar_w) / 2;
    let by = (fb_h / 2) + 74;
    let fill_w = (bar_w.saturating_sub(4) * pct.min(100)) / 100;

    fb::with_fb_no_present(|f| {
        f.fill_rect(bx.saturating_sub(60), by.saturating_sub(4), bar_w + 120, 40, 0, 0, 0);
        f.draw_rect_outline(bx, by, bar_w, bar_h, 55, 95, 130);
        if fill_w > 0 {
            f.fill_rect(bx + 2, by + 2, fill_w, bar_h - 4, 85, 235, 255);
        }
        let lw = label.len() * 8;
        let lx = fb_w.saturating_sub(lw) / 2;
        f.draw_str_8x8(lx, by + 18, label, 150, 170, 195, 1);
        f.present_rect(bx.saturating_sub(60), by.saturating_sub(4), bar_w + 120, 40);
    });
}

fn boot_splash_anim() {

    vga_buffer::clear_screen();
    vga_buffer::hide_cursor();

    let (cols, rows) = vga_buffer::dims();
    let start_row = rows.saturating_sub(7) / 2;
    let start_col = cols.saturating_sub(LOGO_LINES[0].len()) / 2;

    for (i, line) in LOGO_LINES.iter().enumerate() {
        let row = start_row + i;

        // Flash blanc rapide sur la ligne qui arrive...
        for (x, &b) in line.as_bytes().iter().enumerate() {
            vga_buffer::write_char_at(row, start_col + x, b, Color::White, Color::Black);
        }
        wait_ticks(2);

        // ...puis elle se pose en LightCyan
        for (x, &b) in line.as_bytes().iter().enumerate() {
            vga_buffer::write_char_at(row, start_col + x, b, Color::LightCyan, Color::Black);
        }
        wait_ticks(2);
    }

    let sub = concat!("x86_64 Rust Kernel  |  v", env!("CARGO_PKG_VERSION"));
    let sub_col = cols.saturating_sub(sub.len()) / 2;
    for (x, &b) in sub.as_bytes().iter().enumerate() {
        vga_buffer::write_char_at(start_row + 6, sub_col + x, b, Color::DarkGray, Color::Black);
    }

    wait_ticks(4);
}

pub fn print_splash() {
    vga_buffer::set_color(Color::LightCyan, Color::Black);
    println!();
    for line in LOGO_LINES {
        println!("{}", line);
    }
    println!();
}
pub static BOOTLOADER_CONFIG: BootloaderConfig = {
    let mut config = BootloaderConfig::new_default();
    config.mappings.physical_memory = Some(bootloader_api::config::Mapping::Dynamic);
    // Default bootloader_api stack is only 80 KiB — too small for TLS/HTTP video streaming
    // and large PNG/JPEG decoders (miniz_oxide / zune-jpeg), causing silent Triple Faults!
    config.kernel_stack_size = 512 * 1024;
    config
};

entry_point!(kernel_main, config = &BOOTLOADER_CONFIG);

fn kernel_main(boot_info: &'static mut BootInfo) -> ! {
    enable_fpu_sse();
    let rsdp_addr = boot_info.rsdp_addr.into_option();
    let phys_offset = boot_info.physical_memory_offset.into_option();
    let (dyn_heap, total_phys) = memory::select_dynamic_heap(phys_offset, &boot_info.memory_regions);
    let reserved_range = dyn_heap.map(|(phys, _, size)| (phys, phys + size as u64));
    allocator::init_dynamic(dyn_heap.map(|(_, virt, size)| (virt, size)), total_phys);
    memory::init(phys_offset, &boot_info.memory_regions, reserved_range);
    if let Some(framebuffer) = boot_info.framebuffer.as_mut() {
        fb::init(framebuffer);
    }
    // Hardware drivers initialize with live progress right after boot_splash_anim()




    user::init();
    interrupts::init_idt();
    unsafe {
        let mut pics = interrupts::PICS.lock();
        pics.initialize();
        // Enable only IRQ 0 (Timer), IRQ 1 (Keyboard), IRQ 2 (PIC2 cascade), and IRQ 12 (Mouse)
        pics.write_masks(0b1111_1000, 0b1110_1111);
    }
    interrupts::init_pit(interrupts::TIMER_HZ as u32);
    mouse::init();
    x86_64::instructions::interrupts::enable();

    // Show boot animation IMMEDIATELY (zero dead delay after bootloader!)
    boot_splash_anim();

    draw_boot_progress(10, "Waking SMP CPU cores (ACPI MADT / LAPIC)...");
    smp::init(rsdp_addr);
    rusty_h265::set_parallel_for(smp::online_cpus(), smp::parallel_for_dyn);
    draw_boot_progress(18, "Initializing AHCI SATA & NVMe (Read-Only)...");
    ahci::init();
    nvme::init();
    draw_boot_progress(30, "Initializing Audio (HDA / AC'97)...");
    ac97::init();
    draw_boot_progress(45, "Initializing Ethernet & DHCP...");
    net::init();
    draw_boot_progress(65, "Mounting ArnsFS disk...");
    ramfs::init();
    rtc::load_saved_timezone();
    fb::load_saved_screenshot_format();
    arns_media::host::init_host(arns_media::host::MediaHostFns {
        free_ram_bytes: || allocator::stats().1,
        file_size: ramfs::file_size,
        read_file_range: ramfs::read_slice,
        ntfs_file_size: |p| ntfs::file_size(p).ok().map(|s| s as usize),
        ntfs_read_file_range: |p, off, len| {
            let mut buf = alloc::vec![0u8; len];
            match ntfs::read_file_range(p, off as u64, &mut buf) {
                Ok(n) => {
                    buf.truncate(n);
                    Some(buf)
                }
                Err(_) => None,
            }
        },
        http_fetch_range_with_total: http::fetch_range_with_total,
    });
    arns_ai::init_parallel_for(|total, work| smp::parallel_for(total, |a, b| work(a, b)));
    draw_boot_progress(80, "Scanning USB 2.0 EHCI & USB 3.x xHCI...");
    usb::init();
    xhci::init();
    draw_boot_progress(92, "Mounting FAT32 & NTFS (Read-Only) volumes...");
    fat32::init();
    ntfs::init();
    let autosave_ok = services::start("autosave", None).is_ok();
    let ftpd_ok = services::start("ftpd", None).is_ok();
    draw_boot_progress(100, "Ready!");

    ac97::play_boot_chime_bg();
    wait_ticks(10);




    vga_buffer::clear_screen();
    print_splash();
    vga_buffer::set_color(Color::White, Color::Black);
    let (fb_w, fb_h) = fb::dimensions();
    println!(
        "Welcome to ArnsOS v{} (x86_64 Rust Kernel | {} CPU core(s) | HD {}x{})",
        env!("CARGO_PKG_VERSION"),
        smp::online_cpus(),
        fb_w,
        fb_h
    );
    if ftpd_ok || autosave_ok {
        println!(
            "Services: {} {}",
            if ftpd_ok { "ftpd (:21)" } else { "" },
            if autosave_ok { "autosave (60s)" } else { "" }
        );
    }
    if let Some(xs) = xhci::boot_summary() {
        println!("{}", xs);
    }
    if nvme::device_count() > 0 || ntfs::volume_count() > 0 {
        println!(
            "Storage : {} NVMe RO drive(s) | {} NTFS RO volume(s) (try 'cd /ntfs')",
            nvme::device_count(),
            ntfs::volume_count()
        );
    }
    println!("Type 'help' for a list of commands.\n");
    shell::print_prompt();

    sched::init();
    #[cfg(feature = "selftest")]
    selftest::run_and_exit();
    interrupts::drain_scancodes();
    hlt_loop();
}

pub fn hlt_loop() -> ! {
    let mut last_tick = 0;
    let mut was_active = false;
    let mut win_start_tick = interrupts::ticks();
    let mut win_start_tsc = unsafe { core::arch::x86_64::_rdtsc() };
    let mut last_sleep_tsc = win_start_tsc;
    let mut idle_cycles: u64 = 0;

    loop {
        x86_64::instructions::hlt();

        let t1 = unsafe { core::arch::x86_64::_rdtsc() };
        idle_cycles = idle_cycles.saturating_add(t1.wrapping_sub(last_sleep_tsc));
        interrupts::process_keyboard_events();

        let now = interrupts::ticks();
        if now != last_tick {
            last_tick = now;
            if now.wrapping_sub(win_start_tick) >= 15 {
                let total_cycles = t1.wrapping_sub(win_start_tsc).max(1);
                let busy_cycles = total_cycles.saturating_sub(idle_cycles);
                let permille = busy_cycles.saturating_mul(1000) / total_cycles;
                interrupts::set_cpu_load_permille(permille);
                interrupts::set_tsc_per_ms((total_cycles / 250).max(1));
                smp::sample_ap_loads(t1);
                win_start_tick = now;
                win_start_tsc = t1;
                idle_cycles = 0;
            }
            sound::tick();
            perf_hud::tick();

            if !miner::uses_net() && !video::uses_net() {
                services::poll();
            }
            ac97::poll();
            sched::reap_finished();

            let matrix_on = matrix::is_active();
            let fire_on = fire::is_active();
            let snake_on = snake::is_active();
            let piano_on = piano::is_active();
            let gfx_on = gfx_demo::is_active();
            let raycast_on = raycast::is_active();
            let grapher_on = grapher::is_active();
            let editor_on = editor::is_active();
            let sand_on = sand::is_active();
            let wm_on = wm::is_active();
            let mandel_on = mandel::is_active();
            let breakout_on = breakout::is_active();
            let paint_on = paint::is_active();
            let viewer_on = viewer::is_active();
            let browser_on = browser::is_active();
            let raster_on = raster::is_active();
            let sheet_on = sheet::is_active();
            let hex_on = hex::is_active();
            let htop_on = htop::is_active();
            let sort_on = sortviz::is_active();
            let video_on = video::is_active();
            let seig_on = seigneurie::is_active();
            let exp_on = explorer::is_active();
            let player_on = player::is_active();
            let bh_on = blackhole::is_active();
            let gal_on = galaxy::is_active();
            let bulb_on = mandelbulb::is_active();
            let fluid_on = fluid::is_active();
            let pt_on = pathtrace::is_active();
            let ds_on = dirstat::is_active();
            let gb_on = gb::is_active();
            let bb_on = bytebeat::is_active();
            let speak_on = speak::is_active();
            let dith_on = dither::is_active();
            let miner_on = miner::is_active();
            let hash_on = hasher::is_active();

            if matrix_on || fire_on || snake_on || piano_on || gfx_on || raycast_on || grapher_on || editor_on || sand_on || wm_on || mandel_on || breakout_on || paint_on || viewer_on || browser_on || raster_on || sheet_on || hex_on || htop_on || sort_on || video_on || seig_on || exp_on || player_on || bh_on || gal_on || bulb_on || fluid_on || pt_on || ds_on || gb_on || bb_on || speak_on || dith_on || miner_on || hash_on {
                was_active = true;
                if gb_on {
                    gb::update();
                } else if bb_on {
                    bytebeat::update();
                } else if speak_on {
                    speak::update();
                } else if dith_on {
                    dither::update();
                } else if miner_on {
                    miner::update();
                } else if hash_on {
                    hasher::update();
                } else if bh_on {
                    blackhole::update();
                } else if gal_on {
                    galaxy::update();
                } else if bulb_on {
                    mandelbulb::update();
                } else if fluid_on {
                    fluid::update();
                } else if pt_on {
                    pathtrace::update();
                } else if ds_on {
                    dirstat::update();
                } else if player_on {
                    player::update();
                } else if exp_on {
                    explorer::update();
                } else if matrix_on {
                    matrix::update();
                } else if fire_on {
                    fire::update();
                } else if snake_on {
                    snake::update();
                } else if piano_on {
                    piano::update();
                } else if gfx_on {
                    gfx_demo::update();
                } else if raycast_on {
                    raycast::update();
                } else if grapher_on {
                    grapher::update();
                } else if editor_on {
                    editor::update();
                } else if sand_on {
                    sand::update();
                } else if wm_on {
                    wm::update();
                } else if mandel_on {
                    mandel::update();
                } else if breakout_on {
                    breakout::update();
                } else if paint_on {
                    paint::update();
                } else if viewer_on {
                    viewer::update();
                } else if browser_on {
                    browser::update();
                } else if raster_on {
                    raster::update();
                } else if sheet_on {
                    sheet::update();
                } else if hex_on {
                    hex::update();
                } else if htop_on {
                    htop::update();
                } else if sort_on {
                    sortviz::update();
                } else if video_on {
                    video::update();
                } else if seig_on {
                    seigneurie::update();
                }
            } else if was_active {
                was_active = false;
                if wm::take_return_to_wm() {
                    wm::resume();
                    was_active = true;
                } else if explorer::take_return_to_explorer() {
                    explorer::resume();
                    was_active = true;
                } else {
                    vga_buffer::redraw_all();
                    shell::print_prompt();
                }
            } else {
                let wheel = mouse::take_scroll();
                if wheel != 0 {
                    vga_buffer::scroll_view((-wheel as isize) * 3);
                }
            }
        }
        last_sleep_tsc = unsafe { core::arch::x86_64::_rdtsc() };
    }
}

/// Zero-allocation fixed-capacity UTF-8 buffer for `#[panic_handler]` (safe during OOM!).
struct PanicBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> PanicBuf<N> {
    const fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl<const N: usize> core::fmt::Write for PanicBuf<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for ch in s.chars() {
            let mut tmp = [0u8; 4];
            let bytes = ch.encode_utf8(&mut tmp).as_bytes();
            if self.len + bytes.len() > N {
                break;
            }
            self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        }
        Ok(())
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    use core::fmt::Write;
    use core::sync::atomic::{AtomicBool, Ordering};

    x86_64::instructions::interrupts::disable();

    // Prevent recursive OOM panic -> stack overflow -> Triple Fault (WHPX exit code 4)
    static IN_PANIC: AtomicBool = AtomicBool::new(false);
    if IN_PANIC.swap(true, Ordering::SeqCst) {
        loop {
            x86_64::instructions::hlt();
        }
    }

    // Retro descending glitch siren on PC speaker
    for freq in [880u32, 660, 440, 220, 140] {
        sound::start_tone(freq);
        for _ in 0..8_000_000u32 {
            core::hint::spin_loop();
        }
    }
    sound::stop_tone();

    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        vga_buffer::set_color(Color::LightRed, Color::Black);
        println!("\nKERNEL PANIC: {}", info);
        loop {
            x86_64::instructions::hlt();
        }
    }

    let mut msg = PanicBuf::<512>::new();
    match info.location() {
        Some(l) => {
            let file = l.file();
            let short = file
                .rsplit(|c| c == '\\' || c == '/')
                .next()
                .unwrap_or(file);
            let _ = write!(msg, "Location: {}:{}:{}  |  {}", short, l.line(), l.column(), info.message());
        }
        None => {
            let _ = write!(msg, "Location: unknown  |  {}", info.message());
        }
    }
    let secs = interrupts::ticks() / interrupts::TIMER_HZ;
    let (used, free, total) = allocator::try_stats();
    let pct = (used * 100) / total.max(1);
    let dt = rtc::read_datetime();

    // Capture live x86_64 CPU control, segment & stack registers at panic time
    let (rsp, rbp, rflags, rip): (u64, u64, u64, u64);
    let (cs, ss): (u16, u16);
    unsafe {
        core::arch::asm!(
            "mov {}, rsp",
            "mov {}, rbp",
            "pushfq; pop {}",
            "lea {}, [rip]",
            "mov {:x}, cs",
            "mov {:x}, ss",
            out(reg) rsp,
            out(reg) rbp,
            out(reg) rflags,
            out(reg) rip,
            out(reg) cs,
            out(reg) ss,
            options(nomem, preserves_flags)
        );
    }
    let cr0 = x86_64::registers::control::Cr0::read_raw();
    let cr2 = x86_64::registers::control::Cr2::read_raw();
    let (cr3_frame, _) = x86_64::registers::control::Cr3::read();
    let cr3 = cr3_frame.start_address().as_u64();
    let cr4 = x86_64::registers::control::Cr4::read_raw();

    let active_app = if wm::is_active() {
        "ArnsWM 3.0"
    } else if explorer::is_active() {
        "ArnsExplorer HD"
    } else if dirstat::is_active() {
        "ArnsDirStat"
    } else if dither::is_active() {
        "ArnsDither 2.0"
    } else if bytebeat::is_active() {
        "ArnsByteBeat 2.0"
    } else if speak::is_active() {
        "ArnsSpeak Studio"
    } else if gb::is_active() {
        "ArnsGB Studio"
    } else if player::is_active() {
        "ArnsPlayer HD"
    } else if video::is_active() {
        "ArnsVideo"
    } else if browser::is_active() {
        "ArnsWeb Browser"
    } else if viewer::is_active() {
        "ArnsView 3.0"
    } else if paint::is_active() {
        "ArnsPaint HD"
    } else if editor::is_active() {
        "ArnsEdit"
    } else if blackhole::is_active() {
        "ArnsBlackHole (GR Raytracer)"
    } else if galaxy::is_active() {
        "ArnsGalaxy (3D Volumetric Space)"
    } else if mandelbulb::is_active() {
        "ArnsMandelbulb (3D SDF)"
    } else if fluid::is_active() {
        "ArnsFluid (Navier-Stokes)"
    } else if pathtrace::is_active() {
        "ArnsPathTrace (Monte Carlo)"
    } else if mandel::is_active() {
        "Mandelbrot"
    } else {
        "Shell / Kernel"
    };

    let mut stats1 = PanicBuf::<160>::new();
    let _ = write!(
        stats1,
        "ArnsOS v{} | Uptime: {}s | RTC: {:04}-{:02}-{:02} {:02}:{:02}:{:02} | Ctx: {}",
        env!("CARGO_PKG_VERSION"), secs, dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second, active_app
    );
    let mut stats2 = PanicBuf::<160>::new();
    let _ = write!(
        stats2,
        "Heap   : {} / {} KiB ({}% used, {} KiB free) | Cores: {} | SIMD: {} | {}x{}",
        used / 1024, total / 1024, pct, free / 1024,
        smp::online_cpus(), ai::detect_simd_tier().name(), fb_w, fb_h
    );
    let mut stats3 = PanicBuf::<160>::new();
    let _ = write!(
        stats3,
        "IRQ/IO : kbd={} mouse={} ticks={} | Audio: {} | FS: {}",
        interrupts::kbd_irqs(), interrupts::mouse_irqs(), interrupts::ticks(),
        ac97::backend_name(), ramfs::backend_name()
    );
    let mut regs1 = PanicBuf::<128>::new();
    let _ = write!(regs1, "CPU    : RIP=0x{:016X}  RSP=0x{:016X}  RBP=0x{:016X}", rip, rsp, rbp);
    let mut regs2 = PanicBuf::<128>::new();
    let _ = write!(regs2, "CTRL   : CR0=0x{:08X}  CR2=0x{:016X}  CR3=0x{:016X}  CR4=0x{:08X}", cr0, cr2, cr3, cr4);
    let mut regs3 = PanicBuf::<128>::new();
    let _ = write!(regs3, "FLAGS  : RFLAGS=0x{:016X}  CS=0x{:04X}  SS=0x{:04X}", rflags, cs, ss);

    let mut stack_lines = [PanicBuf::<96>::new(), PanicBuf::<96>::new(), PanicBuf::<96>::new()];
    for r in 0..3usize {
        let addr = rsp.wrapping_add((r * 16) as u64);
        let _ = write!(stack_lines[r], "STACK  0x{:016X}: ", addr);
        for k in 0..16usize {
            let b = unsafe { *((addr + k as u64) as *const u8) };
            let _ = write!(stack_lines[r], "{:02X} ", b);
        }
    }

    let mut bt_line = PanicBuf::<160>::new();
    let _ = write!(bt_line, "TRACE  : ");
    let mut cur_rbp = rbp;
    let mut frames_found = 0usize;
    for depth in 0..4usize {
        if cur_rbp == 0 || (cur_rbp & 7) != 0 || cur_rbp < 0x1000 || cur_rbp.abs_diff(rsp) > 0x20000 {
            break;
        }
        let next_rbp = unsafe { *(cur_rbp as *const u64) };
        let ret_rip = unsafe { *((cur_rbp + 8) as *const u64) };
        if ret_rip < 0x1000 {
            break;
        }
        if depth > 0 {
            let _ = write!(bt_line, " -> ");
        }
        let _ = write!(bt_line, "#{}:0x{:X}", depth, ret_rip);
        frames_found += 1;
        if next_rbp <= cur_rbp {
            break;
        }
        cur_rbp = next_rbp;
    }
    if frames_found == 0 {
        let _ = write!(bt_line, "(frame pointers omitted in release LTO)");
    }

    let mut t: u32 = 0;
    let mut rng: u64 = 0xDEAD_BEEF_CAFE_BABE;
    loop {
        t = t.wrapping_add(3);
        fb::with_fb(|f| {
            // Psychedelic animated plasma background (8x8 blocks for smooth animation)
            let step = 8usize;
            let mut y = 0usize;
            while y < fb_h {
                let mut x = 0usize;
                while x < fb_w {
                    let v1 = ((x / 6) as u32).wrapping_add(t);
                    let v2 = ((y / 6) as u32).wrapping_sub(t.wrapping_mul(2));
                    let v3 = (((x ^ y) / 8) as u32).wrapping_add(t);
                    let r = ((v1.wrapping_mul(3) ^ v2) & 0xFF) as u8;
                    let g = ((v2.wrapping_mul(2).wrapping_add(v3)) & 0xFF) as u8;
                    let b = ((v3.wrapping_mul(4).wrapping_add(t)) & 0xFF) as u8;
                    f.fill_rect(x, y, step, step, r, g, b);
                    x += step;
                }
                y += step;
            }

            // Random glitch scanlines
            for _ in 0..10 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let gy = (rng as usize) % fb_h;
                let gh = 2 + ((rng >> 16) as usize % 6);
                let col = if (rng & 1) == 0 { (255, 40, 220) } else { (40, 255, 240) };
                f.fill_rect(0, gy, fb_w, gh, col.0, col.1, col.2);
            }

            // Central dark panic card with pulsing neon border
            let ox = 48usize;
            let oy = 48usize;
            let cw = fb_w.saturating_sub(ox * 2);
            let ch = fb_h.saturating_sub(oy * 2);
            f.fill_rect(ox, oy, cw, ch, 12, 8, 24);
            let br = ((t * 5) & 255) as u8;
            let bg = (255u8).wrapping_sub(br);
            f.draw_rect_outline(ox, oy, cw, ch, br, bg, 255);
            f.draw_rect_outline(ox + 2, oy + 2, cw - 4, ch - 4, 255, br, bg);

            f.draw_str_8x8(ox + 24, oy + 24, ":(", 255, 80, 220, 6);
            f.draw_str_8x8(ox + 140, oy + 42, "ARNS_OS KERNEL PANIC", 80, 255, 255, 2);
            f.draw_str_8x8(
                ox + 140,
                oy + 68,
                "A fatal kernel error occurred.",
                255,
                220,
                80,
                1,
            );

            // Error box
            let box_x = ox + 24;
            let box_y = oy + 110;
            let box_w = cw.saturating_sub(48);
            let box_h = 130usize;
            f.fill_rect(box_x, box_y, box_w, box_h, 20, 12, 42);
            f.draw_rect_outline(box_x, box_y, box_w, box_h, 255, 80, 220);

            let max_chars = (box_w.saturating_sub(24)) / 8;
            let mut row = 0usize;
            let bytes = msg.as_str().as_bytes();
            let mut pos = 0usize;
            while pos < bytes.len() && row < 6 {
                let end = (pos + max_chars).min(bytes.len());
                if let Ok(slice) = core::str::from_utf8(&bytes[pos..end]) {
                    f.draw_str_8x8(box_x + 12, box_y + 14 + row * 16, slice, 255, 240, 120, 1);
                }
                pos = end;
                row += 1;
            }

            f.draw_str_8x8(box_x, box_y + box_h + 16, stats1.as_str(), 160, 240, 255, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 34, stats2.as_str(), 130, 255, 180, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 52, stats3.as_str(), 185, 200, 245, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 76, regs1.as_str(), 255, 195, 110, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 94, regs2.as_str(), 255, 195, 110, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 112, regs3.as_str(), 255, 195, 110, 1);
            f.draw_str_8x8(box_x, box_y + box_h + 136, bt_line.as_str(), 240, 150, 255, 1);
            for r in 0..3usize {
                let sy = box_y + box_h + 158 + r * 16;
                if sy + 18 < oy + ch.saturating_sub(36) {
                    f.draw_str_8x8(box_x, sy, stack_lines[r].as_str(), 150, 175, 210, 1);
                }
            }
            f.draw_str_8x8(
                box_x,
                oy + ch.saturating_sub(32),
                "SYSTEM HALTED - Press 'R' to reboot or power off.",
                255,
                120,
                240,
                1,
            );
        });

        // Poll keyboard controller: pressing 'R' (scancode 0x13) triggers hardware reboot
        unsafe {
            let mut status = x86_64::instructions::port::Port::<u8>::new(0x64);
            let mut data = x86_64::instructions::port::Port::<u8>::new(0x60);
            if (status.read() & 0x01) != 0 && data.read() == 0x13 {
                status.write(0xFE);
            }
        }
    }
}