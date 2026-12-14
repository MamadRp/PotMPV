//! Events emitted by the engine; the UI/CLI layer consumes these.

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    StateChanged {
        from: crate::player::PlayerState,
        to: crate::player::PlayerState,
    },
    TrackChanged {
        index: usize,
        title: String,
    },
    PositionMs {
        ms: u64,
    },
    DurationMs {
        ms: u64,
    },
    VolumeChanged {
        percent: i32,
        muted: bool,
    },
    SpeedChanged {
        speed: f64,
    },
    /// Playback reached the end of the current track.
    EndOfTrack,
    /// Auto-advance selected a new track.
    AutoAdvanced {
        index: usize,
    },
    /// Playback fully stopped (playlist exhausted, repeat off).
    PlaylistFinished,
    Error {
        message: String,
    },
}
