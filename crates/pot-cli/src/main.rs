//! `pot` — command-line front end.
//!
//! Covers the classic desktop-player command-line ground: open files/URLs, inspect media, run a playlist,
//! transcode with the same encoder presets, and dump the recovered
//! architecture. Everything is subcommand-based so scripts can drive it.

mod chrome;
mod console;
mod convert;
mod db_cmd;
#[cfg(feature = "gui")]
mod gui_mpv;
#[cfg(feature = "gui")]
mod gui_play;
mod info;
mod menu;
#[cfg(feature = "gui")]
mod mpv;
mod panels;
mod play;
mod probe_args;
mod record;
mod skin_info;
mod stream;
mod telegram;
mod text;
mod ui;
mod whisper_cmd;

use std::process::ExitCode;

use pot_core::config::PlayerConfig;

const USAGE: &str = "\
pot — PotMPV, a Linux media player powered by mpv

USAGE:
    pot <COMMAND> [OPTIONS]

COMMANDS:
    play <FILE>...      Play files or URLs (headless, or --gui for the window)
    info <FILE>         Show container/tracks/metadata (media info)
    probe <FILE>        Machine-readable JSON track inventory
    convert <IN> <OUT>  Transcode/convert (transcode)
    skin-info <DSF>     Inspect/render a .dsf skin
    db <COMMAND>        Media library: recent, resume, bookmarks, playlists, stats
    record [OUTPUT]     Record the screen/game with ffmpeg (x11grab + PulseAudio)
    whisper <MEDIA>     Generate subtitles with whisper.cpp
    telegram <COMMAND>  Telegram account: login (QR) | logout | status
    codecs              List encoder/decoder families the build supports
    config [PATH]       Print the effective configuration (TOML)
    version             Print version and build features
    help                Show this help

OPTIONS (play):
    --gui                    Open a real window and play video + audio
    --size <WxH>             Window size for --gui (default: up to 1280x720)
    --hw <auto|vaapi|cuda|qsv|none>  Hardware decode for --gui
    --aspect <fit|crop|stretch|16:9>  Picture aspect mode
    --audio-device <NAME>    Pick an output device by name substring
    --audio-track <N>        Pick an audio track (0-based, GUI)
    --quality <Q>            Stream quality: best|2160|1440|1080|720|480|360|worst
    --start <MS>             Start position for --gui
    --fullscreen             Start borderless fullscreen (F/F11 toggles)
    --sub <FILE>             Force a subtitle file (SRT/VTT/ASS/SSA)
    --no-sub                 Disable subtitles; --sub-track <N> picks a track
    --sub-delay <MS>         Subtitle delay (+ late, - early)
    --sub-scale <PCT>        Subtitle font scale (default 100)
    --sub-bottom <PCT>       Raise subtitles from the bottom (0..50)
    --brightness <N>         Picture brightness -1.0..1.0
    --contrast <N>           Picture contrast 0.0..3.0 (default 1.0)
    --saturation <N>         Picture saturation 0.0..3.0 (default 1.0)
    --gamma <N>              Picture gamma 0.1..10.0 (default 1.0)
    --deinterlace            Apply yadif deinterlacing
    --rotate <0|90|180|270>  Rotate the picture
    --flip <none|h|v|both>   Flip the picture
    --skin <DSF>             Use a .dsf skin file
    --no-resume              Ignore the MediaDB resume point
    --cache-secs <N>         Streaming read-ahead cache, seconds (default 30)
    --audio-delay <MS>       Audio delay (+ late, - early)
    --config <PATH>          Settings file (default ~/.config/pot/config.toml)
    --quiet                  Suppress status output
    --mute                   Start muted
    --repeat <off|one|all>   Playlist repeat mode
    --shuffle                Random order
    --speed <X>              Playback rate 0.25..4.0
    --volume <0-100>         Initial volume
    --no-audio               Decode but do not output audio
    --until-end <MS>         Stop after MS milliseconds (testing/benchmark)

OPTIONS (convert):
    --crf <N>            Constant quality (default 23)
    --bitrate <KBPS>     Average video bitrate
    --preset <NAME>      libx264/x265 preset (ultrafast..veryslow)
    --hw <nvenc|amf|qsv|vaapi>   Hardware encoder
    --size <WxH>         Scale output
    --fps <N>            Force output frame rate
    --no-audio           Drop the audio stream
    --start <SEC>        Start offset
    --duration <SEC>     Duration to convert

EXAMPLES:
    pot info Movie.mkv
    pot play Movie.mkv --gui
    pot play Movie.mkv --gui --fullscreen --sub Movie.srt
    pot play --gui https://example.com/live.m3u8
    pot play a.mkv b.mkv --gui --repeat all --speed 1.5
    pot db recent
    pot record game.mkv --fps 60 --audio default
    pot whisper talk.mp4 --language auto
    pot convert in.mkv out.mp4 --crf 20 --preset slow
    pot convert in.ts out.mkv --hw nvenc --size 1280x720
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first().map(|s| s.as_str()) else {
        print!("{USAGE}");
        return ExitCode::FAILURE;
    };

    let rest = &args[1..];
    let result = match cmd {
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        "version" | "-V" | "--version" => {
            println!("pot {} ({})", env!("CARGO_PKG_VERSION"), build_features());
            return ExitCode::SUCCESS;
        }
        "play" => play::run(rest),
        "info" => info::run(rest),
        "probe" => info::run_probe(rest),
        "convert" => convert::run(rest),
        "skin-info" => skin_info::run(rest),
        "db" => db_cmd::run(rest),
        "record" => record::run(rest),
        "whisper" => whisper_cmd::run(rest),
        "telegram" => telegram_cmd(rest),
        "codecs" => {
            println!("{}", convert::codec_report());
            Ok(())
        }
        "config" => print_config(rest),
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("pot: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Feature string so a user can tell which backends this binary carries.
fn build_features() -> String {
    let mut f = Vec::new();
    f.push("symphonia");
    #[cfg(feature = "ffmpeg-backend")]
    f.push("ffmpeg");
    #[cfg(feature = "gui")]
    f.push("gui+libmpv");
    f.join("+")
}

fn print_config(args: &[String]) -> Result<(), String> {
    let path = args
        .first()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(default_config_path);
    let cfg = PlayerConfig::load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = toml::to_string_pretty(&cfg).map_err(|e| e.to_string())?;
    println!("# {}", path.display());
    print!("{text}");
    Ok(())
}

/// XDG-style location on Linux, `%APPDATA%` on Windows — same idea as
/// PotMPV's per-user profile, minus the registry.
pub fn default_config_path() -> std::path::PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("pot")
            .join("config.toml")
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config"))
            })
            .unwrap_or_else(std::env::temp_dir)
            .join("pot")
            .join("config.toml")
    }
}


fn telegram_cmd(args: &[String]) -> Result<(), String> {
    match args.first().map(|s| s.as_str()) {
        Some("status") => {
            let cfg = telegram::load_api_config();
            println!(
                "api credentials: {}",
                if cfg.is_some() { "configured" } else { "missing (see README)" }
            );
            println!(
                "session file: {} ({})",
                telegram::session_path().display(),
                if telegram::has_session() { "present" } else { "none" }
            );
            if let Some(cfg) = cfg {
                println!(
                    "logged in: {}",
                    if telegram::is_authorized(&cfg) { "yes" } else { "no" }
                );
            }
            Ok(())
        }
        Some("logout") => {
            let cfg = telegram::load_api_config()
                .ok_or("no Telegram API credentials configured")?;
            telegram::logout(&cfg)?;
            println!("Logged out; session terminated and local file deleted.");
            Ok(())
        }
        Some("login") => {
            let cfg = telegram::load_api_config().ok_or(
                "set POT_TG_API_ID/POT_TG_API_HASH or ~/.config/pot/telegram-api.toml first (my.telegram.org)",
            )?;
            println!("{}", telegram::TRUST_TEXT);
            let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
            telegram::qr_login(cfg, move |event| match event {
                telegram::LoginEvent::Qr(url) => {
                    println!("Scan this QR with Telegram (Settings > Devices > Link Desktop Device):");
                    if let Ok(code) = qrcode::QrCode::new(url.as_bytes()) {
                        println!(
                            "{}",
                            code.render::<qrcode::render::unicode::Dense1x2>()
                                .quiet_zone(true)
                                .build()
                        );
                    }
                    Some(String::new())
                }
                telegram::LoginEvent::PasswordNeeded(hint) => {
                    eprint!(
                        "Two-step password{}: ",
                        hint.map(|h| format!(" (hint: {h})")).unwrap_or_default()
                    );
                    let mut line = String::new();
                    let _ = std::io::stdin().read_line(&mut line);
                    Some(line)
                }
                telegram::LoginEvent::Done(name) => {
                    let _ = tx.send(Ok(name));
                    None
                }
                telegram::LoginEvent::Failed(e) => {
                    let _ = tx.send(Err(e));
                    None
                }
            });
            match rx.recv() {
                Ok(Ok(name)) => {
                    println!("Logged in to Telegram as {name}. Session stays on this computer only.");
                    Ok(())
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Err("login interrupted".into()),
            }
        }
        _ => Err("usage: pot telegram login|logout|status".into()),
    }
}
