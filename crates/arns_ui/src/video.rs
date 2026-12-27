//! Reusable HD Video Player widgets for `arns_ui`:
//! - [`VideoViewport`]: aspect-ratio-preserving rect calculation + letterbox/pillarbox fill
//! - [`draw_loading_card`]: centered Tokyo Night media loading modal with progress bar
//! - [`VideoTransportState`] / [`draw_transport_bar`]: media player bottom control & seek bar
//! - [`draw_info_card`]: toggleable `[I]` video/codec telemetry OSD card

use alloc::format;

use crate::{Canvas, Rgb, Theme, trunc_str};

/// Simple 2D integer rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoRect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl VideoRect {
    #[inline]
    pub const fn new(x: usize, y: usize, w: usize, h: usize) -> Self {
        Self { x, y, w, h }
    }
}

/// Aspect-ratio-preserving video surface rectangle inside a viewport.
#[derive(Clone, Copy, Debug)]
pub struct VideoViewport {
    pub view: VideoRect,
    pub video: VideoRect,
}

impl VideoViewport {
    /// Compute the largest aspect-ratio-preserving `video` rect inside `view`.
    pub fn fit(src_w: usize, src_h: usize, view: VideoRect) -> Self {
        if src_w == 0 || src_h == 0 || view.w == 0 || view.h == 0 {
            return Self {
                view,
                video: VideoRect::new(view.x, view.y, 0, 0),
            };
        }
        let scale_w = (view.w as u64) * (src_h as u64);
        let scale_h = (view.h as u64) * (src_w as u64);
        let (draw_w, draw_h) = if scale_w <= scale_h {
            (view.w, ((view.w as u64 * src_h as u64) / src_w as u64) as usize)
        } else {
            (((view.h as u64 * src_w as u64) / src_h as u64) as usize, view.h)
        };
        let ox = view.x + (view.w.saturating_sub(draw_w)) / 2;
        let oy = view.y + (view.h.saturating_sub(draw_h)) / 2;
        Self {
            view,
            video: VideoRect::new(ox, oy, draw_w, draw_h),
        }
    }

    /// Fill only the letterbox/pillarbox bands around `self.video` (never overdraws the video pixels).
    pub fn draw_letterbox<C: Canvas>(&self, c: &mut C, bg: Rgb) {
        let (r, g, b) = bg;
        let vx = self.view.x;
        let vy = self.view.y;
        let vw = self.view.w;
        let vh = self.view.h;
        let ox = self.video.x;
        let oy = self.video.y;
        let dw = self.video.w;
        let dh = self.video.h;

        if oy > vy {
            c.fill_rect(vx, vy, vw, oy - vy, r, g, b);
        }
        let vid_bot = oy + dh;
        let view_bot = vy + vh;
        if view_bot > vid_bot {
            c.fill_rect(vx, vid_bot, vw, view_bot - vid_bot, r, g, b);
        }
        if ox > vx {
            c.fill_rect(vx, oy, ox - vx, dh, r, g, b);
        }
        let vid_right = ox + dw;
        let view_right = vx + vw;
        if view_right > vid_right {
            c.fill_rect(vid_right, oy, view_right - vid_right, dh, r, g, b);
        }
    }
}

/// Draw a centered Tokyo Night media loading modal with shadow, header, and progress bar.
pub fn draw_loading_card<C: Canvas>(
    c: &mut C,
    title: &str,
    filename: &str,
    stage: &str,
    pct: usize,
    detail: &str,
    theme: &Theme,
) {
    let fw = c.width();
    let fh = c.height();
    let cw = 500usize.min(fw.saturating_sub(32));
    let ch = 148usize;
    let cx = (fw.saturating_sub(cw)) / 2;
    let cy = (fh.saturating_sub(ch)) / 2;

    c.fill_rect(cx + 6, cy + 6, cw, ch, 6, 8, 12);
    crate::draw_panel(c, cx, cy, cw, ch, 28, true, theme);
    c.draw_text(cx + 14, cy + 11, title, theme.accent.0, theme.accent.1, theme.accent.2);

    let max_c = cw.saturating_sub(28) / 8;
    let f_line = format!("File  : {}", filename);
    c.draw_text(cx + 14, cy + 44, trunc_str(&f_line, max_c), theme.text.0, theme.text.1, theme.text.2);
    c.draw_text(cx + 14, cy + 64, trunc_str(stage, max_c), theme.success.0, theme.success.1, theme.success.2);

    let bx = cx + 14;
    let by = cy + 88;
    let bw = cw.saturating_sub(28);
    let bh = 16usize;
    crate::draw_progress_bar(c, bx, by, bw, bh, pct.min(100), theme.border_focus, theme);
    c.draw_rect_outline(bx, by, bw, bh, theme.border.0, theme.border.1, theme.border.2);

    c.draw_text(
        cx + 14,
        cy + 116,
        trunc_str(detail, max_c),
        theme.text_dim.0,
        theme.text_dim.1,
        theme.text_dim.2,
    );
}

/// Format seconds as `MM:SS`, or `HH:MM:SS` when >= 1 hour.
pub fn fmt_mmss(secs: u64) -> alloc::string::String {
    if secs >= 3600 {
        format!("{:02}:{:02}:{:02}", secs / 3600, (secs % 3600) / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

/// State needed to draw the bottom media player transport & scrub bar.
pub struct VideoTransportState<'a> {
    pub cur_secs: u64,
    pub total_secs: u64,
    pub cur_frame: usize,
    pub total_frames: usize,
    pub hints: &'a str,
}

/// Draw the bottom video player transport bar with timecode, seek bar, frame counter, and hints.
pub fn draw_transport_bar<C: Canvas>(
    c: &mut C,
    y: usize,
    h: usize,
    st: &VideoTransportState<'_>,
    theme: &Theme,
) {
    let w = c.width();
    c.fill_rect(0, y, w, h, theme.bar.0, theme.bar.1, theme.bar.2);
    c.fill_rect(0, y, w, 1, theme.border.0, theme.border.1, theme.border.2);

    let time_s = format!("{} / {}", fmt_mmss(st.cur_secs), fmt_mmss(st.total_secs));
    c.draw_text(10, y + 7, &time_s, theme.text.0, theme.text.1, theme.text.2);

    let bar_x = if st.total_secs >= 3600 { 172usize } else { 120usize };
    let fr_s = format!("{}/{}", st.cur_frame + 1, st.total_frames);
    let fr_w = fr_s.len() * 8 + 20;
    let bar_w = w.saturating_sub(bar_x + fr_w);
    let bar_y = y + 8;
    let pct = (((st.cur_frame + 1) as u64 * 100) / st.total_frames.max(1) as u64).min(100) as usize;
    crate::draw_progress_bar(c, bar_x, bar_y, bar_w, 8, pct, theme.accent, theme);
    c.draw_rect_outline(bar_x, bar_y, bar_w, 8, theme.border.0, theme.border.1, theme.border.2);

    let fx = w.saturating_sub(fr_s.len() * 8 + 10);
    c.draw_text(fx, y + 7, &fr_s, 187, 154, 247);

    let max_h = w.saturating_sub(20) / 8;
    c.draw_text(
        10,
        y + 23,
        trunc_str(st.hints, max_h),
        theme.text_dim.0,
        theme.text_dim.1,
        theme.text_dim.2,
    );
}

/// Draw the toggleable `[I]` video/codec telemetry OSD card.
pub fn draw_info_card<C: Canvas, S: AsRef<str>>(
    c: &mut C,
    x: usize,
    y: usize,
    title: &str,
    lines: &[S],
    theme: &Theme,
) {
    let cw = 420usize.min(c.width().saturating_sub(x + 10));
    let ch = 28 + lines.len() * 19 + 8;
    crate::draw_panel(c, x, y, cw, ch, 20, true, theme);
    c.draw_text(x + 10, y + 7, title, theme.accent.0, theme.accent.1, theme.accent.2);

    let max_c = cw.saturating_sub(20) / 8;
    for (idx, line) in lines.iter().enumerate() {
        c.draw_text(
            x + 10,
            y + 28 + idx * 19,
            trunc_str(line.as_ref(), max_c),
            theme.text.0,
            theme.text.1,
            theme.text.2,
        );
    }
}
