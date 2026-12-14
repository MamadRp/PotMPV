//! Render an [`EncodeJob`] into an `ffmpeg` argument vector.
//!
//! Kept separate from execution so the command can be asserted in tests and
//! shown to the user (PotMPV's convert dialog shows the same settings).

use crate::job::{AudioCodec, EncodeJob, RateControl, VideoCodec};

/// Build the full argument list (program name excluded).
pub fn ffmpeg_args(job: &EncodeJob) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    a.push("-hide_banner".into());
    a.push("-nostdin".into());
    a.push("-loglevel".into());
    a.push("info".into());
    // Machine-readable progress on stderr, parsed by `ProgressParser`.
    a.push("-progress".into());
    a.push("pipe:2".into());

    if job.overwrite {
        a.push("-y".into());
    } else {
        a.push("-n".into());
    }

    if let Some(sec) = job.start_sec {
        a.push("-ss".into());
        a.push(format!("{sec}"));
    }
    a.push("-i".into());
    a.push(job.input.clone());
    if let Some(sec) = job.duration_sec {
        a.push("-t".into());
        a.push(format!("{sec}"));
    }

    // Video -----------------------------------------------------------------
    if job.video == VideoCodec::Copy && job.audio == AudioCodec::Copy {
        // Pure remux: let ffmpeg map everything as-is.
        a.push("-c".into());
        a.push("copy".into());
        finalize(job, &mut a);
        return a;
    } else {
        a.push("-c:v".into());
        a.push(video_encoder(job).into());

        if job.video != VideoCodec::Copy {
            if let Some(w) = job.width {
                a.push("-s".into());
                let h = job.height.unwrap_or(0);
                a.push(format!("{w}x{h}"));
            }
            if let Some(fps) = job.fps {
                a.push("-r".into());
                a.push(format!("{fps}"));
            }
            a.push("-pix_fmt".into());
            a.push(job.video.default_pix_fmt().into());

            match job.rate {
                RateControl::Crf(v) => {
                    // Each backend names constant quality differently —
                    // passing plain `-crf` to a hardware encoder makes
                    // ffmpeg fail with "Error setting option crf".
                    match job.hw {
                        crate::job::HwEncoder::None => {
                            a.push("-crf".into());
                            a.push(format!("{v}"));
                        }
                        crate::job::HwEncoder::Nvenc => {
                            a.push("-cq".into());
                            a.push(format!("{v}"));
                        }
                        crate::job::HwEncoder::Qsv => {
                            a.push("-global_quality".into());
                            a.push(format!("{v}"));
                        }
                        crate::job::HwEncoder::Vaapi => {
                            a.push("-qp".into());
                            a.push(format!("{v}"));
                        }
                        crate::job::HwEncoder::Amf => {
                            a.push("-rc".into());
                            a.push("cqp".into());
                            a.push("-qp_i".into());
                            a.push(format!("{v}"));
                            a.push("-qp_p".into());
                            a.push(format!("{v}"));
                        }
                    }
                }
                RateControl::CbrKbps(k) => {
                    a.push("-b:v".into());
                    a.push(format!("{k}k"));
                    a.push("-maxrate".into());
                    a.push(format!("{k}k"));
                    a.push("-bufsize".into());
                    a.push(format!("{}k", k * 2));
                }
                RateControl::ABRKbps { kbps, maxrate_kbps } => {
                    a.push("-b:v".into());
                    a.push(format!("{kbps}k"));
                    a.push("-maxrate".into());
                    a.push(format!("{maxrate_kbps}k"));
                    a.push("-bufsize".into());
                    a.push(format!("{}k", maxrate_kbps * 2));
                }
            }

            // Presets: only the encoders that actually define one get it.
            // NVENC/QSV accept the same slow/medium/fast vocabulary (plus
            // p1..p7 for NVENC), AMF wants speed/balanced/quality, VAAPI
            // has no preset option at all.
            if let Some(p) = preset_for(job) {
                a.push("-preset".into());
                a.push(p.to_string());
            }
        }
    }

    // Audio -----------------------------------------------------------------
    match job.audio {
        // `--no-audio` drops the audio track: `-an`. (`-vn` is the opposite
        // flag — it would drop the *video* track.)
        AudioCodec::None => a.push("-an".into()),
        codec => {
            a.push("-c:a".into());
            a.push(codec.ffmpeg_name().into());
            if codec != AudioCodec::Copy {
                a.push("-b:a".into());
                a.push(format!("{}k", job.audio_bitrate_kbps));
                if let Some(sr) = job.audio_sample_rate {
                    a.push("-ar".into());
                    a.push(format!("{sr}"));
                }
            }
        }
    }

    finalize(job, &mut a);
    a
}

/// The `-preset` value for this job's encoder, or `None` when the encoder
/// has no preset option (or the requested preset is outside its vocabulary).
fn preset_for(job: &EncodeJob) -> Option<String> {
    if job.preset.is_empty() || job.video == VideoCodec::Copy {
        return None;
    }
    match job.hw {
        // Software x264/x265/vpx: the full ultrafast..veryslow range.
        crate::job::HwEncoder::None => Some(job.preset.clone()),
        // NVENC accepts slow/medium/fast/default plus p1..p7.
        crate::job::HwEncoder::Nvenc => {
            let p = job.preset.as_str();
            let ok = matches!(p, "default" | "slow" | "medium" | "fast")
                || (p.len() == 2 && p.starts_with('p') && matches!(p.as_bytes()[1], b'1'..=b'7'));
            ok.then(|| job.preset.clone())
        }
        // QSV: veryfast..veryslow.
        crate::job::HwEncoder::Qsv => {
            let p = job.preset.as_str();
            matches!(
                p,
                "veryfast" | "faster" | "fast" | "medium" | "slow" | "slower" | "veryslow"
            )
            .then(|| job.preset.clone())
        }
        // AMF: speed/balanced/quality — map the x264 words across.
        crate::job::HwEncoder::Amf => match job.preset.as_str() {
            "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" => Some("speed".into()),
            "medium" => Some("balanced".into()),
            "slow" | "slower" | "veryslow" => Some("quality".into()),
            "speed" | "balanced" | "quality" => Some(job.preset.clone()),
            _ => None,
        },
        // VAAPI exposes no preset option.
        crate::job::HwEncoder::Vaapi => None,
    }
}

/// The encoder actually used: the hardware backend wins when it can encode
/// the requested codec, otherwise the software name.
fn video_encoder(job: &EncodeJob) -> &str {
    if job.video == VideoCodec::Copy {
        return "copy";
    }
    match job.hw.encoder_for(job.video) {
        Some(name) => name,
        None => job.video.ffmpeg_name(),
    }
}

fn finalize(job: &EncodeJob, a: &mut Vec<String>) {
    a.push("-f".into());
    a.push(container_format(&job.output).into());
    a.push(job.output.clone());
}

/// Guess the muxer from the output extension (ffmpeg would do this too,
/// but being explicit keeps behaviour identical across versions).
pub fn container_format(output: &str) -> &'static str {
    let ext = output.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => "mp4",
        "mkv" => "matroska",
        "webm" => "webm",
        "ts" | "m2ts" => "mpegts",
        "avi" => "avi",
        "mov" => "mov",
        "flv" => "flv",
        "gif" => "gif",
        "wav" => "wav",
        "mp3" => "mp3",
        "m4a" => "ipod",
        "opus" | "ogg" => "ogg",
        "flac" => "flac",
        _ => "matroska",
    }
}

/// Convenience: full command including the program name.
pub fn ffmpeg_cmd(job: &EncodeJob) -> Vec<String> {
    let mut v = vec!["ffmpeg".to_string()];
    v.extend(ffmpeg_args(job));
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::job::{AudioCodec, HwEncoder, VideoCodec};

    fn str_of(args: &[String]) -> String {
        args.join(" ")
    }

    #[test]
    fn crf_job_builds_expected_flags() {
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.start_sec = Some(10.0);
        job.duration_sec = Some(5.0);
        let args = ffmpeg_args(&job);
        let s = str_of(&args);
        assert!(s.contains("-i in.mkv"), "{s}");
        assert!(s.contains("-ss 10"), "{s}");
        assert!(s.contains("-t 5"), "{s}");
        assert!(s.contains("-c:v libx264"), "{s}");
        assert!(s.contains("-crf 23"), "{s}");
        assert!(s.contains("-preset medium"), "{s}");
        assert!(s.contains("-c:a aac"), "{s}");
        assert!(s.contains("-b:a 192k"), "{s}");
        assert!(s.ends_with("out.mp4"), "{s}");
        assert_eq!(args[0], "-hide_banner");
    }

    #[test]
    fn nvenc_replaces_libx264_and_keeps_valid_preset() {
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.hw = HwEncoder::Nvenc;
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-c:v h264_nvenc"), "{s}");
        // NVENC does understand slow/medium/fast, so the preset survives.
        assert!(s.contains("-preset medium"), "{s}");
        // ...but CRF must be translated to NVENC's own quality option.
        assert!(!s.contains("-crf"), "nvenc has no -crf: {s}");
        assert!(s.contains("-cq 23"), "{s}");
    }

    #[test]
    fn crf_maps_to_each_hardware_quality_option() {
        // Every backend names constant quality differently; a bare `-crf`
        // makes ffmpeg abort with "Error setting option crf".
        let mut job = EncodeJob::new("in.mkv", "out.mkv");
        job.hw = HwEncoder::Qsv;
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-global_quality 23"), "{s}");
        assert!(!s.contains("-crf"), "{s}");

        let mut job = EncodeJob::new("in.mkv", "out.mkv");
        job.hw = HwEncoder::Vaapi;
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-qp 23"), "{s}");
        assert!(!s.contains("-preset"), "vaapi has no preset: {s}");

        let mut job = EncodeJob::new("in.mkv", "out.mkv");
        job.hw = HwEncoder::Amf;
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-rc cqp"), "{s}");
        assert!(s.contains("-qp_i 23"), "{s}");
        assert!(s.contains("-qp_p 23"), "{s}");
        // AMF's vocabulary is speed/balanced/quality, not x264's words.
        assert!(s.contains("-preset balanced"), "{s}");

        // Software keeps plain -crf.
        let job = EncodeJob::new("in.mkv", "out.mkv");
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-crf 23"), "{s}");
    }

    #[test]
    fn amf_preset_maps_across_vocabularies() {
        let mut job = EncodeJob::new("in.mkv", "out.mkv");
        job.hw = HwEncoder::Amf;
        job.preset = "veryslow".into();
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-preset quality"), "{s}");

        job.preset = "ultrafast".into();
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-preset speed"), "{s}");
    }

    #[test]
    fn remux_uses_copy_for_both_streams() {
        let job = EncodeJob::remux("in.ts", "out.mkv");
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-c copy"), "{s}");
        assert!(!s.contains("-c:v"), "{s}");
        assert!(!s.contains("-crf"), "{s}");
    }

    #[test]
    fn no_audio_emits_an_and_keeps_video() {
        let has = |s: &str, t: &str| s.split(' ').any(|w| w == t);

        // Video-only output: `-an` drops audio, video keeps encoding.
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.audio = AudioCodec::None;
        let s = str_of(&ffmpeg_args(&job));
        assert!(has(&s, "-an"), "{s}");
        assert!(!has(&s, "-vn"), "{s}");
        assert!(has(&s, "-c:v") && has(&s, "libx264"), "{s}");
        assert!(!has(&s, "-c:a"), "{s}");

        // Stream-copy video while dropping audio is still a remux-style job.
        let mut job = EncodeJob::remux("in.ts", "out.mkv");
        job.audio = AudioCodec::None;
        let s = str_of(&ffmpeg_args(&job));
        assert!(has(&s, "-c:v") && has(&s, "copy"), "{s}");
        assert!(has(&s, "-an"), "{s}");
        assert!(!has(&s, "-vn"), "{s}");
    }

    #[test]
    fn cbr_adds_maxrate_and_bufsize() {
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.rate = RateControl::CbrKbps(2500);
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-b:v 2500k"), "{s}");
        assert!(s.contains("-maxrate 2500k"), "{s}");
        assert!(s.contains("-bufsize 5000k"), "{s}");
        assert!(!s.contains("-crf"), "{s}");
    }

    #[test]
    fn ten_bit_hevc_selects_10_bit_pix_fmt() {
        let mut job = EncodeJob::new("in.mkv", "out.mkv");
        job.video = VideoCodec::Hevc;
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-c:v libx265"), "{s}");
        assert!(s.contains("-pix_fmt yuv420p10le"), "{s}");
    }

    #[test]
    fn container_format_follows_extension() {
        assert_eq!(container_format("a.mp4"), "mp4");
        assert_eq!(container_format("a.mkv"), "matroska");
        assert_eq!(container_format("a.webm"), "webm");
        assert_eq!(container_format("a.weird"), "matroska");
    }

    #[test]
    fn size_and_fps_are_applied() {
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.width = Some(1280);
        job.height = Some(720);
        job.fps = Some(30.0);
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-s 1280x720"), "{s}");
        assert!(s.contains("-r 30"), "{s}");
    }

    #[test]
    fn progress_flag_points_at_stderr() {
        let job = EncodeJob::new("a.mkv", "b.mkv");
        let s = str_of(&ffmpeg_args(&job));
        assert!(s.contains("-progress pipe:2"), "{s}");
    }
}
