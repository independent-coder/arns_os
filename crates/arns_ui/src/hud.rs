//! Live MangoHud-style Performance Overlay (`ArnsHUD` / `F11`) widget rendered on any `arns_ui::Canvas`.

use alloc::format;

use crate::{Canvas, Rgb};

pub const HUD_W: usize = 264;
pub const HIST_LEN: usize = 48;

/// Hardware-independent snapshot of live OS telemetry drawn by [`draw_perf_hud`].
pub struct PerfHudMetrics {
    pub fb_w: usize,
    pub fb_h: usize,
    pub n_cpus: usize,
    pub fps_x10: u64,
    pub frame_ms_x10: u64,
    pub uptime_secs: u64,
    pub avg_cpu_pm: u64,
    pub core_pct: [u8; 32],
    pub cpu_hist: [u16; HIST_LEN],
    pub hist_idx: usize,
    pub heap_used: usize,
    pub heap_total: usize,
    pub phys_ram: usize,
}

#[inline]
pub fn compute_hud_height(n_cpus: usize) -> usize {
    let shown = n_cpus.min(32).max(1);
    let rows = if shown <= 16 {
        (shown + 1) / 2
    } else {
        (shown + 3) / 4
    };
    // Header(20) + FPS(15) + CPU/Sparkline(36) + CoreGrid(rows*11 + 4) + Heap(26) + padding(8)
    20 + 15 + 36 + (rows * 11 + 4) + 26 + 8
}

#[inline]
pub fn load_color(pct: u64) -> Rgb {
    if pct >= 85 {
        (247, 118, 142) // Tokyo Night red/pink
    } else if pct >= 55 {
        (224, 175, 104) // amber/yellow
    } else if pct >= 25 {
        (125, 207, 255) // cyan
    } else {
        (158, 206, 106) // green
    }
}

/// Render the full Tokyo Night `ArnsHUD` overlay onto any `Canvas` of size `(HUD_W, compute_hud_height(n_cpus))`.
pub fn draw_perf_hud<C: Canvas + ?Sized>(c: &mut C, m: &PerfHudMetrics) {
    let hud_h = c.height();

    // Dark Tokyo Night background + crisp border
    c.fill_rect(0, 0, HUD_W, hud_h, 15, 17, 26);
    c.draw_rect_outline(0, 0, HUD_W, hud_h, 65, 72, 104);

    // Header bar
    c.fill_rect(1, 1, HUD_W - 2, 18, 24, 28, 44);
    c.draw_text(6, 6, "ARNS-HUD", 122, 162, 247);
    let res_str = format!("{}x{}", m.fb_w, m.fb_h);
    c.draw_text(80, 6, &res_str, 169, 177, 214);
    c.draw_text(HUD_W - 44, 6, "[F11]", 158, 206, 106);

    // FPS / Frame time / Uptime row
    let mut y = 23usize;
    let up_m = m.uptime_secs / 60;
    let up_sec = m.uptime_secs % 60;
    if m.fps_x10 > 0 {
        let fps_s = format!(
            "FPS {:2}.{} ({}.{}ms)",
            m.fps_x10 / 10,
            m.fps_x10 % 10,
            m.frame_ms_x10 / 10,
            m.frame_ms_x10 % 10
        );
        c.draw_text(6, y, &fps_s, 158, 206, 106);
    } else {
        c.draw_text(6, y, "FPS  --  (idle)", 110, 120, 150);
    }
    let up_str = format!("{:02}:{:02}", up_m, up_sec);
    c.draw_text(HUD_W - 46, y, &up_str, 130, 140, 175);

    // CPU Total + Live Sparkline
    y += 14;
    c.fill_rect(6, y - 2, HUD_W - 12, 1, 38, 44, 68);
    let avg_pct = (m.avg_cpu_pm / 10).min(100);
    let (cr, cg, cb) = load_color(avg_pct);
    let cpu_lbl = format!("CPU {:3}%", avg_pct);
    c.draw_text(6, y + 3, &cpu_lbl, cr, cg, cb);
    let cores_lbl = format!("{} CORE{}", m.n_cpus, if m.n_cpus > 1 { "S" } else { "" });
    c.draw_text(6, y + 16, &cores_lbl, 130, 140, 175);

    // Sparkline box (48 samples * 3px = 144px wide, 26px tall)
    let gx = HUD_W - 6 - HIST_LEN * 3;
    let gy = y + 2;
    let gw = HIST_LEN * 3;
    let gh = 26usize;
    c.fill_rect(gx, gy, gw, gh, 20, 23, 36);
    c.draw_rect_outline(gx, gy, gw, gh, 45, 52, 80);
    for i in 0..HIST_LEN {
        let s_idx = (m.hist_idx + i) % HIST_LEN;
        let pm = m.cpu_hist[s_idx] as usize;
        let bh = ((pm * (gh - 2)) / 1000).min(gh - 2);
        if bh > 0 {
            let (sr, sg, sb) = load_color((pm / 10) as u64);
            c.fill_rect(gx + 1 + i * 3, gy + gh - 1 - bh, 2, bh, sr, sg, sb);
        }
    }

    // Per-Core SMP load bars
    y += 34;
    c.fill_rect(6, y - 2, HUD_W - 12, 1, 38, 44, 68);
    let shown = m.n_cpus.min(32);
    if shown <= 16 {
        let col_w = (HUD_W - 16) / 2;
        for ci in 0..shown {
            let col = ci % 2;
            let row = ci / 2;
            let cx = 6 + col * (col_w + 4);
            let cy = y + 2 + row * 11;
            let pct = m.core_pct[ci] as u64;
            let (br, bg, bb) = load_color(pct);
            let tag = format!("C{:X}", ci);
            c.draw_text(cx, cy, &tag, 150, 160, 195);
            let bx = cx + 20;
            let bw = col_w.saturating_sub(54);
            c.fill_rect(bx, cy + 1, bw, 6, 28, 32, 50);
            let fill_w = ((pct as usize) * bw) / 100;
            if fill_w > 0 {
                c.fill_rect(bx, cy + 1, fill_w, 6, br, bg, bb);
            }
            let p_str = format!("{:3}%", pct);
            c.draw_text(bx + bw + 3, cy, &p_str, br, bg, bb);
        }
        let rows = (shown + 1) / 2;
        y += rows * 11 + 6;
    } else {
        let col_w = (HUD_W - 18) / 4;
        for ci in 0..shown {
            let col = ci % 4;
            let row = ci / 4;
            let cx = 6 + col * (col_w + 2);
            let cy = y + 2 + row * 11;
            let pct = m.core_pct[ci] as u64;
            let (br, bg, bb) = load_color(pct);
            let tag = format!("{:02}", ci);
            c.draw_text(cx, cy, &tag, 150, 160, 195);
            let bx = cx + 18;
            let bw = col_w.saturating_sub(20);
            c.fill_rect(bx, cy + 1, bw, 6, 28, 32, 50);
            let fill_w = ((pct as usize) * bw) / 100;
            if fill_w > 0 {
                c.fill_rect(bx, cy + 1, fill_w, 6, br, bg, bb);
            }
        }
        let rows = (shown + 3) / 4;
        y += rows * 11 + 6;
    }

    // Heap / RAM footer
    if y + 22 <= hud_h {
        c.fill_rect(6, y - 2, HUD_W - 12, 1, 38, 44, 68);
        let used_m = m.heap_used / (1024 * 1024);
        let tot_m = (m.heap_total / (1024 * 1024)).max(1);
        let phys_m = m.phys_ram / (1024 * 1024);
        let mem_str = if tot_m >= 1024 && phys_m >= 1024 {
            let tot_g10 = (tot_m * 10) / 1024;
            let phys_g10 = (phys_m * 10) / 1024;
            format!(
                "HEAP {}M/{}.{}G RAM {}.{}G",
                used_m,
                tot_g10 / 10,
                tot_g10 % 10,
                phys_g10 / 10,
                phys_g10 % 10
            )
        } else if phys_m >= 1024 {
            format!("HEAP {}/{}M  RAM {}G", used_m, tot_m, (phys_m + 512) / 1024)
        } else {
            format!("HEAP {}/{}M  RAM {}M", used_m, tot_m, phys_m)
        };
        c.draw_text(6, y + 2, &mem_str, 187, 154, 247);

        let bar_w = HUD_W - 12;
        let fill_w = ((m.heap_used as u128 * bar_w as u128) / (m.heap_total.max(1) as u128)) as usize;
        c.fill_rect(6, y + 13, bar_w, 6, 28, 32, 50);
        c.fill_rect(6, y + 13, fill_w.min(bar_w), 6, 187, 154, 247);
    }
}
