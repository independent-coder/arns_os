use alloc::format;
use core::sync::atomic::{AtomicBool, Ordering};
use pc_keyboard::{DecodedKey, KeyCode};
use spin::Mutex;

use crate::fb::{self, Framebuffer};
use crate::{mouse, sound};

const HUD_H: usize = 28;
const ROWS: usize = 6;
const COLS: usize = 12;

static ACTIVE: AtomicBool = AtomicBool::new(false);

const ROW_COLORS: [(u8, u8, u8); ROWS] = [
    (240, 64, 76),  // Red
    (248, 144, 48), // Orange
    (248, 224, 64), // Yellow
    (72, 224, 112), // Green
    (64, 216, 248), // Cyan
    (176, 104, 248),// Purple
];

struct BreakoutState {
    bricks: [[bool; COLS]; ROWS],
    paddle_x: f32, // 0.0..1.0 normalized
    ball_x: f32,
    ball_y: f32,
    ball_vx: f32,
    ball_vy: f32,
    launched: bool,
    score: u32,
    best: u32,
    lives: u8,
    level: u32,
    game_over: bool,
    k_left: bool,
    k_right: bool,
    prev_mouse_x: i32,
    prev_left: bool,
}

impl BreakoutState {
    fn reset_bricks(&mut self) {
        self.bricks = [[true; COLS]; ROWS];
    }

    fn reset_ball(&mut self) {
        self.launched = false;
        self.ball_x = self.paddle_x;
        self.ball_y = 0.86;
        let spd = 0.009 + (self.level.saturating_sub(1) as f32) * 0.0015;
        self.ball_vx = spd * 0.75;
        self.ball_vy = -spd;
    }

    fn reset_game(&mut self) {
        self.paddle_x = 0.5;
        self.score = 0;
        self.lives = 3;
        self.level = 1;
        self.game_over = false;
        self.k_left = false;
        self.k_right = false;
        self.prev_mouse_x = mouse::state().0;
        self.prev_left = false;
        self.reset_bricks();
        self.reset_ball();
    }

    fn bricks_left(&self) -> usize {
        let mut n = 0;
        for r in 0..ROWS {
            for c in 0..COLS {
                if self.bricks[r][c] {
                    n += 1;
                }
            }
        }
        n
    }
}

static STATE: Mutex<BreakoutState> = Mutex::new(BreakoutState {
    bricks: [[true; COLS]; ROWS],
    paddle_x: 0.5,
    ball_x: 0.5,
    ball_y: 0.86,
    ball_vx: 0.007,
    ball_vy: -0.009,
    launched: false,
    score: 0,
    best: 0,
    lives: 3,
    level: 1,
    game_over: false,
    k_left: false,
    k_right: false,
    prev_mouse_x: 160,
    prev_left: false,
});

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn start() {
    STATE.lock().reset_game();
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn handle_key(key: DecodedKey) {
    if !is_active() {
        return;
    }
    let mut s = STATE.lock();
    match key {
        DecodedKey::Unicode('\x1b' | 'q' | 'Q') | DecodedKey::RawKey(KeyCode::Escape) => {
            ACTIVE.store(false, Ordering::Relaxed);
        }
        DecodedKey::Unicode('r' | 'R') => s.reset_game(),
        DecodedKey::Unicode(' ' | '\n') => {
            if s.game_over {
                s.reset_game();
            } else {
                s.launched = true;
            }
        }
        DecodedKey::RawKey(KeyCode::ArrowLeft) | DecodedKey::Unicode('a' | 'A') => {
            s.paddle_x = (s.paddle_x - 0.045).clamp(0.08, 0.92);
        }
        DecodedKey::RawKey(KeyCode::ArrowRight) | DecodedKey::Unicode('d' | 'D') => {
            s.paddle_x = (s.paddle_x + 0.045).clamp(0.08, 0.92);
        }
        _ => {}
    }
}

pub fn update() {
    if !is_active() {
        return;
    }
    let (fb_w, fb_h) = fb::dimensions();
    if fb_w == 0 || fb_h == 0 {
        return;
    }

    let (mx_raw, _, buttons) = mouse::state();
    let left = (buttons & 0x01) != 0;
    let mut sfx: Option<(u32, u32)> = None;

    {
        let mut s = STATE.lock();
        if mx_raw != s.prev_mouse_x {
            s.prev_mouse_x = mx_raw;
            s.paddle_x = (mx_raw as f32 / 319.0).clamp(0.08, 0.92);
        }

        let just_left = left && !s.prev_left;
        s.prev_left = left;
        if just_left {
            if s.game_over {
                s.reset_game();
            } else if !s.launched {
                s.launched = true;
            }
        }

        if !s.game_over {
            if !s.launched {
                s.ball_x = s.paddle_x;
                s.ball_y = 0.87;
            } else {
                s.ball_x += s.ball_vx;
                s.ball_y += s.ball_vy;

                // Side walls
                if s.ball_x <= 0.01 {
                    s.ball_x = 0.01;
                    s.ball_vx = s.ball_vx.abs();
                    sfx = Some((320, 20));
                } else if s.ball_x >= 0.99 {
                    s.ball_x = 0.99;
                    s.ball_vx = -s.ball_vx.abs();
                    sfx = Some((320, 20));
                }

                // Ceiling
                if s.ball_y <= 0.02 {
                    s.ball_y = 0.02;
                    s.ball_vy = s.ball_vy.abs();
                    sfx = Some((360, 20));
                }

                // Paddle collision (y ≈ 0.90)
                if s.ball_vy > 0.0
                    && s.ball_y >= 0.885
                    && s.ball_y <= 0.925
                    && (s.ball_x - s.paddle_x).abs() <= 0.085
                {
                    s.ball_y = 0.885;
                    s.ball_vy = -s.ball_vy.abs();
                    let offset = (s.ball_x - s.paddle_x) / 0.085; // -1..1
                    s.ball_vx = offset * 0.013;
                    sfx = Some((520, 30));
                }

                // Brick collisions (y in 0.08..0.38)
                let brick_top = 0.08f32;
                let brick_h = 0.048f32;
                let brick_w = 1.0f32 / (COLS as f32);
                if s.ball_y >= brick_top && s.ball_y <= brick_top + (ROWS as f32) * brick_h {
                    let r = ((s.ball_y - brick_top) / brick_h) as usize;
                    let c = (s.ball_x / brick_w) as usize;
                    if r < ROWS && c < COLS && s.bricks[r][c] {
                        s.bricks[r][c] = false;
                        s.ball_vy = -s.ball_vy;
                        s.score += ((ROWS - r) as u32) * 10;
                        if s.score > s.best {
                            s.best = s.score;
                        }
                        sfx = Some((660 + ((ROWS - r) as u32) * 60, 30));
                        if s.bricks_left() == 0 {
                            s.level += 1;
                            s.reset_bricks();
                            s.reset_ball();
                            sfx = Some((880, 120));
                        }
                    }
                }

                // Missed ball
                if s.ball_y > 1.02 {
                    if s.lives > 1 {
                        s.lives -= 1;
                        s.reset_ball();
                        sfx = Some((180, 140));
                    } else {
                        s.lives = 0;
                        s.game_over = true;
                        sfx = Some((140, 220));
                    }
                }
            }
        }

        fb::with_fb(|f| render(&s, f, fb_w, fb_h));
    }

    if let Some((freq, ms)) = sfx {
        sound::play_tone(freq, ms);
    }
}

fn render(s: &BreakoutState, f: &mut Framebuffer, fb_w: usize, fb_h: usize) {
    let play_h = fb_h.saturating_sub(HUD_H);
    f.clear(12, 16, 28);

    // Top HUD
    f.fill_rect(0, 0, fb_w, HUD_H, 20, 28, 46);
    f.fill_rect(0, HUD_H - 1, fb_w, 1, 56, 189, 248);
    let hud = format!(
        "BREAKOUT HD  |  Score: {}  |  Best: {}  |  Lives: {}  |  Lvl: {}  |  Mouse/A-D  Click/Space:Launch  Q:Exit",
        s.score, s.best, s.lives, s.level
    );
    f.draw_str_8x8(10, 10, &hud, 235, 245, 255, 1);

    // Bricks
    let bw = fb_w / COLS;
    let bh = (play_h as f32 * 0.048) as usize;
    let top_y = HUD_H + (play_h as f32 * 0.08) as usize;
    for r in 0..ROWS {
        let (cr, cg, cb) = ROW_COLORS[r];
        let by = top_y + r * bh;
        for c in 0..COLS {
            if s.bricks[r][c] {
                let bx = c * bw;
                f.fill_rect(bx + 3, by + 3, bw.saturating_sub(6), bh.saturating_sub(6), cr, cg, cb);
                f.fill_rect(bx + 3, by + 3, bw.saturating_sub(6), 3, 255, 255, 255);
            }
        }
    }

    // Paddle
    let pw = (fb_w as f32 * 0.15) as usize;
    let ph = 14usize;
    let px = ((s.paddle_x * fb_w as f32) as usize).saturating_sub(pw / 2);
    let py = HUD_H + (play_h as f32 * 0.90) as usize;
    f.fill_rect(px, py, pw, ph, 64, 210, 255);
    f.fill_rect(px + 2, py + 2, pw.saturating_sub(4), 3, 210, 248, 255);

    // Ball
    let bs = 12usize;
    let bx = ((s.ball_x * fb_w as f32) as usize).saturating_sub(bs / 2);
    let by = HUD_H + ((s.ball_y * play_h as f32) as usize).saturating_sub(bs / 2);
    f.fill_rect(bx, by, bs, bs, 255, 240, 120);
    f.fill_rect(bx + 2, by + 2, 4, 4, 255, 255, 255);

    if s.game_over {
        let gw = 340usize;
        let gh = 74usize;
        let gx = (fb_w.saturating_sub(gw)) / 2;
        let gy = (fb_h.saturating_sub(gh)) / 2;
        f.fill_rect(gx, gy, gw, gh, 170, 36, 48);
        f.draw_rect_outline(gx, gy, gw, gh, 255, 210, 80);
        f.draw_str_8x8(gx + 92, gy + 16, "GAME OVER!", 255, 255, 255, 2);
        f.draw_str_8x8(gx + 40, gy + 48, "[CLICK / SPACE] RETRY   [Q] EXIT", 255, 230, 120, 1);
    }

    fb::tick_and_draw_fps(f);
}
