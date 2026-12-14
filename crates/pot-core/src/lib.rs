//! pot-core: platform-independent playback engine.
//!
//! This crate mirrors the semantics recovered from PotMPV 26.10.21
//! (PotMPV64.dll) during the REA pass: transport state machine, playlist
//! with repeat/shuffle, master clock with A/V sync math, command IDs and
//! configuration schema. No OS or rendering dependency, so it builds and is
//! testable on any target.

pub mod clock;
pub mod commands;
pub mod config;
pub mod events;
pub mod player;
pub mod playlist;

pub use clock::MasterClock;
pub use commands::Command;
pub use config::PlayerConfig;
pub use events::Event;
pub use player::{PlayerEngine, PlayerState};
pub use playlist::{Playlist, PlaylistItem, RepeatMode};
