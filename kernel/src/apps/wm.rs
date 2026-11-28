use alloc::format;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{allocator, interrupts, mouse, ramfs, rtc};

const TOPBAR_H: usize = 24;
const TITLE_H: usize = 22;

static ACTIVE: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, PartialEq, Eq)]
enum WinKind {
    Launcher,
    SysMon,
    Notes,
}

#[derive(Clone, Copy)]
struct Window {
    kind: WinKind,
    title: &'static str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    open: bool,
}

struct WmState {
    windows: [Window; 3],
    order: [usize; 3], // back-to-front draw order; order[2] is focused
    dragging: Option<(usize, i32, i32)>,
    prev_left: bool,
    prev_mx: i32,
    prev_my: i32,
    last_sec: u64,
    dirty: bool,
    pending_launch: Option<&'static str>,
    frame: u32,
}

impl WmState {
    fn reset(&mut self) {
        self.windows = [
            Window {
                kind: WinKind::Launcher,
                title: "Launcher",
                x: 32,
                y: 48,
                w: 220,
                h: 210,
                open: true,
            },
            Window {
                kind: WinKind::SysMon,
                title: "System Monitor",
                x: 280,
                y: 48,
                w: 310,
                h: 170,
                open: true,
            },
            Window {
                kind: WinKind::Notes,
                title: "Notes (readme.txt)",
                x: 160,
                y: 250,
                w: 440,
                h: 190,
                open: true,
            },
        ];
        self.order = [2, 1, 0];
        self.dragging = None;
        self.prev_left = false;
        self.prev_mx = -1;
        self.prev_my = -1;
        self.last_sec = u64::MAX;
        self.dirty = true;
        self.pending_launch = None;
        self.frame = 0;
    }

    fn bring_to_front(&mut self, idx: usize) {
        if let Some(pos) = self.order.iter().position(|&i| i == idx) {
            for k in pos..2 {
                self.order[k] = self.order[k + 1];
            }
            self.order[2] = idx;
        }
    }

    fn handle_mouse(&mut self, mx: i32, my: i32, left: bool, fb_w: i32, fb_h: i32) {
        let just_pressed = left && !self.prev_left;
        self.prev_left = left;

        if !left {
            self.dragging = None;
            return;
        }

        if let Some((idx, ox, oy)) = self.dragging {
            let w = &mut self.windows[idx];
            w.x = (mx - ox).clamp(0, (fb_w - w.w).max(0));
            w.y = (my - oy).clamp(TOPBAR_H as i32, (fb_h - TITLE_H as i32).max(TOPBAR_H as i32));
            return;
        }

        if !just_pressed {
            return;
        }

        // Check windows front-to-back
        for &idx in self.order.iter().rev() {
            let win = self.windows[idx];
            if !win.open {
                continue;
            }
            if mx >= win.x && mx < win.x + win.w && my >= win.y && my < win.y + win.h {
                self.bring_to_front(idx);

                // Close button [X] in top-right of titlebar
                if my < win.y + TITLE_H as i32 && mx >= win.x + win.w - 22 {
                    self.windows[idx].open = false;
                    return;
                }

                // Titlebar drag
                if my < win.y + TITLE_H as i32 {
                    self.dragging = Some((idx, mx - win.x, my - win.y));
                    return;
                }

                // Launcher buttons
                if win.kind == WinKind::Launcher {
                    let buttons: [(&str, &str); 6] = [
                        ("Falling Sand", "sand"),
                        ("3D Raycaster", "raycast"),
                        ("DOOM Fire", "fire"),
                        ("Snake Game", "snake"),
                        ("Text Editor", "editor"),
                        ("Back to Shell", "shell"),
                    ];
                    let rel_x = mx - win.x;
                    let rel_y = my - (win.y + TITLE_H as i32 + 10);
                    if rel_x >= 14 && rel_x < win.w - 14 && rel_y >= 0 {
                        let slot = (rel_y / 28) as usize;
                        if slot < buttons.len() && (rel_y % 28) < 22 {
                            self.pending_launch = Some(buttons[slot].1);
                        }
                    }
                }
                return;
            }
        }
    }

    fn render(&self, f: &mut Framebuffer, fb_w: usize, fb_h: usize, mx: i32, my: i32) {
        // Dark slate desktop background
        f.clear(14, 20, 32);

        // Subtle grid dots on desktop
        for gy in (TOPBAR_H + 24..fb_h).step_by(32) {
            for gx in (24..fb_w).step_by(32) {
                f.put_pixel(gx, gy, 34, 48, 72);
            }
        }

        // Top bar
        f.fill_rect(0, 0, fb_w, TOPBAR_H, 20, 28, 46);
        f.fill_rect(0, TOPBAR_H - 1, fb_w, 1, 56, 189, 248);
        f.draw_str_8x8(10, 8, "ArnsWM", 85, 255, 255, 1);
        f.draw_str_8x8(76, 8, "| Esc: Shell | 1-3: Windows", 150, 170, 200, 1);

        let dt = rtc::read_datetime();
        let (used, _, total) = allocator::stats();
        let right_info = format!(
            "RAM: {}/{} KiB | {:02}:{:02}:{:02}",
            used / 1024,
            total / 1024,
            dt.hour,
            dt.minute,
            dt.second
        );
        let rx = fb_w.saturating_sub(right_info.len() * 8 + 10);
        f.draw_str_8x8(rx, 8, &right_info, 220, 235, 250, 1);

        // Draw windows back-to-front
        let focused = self.order[2];
        for &idx in &self.order {
            let win = self.windows[idx];
            if !win.open {
                continue;
            }
            let x = win.x.max(0) as usize;
            let y = win.y.max(0) as usize;
            let w = win.w as usize;
            let h = win.h as usize;
            let is_focus = idx == focused;

            // Drop shadow
            f.fill_rect(x + 4, y + 4, w, h, 6, 9, 15);
            // Window body
            f.fill_rect(x, y, w, h, 24, 32, 48);
            // Titlebar
            if is_focus {
                f.fill_rect(x, y, w, TITLE_H, 28, 86, 132);
            } else {
                f.fill_rect(x, y, w, TITLE_H, 36, 46, 66);
            }
            // Border
            let (br, bg, bb) = if is_focus {
                (85, 220, 255)
            } else {
                (64, 80, 108)
            };
            f.draw_rect_outline(x, y, w, h, br, bg, bb);

            // Title text & close button
            f.draw_str_8x8(x + 8, y + 7, win.title, 255, 255, 255, 1);
            f.fill_rect(x + w - 20, y + 3, 16, 16, 180, 50, 60);
            f.draw_str_8x8(x + w - 16, y + 7, "X", 255, 255, 255, 1);

            // Window contents
            let cx = x + 10;
            let cy = y + TITLE_H + 10;
            match win.kind {
                WinKind::Launcher => {
                    let labels = [
                        "Falling Sand",
                        "3D Raycaster",
                        "DOOM Fire",
                        "Snake Game",
                        "Text Editor",
                        "Back to Shell",
                    ];
                    for (i, label) in labels.iter().enumerate() {
                        let by = cy + i * 28;
                        let hovered = mx >= (x as i32 + 14)
                            && mx < (x as i32 + w as i32 - 14)
                            && my >= by as i32
                            && my < (by + 22) as i32;
                        let (r, g, b) = if hovered {
                            (46, 120, 175)
                        } else {
                            (34, 48, 72)
                        };
                        f.fill_rect(x + 14, by, w - 28, 22, r, g, b);
                        f.draw_rect_outline(x + 14, by, w - 28, 22, 80, 130, 180);
                        f.draw_str_8x8(x + 24, by + 7, label, 235, 245, 255, 1);
                    }
                }
                WinKind::SysMon => {
                    let ticks = interrupts::ticks();
                    let secs = ticks / interrupts::TIMER_HZ;
                    let (used, free, total) = allocator::stats();
                    let l1 = format!("Resolution : {}x{} (32bpp)", fb_w, fb_h);
                    let l2 = format!("Uptime     : {}s ({} ticks)", secs, ticks);
                    let l3 = format!("Heap Used  : {} KiB", used / 1024);
                    let l4 = format!("Heap Free  : {} KiB", free / 1024);
                    let l5 = format!("Files RAMFS: {}", ramfs::list().len());
                    f.draw_str_8x8(cx, cy, &l1, 180, 230, 255, 1);
                    f.draw_str_8x8(cx, cy + 18, &l2, 210, 225, 240, 1);
                    f.draw_str_8x8(cx, cy + 36, &l3, 120, 255, 160, 1);
                    f.draw_str_8x8(cx, cy + 54, &l4, 210, 225, 240, 1);
                    f.draw_str_8x8(cx, cy + 72, &l5, 255, 230, 120, 1);

                    // Usage bar
                    let bar_w = w - 20;
                    let fill_w = if total > 0 { (used * bar_w) / total } else { 0 };
                    f.fill_rect(cx, cy + 98, bar_w, 14, 14, 20, 32);
                    f.fill_rect(cx, cy + 98, fill_w.max(2), 14, 56, 189, 248);
                    f.draw_rect_outline(cx, cy + 98, bar_w, 14, 80, 110, 150);
                }
                WinKind::Notes => {
                    if let Some(data) = ramfs::read("readme.txt") {
                        let text = core::str::from_utf8(&data).unwrap_or("");
                        let lines: Vec<&str> = text.lines().collect();
                        let max_chars = (w - 20) / 8;
                        for (i, line) in lines.iter().take(9).enumerate() {
                            let clipped = if line.len() > max_chars {
                                &line[..max_chars]
                            } else {
                                line
                            };
                            f.draw_str_8x8(cx, cy + i * 16, clipped, 225, 235, 245, 1);
                        }
                    } else {
                        f.draw_str_8x8(cx, cy, "(readme.txt not found)", 160, 160, 180, 1);
                    }
                }
            }
        }

        // Crisp HD mouse arrow cursor
        let cx = mx.max(0) as usize;
        let cy = my.max(0) as usize;
        for dy in 0..12usize {
            let span = (12 - dy).min(dy + 1);
            for dx in 0..span {
                let is_edge = dx == 0 || dx + 1 == span || dy == 11;
                if is_edge {
                    f.put_pixel(cx + dx, cy + dy, 0, 0, 0);
                } else {
                    f.put_pixel(cx + dx, cy + dy, 255, 255, 255);
                }
            }
        }
    }
}

static STATE: Mutex<WmState> = Mutex::new(WmState {
    windows: [
        Window { kind: WinKind::Launcher, title: "", x: 0, y: 0, w: 0, h: 0, open: false },
        Window { kind: WinKind::SysMon, title: "", x: 0, y: 0, w: 0, h: 0, open: false },
        Window { kind: WinKind::Notes, title: "", x: 0, y: 0, w: 0, h: 0, open: false },
    ],
    order: [0, 1, 2],
    dragging: None,
    prev_left: false,
    prev_mx: -1,
    prev_my: -1,
    last_sec: u64::MAX,
    dirty: true,
    pending_launch: None,
    frame: 0,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    STATE.lock().reset();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    // Scale mouse (0..320, 0..200) to native HD framebuffer coordinates
    let (raw_x, raw_y, buttons) = mouse::state();
    let mx = (raw_x * fb_w as i32) / 320;
    let my = (raw_y * fb_h as i32) / 200;
    let left = (buttons & 0x01) != 0;

    let launch = {
        let mut s = STATE.lock();
        s.frame = s.frame.wrapping_add(1);
        let cur_sec = interrupts::ticks() / interrupts::TIMER_HZ;
        if mx != s.prev_mx || my != s.prev_my || left != s.prev_left || cur_sec != s.last_sec {
            s.prev_mx = mx;
            s.prev_my = my;
            s.last_sec = cur_sec;
            s.dirty = true;
        }
        s.handle_mouse(mx, my, left, fb_w as i32, fb_h as i32);
        let l = s.pending_launch.take();
        if l.is_none() && s.dirty {
            s.dirty = false;
            fb::with_fb(|f| s.render(f, fb_w, fb_h, mx, my));
        }
        l
    };

    if let Some(app) = launch {
        ACTIVE.store(false, Ordering::Relaxed);
        match app {
            "sand" => crate::sand::start(),
            "raycast" => crate::raycast::start(),
            "fire" => crate::fire::start(),
            "snake" => crate::snake::start(),
            "editor" => crate::editor::start("readme.txt"),
            _ => {} // "shell": hlt_loop clears screen & prints prompt
        }
    }
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    match key {
        DecodedKey::Unicode('\x1b')
        | DecodedKey::RawKey(KeyCode::Escape)
        | DecodedKey::Unicode('q')
        | DecodedKey::Unicode('Q') => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('\t') => {
            let mut s = STATE.lock();
            let front = s.order[0];
            s.bring_to_front(front);
            s.dirty = true;
        }
        DecodedKey::Unicode('1') => {
            let mut s = STATE.lock();
            s.windows[0].open = true;
            s.bring_to_front(0);
            s.dirty = true;
        }
        DecodedKey::Unicode('2') => {
            let mut s = STATE.lock();
            s.windows[1].open = true;
            s.bring_to_front(1);
            s.dirty = true;
        }
        DecodedKey::Unicode('3') => {
            let mut s = STATE.lock();
            s.windows[2].open = true;
            s.bring_to_front(2);
            s.dirty = true;
        }
        _ => {}
    }
}
