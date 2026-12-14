//! Master clock: single time reference driving audio and video presentation.
//!
//! Model recovered from the core's A/V sync classes (CAudioRenderer /
//! CBaseVideoRenderer RTTI + WASAPI/D3D clock usage): media time is anchored
//! to a wall-clock instant, advances at `rate`, and pauses by dropping the
//! anchor. Presentation error for a frame is `media_time - frame_pts`;
//! positive means the frame is late and must be dropped or shown immediately.

use std::time::Instant;

#[derive(Debug, Clone)]
pub struct MasterClock {
    /// Media time at the anchor instant, in milliseconds.
    anchor_media_ms: f64,
    /// Wall-clock anchor; None while paused/stopped.
    anchor: Option<Instant>,
    /// Playback rate (PotMPV allows 0.25x..4.0x; higher with the speed hook).
    pub rate: f64,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self {
            anchor_media_ms: 0.0,
            anchor: None,
            rate: 1.0,
        }
    }
}

impl MasterClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Begin (or resume) running from `media_ms`.
    pub fn start_at(&mut self, media_ms: f64) {
        self.anchor_media_ms = media_ms;
        self.anchor = Some(Instant::now());
    }

    pub fn pause(&mut self) {
        if self.anchor.is_some() {
            // Read media time *before* dropping the anchor: `media_time_ms_at`
            // requires the anchor to still be present.
            let now = self.media_time_ms();
            self.anchor = None;
            self.anchor_media_ms = now;
        }
    }

    pub fn resume(&mut self) {
        if self.anchor.is_none() {
            self.anchor = Some(Instant::now());
        }
    }

    pub fn is_running(&self) -> bool {
        self.anchor.is_some()
    }

    /// Jump to `media_ms`, keeping run/pause state.
    pub fn seek(&mut self, media_ms: f64) {
        self.anchor_media_ms = media_ms;
        if self.anchor.is_some() {
            self.anchor = Some(Instant::now());
        }
    }

    pub fn set_rate(&mut self, rate: f64) {
        // Re-anchor so the change applies from now, not retroactively.
        let now_media = self.media_time_ms();
        self.anchor_media_ms = now_media;
        self.rate = rate;
        if self.anchor.is_some() {
            self.anchor = Some(Instant::now());
        }
    }

    /// Media time at `anchor` + the wall time elapsed since it was set.
    ///
    /// `anchor` must be the stored anchor instant (not an arbitrary "now"):
    /// `Instant::elapsed()` on it yields exactly `now - anchor`, which is
    /// what `media_time_ms_at(a)` from `media_time_ms` needs.
    fn media_time_ms_at(&self, anchor: Instant) -> f64 {
        let elapsed = anchor.elapsed().as_secs_f64() * 1000.0;
        self.anchor_media_ms + elapsed * self.rate
    }

    /// Current media time in milliseconds.
    pub fn media_time_ms(&self) -> f64 {
        match self.anchor {
            Some(a) => self.media_time_ms_at(a),
            None => self.anchor_media_ms,
        }
    }

    /// Presentation error for a frame with `frame_pts_ms`.
    /// > 0: frame is late (media time already passed it).
    /// < 0: frame is early (still waiting).
    pub fn sync_error_ms(&self, frame_pts_ms: f64) -> f64 {
        self.media_time_ms() - frame_pts_ms
    }

    /// How long to wait before a frame with `frame_pts_ms` may be shown.
    /// Returns 0 when the frame is due now or already late.
    pub fn delay_until_ms(&self, frame_pts_ms: f64) -> f64 {
        (-self.sync_error_ms(frame_pts_ms)).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;
    use std::time::Duration;

    /// Tolerance for "position held / sign correct" assertions.
    ///
    /// `start_at` → `pause` genuinely takes a few microseconds of wall time,
    /// and that time is *correctly* counted as media time. Demanding
    /// 1e-6 ms (one nanosecond) would test the timer's resolution, not the
    /// clock's behaviour, so allow a few ms of setup slack instead.
    const EPS_MS: f64 = 10.0;

    #[test]
    fn paused_clock_does_not_advance() {
        let mut c = MasterClock::new();
        c.start_at(1_000.0);
        c.pause();
        let t1 = c.media_time_ms();
        sleep(Duration::from_millis(20));
        assert!(
            (c.media_time_ms() - t1).abs() < 1e-9,
            "paused clock is frozen"
        );
        assert!(
            (t1 - 1_000.0).abs() < EPS_MS,
            "pause keeps media position (within setup time), got {t1}"
        );
    }

    #[test]
    fn running_clock_advances_at_rate() {
        let mut c = MasterClock::new();
        c.start_at(0.0);
        sleep(Duration::from_millis(60));
        let t = c.media_time_ms();
        assert!(t >= 40.0 && t < 500.0, "roughly 60ms at 1x, got {t}");

        c.set_rate(2.0);
        let base = c.media_time_ms();
        sleep(Duration::from_millis(50));
        let advanced = c.media_time_ms() - base;
        assert!(
            advanced >= 70.0 && advanced < 300.0,
            "2x advances faster, got {advanced}"
        );
    }

    #[test]
    fn seek_while_paused_holds_position() {
        let mut c = MasterClock::new();
        c.start_at(5_000.0);
        c.pause();
        c.seek(9_000.0);
        assert!((c.media_time_ms() - 9_000.0).abs() < EPS_MS);
        c.resume();
        sleep(Duration::from_millis(20));
        assert!(c.media_time_ms() >= 9_000.0);
    }

    #[test]
    fn sync_error_sign_convention() {
        let mut c = MasterClock::new();
        c.start_at(2_000.0);
        c.pause();
        // Media at ~2000ms: a frame at 1500 is late (+500), at 2500 early (-500).
        let err_late = c.sync_error_ms(1_500.0);
        let err_early = c.sync_error_ms(2_500.0);
        assert!(
            (err_late - 500.0).abs() < EPS_MS,
            "late frame has positive error, got {err_late}"
        );
        assert!(
            (err_early + 500.0).abs() < EPS_MS,
            "early frame has negative error, got {err_early}"
        );
        assert_eq!(c.delay_until_ms(1_500.0), 0.0, "late frame shows now");
        assert!(
            (c.delay_until_ms(2_500.0) - 500.0).abs() < EPS_MS,
            "early frame waits out the difference"
        );
    }
}
