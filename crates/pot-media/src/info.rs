//! Track inventory — the Rust equivalent of what PotMPV shows in its
//! Media Information window (backed by MediaInfo64.dll in the original).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VideoTrack {
    pub index: usize,
    pub codec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f64>,
    pub bitrate_bps: Option<u64>,
    pub pix_fmt: Option<String>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AudioTrack {
    pub index: usize,
    pub codec: String,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub bitrate_bps: Option<u64>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SubtitleTrack {
    pub index: usize,
    pub codec: String,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MediaInfo {
    pub path: String,
    /// Container/muxer name (e.g. "matroska", "mov,mp4,m4a,3gp,3g2,mj2").
    pub container: String,
    pub duration_ms: Option<u64>,
    pub video: Vec<VideoTrack>,
    pub audio: Vec<AudioTrack>,
    pub subtitle: Vec<SubtitleTrack>,
    /// Free-form metadata tags (title, artist, ...).
    pub tags: Vec<(String, String)>,
}

impl MediaInfo {
    pub fn has_video(&self) -> bool {
        !self.video.is_empty()
    }
    pub fn has_audio(&self) -> bool {
        !self.audio.is_empty()
    }
}
