//! `pot convert` — transcoding with PotMPV's Convert-dialog settings.

use std::process::{Command as Proc, Stdio};

use crate::console::{
    clear_progress_line, format_duration, print_progress_in_place, progress_line,
};
use crate::probe_args::{parse_size, Args};
use pot_encode::job::{AudioCodec, EncodeJob, HwEncoder, RateControl, VideoCodec};
use pot_encode::progress::ProgressParser;
use pot_encode::{ffmpeg_args, parse_progress_line};

pub fn run(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    a.reject_unknown(&[
        "crf",
        "bitrate",
        "preset",
        "hw",
        "size",
        "fps",
        "no-audio",
        "start",
        "duration",
        "audio-bitrate",
        "quiet",
        "dry-run",
    ])?;

    let pos = a.positional();
    if pos.len() != 2 {
        return Err("usage: pot convert <INPUT> <OUTPUT> [--crf 20] [--hw nvenc]".into());
    }
    let mut job = EncodeJob::new(pos[0].clone(), pos[1].clone());

    if let Some(v) = a.value("crf") {
        let crf: f32 = v.parse().map_err(|_| format!("invalid --crf `{v}`"))?;
        job.rate = RateControl::Crf(crf);
    }
    if let Some(v) = a.value("bitrate") {
        let kbps: u32 = v.parse().map_err(|_| format!("invalid --bitrate `{v}`"))?;
        let max = (kbps as f64 * 1.5) as u32;
        job.rate = RateControl::ABRKbps {
            kbps,
            maxrate_kbps: max,
        };
    }
    if let Some(p) = a.value("preset") {
        job.preset = p.to_string();
    }
    if let Some(hw) = a.value("hw") {
        job.hw = match hw {
            "nvenc" => HwEncoder::Nvenc,
            "amf" => HwEncoder::Amf,
            "qsv" => HwEncoder::Qsv,
            "vaapi" => HwEncoder::Vaapi,
            "none" | "off" => HwEncoder::None,
            other => return Err(format!("unknown --hw `{other}` (nvenc|amf|qsv|vaapi)")),
        };
        if job.hw.encoder_for(job.video).is_none() {
            return Err(format!(
                "{} cannot encode {}",
                hw,
                match job.video {
                    VideoCodec::H264 => "H.264",
                    VideoCodec::Hevc => "HEVC",
                    _ => "the selected codec",
                }
            ));
        }
    }
    if let Some(s) = a.value("size") {
        let (w, h) = parse_size(s)?;
        job.width = Some(w);
        job.height = Some(h);
    }
    if let Some(f) = a.value("fps") {
        job.fps = Some(f.parse().map_err(|_| format!("invalid --fps `{f}`"))?);
    }
    if a.has("no-audio") {
        job.audio = AudioCodec::None;
    }
    if let Some(v) = a.value("audio-bitrate") {
        job.audio_bitrate_kbps = v
            .parse()
            .map_err(|_| format!("invalid --audio-bitrate `{v}`"))?;
    }
    if let Some(v) = a.value("start") {
        job.start_sec = Some(v.parse().map_err(|_| format!("invalid --start `{v}`"))?);
    }
    if let Some(v) = a.value("duration") {
        job.duration_sec = Some(v.parse().map_err(|_| format!("invalid --duration `{v}`"))?);
    }

    if !std::path::Path::new(&job.input).exists() {
        return Err(format!("no such file: {}", job.input));
    }

    let args = ffmpeg_args(&job);
    if a.has("dry-run") {
        println!("ffmpeg {}", args.join(" "));
        return Ok(());
    }

    // Total duration for the percentage display.
    let total = pot_media::probe(std::path::Path::new(&job.input))
        .ok()
        .and_then(|i| i.duration_ms)
        .map(Duration::from_millis);

    let quiet = a.has("quiet");
    if !quiet {
        println!(
            "converting {} -> {} ({})",
            job.input,
            job.output,
            if job.is_remux() {
                "stream copy"
            } else {
                "re-encode"
            }
        );
    }

    let mut child = Proc::new("ffmpeg")
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;

    let mut stderr = child.stderr.take().ok_or("no stderr pipe")?;
    let mut parser = ProgressParser::new();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    use std::io::Read;

    loop {
        let n = match stderr.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("reading ffmpeg output: {e}")),
        };
        buf.extend_from_slice(&tmp[..n]);
        // Process complete lines only.
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            if parse_progress_line(&text, &mut parser) && !quiet {
                if let (Some(total), Some(pct)) =
                    (total, total.and_then(|t| parser.progress().percent_of(t)))
                {
                    let eta = total
                        .saturating_sub(parser.progress().out_time().unwrap_or(Duration::ZERO));
                    print_progress_in_place(&format!(
                        "{}  eta {}",
                        progress_line(pct, 30),
                        format_duration(eta)
                    ));
                }
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("waiting for ffmpeg: {e}"))?;
    clear_progress_line();

    if !status.success() {
        return Err(format!("ffmpeg exited with {status}"));
    }
    if !quiet {
        let size = std::fs::metadata(&job.output).map(|m| m.len()).unwrap_or(0);
        println!(
            "done: {} ({})",
            job.output,
            crate::console::format_bytes(size)
        );
    }
    Ok(())
}

/// Text report for `pot codecs` — what this build can encode/decode.
pub fn codec_report() -> String {
    let mut out = String::new();
    out.push_str("video encoders (software): ");
    out.push_str("H.264(libx264), HEVC(libx265), VP9(libvpx-vp9), AV1(svt-av1), MPEG-4\n");
    out.push_str("video encoders (hardware): ");
    out.push_str("NVENC, AMF, QSV, VAAPI\n");
    out.push_str("audio encoders:            ");
    out.push_str("AAC, Opus, MP3(LAME), FLAC, PCM s16le\n");
    out.push_str("decode (pure Rust):        ");
    out.push_str("WAV/PCM, MP3, FLAC, OGG/Vorbis, MKV/MP4(AAC)\n");
    out.push_str("decode (via ffmpeg):       ");
    out.push_str("H.264/HEVC/AV1/VP9, AAC/Opus/DTS/TrueHD, all containers\n");
    out.push_str("hardware decode:           ");
    out.push_str("VAAPI, NVDEC, QSV, D3D11VA (ffmpeg -hwaccel)\n");
    out
}

use std::time::Duration;

#[cfg(test)]
mod tests {
    use super::*;
    use pot_encode::job::EncodeJob;

    #[test]
    fn dry_run_builds_a_valid_command() {
        // Mirrors the argument construction the CLI performs.
        let mut job = EncodeJob::new("in.mkv", "out.mp4");
        job.rate = RateControl::Crf(20.0);
        job.hw = HwEncoder::Nvenc;
        let args = ffmpeg_args(&job);
        let joined = args.join(" ");
        assert!(joined.contains("-c:v h264_nvenc"));
        // NVENC's constant-quality option is -cq; a bare -crf would make
        // ffmpeg abort ("Error setting option crf").
        assert!(joined.contains("-cq 20"), "{joined}");
        assert!(!joined.contains("-crf"), "{joined}");
        assert!(joined.ends_with("out.mp4"));
    }

    #[test]
    fn codec_report_mentions_both_backends() {
        let r = codec_report();
        assert!(r.contains("libx264"));
        assert!(r.contains("NVENC"));
        assert!(r.contains("VAAPI"));
        assert!(r.contains("ffmpeg"));
    }

    #[test]
    fn size_parsing_is_shared_with_cli() {
        assert_eq!(parse_size("1920x1080").unwrap(), (1920, 1080));
    }
}
