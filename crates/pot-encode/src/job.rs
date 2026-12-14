//! Encode job description — the data behind PotMPV's
//! "Video Encoding / Audio Encoding / Convert" dialogs.

/// Video encoder selection, mirroring PotMPV's codec list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoCodec {
    /// libx264 — the default, matches PotMPV's H.264 output.
    H264,
    /// libx265 — HEVC.
    Hevc,
    /// libvpx-vp9 (web) / AV1 via libaom or svt-av1.
    Vp9,
    Av1,
    /// Mpeg4 part 2, for legacy compatibility output.
    Mpeg4,
    /// Stream copy — no re-encode (PotMPV's "Copy" option).
    Copy,
}

impl VideoCodec {
    /// ffmpeg `-c:v` value.
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            VideoCodec::H264 => "libx264",
            VideoCodec::Hevc => "libx265",
            VideoCodec::Vp9 => "libvpx-vp9",
            VideoCodec::Av1 => "libsvtav1",
            VideoCodec::Mpeg4 => "mpeg4",
            VideoCodec::Copy => "copy",
        }
    }

    /// Container-safe default pixel format.
    pub fn default_pix_fmt(self) -> &'static str {
        match self {
            VideoCodec::Copy => "copy",
            VideoCodec::Hevc | VideoCodec::Av1 => "yuv420p10le",
            _ => "yuv420p",
        }
    }
}

/// Hardware encoder backends (PotMPV exposes these alongside the
/// software ones; ffcodec64 exports `GetHWCodec`/`SetHWFunction` for them).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HwEncoder {
    #[default]
    None,
    /// NVIDIA NVENC.
    Nvenc,
    /// AMD AMF.
    Amf,
    /// Intel Quick Sync.
    Qsv,
    /// VAAPI (the Linux path; PotMPV is Windows-only here).
    Vaapi,
}

impl HwEncoder {
    /// The ffmpeg encoder name for this backend and codec, or `None` when
    /// the backend cannot encode that codec.
    pub fn encoder_for(self, codec: VideoCodec) -> Option<&'static str> {
        match self {
            HwEncoder::None => None,
            HwEncoder::Nvenc => match codec {
                VideoCodec::H264 => Some("h264_nvenc"),
                VideoCodec::Hevc => Some("hevc_nvenc"),
                VideoCodec::Av1 => Some("av1_nvenc"),
                _ => None,
            },
            HwEncoder::Amf => match codec {
                VideoCodec::H264 => Some("h264_amf"),
                VideoCodec::Hevc => Some("hevc_amf"),
                VideoCodec::Av1 => Some("av1_amf"),
                _ => None,
            },
            HwEncoder::Qsv => match codec {
                VideoCodec::H264 => Some("h264_qsv"),
                VideoCodec::Hevc => Some("hevc_qsv"),
                VideoCodec::Vp9 => Some("vp9_qsv"),
                VideoCodec::Av1 => Some("av1_qsv"),
                _ => None,
            },
            HwEncoder::Vaapi => match codec {
                VideoCodec::H264 => Some("h264_vaapi"),
                VideoCodec::Hevc => Some("hevc_vaapi"),
                VideoCodec::Av1 => Some("av1_vaapi"),
                _ => None,
            },
        }
    }
}

/// Audio encoder selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Opus,
    Mp3,
    Flac,
    /// PCM s16le, for WAV output.
    PcmS16,
    Copy,
    /// Drop the audio track entirely (PotMPV's "no audio" option).
    None,
}

impl AudioCodec {
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            AudioCodec::Aac => "aac",
            AudioCodec::Opus => "libopus",
            AudioCodec::Mp3 => "libmp3lame",
            AudioCodec::Flac => "flac",
            AudioCodec::PcmS16 => "pcm_s16le",
            AudioCodec::Copy => "copy",
            AudioCodec::None => "none",
        }
    }
}

/// Rate-control mode with its governing value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RateControl {
    /// Constant quality: CRF/CQ value (lower = better; x264/x265 0..51).
    Crf(f32),
    /// Constant bitrate in kbps.
    CbrKbps(u32),
    /// Average bitrate in kbps with a maxrate multiplier.
    ABRKbps { kbps: u32, maxrate_kbps: u32 },
}

impl Default for RateControl {
    fn default() -> Self {
        // PotMPV's H.264 default is CRF 23 (x264's own default).
        RateControl::Crf(23.0)
    }
}

/// A complete encode job: input, output, stream selection and settings.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodeJob {
    pub input: String,
    pub output: String,
    pub video: VideoCodec,
    pub audio: AudioCodec,
    pub hw: HwEncoder,
    pub rate: RateControl,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Frames per second; `None` keeps the source rate.
    pub fps: Option<f64>,
    /// `-crf` style preset (ultrafast..veryslow) for the software encoders.
    pub preset: String,
    pub audio_bitrate_kbps: u32,
    pub audio_sample_rate: Option<u32>,
    /// Start time in seconds (input seek, as PotMPV's convert does).
    pub start_sec: Option<f64>,
    /// Duration in seconds; `None` runs to the end.
    pub duration_sec: Option<f64>,
    /// Overwrite the output without asking.
    pub overwrite: bool,
}

impl EncodeJob {
    /// A job with PotMPV-like defaults for a source/destination pair.
    pub fn new(input: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            output: output.into(),
            video: VideoCodec::H264,
            audio: AudioCodec::Aac,
            hw: HwEncoder::None,
            rate: RateControl::default(),
            width: None,
            height: None,
            fps: None,
            preset: "medium".into(),
            audio_bitrate_kbps: 192,
            audio_sample_rate: None,
            start_sec: None,
            duration_sec: None,
            overwrite: true,
        }
    }

    /// Stream-copy job (remux only, no quality loss).
    pub fn remux(input: impl Into<String>, output: impl Into<String>) -> Self {
        Self {
            video: VideoCodec::Copy,
            audio: AudioCodec::Copy,
            ..Self::new(input, output)
        }
    }

    /// True when neither stream is re-encoded.
    pub fn is_remux(&self) -> bool {
        self.video == VideoCodec::Copy && matches!(self.audio, AudioCodec::Copy | AudioCodec::None)
    }

    /// True when the job needs the `ffmpeg` binary.
    pub fn needs_ffmpeg(&self) -> bool {
        !matches!(
            (self.video, self.audio),
            (VideoCodec::Copy, AudioCodec::None)
        ) || self.audio == AudioCodec::None && self.video != VideoCodec::Copy
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_encoder_maps_codec_to_ffmpeg_name() {
        assert_eq!(
            HwEncoder::Nvenc.encoder_for(VideoCodec::H264),
            Some("h264_nvenc")
        );
        assert_eq!(
            HwEncoder::Qsv.encoder_for(VideoCodec::Hevc),
            Some("hevc_qsv")
        );
        assert_eq!(HwEncoder::Vaapi.encoder_for(VideoCodec::Vp9), None);
        assert_eq!(HwEncoder::None.encoder_for(VideoCodec::H264), None);
    }

    #[test]
    fn defaults_match_potmpv_convert() {
        let j = EncodeJob::new("in.mkv", "out.mp4");
        assert_eq!(j.video, VideoCodec::H264);
        assert_eq!(j.audio, AudioCodec::Aac);
        assert_eq!(j.rate, RateControl::Crf(23.0));
        assert_eq!(j.audio_bitrate_kbps, 192);
        assert!(j.overwrite);
    }

    #[test]
    fn remux_needs_no_reencode() {
        let j = EncodeJob::remux("a.ts", "b.mkv");
        assert!(j.is_remux());
        assert_eq!(j.video.ffmpeg_name(), "copy");
    }

    #[test]
    fn ten_bit_codec_selects_10_bit_pix_fmt() {
        assert_eq!(VideoCodec::Hevc.default_pix_fmt(), "yuv420p10le");
        assert_eq!(VideoCodec::H264.default_pix_fmt(), "yuv420p");
    }
}
