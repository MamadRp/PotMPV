//! Built-in player chrome: dark title bar, full-width seek bar and a compact
//! transport row, laid out in the style of desktop players such as PotMPV.
//! All icons are drawn from simple shapes, so no skin images are stretched.

use pot_skin::{Rect, SkinHit, SkinState};

use crate::ui::{draw_ttf, ellipsize, format_time, measure_text};

pub const TITLE_H: u32 = 48;
const SEEK_H: u32 = 22;
const ROW_H: u32 = 54;
pub const BOTTOM_H: u32 = SEEK_H + ROW_H;

const BG: u32 = 0x001b1b1d;
const LINE: u32 = 0x002e2e32;
const TRACK: u32 = 0x003a3a3f;
const ACCENT: u32 = 0x00f2b632;
const ICON: u32 = 0x00c9c9ce;
const BRIGHT: u32 = 0x00ffffff;
const DIM: u32 = 0x008a8a92;
const HOVER: u32 = 0x00303035;
const CLOSE_HOVER: u32 = 0x00c42b1c;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Icon {
    Play,
    Stop,
    Prev,
    Next,
    Speaker,
    Min,
    Max,
    Full,
    Close,
}

/// Title-bar buttons, right to left.
const WINDOW_BUTTONS: [(Icon, &str); 4] = [
    (Icon::Close, "ID_APP_EXIT"),
    (Icon::Max, "CMD_TOGGLE_MAX"),
    (Icon::Full, "CMD_FULL_WINDOW"),
    (Icon::Min, "CMD_MIN_WINDOW"),
];

/// Transport buttons, left to right.
const TRANSPORT: [(Icon, &str); 4] = [
    (Icon::Play, "CMD_MEDIA_PLAY"),
    (Icon::Stop, "CMD_STOP"),
    (Icon::Prev, "ID_PROCESS_PREV"),
    (Icon::Next, "ID_PROCESS_NEXT"),
];

pub struct Layout {
    width: u32,
    height: u32,
}

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect { x, y, w, h }
}

fn contains(r: Rect, x: f64, y: f64) -> bool {
    x >= r.x as f64
        && y >= r.y as f64
        && x < (r.x + r.w as i32) as f64
        && y < (r.y + r.h as i32) as f64
}

impl Layout {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
        }
    }

    pub fn video(&self) -> Rect {
        rect(
            0,
            TITLE_H as i32,
            self.width,
            self.height.saturating_sub(TITLE_H + BOTTOM_H).max(1),
        )
    }

    fn window_button(&self, i: usize) -> Rect {
        rect(self.width as i32 - 40 * (i as i32 + 1), 0, 40, TITLE_H - 1)
    }

    fn row_y(&self) -> i32 {
        self.height as i32 - ROW_H as i32
    }

    fn transport_button(&self, i: usize) -> Rect {
        rect(6 + 34 * i as i32, self.row_y() + 3, 32, 30)
    }

    fn seek_track(&self) -> Rect {
        rect(
            10,
            self.height as i32 - BOTTOM_H as i32 + 6,
            self.width.saturating_sub(20).max(1),
            4,
        )
    }

    fn volume_track(&self) -> Rect {
        let w = if self.width >= 460 { 90 } else { 50 };
        rect(self.width as i32 - w as i32 - 14, self.row_y() + 16, w, 4)
    }

    fn mute_button(&self) -> Rect {
        rect(self.volume_track().x - 38, self.row_y() + 3, 30, 30)
    }

    fn seek_zone(&self) -> Rect {
        let t = self.seek_track();
        rect(t.x, t.y - 6, t.w, SEEK_H)
    }

    fn volume_zone(&self) -> Rect {
        let t = self.volume_track();
        rect(t.x - 4, t.y - 10, t.w + 8, 24)
    }

    /// Slider fraction for a pointer x, used while dragging.
    pub fn seek_fraction(&self, x: f64) -> f32 {
        fraction(self.seek_track(), x)
    }

    pub fn volume_fraction(&self, x: f64) -> f32 {
        fraction(self.volume_track(), x)
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<SkinHit> {
        for (i, (_, cmd)) in WINDOW_BUTTONS.iter().enumerate() {
            if contains(self.window_button(i), x, y) {
                return Some(SkinHit::Command(cmd.to_string()));
            }
        }
        for (i, (_, cmd)) in TRANSPORT.iter().enumerate() {
            if contains(self.transport_button(i), x, y) {
                return Some(SkinHit::Command(cmd.to_string()));
            }
        }
        if contains(self.mute_button(), x, y) {
            return Some(SkinHit::Command("ID_AUDIO_MUTE".into()));
        }
        if contains(self.seek_zone(), x, y) {
            return Some(SkinHit::Seek(self.seek_fraction(x)));
        }
        if contains(self.volume_zone(), x, y) {
            return Some(SkinHit::Volume(self.volume_fraction(x)));
        }
        None
    }

    /// Draw everything except text.
    pub fn draw(&self, frame: &mut [u32], state: &SkinState, hover: Option<(f64, f64)>) {
        let (w, h) = (self.width as usize, self.height as usize);
        let hovered = |r: Rect| hover.map_or(false, |(x, y)| contains(r, x, y));
        let bottom = self.height as i32 - BOTTOM_H as i32;
        fill(frame, w, h, rect(0, 0, self.width, TITLE_H), BG);
        fill(
            frame,
            w,
            h,
            rect(0, TITLE_H as i32 - 1, self.width, 1),
            LINE,
        );
        fill(frame, w, h, rect(0, bottom, self.width, BOTTOM_H), BG);
        fill(frame, w, h, rect(0, bottom, self.width, 1), LINE);

        for (i, (icon, _)) in WINDOW_BUTTONS.iter().enumerate() {
            let r = self.window_button(i);
            let on = hovered(r);
            if on {
                fill(
                    frame,
                    w,
                    h,
                    r,
                    if *icon == Icon::Close {
                        CLOSE_HOVER
                    } else {
                        HOVER
                    },
                );
            }
            draw_icon(frame, w, h, *icon, r, if on { BRIGHT } else { ICON });
        }

        let seek = self.seek_track();
        slider(
            frame,
            w,
            h,
            seek,
            state.position,
            hovered(self.seek_zone()),
            true,
            &state.buffered,
            0x000000,
        );

        for (i, (icon, _)) in TRANSPORT.iter().enumerate() {
            let r = self.transport_button(i);
            let on = hovered(r);
            if on {
                fill(frame, w, h, r, HOVER);
            }
            // The first slot shows "pause" while playing.
            if *icon == Icon::Play && state.playing {
                let (cx, cy) = (r.x + r.w as i32 / 2, r.y + r.h as i32 / 2);
                let c = if on { BRIGHT } else { ICON };
                fill(frame, w, h, rect(cx - 5, cy - 6, 3, 12), c);
                fill(frame, w, h, rect(cx + 2, cy - 6, 3, 12), c);
            } else {
                draw_icon(frame, w, h, *icon, r, if on { BRIGHT } else { ICON });
            }
        }

        let mute = self.mute_button();
        if hovered(mute) {
            fill(frame, w, h, mute, HOVER);
        }
        draw_icon(
            frame,
            w,
            h,
            Icon::Speaker,
            mute,
            if state.muted { DIM } else { ICON },
        );
        if state.muted {
            let (cx, cy) = (mute.x as f32 + 15.0, mute.y as f32 + 15.0);
            shape(frame, w, h, mute, CLOSE_HOVER, |x, y| {
                segment(x, y, cx - 8.0, cy + 8.0, cx + 8.0, cy - 8.0) <= 1.0
            });
        }
        let vol = if state.muted { 0.0 } else { state.volume };
        slider(
            frame,
            w,
            h,
            self.volume_track(),
            vol,
            hovered(self.volume_zone()),
            false,
            &[],
            TRACK,
        );
    }

    /// Title, time and codec badges.
    pub fn draw_text(
        &self,
        frame: &mut [u32],
        title: &str,
        position_ms: u64,
        duration_ms: u64,
        badges: &[String],
    ) {
        let (w, h) = (self.width as usize, self.height as usize);
        let avail = self.width.saturating_sub(40 * 4 + 24) as f32;
        if avail > 30.0 {
            let t = ellipsize(title, 22.0, avail);
            draw_ttf(
                frame,
                w,
                h,
                12,
                0,
                TITLE_H as i32,
                &t,
                22.0,
                0x00dcdce0,
                false,
            );
        }
        let limit = self.mute_button().x - 8;
        let mut x = 6 + 34 * TRANSPORT.len() as i32 + 10;
        let now = format_time(position_ms);
        let total = format!(" / {}", format_time(duration_ms));
        let now_w = measure_text(&now, 20.0).ceil() as i32;
        let total_w = measure_text(&total, 20.0).ceil() as i32;
        if x + now_w + total_w > limit {
            return;
        }
        let y = self.row_y();
        draw_ttf(frame, w, h, x, y, ROW_H as i32, &now, 20.0, ACCENT, false);
        draw_ttf(
            frame,
            w,
            h,
            x + now_w,
            y,
            ROW_H as i32,
            &total,
            20.0,
            DIM,
            false,
        );
        x += now_w + total_w + 16;
        for badge in badges.iter().filter(|b| !b.is_empty()) {
            let tw = measure_text(badge, 17.0).ceil() as i32;
            let bw = tw + 20;
            if x + bw > limit {
                break;
            }
            fill(frame, w, h, rect(x, y + 12, bw as u32, 30), TRACK);
            fill(frame, w, h, rect(x + 1, y + 13, bw as u32 - 2, 28), BG);
            draw_ttf(frame, w, h, x + 10, y + 12, 30, badge, 17.0, ICON, false);
            x += bw + 10;
        }
    }
}

fn fraction(track: Rect, x: f64) -> f32 {
    ((x - track.x as f64) / track.w.max(1) as f64).clamp(0.0, 1.0) as f32
}

fn fill(frame: &mut [u32], w: usize, h: usize, r: Rect, color: u32) {
    let x0 = (r.x.max(0) as usize).min(w);
    let x1 = ((r.x + r.w as i32).max(0) as usize).min(w);
    for y in r.y.max(0) as usize..((r.y + r.h as i32).max(0) as usize).min(h) {
        frame[y * w + x0..y * w + x1.max(x0)].fill(color);
    }
}

fn slider(
    frame: &mut [u32],
    w: usize,
    h: usize,
    track: Rect,
    value: f32,
    hover: bool,
    knob_on_hover: bool,
    buffered: &[(f32, f32)],
    track_color: u32,
) {
    let done = (value.clamp(0.0, 1.0) * track.w as f32).round() as u32;
    fill(frame, w, h, track, track_color);
    // Buffered/downloaded ranges: solid #444 like the stock skin
    // AltImage rail, over the black track, under the played fill.
    for &(start, end) in buffered {
        let x0 = track.x + (start.clamp(0.0, 1.0) * track.w as f32).round() as i32;
        let x1 = track.x + (end.clamp(0.0, 1.0) * track.w as f32).round() as i32;
        if x1 > x0 {
            fill(
                frame,
                w,
                h,
                rect(x0, track.y, (x1 - x0) as u32, track.h),
                0x444444,
            );
        }
    }
    fill(frame, w, h, rect(track.x, track.y, done, track.h), ACCENT);
    if hover || !knob_on_hover {
        let (cx, cy) = (
            track.x as f32 + done as f32,
            track.y as f32 + track.h as f32 / 2.0,
        );
        let area = rect(cx as i32 - 7, cy as i32 - 7, 15, 15);
        shape(frame, w, h, area, BRIGHT, |x, y| {
            (x - cx).hypot(y - cy) <= 5.5
        });
    }
}

/// Distance from a point to a line segment.
fn segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy).max(0.001)).clamp(0.0, 1.0);
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

/// Anti-aliased fill of an implicit shape (4x4 samples per pixel).
fn shape(
    frame: &mut [u32],
    w: usize,
    h: usize,
    area: Rect,
    color: u32,
    inside: impl Fn(f32, f32) -> bool,
) {
    for y in area.y.max(0)..(area.y + area.h as i32).min(h as i32) {
        for x in area.x.max(0)..(area.x + area.w as i32).min(w as i32) {
            let mut n = 0u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    if inside(
                        x as f32 + (sx as f32 + 0.5) / 4.0,
                        y as f32 + (sy as f32 + 0.5) / 4.0,
                    ) {
                        n += 1;
                    }
                }
            }
            if n == 0 {
                continue;
            }
            let i = y as usize * w + x as usize;
            let base = frame[i];
            let mix =
                |s: u32| ((((color >> s) & 0xff) * n + ((base >> s) & 0xff) * (16 - n)) / 16) << s;
            frame[i] = mix(16) | mix(8) | mix(0);
        }
    }
}

fn draw_icon(frame: &mut [u32], w: usize, h: usize, icon: Icon, r: Rect, color: u32) {
    let cx = (r.x + r.w as i32 / 2) as f32;
    let cy = (r.y + r.h as i32 / 2) as f32;
    shape(frame, w, h, r, color, |px, py| {
        let (x, y) = (px - cx, py - cy);
        let boxed = |x0: f32, x1: f32, y0: f32, y1: f32| x >= x0 && x < x1 && y >= y0 && y < y1;
        // Triangle with a vertical edge at `base` and its tip at `tip`.
        let tri = |base: f32, tip: f32, half: f32| {
            let t = (x - base) / (tip - base);
            (0.0..=1.0).contains(&t) && y.abs() <= half * (1.0 - t)
        };
        match icon {
            Icon::Play => tri(-4.0, 7.0, 7.0),
            Icon::Stop => boxed(-5.0, 5.0, -5.0, 5.0),
            Icon::Prev => boxed(-7.0, -5.0, -6.0, 6.0) || tri(1.0, -5.0, 6.0) || tri(7.0, 1.0, 6.0),
            Icon::Next => boxed(5.0, 7.0, -6.0, 6.0) || tri(-7.0, -1.0, 6.0) || tri(-1.0, 5.0, 6.0),
            Icon::Speaker => {
                let cone = x >= -5.0 && x < 0.0 && y.abs() <= 3.0 + (x + 5.0) * 0.9;
                let wave = x > 2.0
                    && ((x.hypot(y) - 4.5).abs() <= 0.7 || (x.hypot(y) - 8.0).abs() <= 0.7)
                    && y.abs() < x * 1.4;
                boxed(-8.0, -5.0, -3.0, 3.0) || cone || wave
            }
            Icon::Min => boxed(-5.0, 5.0, 0.0, 1.0),
            Icon::Max => boxed(-5.0, 5.0, -5.0, 5.0) && !boxed(-4.0, 4.0, -4.0, 4.0),
            Icon::Full => {
                boxed(-6.0, 6.0, -5.0, 5.0)
                    && !boxed(-5.0, 5.0, -4.0, 4.0)
                    && x.abs() > 2.5
                    && y.abs() > 1.5
            }
            Icon::Close => {
                segment(x, y, -4.5, -4.5, 4.5, 4.5) <= 0.7
                    || segment(x, y, -4.5, 4.5, 4.5, -4.5) <= 0.7
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_button_is_clickable_and_inside_the_window() {
        for (w, h) in [(320, 240), (640, 360), (1280, 720), (1920, 1080)] {
            let l = Layout::new(w, h);
            let buttons = (0..4)
                .map(|i| l.window_button(i))
                .chain((0..4).map(|i| l.transport_button(i)))
                .chain([l.mute_button()]);
            for r in buttons {
                assert!(r.x >= 0 && r.x + r.w as i32 <= w as i32, "{w}x{h} {r:?}");
                assert!(matches!(
                    l.hit(r.x as f64 + 1.0, r.y as f64 + 1.0),
                    Some(SkinHit::Command(_))
                ));
            }
            assert!(
                l.transport_button(3).x + 32 <= l.mute_button().x,
                "overlap at {w}"
            );
        }
    }

    #[test]
    fn sliders_report_fractions_and_video_is_not_a_hit() {
        let l = Layout::new(1000, 600);
        let s = l.seek_track();
        assert!(
            matches!(l.hit(500.0, s.y as f64 + 1.0), Some(SkinHit::Seek(v)) if (v - 0.5).abs() < 0.01)
        );
        assert_eq!(l.seek_fraction(-50.0), 0.0);
        assert_eq!(l.volume_fraction(5000.0), 1.0);
        assert!(l.hit(500.0, 300.0).is_none());
    }
}
