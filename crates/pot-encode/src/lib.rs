//! pot-encode: encoding and transcoding.
//!
//! PotMPV's encode side lives in `ffcodec64.dll` (libavcodec plus
//! libx264/x265, nvenc, AMF, QSV and the OpenCodec encoders) and is exposed
//! through its Capture/Convert dialogs. This crate models the same job as a
//! pure data structure (`EncodeJob`), renders it to an `ffmpeg` command
//! line (`ffmpeg_cmd`), and can run it with live progress parsing
//! (`run_with_progress`). A dependency-free WAV writer (`wav`) covers the
//! one case that must work with no external tooling at all.

pub mod ffmpeg_cmd;
pub mod job;
pub mod progress;
pub mod wav;

pub use ffmpeg_cmd::{ffmpeg_args, ffmpeg_cmd};
pub use job::{AudioCodec, EncodeJob, HwEncoder, RateControl, VideoCodec};
pub use progress::{parse_progress_line, Progress, ProgressParser};
pub use wav::write_wav;
