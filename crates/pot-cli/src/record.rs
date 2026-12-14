//! `pot record` — desktop/game recording, PotMPV's capture feature.
//!
//! Uses ffmpeg's `x11grab` for the screen and PulseAudio for the system
//! monitor, which covers the same ground as PotMPV's "Record Screen" and
//! "Record Game" modes on Linux without privileged kernel modules.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::probe_args::{parse_size, Args};

const USAGE: &str = "\
usage: pot record [OUTPUT] [OPTIONS]

  --screen :0.0        X11 display (default $DISPLAY or :0)
  --size WxH           capture size (default 1920x1080)
  --offset X,Y         top-left corner of the capture area (default 0,0)
  --fps N              frame rate (default 30)
  --audio SOURCE       pulse source name, `default`, `mic`, or `none`
  --duration SECONDS   stop after this many seconds
  --crf N              x264 quality, lower is better (default 23)
  --preset NAME        x264 preset (default veryfast)
  --dry-run            print the ffmpeg command instead of running it

The output defaults to pot-recording-<timestamp>.mkv in the current
directory. Press Ctrl+C to stop a recording early; the file is finalised
cleanly by ffmpeg.";

pub fn run(args: &[String]) -> Result<(), String> {
    if args
        .iter()
        .any(|a| a == "--help" || a == "-h" || a == "help")
    {
        print!("{USAGE}");
        return Ok(());
    }
    let a = Args::parse(args)?;
    a.reject_unknown(&[
        "screen", "size", "offset", "fps", "audio", "duration", "crf", "preset", "dry-run", "quiet",
    ])?;
    if Command::new("ffmpeg").arg("-version").output().is_err() {
        return Err(
            "`ffmpeg` not found; install it (Debian/Ubuntu/Mint: sudo apt install ffmpeg)".into(),
        );
    }

    let output = a
        .positional()
        .first()
        .cloned()
        .unwrap_or_else(default_output);
    let display = a
        .value("screen")
        .map(str::to_string)
        .or_else(|| std::env::var("DISPLAY").ok())
        .unwrap_or_else(|| ":0".to_string());
    let (width, height) = match a.value("size") {
        Some(s) => parse_size(s)?,
        None => (1920, 1080),
    };
    let offset = a.value("offset").unwrap_or("0,0");
    let fps = a.parse_or("fps", 30u32)?.clamp(1, 120);
    let crf = a.parse_or("crf", 23u32)?.min(51);
    let preset = a.value("preset").unwrap_or("veryfast");
    let audio = a.value("audio").unwrap_or("default");
    let duration = a.parse_or("duration", 0u64).ok().filter(|d| *d > 0);

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-y"]);
    cmd.args(["-f", "x11grab", "-framerate", &fps.to_string()]);
    cmd.args(["-video_size", &format!("{width}x{height}")]);
    cmd.args(["-i", &format!("{display}+{offset}")]);

    let with_audio = !audio.eq_ignore_ascii_case("none");
    if with_audio {
        let source = match audio {
            "mic" => "default",
            other => other,
        };
        cmd.args(["-f", "pulse", "-i", source]);
    }
    if let Some(seconds) = duration {
        cmd.args(["-t", &seconds.to_string()]);
    }
    cmd.args([
        "-c:v",
        "libx264",
        "-preset",
        preset,
        "-crf",
        &crf.to_string(),
        "-pix_fmt",
        "yuv420p",
    ]);
    if with_audio {
        cmd.args(["-c:a", "aac", "-b:a", "160k"]);
    } else {
        cmd.arg("-an");
    }
    cmd.arg(&output);

    if a.has("dry-run") {
        println!("{}", shell_join(&cmd));
        return Ok(());
    }
    if !a.has("quiet") {
        println!("Recording {width}x{height} at {fps} fps from {display} -> {output}");
        println!("Press Ctrl+C to stop.");
    }
    let status = cmd
        .status()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    if !status.success() {
        return Err(format!(
            "ffmpeg recording failed (status {status}); is {display} reachable and PulseAudio running?"
        ));
    }
    if !a.has("quiet") {
        println!("Saved {output}");
    }
    Ok(())
}

fn default_output() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("pot-recording-{secs}.mkv")
}

fn shell_join(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    for arg in cmd.get_args() {
        let arg = arg.to_string_lossy();
        if arg.contains(' ') || arg.is_empty() {
            parts.push(format!("'{arg}'"));
        } else {
            parts.push(arg.into_owned());
        }
    }
    parts.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_round_trips() {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-f", "x11grab", "-i", ":0+0,0"]);
        let line = shell_join(&cmd);
        assert!(line.starts_with("ffmpeg -f x11grab"));
        assert!(line.contains(":0+0,0"));
    }
}
