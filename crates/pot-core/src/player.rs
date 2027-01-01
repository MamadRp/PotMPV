//! Playback engine: transport state machine on top of playlist + clock.
//!
//! The state model follows PotMPV's observed behaviour: Stopped -> Playing
//! on open+play, Paused toggling, end-of-track auto-advance honouring the
//! repeat mode, volume 0..100 with mute, speed 0.25..4.0 (PotMPV's
//! slider range), seek clamped to the known duration.

use crate::clock::MasterClock;
use crate::commands::Command;
use crate::events::Event;
use crate::playlist::{Playlist, RepeatMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerState {
    Stopped,
    Playing,
    Paused,
}

pub struct PlayerEngine {
    pub state: PlayerState,
    pub playlist: Playlist,
    pub clock: MasterClock,
    pub volume: i32,
    pub muted: bool,
    pub speed: f64,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub ab_repeat: Option<(u64, u64)>,
    bookmarks: Vec<u64>,
    events: Vec<Event>,
}

impl Default for PlayerEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayerEngine {
    pub fn new() -> Self {
        Self {
            state: PlayerState::Stopped,
            playlist: Playlist::new(),
            clock: MasterClock::new(),
            volume: 100,
            muted: false,
            speed: 1.0,
            position_ms: 0,
            duration_ms: None,
            ab_repeat: None,
            bookmarks: Vec::new(),
            events: Vec::new(),
        }
    }

    pub fn drain_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn set_state(&mut self, to: PlayerState) {
        if self.state != to {
            let from = self.state;
            self.state = to;
            self.events.push(Event::StateChanged { from, to });
        }
    }

    /// Load a playlist index as the current media (stopped at position 0).
    pub fn open(&mut self, index: usize) -> bool {
        if self.playlist.select(index).is_none() {
            return false;
        }
        self.clock.pause();
        self.position_ms = 0;
        self.duration_ms = self.playlist.current_item().and_then(|i| i.duration_ms);
        self.clock.seek(0.0);
        self.set_state(PlayerState::Stopped);
        if let Some(item) = self.playlist.current_item() {
            self.events.push(Event::TrackChanged {
                index,
                title: item.title.clone(),
            });
        }
        if let Some(d) = self.duration_ms {
            self.events.push(Event::DurationMs { ms: d });
        }
        true
    }

    pub fn play(&mut self) {
        if self.playlist.current().is_none() && !self.playlist.is_empty() {
            self.open(0);
        }
        if self.playlist.current().is_none() {
            return;
        }
        self.set_state(PlayerState::Playing);
        self.clock.set_rate(self.speed);
        self.clock.start_at(self.position_ms as f64);
    }

    pub fn pause(&mut self) {
        if self.state == PlayerState::Playing {
            self.clock.pause();
            self.set_state(PlayerState::Paused);
        }
    }

    pub fn toggle_play(&mut self) {
        match self.state {
            PlayerState::Playing => self.pause(),
            _ => self.play(),
        }
    }

    pub fn stop(&mut self) {
        self.clock.pause();
        self.position_ms = 0;
        self.clock.seek(0.0);
        self.set_state(PlayerState::Stopped);
    }

    pub fn close_media(&mut self) {
        self.stop();
        self.duration_ms = None;
        self.bookmarks.clear();
        self.ab_repeat = None;
    }

    fn clamp_seek(&self, target: u64) -> u64 {
        // Prefer the opened track's duration, but fall back to the playlist
        // entry so seeking clamps even before/without `open()`.
        let limit = self
            .duration_ms
            .or_else(|| self.playlist.current_item().and_then(|i| i.duration_ms));
        match limit {
            Some(d) if d > 0 => target.min(d),
            _ => target,
        }
    }

    pub fn seek(&mut self, ms: u64) {
        let ms = self.clamp_seek(ms);
        self.position_ms = ms;
        self.clock.seek(ms as f64);
        self.events.push(Event::PositionMs { ms });
    }

    pub fn seek_by(&mut self, delta_ms: i64) {
        let base = self.position_ms as i64 + delta_ms;
        self.seek(base.max(0) as u64);
    }

    /// Advance playback by `elapsed_ms` of wall time. Returns true while
    /// media time is still advancing.
    pub fn tick(&mut self, elapsed_ms: u64) -> bool {
        if self.state != PlayerState::Playing {
            return false;
        }
        let delta = (elapsed_ms as f64 * self.speed).round() as u64;
        let pos = self.position_ms + delta;

        if let Some((a, b)) = self.ab_repeat {
            if pos >= b {
                self.seek(a);
                return true;
            }
        }

        if let Some(d) = self.duration_ms {
            if pos >= d {
                self.position_ms = d;
                self.events.push(Event::PositionMs { ms: d });
                self.on_end_of_track();
                return self.state == PlayerState::Playing;
            }
        }
        self.position_ms = pos;
        self.events.push(Event::PositionMs { ms: pos });
        true
    }

    fn on_end_of_track(&mut self) {
        self.events.push(Event::EndOfTrack);
        let repeat = self.playlist.repeat;
        if repeat == RepeatMode::One {
            self.seek(0);
            return;
        }
        match self.playlist.advance() {
            Some(idx) => {
                self.open(idx);
                self.play();
                self.events.push(Event::AutoAdvanced { index: idx });
            }
            None => {
                self.stop();
                self.events.push(Event::PlaylistFinished);
            }
        }
    }

    pub fn next(&mut self) {
        let resume = self.state != PlayerState::Stopped;
        if let Some(idx) = self.playlist.advance() {
            self.open(idx);
            if resume {
                self.play();
            }
        }
    }

    pub fn previous(&mut self) {
        let resume = self.state != PlayerState::Stopped;
        if let Some(idx) = self.playlist.previous() {
            self.open(idx);
            if resume {
                self.play();
            }
        }
    }

    pub fn set_volume(&mut self, percent: i32) {
        self.volume = percent.clamp(0, 100);
        self.events.push(Event::VolumeChanged {
            percent: self.volume,
            muted: self.muted,
        });
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        self.events.push(Event::VolumeChanged {
            percent: self.volume,
            muted: self.muted,
        });
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.25, 4.0);
        self.clock.set_rate(self.speed);
        self.events.push(Event::SpeedChanged { speed: self.speed });
    }

    pub fn add_bookmark(&mut self) {
        let pos = self.position_ms;
        if !self.bookmarks.contains(&pos) {
            self.bookmarks.push(pos);
            self.bookmarks.sort_unstable();
        }
    }

    pub fn next_bookmark(&mut self) -> Option<u64> {
        let pos = self.position_ms;
        let next = self.bookmarks.iter().copied().find(|&b| b > pos);
        if let Some(b) = next {
            self.seek(b);
        }
        next
    }

    pub fn prev_bookmark(&mut self) -> Option<u64> {
        let pos = self.position_ms;
        let prev = self.bookmarks.iter().rev().copied().find(|&b| b < pos);
        if let Some(b) = prev {
            self.seek(b);
        }
        prev
    }

    pub fn toggle_ab_repeat(&mut self) {
        self.ab_repeat = match self.ab_repeat {
            None => Some((self.position_ms, self.position_ms.saturating_add(5_000))),
            Some(_) => None,
        };
    }

    /// Dispatch a typed command through one entry point (GUI/CLI/hotkeys).
    pub fn handle(&mut self, cmd: &Command) {
        use Command::*;
        match cmd.clone() {
            Open => {
                if let Some(i) = self.playlist.current() {
                    self.open(i);
                } else if !self.playlist.is_empty() {
                    self.open(0);
                }
            }
            CloseMedia => self.close_media(),
            Play => self.play(),
            Pause => self.pause(),
            TogglePlay => self.toggle_play(),
            Stop => self.stop(),
            SeekAbsolute { ms } => self.seek(ms),
            SeekRelative { delta_ms } => self.seek_by(delta_ms),
            SeekForward => self.seek_by(5_000),
            SeekBackward => self.seek_by(-5_000),
            Next => self.next(),
            Previous => self.previous(),
            First => {
                if !self.playlist.is_empty() {
                    let s = self.state;
                    self.open(0);
                    if s != PlayerState::Stopped {
                        self.play();
                    }
                }
            }
            Last => {
                let n = self.playlist.len();
                if n > 0 {
                    let s = self.state;
                    self.open(n - 1);
                    if s != PlayerState::Stopped {
                        self.play();
                    }
                }
            }
            SetVolume { percent } => self.set_volume(percent),
            VolumeUp => self.set_volume(self.volume + 5),
            VolumeDown => self.set_volume(self.volume - 5),
            ToggleMute => self.toggle_mute(),
            SetSpeed { speed } => self.set_speed(speed),
            SpeedUp => self.set_speed(self.speed + 0.25),
            SpeedDown => self.set_speed(self.speed - 0.25),
            ToggleRepeat => {
                self.playlist.cycle_repeat();
            }
            ToggleShuffle => {
                self.playlist.toggle_shuffle();
            }
            AddBookmark => self.add_bookmark(),
            NextBookmark => {
                self.next_bookmark();
            }
            PrevBookmark => {
                self.prev_bookmark();
            }
            ToggleAbRepeat => self.toggle_ab_repeat(),
            FrameStep { .. } | CycleSubtitle { .. } => {
                // The windowed player owns frame stepping and subtitle
                // source switching; the engine has no decoded frame or
                // subtitle list to act on.
            }
            ToggleFullscreen
            | Minimize
            | Maximize
            | Restore
            | FitScreen
            | WindowSize { .. }
            | SelectAudioTrack { .. }
            | SelectSubtitleTrack { .. }
            | ToggleSubtitle
            | CycleAudio
            | NextChapter
            | PrevChapter
            | SubDelayStep { .. }
            | AudioDelayStep { .. }
            | SubDelayReset
            | AudioDelayReset
            | CycleAspect
            | CycleRotate
            | ToggleDeinterlace
            | TogglePlaylist
            | ShowSettings
            | LoadSubtitle
            | Screenshot
            | Exit
            | OpenUrl
            | Unknown(_) => {
                // Platform layer owns these; engine records nothing.
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_with_tracks(n: usize, dur: u64) -> PlayerEngine {
        let mut e = PlayerEngine::new();
        for i in 0..n {
            let idx = e.playlist.add_path(format!("/m/t{i}.mkv"));
            e.playlist.set_duration(idx, dur);
        }
        // Select the first track so the engine has a duration to clamp and
        // an end-of-track to detect — exactly what `open(0)` does on load.
        e.open(0);
        e
    }

    #[test]
    fn play_pause_toggle() {
        let mut e = engine_with_tracks(2, 10_000);
        assert_eq!(e.state, PlayerState::Stopped);
        e.play();
        assert_eq!(e.state, PlayerState::Playing);
        e.toggle_play();
        assert_eq!(e.state, PlayerState::Paused);
        e.toggle_play();
        assert_eq!(e.state, PlayerState::Playing);
    }

    #[test]
    fn tick_advances_position() {
        let mut e = engine_with_tracks(1, 60_000);
        e.play();
        e.tick(1_000);
        assert_eq!(e.position_ms, 1_000);
        e.tick(2_000);
        assert_eq!(e.position_ms, 3_000);
    }

    #[test]
    fn speed_scales_tick() {
        let mut e = engine_with_tracks(1, 60_000);
        e.set_speed(2.0);
        e.play();
        e.tick(1_000);
        assert_eq!(e.position_ms, 2_000);
    }

    #[test]
    fn end_of_track_auto_advances() {
        let mut e = engine_with_tracks(2, 1_000);
        e.play();
        e.tick(1_500);
        let events = e.drain_events();
        assert!(
            events.iter().any(|ev| matches!(ev, Event::EndOfTrack)),
            "{events:?}"
        );
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, Event::AutoAdvanced { index: 1, .. })),
            "{events:?}"
        );
        assert_eq!(e.playlist.current(), Some(1));
        assert_eq!(e.state, PlayerState::Playing);
    }

    #[test]
    fn finish_stops_when_playlist_exhausted() {
        let mut e = engine_with_tracks(1, 500);
        e.play();
        e.tick(900);
        assert_eq!(e.state, PlayerState::Stopped);
        let events = e.drain_events();
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, Event::PlaylistFinished)),
            "{events:?}"
        );
    }

    #[test]
    fn repeat_one_restarts_same_track() {
        let mut e = engine_with_tracks(2, 500);
        e.playlist.repeat = RepeatMode::One;
        e.play();
        e.tick(900);
        assert_eq!(e.playlist.current(), Some(0));
        assert_eq!(e.position_ms, 0, "restarts from the top");
        assert_eq!(e.state, PlayerState::Playing);
    }

    #[test]
    fn seek_is_clamped_to_duration() {
        let mut e = engine_with_tracks(1, 4_000);
        e.seek(99_999);
        assert_eq!(e.position_ms, 4_000);
        e.seek_by(-10_000);
        assert_eq!(e.position_ms, 0, "clamped at zero");
    }

    #[test]
    fn volume_clamps_and_mutes() {
        let mut e = PlayerEngine::new();
        e.set_volume(150);
        assert_eq!(e.volume, 100);
        e.set_volume(-5);
        assert_eq!(e.volume, 0);
        e.set_volume(80);
        e.toggle_mute();
        assert!(e.muted);
    }

    #[test]
    fn speed_clamps_to_potmpv_range() {
        let mut e = PlayerEngine::new();
        e.set_speed(100.0);
        assert_eq!(e.speed, 4.0);
        e.set_speed(0.01);
        assert_eq!(e.speed, 0.25);
    }

    #[test]
    fn bookmarks_navigate() {
        let mut e = engine_with_tracks(1, 60_000);
        e.seek(10_000);
        e.add_bookmark();
        e.seek(30_000);
        e.add_bookmark();
        e.seek(50_000);
        e.add_bookmark();
        assert_eq!(e.prev_bookmark(), Some(30_000));
        assert_eq!(e.position_ms, 30_000);
        assert_eq!(e.next_bookmark(), Some(50_000));
        assert_eq!(e.position_ms, 50_000);
    }

    #[test]
    fn command_dispatch_roundtrip() {
        let mut e = engine_with_tracks(1, 10_000);
        e.handle(&Command::from_name("ID_PLAY_PAUSE"));
        assert_eq!(e.state, PlayerState::Playing);
        e.handle(&Command::VolumeUp);
        assert_eq!(e.volume, 100, "already at max");
        e.handle(&Command::SeekForward);
        assert_eq!(e.position_ms, 5_000);
    }
}
