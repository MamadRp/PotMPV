//! pot-media: container probing, demuxing and decoding.
//!
//! Default build is pure Rust (symphonia) so the player works everywhere
//! with zero system dependencies. The `ffmpeg` feature adds the full
//! FFmpeg backend that mirrors PotMPV's ffcodec64.dll surface
//! (avformat/avcodec/avutil/swscale/swresample + HW decode hooks).

pub mod error;
pub mod info;
pub mod source;

#[cfg(feature = "symphonia")]
pub mod symphonia_backend;

#[cfg(feature = "ffmpeg")]
pub mod ffmpeg_backend;

pub use error::MediaError;
pub use info::{AudioTrack, MediaInfo, SubtitleTrack, VideoTrack};
pub use source::{AudioBlock, AudioSource, FrameData, VideoFrame, VideoSource};

/// Probe a media file and return its track inventory.
#[cfg(feature = "symphonia")]
pub fn probe(path: &std::path::Path) -> Result<MediaInfo, MediaError> {
    symphonia_backend::probe(path)
}
