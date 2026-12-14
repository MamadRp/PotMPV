//! `pot play` — the playback path.
//!
//! Drives the same `PlayerEngine` a GUI would: playlist in, transport
//! commands, master clock, audio through a sink. Without a display server
//! it runs headless against a null (or cpal) sink, which is exactly how the
//! engine is exercised in tests and how benchmarks are run.

use std::time::{Duration, Instant};

use crate::console::{clear_progress_line, format_ms, print_progress_in_place, progress_line};
use crate::probe_args::Args;
use pot_audio::sink::{AudioSink, NullSink};
use pot_core::commands::Command;
use pot_core::config::PlayerConfig;
use pot_core::player::{PlayerEngine, PlayerState};
use pot_core::playlist::RepeatMode;
use pot_media::source::AudioSource;

pub fn run(args: &[String]) -> Result<(), String> {
    let a = Args::parse(args)?;
    a.reject_unknown(&[
        "repeat",
        "shuffle",
        "speed",
        "volume",
        "no-audio",
        "until-end",
        "quiet",
        "config",
        "gui",
        "mute",
        "size",
        "hw",
        "aspect",
        "audio-device",
        "start",
        "fullscreen",
        "sub",
        "no-sub",
        "sub-track",
        "sub-delay",
        "sub-scale",
        "sub-bottom",
        "audio-track",
        "quality",
        "brightness",
        "contrast",
        "saturation",
        "gamma",
        "deinterlace",
        "rotate",
        "flip",
        "no-sub-auto",
        "skin",
        "skin-layout",
        "no-resume",
        "cache-secs",
        "audio-delay",
    ])?;

    // `--gui` is the desktop path: real window, video and audio. The
    // headless path below stays the default so scripts and CI work without
    // a display server.
    #[cfg(feature = "gui")]
    if a.has("gui") {
        return crate::gui_play::run(&a);
    }
    #[cfg(not(feature = "gui"))]
    if a.has("gui") {
        return Err("this build has no GUI support (rebuild with --features gui)".into());
    }

    let files = a.positional();
    if files.is_empty() {
        return Err("usage: pot play <FILE>... [--repeat all] [--speed 1.5] [--gui]".into());
    }
    // Fail fast on missing input: without this the playback loop would run
    // forever on a file whose duration can never be resolved.
    for f in files {
        if crate::stream::is_url(f) {
            return Err(format!(
                "{f} is a network stream; use `pot play --gui {f}` (the headless path decodes local files only)"
            ));
        }
        if !std::path::Path::new(f).exists() {
            return Err(format!("no such file: {f}"));
        }
    }

    let cfg = match a.value("config") {
        Some(p) => PlayerConfig::load(std::path::Path::new(p)).map_err(|e| e.to_string())?,
        None => PlayerConfig::load(&crate::default_config_path()).unwrap_or_default(),
    };

    let mut engine = PlayerEngine::new();
    // Route through the setters: they clamp to PotMPV's ranges
    // (volume 0..100, speed 0.25..4.0) and keep the master clock's rate
    // in sync with the engine's speed.
    engine.set_volume(a.parse_or("volume", cfg.volume)?);
    engine.set_speed(a.parse_or("speed", cfg.speed)?);

    match a.value("repeat") {
        Some("one") => engine.playlist.repeat = RepeatMode::One,
        Some("all") => engine.playlist.repeat = RepeatMode::All,
        Some("off") | None => {}
        Some(other) => return Err(format!("invalid --repeat `{other}` (off|one|all)")),
    }
    if a.has("shuffle") {
        engine.playlist.toggle_shuffle();
    }

    for f in files {
        engine.playlist.add_path(f.clone());
    }

    // Resolve duration up front so the progress bar and end detection work
    // even with the headless clock. A file that cannot be probed at all is
    // a hard error — otherwise playback would loop forever with no duration
    // to end on.
    resolve_durations(&mut engine)?;

    let quiet = a.has("quiet");
    let no_audio = a.has("no-audio") || cfg.audio_backend == pot_core::config::AudioBackend::Null;
    let until_end: Option<u64> = a.parse_or("until-end", 0u64).ok().filter(|&v| v > 0);

    engine.handle(&Command::Open);
    engine.handle(&Command::Play);

    let mut sink: Option<Box<dyn AudioSink>> = if no_audio {
        None
    } else {
        Some(Box::new(NullSink::new(48_000, 2)))
    };

    if !quiet {
        if let Some(item) = engine.playlist.current_item() {
            println!("Playing: {}", item.title);
        }
    }

    let start = Instant::now();
    let mut last_report = Instant::now();
    let tick = Duration::from_millis(100);

    loop {
        if engine.state == PlayerState::Stopped {
            break;
        }
        std::thread::sleep(tick);
        let elapsed = start.elapsed().as_millis() as u64;
        if let Some(limit) = until_end {
            if elapsed >= limit {
                if !quiet {
                    println!("\nstopped after {limit} ms (--until-end)");
                }
                break;
            }
        }

        // Advance the engine by wall time; the master clock tracks the same
        // media time so a GUI could read either.
        engine.tick(tick.as_millis() as u64);

        // Feed the sink so the audio path is exercised end to end.
        if let (Some(sink), Some(block)) = (sink.as_mut(), next_block(&mut engine)) {
            let _ = sink.write(&block);
        }

        if !quiet && last_report.elapsed() >= tick {
            last_report = Instant::now();
            let pct = engine
                .duration_ms
                .map(|d| {
                    if d > 0 {
                        engine.position_ms as f64 * 100.0 / d as f64
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            let line = format!(
                "{} {} / {}  vol {}{}",
                progress_line(pct, 24),
                format_ms(engine.position_ms),
                engine
                    .duration_ms
                    .map(format_ms)
                    .unwrap_or_else(|| "--:--".into()),
                engine.volume,
                if engine.muted { " (muted)" } else { "" },
            );
            print_progress_in_place(&line);
        }

        for ev in engine.drain_events() {
            if let pot_core::events::Event::PlaylistFinished = ev {
                clear_progress_line();
                if !quiet {
                    println!("\nplaylist finished");
                }
                return Ok(());
            }
        }
    }

    clear_progress_line();
    if !quiet {
        println!(
            "\nposition {} / {}",
            format_ms(engine.position_ms),
            engine
                .duration_ms
                .map(format_ms)
                .unwrap_or_else(|| "--:--".into())
        );
    }
    Ok(())
}

/// Look up each playlist entry's duration so end-of-track handling works
/// without a decoder loop. Fails when a file cannot be probed at all.
fn resolve_durations(engine: &mut PlayerEngine) -> Result<(), String> {
    let n = engine.playlist.len();
    for i in 0..n {
        let path = engine.playlist.items()[i].path.clone();
        match pot_media::probe(std::path::Path::new(&path)) {
            Ok(info) => {
                if let Some(d) = info.duration_ms {
                    engine.playlist.set_duration(i, d);
                }
            }
            Err(e) => return Err(format!("cannot open {path}: {e}")),
        }
    }
    Ok(())
}

/// Pull one decoded audio block for the current track. Returns `None` when
/// the backend cannot decode the file (video-only, unsupported codec) —
/// playback then continues on the clock alone.
fn next_block(engine: &mut PlayerEngine) -> Option<Vec<f32>> {
    // A real pipeline keeps the decoder open per track; the headless path
    // re-opens per call so it never leaks state across seeks.
    let path = engine.playlist.current_item()?.path.clone();
    let mut src =
        pot_media::symphonia_backend::SymphoniaAudio::open(std::path::Path::new(&path)).ok()?;
    // Jump to the current position before reading.
    let _ = src.seek_ms(engine.position_ms);
    let block = src.next_block().ok().flatten()?;
    Some(block.samples)
}
