//! `pot whisper` — generate subtitles with whisper.cpp.
//!
//! PotMPV ships Whisper modules for the same purpose. On Linux the
//! player uses a `whisper-cli` binary and a ggml model; this command extracts
//! a 16 kHz mono track with ffmpeg, transcribes it, and writes an SRT next to
//! the media so the normal subtitle loader picks it up on the next play.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::probe_args::Args;

const USAGE: &str = "\
usage: pot whisper <MEDIA> [OPTIONS]

  --model PATH         ggml model (default: $POT_WHISPER_MODEL or
                       ~/.local/share/pot/models/ggml-base.en.bin)
  --language LANG      spoken language (`auto` lets whisper detect it)
  --format srt|vtt|txt output format (default srt)
  --output PATH        output file (default: <media>.srt, or <media>.whisper.srt
                       when the sidecar already exists)
  --translate          translate the speech to English
  --threads N          worker threads (default: half the CPU count)
  --keep-wav           keep the extracted 16 kHz WAV next to the subtitle
  --dry-run            print the commands instead of running them

whisper-cli is looked up in $POT_WHISPER_BIN, PATH, ~/.local/bin, and
~/.local/share/pot/whisper/.";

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
        "model",
        "language",
        "format",
        "output",
        "translate",
        "threads",
        "keep-wav",
        "dry-run",
        "quiet",
    ])?;
    let Some(media) = a.positional().first() else {
        return Err(format!(
            "usage: pot whisper <MEDIA> [--model PATH] [--language en]\n\n{USAGE}"
        ));
    };
    let media_path = Path::new(media);
    if !media_path.exists() {
        return Err(format!("no such file: {media}"));
    }
    for tool in ["ffmpeg"] {
        if Command::new(tool).arg("-version").output().is_err() {
            return Err(format!("`{tool}` not found; install ffmpeg first"));
        }
    }

    let whisper = find_whisper()?;
    let model = find_model(a.value("model"))?;
    let format = a.value("format").unwrap_or("srt").to_ascii_lowercase();
    if !matches!(format.as_str(), "srt" | "vtt" | "txt") {
        return Err(format!("unsupported format `{format}` (srt|vtt|txt)"));
    }
    let output = match a.value("output") {
        Some(path) => PathBuf::from(path),
        None => default_output(media_path, &format),
    };
    let stem = media_path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitles".to_string());
    let wav = std::env::temp_dir().join(format!("pot-whisper-{}-{stem}.wav", std::process::id()));
    let prefix = output.with_extension("");

    let mut extract = Command::new("ffmpeg");
    extract
        .args(["-hide_banner", "-v", "error", "-y", "-i"])
        .arg(media_path)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le"])
        .arg(&wav);

    let mut recognize = Command::new(&whisper);
    recognize.arg("-m").arg(&model).arg("-f").arg(&wav);
    recognize.arg(match format.as_str() {
        "vtt" => "-ovtt",
        "txt" => "-otxt",
        _ => "-osrt",
    });
    recognize.arg("-of").arg(&prefix);
    if let Some(lang) = a.value("language") {
        if !lang.eq_ignore_ascii_case("auto") {
            recognize.args(["-l", lang]);
        }
    }
    if a.has("translate") {
        recognize.arg("-tr");
    }
    let threads = a
        .parse_or("threads", (num_cpus() / 2).max(1) as u32)
        .unwrap_or(4)
        .clamp(1, 64);
    recognize.args(["-t", &threads.to_string()]);
    recognize.arg("--no-prints");
    if let Some(dir) = whisper.parent() {
        let mut libs = dir.to_path_buf();
        if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
            libs.push(":");
            libs.push(existing);
        }
        recognize.env("LD_LIBRARY_PATH", libs);
    }

    if a.has("dry-run") {
        println!("{}", command_line(&extract));
        println!("{}", command_line(&recognize));
        return Ok(());
    }

    if !a.has("quiet") {
        println!("Extracting audio: {}", media_path.display());
    }
    let status = extract
        .status()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    if !status.success() || !wav.exists() {
        return Err("ffmpeg could not extract audio from the media".into());
    }

    if !a.has("quiet") {
        println!(
            "Transcribing with {} ({})...",
            model.display(),
            format.to_uppercase()
        );
    }
    let status = recognize
        .status()
        .map_err(|e| format!("cannot start whisper-cli: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&wav);
        return Err("whisper-cli failed (check the model file and language)".into());
    }

    let produced = output.with_extension(&format);
    let produced_alt = PathBuf::from(format!("{}.{}", prefix.display(), format));
    let actual = if produced.exists() {
        produced.clone()
    } else {
        produced_alt
    };
    if actual != output && actual.exists() {
        std::fs::rename(&actual, &output)
            .map_err(|e| format!("cannot move subtitles to {}: {e}", output.display()))?;
    }
    if !output.exists() {
        let _ = std::fs::remove_file(&wav);
        return Err(format!(
            "whisper-cli finished but produced no {} file",
            format.to_uppercase()
        ));
    }

    if a.has("keep-wav") {
        let kept = output.with_extension("wav");
        let _ = std::fs::rename(&wav, &kept);
        if !a.has("quiet") {
            println!("Audio kept at {}", kept.display());
        }
    } else {
        let _ = std::fs::remove_file(&wav);
    }
    if !a.has("quiet") {
        println!("Subtitles: {}", output.display());
    }
    Ok(())
}

fn default_output(media: &Path, format: &str) -> PathBuf {
    let direct = media.with_extension(format);
    if !direct.exists() {
        return direct;
    }
    let stem = media
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "subtitles".to_string());
    media.with_file_name(format!("{stem}.whisper.{format}"))
}

fn find_whisper() -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = std::env::var_os("POT_WHISPER_BIN") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = which("whisper-cli") {
        candidates.push(path);
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(&home).join(".local/bin/whisper-cli"));
        candidates.push(PathBuf::from(&home).join(".local/share/pot/whisper/whisper-cli"));
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(
        "whisper-cli not found: install whisper.cpp (`make -C whisper.cpp`) or set POT_WHISPER_BIN"
            .into(),
    )
}

fn find_model(explicit: Option<&str>) -> Result<PathBuf, String> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        candidates.push(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os("POT_WHISPER_MODEL") {
        candidates.push(PathBuf::from(path));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let models = PathBuf::from(&home).join(".local/share/pot/models");
        for name in ["ggml-base.en.bin", "ggml-base.bin", "ggml-small.en.bin"] {
            candidates.push(models.join(name));
        }
    }
    candidates.push(PathBuf::from("models/ggml-base.en.bin"));
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("no Whisper model found: download a ggml model to ~/.local/share/pot/models/ggml-base.en.bin or pass --model".into())
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn num_cpus() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

fn command_line(cmd: &Command) -> String {
    let mut out = cmd.get_program().to_string_lossy().into_owned();
    for arg in cmd.get_args() {
        let arg = arg.to_string_lossy();
        if arg.contains(' ') || arg.is_empty() {
            out.push_str(&format!(" '{arg}'"));
        } else {
            out.push(' ');
            out.push_str(&arg);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_output_avoids_overwriting() {
        let dir = std::env::temp_dir().join(format!("pot-whisper-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let media = dir.join("movie.mp4");
        std::fs::write(&media, b"").unwrap();
        assert_eq!(default_output(&media, "srt"), dir.join("movie.srt"));
        std::fs::write(dir.join("movie.srt"), b"x").unwrap();
        assert_eq!(default_output(&media, "srt"), dir.join("movie.whisper.srt"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
