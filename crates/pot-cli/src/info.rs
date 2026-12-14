//! `pot info` / `pot probe` — the Media Information window equivalent.

use crate::console::{format_bitrate, format_ms};
use crate::probe_args::Args;
use pot_media::info::MediaInfo;

/// `pot info FILE` — human-readable track inventory.
pub fn run(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    a.reject_unknown(&[])?;
    let path = a.positional().first().ok_or("usage: pot info <FILE>")?;

    let info = probe_best(path)?;
    print_info(&info);
    Ok(())
}

/// `pot probe FILE` — JSON on stdout for scripts.
pub fn run_probe(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    a.reject_unknown(&[])?;
    let path = a.positional().first().ok_or("usage: pot probe <FILE>")?;
    let info = probe_best(path)?;
    to_json(&info)
        .map(|s| println!("{s}"))
        .map_err(|e| e.to_string())
}

/// Probe with the FFmpeg backend when it was compiled in, otherwise the
/// pure-Rust backend.
fn probe_best(path: &str) -> Result<MediaInfo, String> {
    let p = std::path::Path::new(path);
    if !p.exists() {
        return Err(format!("no such file: {path}"));
    }
    #[cfg(feature = "ffmpeg-backend")]
    {
        match pot_media::ffmpeg_backend::probe(p) {
            Ok(i) => return Ok(i),
            Err(e) => eprintln!("pot: ffprobe unavailable ({e}); falling back"),
        }
    }
    pot_media::probe(p).map_err(|e| e.to_string())
}

fn print_info(info: &MediaInfo) {
    println!("File        : {}", info.path);
    println!("Container   : {}", info.container);
    println!(
        "Duration    : {}",
        info.duration_ms
            .map(format_ms)
            .unwrap_or_else(|| "-".into())
    );

    if !info.video.is_empty() {
        println!("\nVideo tracks:");
        for t in &info.video {
            println!(
                "  [{}] {} {}x{} {} {} {}",
                t.index,
                t.codec,
                t.width.unwrap_or(0),
                t.height.unwrap_or(0),
                t.fps
                    .map(|f| format!("{f:.3} fps"))
                    .unwrap_or_else(|| "-".into()),
                format_bitrate(t.bitrate_bps),
                t.language.as_deref().unwrap_or(""),
            );
        }
    }

    if !info.audio.is_empty() {
        println!("\nAudio tracks:");
        for t in &info.audio {
            println!(
                "  [{}] {} {} Hz {}ch {} {}",
                t.index,
                t.codec,
                t.sample_rate.unwrap_or(0),
                t.channels.unwrap_or(0),
                format_bitrate(t.bitrate_bps),
                t.language.as_deref().unwrap_or(""),
            );
        }
    }

    if !info.subtitle.is_empty() {
        println!("\nSubtitle tracks:");
        for t in &info.subtitle {
            println!(
                "  [{}] {} {}",
                t.index,
                t.codec,
                t.language.as_deref().unwrap_or("")
            );
        }
    }

    if !info.tags.is_empty() {
        println!("\nMetadata:");
        for (k, v) in &info.tags {
            println!("  {k}: {v}");
        }
    }
}

/// Serialise to JSON without pulling in serde_json for this path — the
/// shape matches what `pot probe` consumers expect.
fn to_json(info: &MediaInfo) -> Result<String, String> {
    let mut out = String::from("{\n");
    out.push_str(&format!("  \"path\": {},\n", json_str(&info.path)));
    out.push_str(&format!(
        "  \"container\": {},\n",
        json_str(&info.container)
    ));
    out.push_str(&format!(
        "  \"duration_ms\": {},\n",
        match info.duration_ms {
            Some(d) => d.to_string(),
            None => "null".into(),
        }
    ));

    out.push_str("  \"video\": [\n");
    for (i, t) in info.video.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"index\": {}, \"codec\": {}, \"width\": {}, \"height\": {}, \"fps\": {}, \"language\": {}}}{}\n",
            t.index,
            json_str(&t.codec),
            opt_num(t.width.map(|w| w as u64)),
            opt_num(t.height.map(|h| h as u64)),
            opt_num(t.fps.map(|f| f as u64)),
            opt_str(t.language.as_deref()),
            if i + 1 == info.video.len() { "" } else { "," }
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"audio\": [\n");
    for (i, t) in info.audio.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"index\": {}, \"codec\": {}, \"sample_rate\": {}, \"channels\": {}, \"bitrate_bps\": {}, \"language\": {}}}{}\n",
            t.index,
            json_str(&t.codec),
            opt_num(t.sample_rate.map(|s| s as u64)),
            opt_num(t.channels.map(|c| c as u64)),
            opt_num(t.bitrate_bps),
            opt_str(t.language.as_deref()),
            if i + 1 == info.audio.len() { "" } else { "," }
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"subtitle\": [\n");
    for (i, t) in info.subtitle.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"index\": {}, \"codec\": {}, \"language\": {}}}{}\n",
            t.index,
            json_str(&t.codec),
            opt_str(t.language.as_deref()),
            if i + 1 == info.subtitle.len() {
                ""
            } else {
                ","
            }
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"tags\": {");
    for (i, (k, v)) in info.tags.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&format!("{}: {}", json_str(k), json_str(v)));
    }
    out.push_str("}\n}");
    Ok(out)
}

fn opt_num(v: Option<u64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "null".into())
}

fn opt_str(v: Option<&str>) -> String {
    v.map(json_str).unwrap_or_else(|| "null".into())
}

fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pot_media::info::{AudioTrack, MediaInfo, VideoTrack};

    #[test]
    fn json_escapes_quotes_and_control_chars() {
        assert_eq!(json_str("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_str("c\\d"), "\"c\\\\d\"");
        assert_eq!(json_str("tab\there"), "\"tab\\there\"");
    }

    #[test]
    fn json_shape_has_required_keys() {
        let info = MediaInfo {
            path: "/m/x.mkv".into(),
            container: "matroska".into(),
            duration_ms: Some(1000),
            video: vec![VideoTrack {
                index: 0,
                codec: "h264".into(),
                width: Some(1920),
                height: Some(1080),
                fps: Some(24.0),
                language: Some("eng".into()),
                ..Default::default()
            }],
            audio: vec![AudioTrack {
                index: 1,
                codec: "aac".into(),
                sample_rate: Some(48_000),
                channels: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        };
        let s = to_json(&info).unwrap();
        assert!(s.contains("\"container\": \"matroska\""));
        assert!(s.contains("\"duration_ms\": 1000"));
        assert!(s.contains("\"codec\": \"h264\""));
        assert!(s.contains("\"language\": \"eng\""));
        assert!(s.contains("\"sample_rate\": 48000"));
        assert!(s.ends_with('}'));
        // Balanced braces/brackets — a cheap well-formedness check.
        assert_eq!(s.matches('{').count(), s.matches('}').count());
        assert_eq!(s.matches('[').count(), s.matches(']').count());
    }
}
