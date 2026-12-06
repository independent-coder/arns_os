use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::{ac97, allocator, fat32, fb, interrupts, mouse, net, ramfs, rtc, sched, services};

static ACTIVE: AtomicBool = AtomicBool::new(false);

const HIST_LEN: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Pid,
    State,
    Uptime,
    Name,
}

impl SortBy {
    fn next(self) -> Self {
        match self {
            SortBy::Pid => SortBy::State,
            SortBy::State => SortBy::Uptime,
            SortBy::Uptime => SortBy::Name,
            SortBy::Name => SortBy::Pid,
        }
    }

    fn label(self) -> &'static str {
        match self {
            SortBy::Pid => "PID",
            SortBy::State => "STATE",
            SortBy::Uptime => "UPTIME",
            SortBy::Name => "NAME",
        }
    }
}

struct TaskRow {
    pid: u16,
    user: &'static str,
    state: &'static str, // "RUN", "RDY", "SLP", "IDLE", "STOP"
    service_name: Option<&'static str>,
    kill_tid: Option<u32>,
    uptime_secs: u64,
    mem_str: String,
    command: String,
}

struct HtopState {
    selected: usize,
    scroll: usize,
    sort_by: SortBy,
    cpu_hist: [u16; HIST_LEN], // 0..=1000 permille
    mem_hist: [u16; HIST_LEN], // 0..=1000 permille
    hist_idx: usize,
    last_sample_tick: u64,
    last_render_tick: u64,
    cpu_brand: String,
    status_msg: String,
    status_until_tick: u64,
    dirty: bool,
}

static STATE: Mutex<Option<HtopState>> = Mutex::new(None);

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn read_cpu_brand() -> String {
    let mut bytes = [0u8; 48];
    let max_ext = core::arch::x86_64::__cpuid(0x8000_0000).eax;
    if max_ext >= 0x8000_0004 {
        for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
            let r = core::arch::x86_64::__cpuid(*leaf);
            let off = i * 16;
            bytes[off..off + 4].copy_from_slice(&r.eax.to_le_bytes());
            bytes[off + 4..off + 8].copy_from_slice(&r.ebx.to_le_bytes());
            bytes[off + 8..off + 12].copy_from_slice(&r.ecx.to_le_bytes());
            bytes[off + 12..off + 16].copy_from_slice(&r.edx.to_le_bytes());
        }
        let s = core::str::from_utf8(&bytes).unwrap_or("x86_64 CPU");
        return s.trim_matches('\0').trim().to_string();
    }
    String::from("x86_64 CPU")
}

pub fn start() {
    let now = interrupts::ticks();
    let (h_used, _, h_total) = allocator::stats();
    let mem_pm = ((h_used as u64 * 1000) / h_total.max(1) as u64).min(1000) as u16;
    let cpu_pm = interrupts::cpu_load_permille().min(1000) as u16;

    let mut cpu_hist = [0u16; HIST_LEN];
    let mut mem_hist = [0u16; HIST_LEN];
    cpu_hist[HIST_LEN - 1] = cpu_pm;
    mem_hist[HIST_LEN - 1] = mem_pm;

    *STATE.lock() = Some(HtopState {
        selected: 0,
        scroll: 0,
        sort_by: SortBy::Pid,
        cpu_hist,
        mem_hist,
        hist_idx: 0,
        last_sample_tick: now,
        last_render_tick: 0,
        cpu_brand: read_cpu_brand(),
        status_msg: String::new(),
        status_until_tick: 0,
        dirty: true,
    });
    ACTIVE.store(true, Ordering::Relaxed);
    update();
}

fn collect_tasks(sort_by: SortBy) -> Vec<TaskRow> {
    let up_sys = interrupts::ticks() / interrupts::TIMER_HZ;
    let (h_used, _, _) = allocator::stats();
    let (fs_used, _, fs_count) = ramfs::disk_usage();
    let mut rows = Vec::with_capacity(14);

    rows.push(TaskRow {
        pid: 1,
        user: "root",
        state: "RUN",
        service_name: None,
        kill_tid: None,
        uptime_secs: up_sys,
        mem_str: format!("{} MiB", h_used / (1024 * 1024)),
        command: format!("arns_kernel v{} (x86_64 ring-0)", env!("CARGO_PKG_VERSION")),
    });

    rows.push(TaskRow {
        pid: 2,
        user: "kern",
        state: "RUN",
        service_name: None,
        kill_tid: None,
        uptime_secs: up_sys,
        mem_str: format!("{} ticks", interrupts::ticks()),
        command: String::from("pit_timer (60 Hz IRQ 0 preemptive)"),
    });

    rows.push(TaskRow {
        pid: 3,
        user: "kern",
        state: "RUN",
        service_name: None,
        kill_tid: None,
        uptime_secs: up_sys,
        mem_str: format!("{}K/{}M", interrupts::kbd_irqs(), interrupts::mouse_irqs()),
        command: String::from("ps2_hid (keyboard IRQ 1 + mouse IRQ 12)"),
    });

    rows.push(TaskRow {
        pid: 4,
        user: "kern",
        state: "RUN",
        service_name: None,
        kill_tid: None,
        uptime_secs: up_sys,
        mem_str: format!("{} MiB", fs_used / (1024 * 1024)),
        command: format!("arnsfs_d ({} | {} files)", ramfs::backend_name(), fs_count),
    });

    let playing = ac97::now_playing();
    let audio_state = if playing.is_some() { "RUN" } else { "IDLE" };
    let audio_cmd = if let Some(track) = playing {
        format!("audio_dma ({} | playing: {})", ac97::backend_name(), track)
    } else if ac97::is_present() {
        format!("audio_dma ({} 48kHz Stereo | vol {}%)", ac97::backend_name(), ac97::volume())
    } else {
        String::from("pc_speaker (PIT Ch2)")
    };
    rows.push(TaskRow {
        pid: 5,
        user: "audio",
        state: audio_state,
        service_name: None,
        kill_tid: None,
        uptime_secs: up_sys,
        mem_str: format!("vol {}%", ac97::volume()),
        command: audio_cmd,
    });

    // Live preemptive kernel threads from sched.rs
    let (threads, _) = sched::snapshot();
    for t in threads {
        if t.tid == 0 {
            continue;
        }
        rows.push(TaskRow {
            pid: 100 + (t.tid as u16),
            user: "thrd",
            state: t.state,
            service_name: None,
            kill_tid: Some(t.tid),
            uptime_secs: t.uptime_secs,
            mem_str: format!("{}t/{}K", t.cpu_ticks, t.stack_kib),
            command: format!("[TID {}] {}", t.tid, t.name),
        });
    }

    let svcs = services::snapshot();
    for (idx, s) in svcs.into_iter().enumerate() {
        rows.push(TaskRow {
            pid: 10 + idx as u16,
            user: "svc",
            state: if s.running { "RUN" } else { "STOP" },
            service_name: Some(s.name),
            kill_tid: None,
            uptime_secs: s.uptime_secs,
            mem_str: if s.running {
                String::from("active")
            } else {
                String::from("-")
            },
            command: format!("{} — {}", s.name, s.info),
        });
    }

    let vols = fat32::list_volumes();
    if !vols.is_empty() {
        rows.push(TaskRow {
            pid: 20,
            user: "kern",
            state: "IDLE",
            service_name: None,
            kill_tid: None,
            uptime_secs: up_sys,
            mem_str: format!("{} vol(s)", vols.len()),
            command: String::from("fat32_vfs (/usb & /fat mount driver)"),
        });
    }

    match sort_by {
        SortBy::Pid => rows.sort_by_key(|r| r.pid),
        SortBy::State => rows.sort_by_key(|r| match r.state {
            "RUN" => (0u8, r.pid),
            "IDLE" => (1u8, r.pid),
            _ => (2u8, r.pid),
        }),
        SortBy::Uptime => rows.sort_by(|a, b| b.uptime_secs.cmp(&a.uptime_secs).then(a.pid.cmp(&b.pid))),
        SortBy::Name => rows.sort_by(|a, b| a.command.cmp(&b.command)),
    }

    rows
}

fn fmt_hms(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

fn set_status(st: &mut HtopState, msg: String) {
    st.status_msg = msg;
    st.status_until_tick = interrupts::ticks() + interrupts::TIMER_HZ * 3;
    st.dirty = true;
}

pub fn handle_key(key: DecodedKey) {
    match key {
        DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('\x1b')
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
            *STATE.lock() = None;
        }
        DecodedKey::RawKey(KeyCode::ArrowUp) | DecodedKey::Unicode('k') | DecodedKey::Unicode('K') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.selected = st.selected.saturating_sub(1);
                st.dirty = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowDown) | DecodedKey::Unicode('j') | DecodedKey::Unicode('J') => {
            if let Some(st) = STATE.lock().as_mut() {
                let count = collect_tasks(st.sort_by).len();
                if st.selected + 1 < count {
                    st.selected += 1;
                }
                st.dirty = true;
            }
        }
        DecodedKey::Unicode('s') | DecodedKey::Unicode('S') => {
            if let Some(st) = STATE.lock().as_mut() {
                st.sort_by = st.sort_by.next();
                let lbl = st.sort_by.label();
                set_status(st, format!("Sorted by {}", lbl));
            }
        }
        DecodedKey::Unicode('d') | DecodedKey::Unicode('D') => {
            let ok = ramfs::sync();
            if let Some(st) = STATE.lock().as_mut() {
                if ok {
                    set_status(st, String::from("ArnsFS synced to disk."));
                } else {
                    set_status(st, String::from("ArnsFS sync skipped (RAM-only or error)."));
                }
            }
        }
        DecodedKey::Unicode('\n') | DecodedKey::Unicode('\r') | DecodedKey::Unicode(' ') => {
            let action = {
                let st_guard = STATE.lock();
                if let Some(st) = st_guard.as_ref() {
                    let tasks = collect_tasks(st.sort_by);
                    tasks.get(st.selected).and_then(|t| {
                        t.service_name.map(|name| (name, t.state == "RUN"))
                    })
                } else {
                    None
                }
            };
            if let Some((svc, running)) = action {
                let res = if running {
                    services::stop(svc)
                } else {
                    services::start(svc, None)
                };
                if let Some(st) = STATE.lock().as_mut() {
                    match res {
                        Ok(msg) => set_status(st, msg),
                        Err(e) => set_status(st, format!("Error: {}", e)),
                    }
                }
            } else if let Some(st) = STATE.lock().as_mut() {
                set_status(st, String::from("Select a service (httpd/ftpd/sshd/netd/autosave) to start/stop."));
            }
        }
        DecodedKey::Unicode('x') | DecodedKey::Unicode('X') => {
            let tid_opt = {
                let st_guard = STATE.lock();
                if let Some(st) = st_guard.as_ref() {
                    let tasks = collect_tasks(st.sort_by);
                    tasks.get(st.selected).and_then(|t| t.kill_tid)
                } else {
                    None
                }
            };
            if let Some(tid) = tid_opt {
                let res = sched::kill(tid);
                if let Some(st) = STATE.lock().as_mut() {
                    match res {
                        Ok(name) => set_status(st, format!("Killed TID {} ('{}').", tid, name)),
                        Err(e) => set_status(st, format!("Kill error: {}", e)),
                    }
                }
            } else if let Some(st) = STATE.lock().as_mut() {
                set_status(st, String::from("Select a spawned [TID] thread to kill with X."));
            }
        }
        DecodedKey::Unicode('r') | DecodedKey::Unicode('R') => {
            let svc_opt = {
                let st_guard = STATE.lock();
                if let Some(st) = st_guard.as_ref() {
                    let tasks = collect_tasks(st.sort_by);
                    tasks.get(st.selected).and_then(|t| t.service_name)
                } else {
                    None
                }
            };
            if let Some(svc) = svc_opt {
                let res = services::restart(svc, None);
                if let Some(st) = STATE.lock().as_mut() {
                    match res {
                        Ok(msg) => set_status(st, msg),
                        Err(e) => set_status(st, format!("Error: {}", e)),
                    }
                }
            }
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }

    let wheel = mouse::take_scroll();
    let now = interrupts::ticks();
    let mut should_render = false;

    {
        let mut guard = STATE.lock();
        let Some(st) = guard.as_mut() else {
            return;
        };

        if wheel != 0 {
            let count = collect_tasks(st.sort_by).len();
            if wheel > 0 {
                st.selected = st.selected.saturating_sub(wheel as usize);
            } else {
                st.selected = (st.selected + (-wheel) as usize).min(count.saturating_sub(1));
            }
            st.dirty = true;
        }

        // Sample CPU & RAM history every 15 ticks (250 ms @ 60 Hz)
        if now.wrapping_sub(st.last_sample_tick) >= 15 {
            st.last_sample_tick = now;
            let (h_used, _, h_total) = allocator::stats();
            let mem_pm = ((h_used as u64 * 1000) / h_total.max(1) as u64).min(1000) as u16;
            let cpu_pm = interrupts::cpu_load_permille().min(1000) as u16;

            st.cpu_hist.copy_within(1..HIST_LEN, 0);
            st.cpu_hist[HIST_LEN - 1] = cpu_pm;
            st.mem_hist.copy_within(1..HIST_LEN, 0);
            st.mem_hist[HIST_LEN - 1] = mem_pm;
            st.hist_idx = st.hist_idx.wrapping_add(1);
            st.dirty = true;
        }

        // Also refresh UI at least 4x/sec so RTC clock & uptime tick smoothly
        if st.dirty || now.wrapping_sub(st.last_render_tick) >= 15 {
            st.dirty = false;
            st.last_render_tick = now;
            should_render = true;
        }
    }

    if should_render {
        render();
    }
}

fn draw_meter_bar(
    f: &mut fb::Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    permille: u64,
    r: u8,
    g: u8,
    b: u8,
) {
    f.fill_rect(x, y, w, h, 24, 28, 44);
    f.draw_rect_outline(x, y, w, h, 56, 66, 98);
    let inner_w = w.saturating_sub(2);
    let fill_w = ((inner_w as u64 * permille.min(1000)) / 1000) as usize;
    if fill_w > 0 && h > 2 {
        f.fill_rect(x + 1, y + 1, fill_w, h - 2, r, g, b);
    }
}

fn draw_sparkline(
    f: &mut fb::Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    samples: &[u16; HIST_LEN],
    r: u8,
    g: u8,
    b: u8,
) {
    f.fill_rect(x, y, w, h, 18, 21, 34);
    f.draw_rect_outline(x, y, w, h, 46, 54, 80);
    let inner_w = w.saturating_sub(2);
    let inner_h = h.saturating_sub(2);
    if inner_w == 0 || inner_h == 0 {
        return;
    }
    let bar_w = (inner_w / HIST_LEN).max(1);
    let start_x = x + 1 + inner_w.saturating_sub(bar_w * HIST_LEN);
    for (i, &val) in samples.iter().enumerate() {
        let bh = ((inner_h as u32 * val as u32) / 1000) as usize;
        let bh = if val > 0 { bh.max(1) } else { 0 };
        if bh > 0 {
            let bx = start_x + i * bar_w;
            let by = y + 1 + inner_h - bh;
            let bw = if bar_w > 2 { bar_w - 1 } else { bar_w };
            f.fill_rect(bx, by, bw, bh, r, g, b);
        }
    }
}

fn render() {
    let mut guard = STATE.lock();
    let Some(st) = guard.as_mut() else {
        return;
    };

    let tasks = collect_tasks(st.sort_by);
    if !tasks.is_empty() && st.selected >= tasks.len() {
        st.selected = tasks.len() - 1;
    }

    let now = interrupts::ticks();
    let up_secs = now / interrupts::TIMER_HZ;
    let dt = rtc::read_datetime();
    let (h_used, _, h_total) = allocator::stats();
    let phys_mib = allocator::phys_ram_bytes() / (1024 * 1024);
    let (fs_used, fs_total, fs_count) = ramfs::disk_usage();
    let cpu_pm = st.cpu_hist[HIST_LEN - 1] as u64;
    let mem_pm = ((h_used as u64 * 1000) / h_total.max(1) as u64).min(1000);
    let fs_pm = ((fs_used as u64 * 1000) / fs_total.max(1) as u64).min(1000);
    let (nic_name, _, _, ip, _, _) = net::summary();
    let nic_present = net::nic_is_present();

    let running_cnt = tasks.iter().filter(|t| t.state == "RUN").count();
    let stopped_cnt = tasks.iter().filter(|t| t.state == "STOP").count();

    fb::with_fb(|f| {
        let fb_w = f.width();
        let fb_h = f.height();
        let pad = 12usize;
        let top_h = 28usize;
        let bot_h = 24usize;

        // Background (Tokyo Night)
        f.fill_rect(0, 0, fb_w, fb_h, 15, 17, 26);

        // Top Header Bar
        f.fill_rect(0, 0, fb_w, top_h, 22, 26, 42);
        f.fill_rect(0, top_h - 1, fb_w, 1, 122, 162, 247);
        let n_cpus = crate::smp::online_cpus();
        let title = format!(
            "ArnsTop v{} (htop) | {} ({} CPU{})",
            env!("CARGO_PKG_VERSION"),
            st.cpu_brand,
            n_cpus,
            if n_cpus > 1 { "s" } else { "" }
        );
        let max_t = (fb_w.saturating_sub(260)) / 8;
        let title_trim = if title.len() > max_t { &title[..max_t] } else { title.as_str() };
        f.draw_str_8x8(pad, 10, title_trim, 125, 207, 255, 1);

        let right_hdr = format!(
            "Up {} | {:02}:{:02}:{:02} UTC",
            fmt_hms(up_secs),
            dt.hour,
            dt.minute,
            dt.second
        );
        let rx = fb_w.saturating_sub(right_hdr.len() * 8 + pad);
        f.draw_str_8x8(rx, 10, &right_hdr, 187, 154, 247, 1);

        // Telemetry Panel (2 columns)
        let panel_y = top_h + 10;
        let panel_h = 152usize;
        let half_w = (fb_w.saturating_sub(pad * 3)) / 2;
        let left_x = pad;
        let right_x = pad * 2 + half_w;

        // Left card: CPU / MEM / FS meters + sparklines
        f.fill_rect(left_x, panel_y, half_w, panel_h, 20, 24, 38);
        f.draw_rect_outline(left_x, panel_y, half_w, panel_h, 52, 62, 94);

        let (cr, cg, cb) = if cpu_pm >= 800 {
            (247, 118, 142)
        } else if cpu_pm >= 500 {
            (224, 175, 104)
        } else {
            (158, 206, 106)
        };
        let bar_x = left_x + 48;
        let bar_w = half_w.saturating_sub(60);

        // CPU meter + per-core SMP breakdown + sparkline
        f.draw_str_8x8(left_x + 10, panel_y + 12, "CPU", 125, 207, 255, 1);
        draw_meter_bar(f, bar_x, panel_y + 9, bar_w, 14, cpu_pm, cr, cg, cb);
        let cpu_lbl = format!("{:>4}.{}%", cpu_pm / 10, cpu_pm % 10);
        if n_cpus > 1 {
            let mut per_cpu = String::new();
            for ci in 0..n_cpus.min(8) {
                if ci > 0 {
                    per_cpu.push(' ');
                }
                let pm = crate::smp::cpu_load_permille(ci);
                per_cpu.push_str(&format!("C{}:{}%", ci, pm / 10));
            }
            let max_c = bar_w.saturating_sub(cpu_lbl.len() * 8 + 16) / 8;
            let trimmed = if per_cpu.len() > max_c { &per_cpu[..max_c] } else { per_cpu.as_str() };
            f.draw_str_8x8(bar_x + 6, panel_y + 12, trimmed, 210, 228, 255, 1);
        }
        f.draw_str_8x8(bar_x + bar_w.saturating_sub(cpu_lbl.len() * 8 + 4), panel_y + 12, &cpu_lbl, 235, 240, 255, 1);

        draw_sparkline(f, bar_x, panel_y + 28, bar_w, 28, &st.cpu_hist, cr, cg, cb);
        f.draw_str_8x8(left_x + 10, panel_y + 38, "LOAD", 110, 122, 160, 1);

        // MEM meter + sparkline
        let (mr, mg, mb) = if mem_pm >= 850 {
            (247, 118, 142)
        } else {
            (122, 162, 247)
        };
        f.draw_str_8x8(left_x + 10, panel_y + 68, "MEM", 125, 207, 255, 1);
        draw_meter_bar(f, bar_x, panel_y + 65, bar_w, 14, mem_pm, mr, mg, mb);
        let mem_lbl = format!(
            "{}/{} MiB ({}.{}%)",
            h_used / (1024 * 1024),
            h_total / (1024 * 1024),
            mem_pm / 10,
            mem_pm % 10
        );
        f.draw_str_8x8(bar_x + 6, panel_y + 68, &mem_lbl, 235, 240, 255, 1);

        draw_sparkline(f, bar_x, panel_y + 84, bar_w, 28, &st.mem_hist, mr, mg, mb);
        f.draw_str_8x8(left_x + 10, panel_y + 94, "HEAP", 110, 122, 160, 1);

        // ArnsFS meter
        f.draw_str_8x8(left_x + 10, panel_y + 126, "DISK", 125, 207, 255, 1);
        draw_meter_bar(f, bar_x, panel_y + 123, bar_w, 14, fs_pm, 187, 154, 247);
        let fs_lbl = format!(
            "{}/{} MiB ({}f | {})",
            fs_used / (1024 * 1024),
            fs_total / (1024 * 1024),
            fs_count,
            ramfs::backend_name()
        );
        let fs_max = bar_w.saturating_sub(12) / 8;
        let fs_trim = if fs_lbl.len() > fs_max { &fs_lbl[..fs_max] } else { fs_lbl.as_str() };
        f.draw_str_8x8(bar_x + 6, panel_y + 126, fs_trim, 235, 240, 255, 1);

        // Right card: System summary
        f.fill_rect(right_x, panel_y, half_w, panel_h, 20, 24, 38);
        f.draw_rect_outline(right_x, panel_y, half_w, panel_h, 52, 62, 94);

        let net_str = if nic_present {
            format!("{} ({}.{}.{}.{})", nic_name, ip[0], ip[1], ip[2], ip[3])
        } else {
            String::from("No NIC detected")
        };
        let audio_str = if let Some(tr) = ac97::now_playing() {
            format!("{} {}% | {}", ac97::backend_name(), ac97::volume(), tr)
        } else if ac97::is_present() {
            format!("{} | Vol {}% (Idle)", ac97::backend_name(), ac97::volume())
        } else {
            String::from("PC Speaker")
        };

        let (th_list, switches) = sched::snapshot();
        let info_rows = [
            ("Tasks  :", format!("{} total | {} thr ({} ctx sw) | {} run", tasks.len(), th_list.len(), switches, running_cnt)),
            ("RAM    :", format!("{} MiB Physical | {} MiB Dynamic Heap", phys_mib, h_total / (1024 * 1024))),
            ("IRQs   :", format!("PIT {} | KBD {} | MSE {}", now, interrupts::kbd_irqs(), interrupts::mouse_irqs())),
            ("Net    :", net_str),
            ("Audio  :", audio_str),
            ("Display:", format!("{}x{} 32bpp | Sort: {} | Stopped: {}", fb_w, fb_h, st.sort_by.label(), stopped_cnt)),
        ];
        let max_val_chars = half_w.saturating_sub(88) / 8;
        for (i, (k, v)) in info_rows.iter().enumerate() {
            let ry = panel_y + 14 + i * 22;
            f.draw_str_8x8(right_x + 12, ry, k, 125, 207, 255, 1);
            let v_trim = if v.len() > max_val_chars { &v[..max_val_chars] } else { v.as_str() };
            f.draw_str_8x8(right_x + 80, ry, v_trim, 215, 222, 248, 1);
        }

        // Process & Service Table
        let tbl_y = panel_y + panel_h + 10;
        let tbl_w = fb_w.saturating_sub(pad * 2);
        let status_h = if now < st.status_until_tick && !st.status_msg.is_empty() { 22 } else { 0 };
        let tbl_h = fb_h.saturating_sub(tbl_y + bot_h + status_h + 8);

        f.fill_rect(pad, tbl_y, tbl_w, tbl_h, 18, 21, 34);
        f.draw_rect_outline(pad, tbl_y, tbl_w, tbl_h, 52, 62, 94);

        // Table Header
        let hdr_h = 22usize;
        f.fill_rect(pad + 1, tbl_y + 1, tbl_w.saturating_sub(2), hdr_h, 34, 42, 68);
        let col_pid = pad + 10;
        let col_usr = pad + 62;
        let col_st = pad + 126;
        let col_mem = pad + 186;
        let col_up = pad + 292;
        let col_cmd = pad + 378;

        f.draw_str_8x8(col_pid, tbl_y + 8, "PID", 224, 175, 104, 1);
        f.draw_str_8x8(col_usr, tbl_y + 8, "USER", 224, 175, 104, 1);
        f.draw_str_8x8(col_st, tbl_y + 8, "STATE", 224, 175, 104, 1);
        f.draw_str_8x8(col_mem, tbl_y + 8, "MEM/STAT", 224, 175, 104, 1);
        f.draw_str_8x8(col_up, tbl_y + 8, "UPTIME", 224, 175, 104, 1);
        f.draw_str_8x8(col_cmd, tbl_y + 8, "COMMAND", 224, 175, 104, 1);

        let row_h = 20usize;
        let vis_rows = tbl_h.saturating_sub(hdr_h + 4) / row_h;
        if st.selected < st.scroll {
            st.scroll = st.selected;
        } else if vis_rows > 0 && st.selected >= st.scroll + vis_rows {
            st.scroll = st.selected + 1 - vis_rows;
        }

        let cmd_max_chars = (pad + tbl_w).saturating_sub(col_cmd + 8) / 8;
        for (vi, task) in tasks.iter().skip(st.scroll).take(vis_rows).enumerate() {
            let idx = st.scroll + vi;
            let ry = tbl_y + hdr_h + 2 + vi * row_h;
            let selected = idx == st.selected;

            if selected {
                f.fill_rect(pad + 1, ry, tbl_w.saturating_sub(2), row_h, 44, 54, 88);
                f.fill_rect(pad + 1, ry, 3, row_h, 125, 207, 255);
            } else if vi % 2 == 1 {
                f.fill_rect(pad + 1, ry, tbl_w.saturating_sub(2), row_h, 21, 25, 40);
            }

            let ty = ry + 6;
            let pid_s = format!("{:>4}", task.pid);
            f.draw_str_8x8(col_pid, ty, &pid_s, 180, 190, 225, 1);
            f.draw_str_8x8(col_usr, ty, task.user, 150, 165, 205, 1);

            let (sr, sg, sb) = match task.state {
                "RUN" => (158, 206, 106),
                "RDY" => (224, 175, 104),
                "SLP" | "IDLE" => (125, 207, 255),
                _ => (115, 122, 155),
            };
            f.draw_str_8x8(col_st, ty, task.state, sr, sg, sb, 1);

            let mem_trim = if task.mem_str.len() > 12 { &task.mem_str[..12] } else { task.mem_str.as_str() };
            f.draw_str_8x8(col_mem, ty, mem_trim, 192, 202, 245, 1);

            let up_s = if task.state == "STOP" {
                String::from("   -    ")
            } else {
                fmt_hms(task.uptime_secs)
            };
            f.draw_str_8x8(col_up, ty, &up_s, 187, 154, 247, 1);

            let cmd_trim = if task.command.len() > cmd_max_chars {
                &task.command[..cmd_max_chars]
            } else {
                task.command.as_str()
            };
            let (tr, tg, tb) = if selected {
                (255, 255, 255)
            } else if task.service_name.is_some() {
                (220, 228, 255)
            } else {
                (195, 205, 235)
            };
            f.draw_str_8x8(col_cmd, ty, cmd_trim, tr, tg, tb, 1);
        }

        // Transient status toast
        if status_h > 0 {
            let sy = fb_h - bot_h - status_h;
            f.fill_rect(pad, sy, tbl_w, 18, 30, 48, 42);
            f.draw_rect_outline(pad, sy, tbl_w, 18, 158, 206, 106);
            let smax = tbl_w.saturating_sub(16) / 8;
            let strim = if st.status_msg.len() > smax { &st.status_msg[..smax] } else { st.status_msg.as_str() };
            f.draw_str_8x8(pad + 8, sy + 5, strim, 158, 206, 106, 1);
        }

        // Bottom Hotkey Bar
        let by = fb_h - bot_h;
        f.fill_rect(0, by, fb_w, bot_h, 22, 26, 42);
        f.fill_rect(0, by, fb_w, 1, 56, 66, 98);
        let hints = "Up/Dn:Select  Enter:Start/Stop Svc  R:Restart  X:Kill Thread  S:Sort  D:Sync FS  Q/Esc:Quit";
        f.draw_str_8x8(pad, by + 8, hints, 165, 178, 215, 1);

        f.present();
    });
}
