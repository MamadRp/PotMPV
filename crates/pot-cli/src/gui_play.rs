//! Windowed playback — the path a desktop user actually runs.
//!
//! Pipeline per track:
//!
//! ```text
//! ffmpeg (video) -> yuv420p -> pot-render (BT.601/709/2020 -> RGB,
//! aspect fit/crop) -> minifb window
//! ffmpeg (audio) -> f32 -> cpal (PipeWire/ALSA/Pulse) -> speakers
//!                     ^ master clock keeps both on the same media time
//! ```
//!
//! Video and audio are separate ffmpeg processes (the same bridge the
//! `pot-media` crate uses); the master clock is the authority, so a slow
//! software present drops frames instead of stretching time. Seeking
//! restarts both decoders at the requested position.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pot_audio::cpal_sink::CpalSink;
use pot_audio::sink::{AudioSink, NullSink};
use pot_core::clock::MasterClock;
use pot_core::config::AspectMode;
use pot_gui::bindings::{key_to_command, Key};
use pot_gui::sink::{FrameSink, PresentedFrame};
use pot_gui::window::{MouseKind, WindowSink};
use pot_media::ffmpeg_backend::{probe, FfmpegAudio, ScaledVideo};
use pot_media::source::{AudioBlock, AudioSource, FrameData, VideoFrame};
use pot_skin::{Rect as SkinRect, SkinHit, SkinState};
use pot_subs::{extract_embedded, find_sidecars, Subtitles};

use crate::menu::{Menu, MenuAction, MenuState};
use crate::panels::PlaylistHit;
use crate::probe_args::{parse_size, Args};
use crate::ui::{self, draw_overlay, Overlay, Ui};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Repeat {
    Off,
    One,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    EndOfTrack,
    Next,
    Previous,
    Quit,
}

pub(crate) struct Options {
    pub(crate) speed: f64,
    pub(crate) muted: bool,
    pub(crate) no_audio: bool,
    pub(crate) until_end: Option<u64>,
    pub(crate) start_ms: u64,
    pub(crate) hw: String,
    pub(crate) audio_device: Option<String>,
    pub(crate) quiet: bool,
    pub(crate) fullscreen: bool,
    pub(crate) sub_path: Option<PathBuf>,
    pub(crate) no_sub: bool,
    pub(crate) sub_track: Option<usize>,
    pub(crate) sub_delay_ms: i64,
    pub(crate) sub_scale: f64,
    pub(crate) sub_bottom: f64,
    pub(crate) sub_auto: bool,
    pub(crate) audio_track: usize,
    pub(crate) resume: bool,
    pub(crate) skin: Option<PathBuf>,
    pub(crate) skin_layout: Option<String>,
    // Picture adjustments (PotMPV's picture properties).
    pub(crate) brightness: f64,
    pub(crate) contrast: f64,
    pub(crate) saturation: f64,
    pub(crate) gamma: f64,
    pub(crate) deinterlace: bool,
    pub(crate) rotate: u32,
    pub(crate) flip: String,
    pub(crate) shuffle: bool,
    pub(crate) cache_secs: u32,
    pub(crate) audio_delay_ms: i64,
    pub(crate) quality: String,
}

/// Running state that survives a track change (volume, speed, aspect).
/// Persisted to the config file on exit.
pub(crate) struct Controls {
    pub(crate) speed: f64,
    pub(crate) volume: i32,
    pub(crate) muted: bool,
    pub(crate) paused: bool,
    pub(crate) aspect: AspectMode,
    pub(crate) repeat: Repeat,
    pub(crate) shuffle: bool,
    pub(crate) cache_secs: u32,
    pub(crate) audio_delay_ms: i64,
    pub(crate) sub_delay_ms: i64,
    pub(crate) rotate: u32,
    pub(crate) deinterlace: bool,
    pub(crate) sub_color: String,
    pub(crate) sub_font_size: u32,
    pub(crate) sub_font_family: String,
    pub(crate) sub_border_size: f32,
    pub(crate) sub_border_color: String,
    pub(crate) sub_border_style: String,
    pub(crate) sub_shadow_offset: f32,
    pub(crate) sub_back_color: String,
    pub(crate) audio_normalize: bool,
    pub(crate) filters: [i32; 5],
    pub(crate) time_remaining: bool,
    pub(crate) auto_resize_window: bool,
    pub(crate) paste_to_play: bool,
}

impl Repeat {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Repeat::Off => "off",
            Repeat::One => "one",
            Repeat::All => "all",
        }
    }
    pub(crate) fn next(self) -> Self {
        match self {
            Repeat::Off => Repeat::All,
            Repeat::All => Repeat::One,
            Repeat::One => Repeat::Off,
        }
    }
}

pub fn run(a: &Args) -> Result<(), String> {
    // Settings: config file first, command line overrides. The same file is
    // written back on exit, so volume/speed/aspect/repeat/cache/delays
    // survive between runs like PotMPV's profile.
    let config_path = a
        .value("config")
        .map(PathBuf::from)
        .unwrap_or_else(crate::default_config_path);
    let mut cfg = pot_core::config::PlayerConfig::load(&config_path)
        .map_err(|e| format!("{}: {e}", config_path.display()))?;

    let quality = a.value("quality").unwrap_or("best").to_string();
    if !crate::stream::valid_quality(&quality) {
        return Err(format!(
            "invalid --quality `{quality}` (best|2160|1440|1080|720|480|360|worst)"
        ));
    }
    let repeat = match a.value("repeat").unwrap_or(&cfg.repeat) {
        "off" => Repeat::Off,
        "one" => Repeat::One,
        "all" => Repeat::All,
        other => return Err(format!("invalid --repeat `{other}` (off|one|all)")),
    };
    let aspect = match a.value("aspect") {
        Some("fit") => AspectMode::Fit,
        Some("crop") => AspectMode::Crop,
        Some("stretch") => AspectMode::Stretch,
        Some("16:9") | Some("keep16x9") => AspectMode::Keep16x9,
        Some(other) => {
            return Err(format!(
                "invalid --aspect `{other}` (fit|crop|stretch|16:9)"
            ))
        }
        None => cfg.aspect,
    };
    let speed = a.parse_or("speed", cfg.speed)?.clamp(0.25, 4.0);
    let volume = a.parse_or("volume", cfg.volume)?.clamp(0, 100);

    let (width, height) = match a.value("size") {
        Some(s) => {
            let (w, h) = parse_size(s)?;
            (w as usize, h as usize)
        }
        None => (1280, 720),
    };
    if width < 160 || height < 120 {
        return Err(format!("window size too small: {width}x{height}"));
    }

    let opts = Options {
        speed,
        muted: a.has("mute") || cfg.muted,
        no_audio: a.has("no-audio"),
        until_end: a.parse_or("until-end", 0u64).ok().filter(|&v| v > 0),
        start_ms: a.parse_or("start", 0u64)?,
        hw: a.value("hw").unwrap_or("auto").to_string(),
        audio_device: a.value("audio-device").map(str::to_string),
        quiet: a.has("quiet"),
        fullscreen: a.has("fullscreen"),
        sub_path: a.value("sub").map(PathBuf::from),
        no_sub: a.has("no-sub"),
        sub_track: a
            .value("sub-track")
            .map(|v| {
                v.parse::<usize>()
                    .map_err(|_| format!("invalid value for --sub-track: `{v}`"))
            })
            .transpose()?,
        sub_delay_ms: a.parse_or("sub-delay", cfg.sub_delay_ms)?,
        sub_scale: a.parse_or("sub-scale", 100.0f64)?.clamp(25.0, 400.0),
        sub_bottom: a.parse_or("sub-bottom", 0.0f64)?.clamp(0.0, 50.0),
        sub_auto: !a.has("no-sub-auto"),
        audio_track: a.parse_or("audio-track", 0usize)?,
        resume: !a.has("no-resume"),
        skin: a.value("skin").map(PathBuf::from),
        skin_layout: a.value("skin-layout").map(str::to_string),
        brightness: a.parse_or("brightness", 0.0f64)?.clamp(-1.0, 1.0),
        contrast: a.parse_or("contrast", 1.0f64)?.clamp(0.0, 3.0),
        saturation: a.parse_or("saturation", 1.0f64)?.clamp(0.0, 3.0),
        gamma: a.parse_or("gamma", 1.0f64)?.clamp(0.1, 10.0),
        deinterlace: a.has("deinterlace") || cfg.deinterlace,
        rotate: a.parse_or("rotate", cfg.rotate)?,
        flip: a.value("flip").unwrap_or("none").to_string(),
        shuffle: a.has("shuffle") || cfg.shuffle,
        cache_secs: a.parse_or("cache-secs", cfg.cache_secs)?.clamp(5, 600),
        audio_delay_ms: a.parse_or("audio-delay", cfg.audio_delay_ms)?,
        quality: quality.clone(),
    };
    if !matches!(opts.rotate, 0 | 90 | 180 | 270) {
        return Err(format!("invalid --rotate `{}` (0|90|180|270)", opts.rotate));
    }
    if !matches!(opts.flip.as_str(), "none" | "h" | "v" | "both") {
        return Err(format!("invalid --flip `{}` (none|h|v|both)", opts.flip));
    }
    let mut ctl = Controls {
        speed,
        volume,
        muted: opts.muted,
        paused: false,
        aspect,
        repeat,
        shuffle: opts.shuffle,
        cache_secs: opts.cache_secs,
        audio_delay_ms: opts.audio_delay_ms,
        sub_delay_ms: opts.sub_delay_ms,
        rotate: opts.rotate,
        deinterlace: opts.deinterlace,
        sub_color: cfg.subtitle.color.clone(),
        sub_font_size: cfg.subtitle.font_size,
        sub_font_family: cfg.subtitle.font_family.clone(),
        sub_border_size: cfg.subtitle.border_size,
        sub_border_color: cfg.subtitle.border_color.clone(),
        sub_border_style: cfg.subtitle.border_style.clone(),
        sub_shadow_offset: cfg.subtitle.shadow_offset,
        sub_back_color: cfg.subtitle.back_color.clone(),
        audio_normalize: cfg.audio_normalize,
        filters: [
            (opts.brightness * 100.0).round() as i32,
            ((opts.contrast - 1.0) * 100.0).round() as i32,
            ((opts.saturation - 1.0) * 100.0).round() as i32,
            ((opts.gamma - 1.0) * 100.0).round() as i32,
            0,
        ],
        time_remaining: cfg.time_remaining,
        auto_resize_window: cfg.auto_resize_window,
        paste_to_play: cfg.paste_to_play,
    };

    let mut window = WindowSink::new("PotMPV", width, height, false)?;
    let mut ui = Ui::new(
        opts.skin.as_deref(),
        opts.skin_layout.as_deref(),
        width as u32,
        height as u32,
    );
    ui.set_time_remaining(ctl.time_remaining);
    if opts.fullscreen {
        window.toggle_fullscreen();
    }
    if !opts.quiet {
        println!("PotMPV — window {width}x{height}");
        if let Some(path) = ui.skin_path() {
            println!("Skin: {} ({})", path.display(), ui.layout_name());
        } else {
            println!("Skin: built-in chrome ({})", ui.layout_name());
        }
        println!("Keys: Space play/pause · ←/→ 5s · ↑/↓ volume · M mute · N/P next/prev · Tab playlist · O open · D audio track · C subtitle track · L subtitle file · G/H subtitle delay · J/K audio delay · U/I chapters · E aspect · W rotate · A A-B repeat · S screenshot · F fullscreen · Q quit");
    }

    let session_start = Instant::now();
    let deadline = opts
        .until_end
        .map(|ms| session_start + Duration::from_millis(ms));
    let db = match pot_db::MediaDb::open_default() {
        Ok(db) => Some(db),
        Err(e) => {
            if !opts.quiet {
                eprintln!("pot: MediaDB disabled: {e}");
            }
            None
        }
    };

    // No media: the idle window still opens files (O key, skin Open button,
    // drag & drop) and then falls through into normal playback.
    let mut originals: Vec<String> = a
        .positional()
        .iter()
        .map(|f| crate::stream::normalize_url(f))
        .collect();
    if originals.is_empty() {
        originals = run_idle(&mut window, &mut ui, &mut ctl, db.as_ref(), deadline);
        if originals.is_empty() {
            save_config(&mut cfg, &ctl, &config_path);
            return Ok(());
        }
    }

    let mut files: Vec<String> = Vec::with_capacity(originals.len());
    for f in &originals {
        if crate::stream::is_url(f) {
            let _ = &quality;
            files.push(f.clone());
        } else {
            if !Path::new(f).exists() {
                return Err(format!("no such file: {f}"));
            }
            files.push(f.clone());
        }
    }

    // Default engine: libmpv (FFmpeg + Vulkan), embedded in the skin frame.
    // `POT_ENGINE=ffmpeg` keeps the legacy in-process pipeline available.
    // Only an engine-initialisation failure falls back; a playback error
    // (bad file/stream) is reported, never replayed from track 0.
    let engine = std::env::var("POT_ENGINE").unwrap_or_default();
    if !engine.eq_ignore_ascii_case("ffmpeg") {
        match crate::gui_mpv::run(
            &mut window,
            &mut ui,
            &files,
            &originals,
            &opts,
            &mut ctl,
            db.as_ref(),
            deadline,
        ) {
            Ok(()) => {
                save_config(&mut cfg, &ctl, &config_path);
                return finalize(&mut window, &opts);
            }
            Err(e) if e.starts_with("engine:") => {
                if !opts.quiet {
                    eprintln!("pot: libmpv engine unavailable ({e}); using FFmpeg");
                }
            }
            Err(e) => {
                save_config(&mut cfg, &ctl, &config_path);
                return Err(e);
            }
        }
    }

    // Legacy FFmpeg pipeline: needs the ffmpeg/ffprobe binaries.
    for tool in ["ffmpeg", "ffprobe"] {
        if Command::new(tool).arg("-version").output().is_err() {
            return Err(format!(
                "`{tool}` not found; install ffmpeg (Debian/Ubuntu/Mint: sudo apt install ffmpeg)"
            ));
        }
    }

    let mut index = 0usize;
    let mut first_track = true;
    loop {
        if deadline.map_or(false, |d| Instant::now() >= d) {
            break;
        }
        let file = &files[index];
        let display = &originals[index];
        if !opts.quiet {
            println!("Playing: {display}");
        }
        window.set_title(&format!(
            "PotMPV — {} [{}/{}]",
            crate::stream::display_name(display),
            index + 1,
            files.len()
        ));

        let outcome = play_track(
            &mut window,
            &mut ui,
            file,
            display,
            &opts,
            &mut ctl,
            db.as_ref(),
            first_track,
            deadline,
        )?;
        first_track = false;
        match outcome {
            Outcome::Quit => break,
            Outcome::Previous => {
                index = if index == 0 {
                    files.len() - 1
                } else {
                    index - 1
                };
            }
            Outcome::Next | Outcome::EndOfTrack => match ctl.repeat {
                Repeat::One => {}
                Repeat::All => index = (index + 1) % files.len(),
                Repeat::Off => {
                    index += 1;
                    if index >= files.len() {
                        break;
                    }
                }
            },
        }
    }

    save_config(&mut cfg, &ctl, &config_path);
    finalize(&mut window, &opts)
}

/// Write the running state back to the config file. Failure is reported but
/// never fatal: playback already happened.
fn save_config(cfg: &mut pot_core::config::PlayerConfig, ctl: &Controls, path: &std::path::Path) {
    cfg.volume = ctl.volume;
    cfg.muted = ctl.muted;
    cfg.speed = ctl.speed;
    cfg.aspect = ctl.aspect;
    cfg.repeat = ctl.repeat.name().to_string();
    cfg.shuffle = ctl.shuffle;
    cfg.cache_secs = ctl.cache_secs;
    cfg.audio_delay_ms = ctl.audio_delay_ms;
    cfg.sub_delay_ms = ctl.sub_delay_ms;
    cfg.rotate = ctl.rotate;
    cfg.deinterlace = ctl.deinterlace;
    cfg.subtitle.color = ctl.sub_color.clone();
    cfg.subtitle.font_size = ctl.sub_font_size;
    cfg.subtitle.font_family = ctl.sub_font_family.clone();
    cfg.subtitle.border_size = ctl.sub_border_size;
    cfg.subtitle.border_color = ctl.sub_border_color.clone();
    cfg.subtitle.border_style = ctl.sub_border_style.clone();
    cfg.subtitle.shadow_offset = ctl.sub_shadow_offset;
    cfg.subtitle.back_color = ctl.sub_back_color.clone();
    cfg.audio_normalize = ctl.audio_normalize;
    cfg.time_remaining = ctl.time_remaining;
    cfg.auto_resize_window = ctl.auto_resize_window;
    cfg.paste_to_play = ctl.paste_to_play;
    if let Err(e) = cfg.save(path) {
        eprintln!("pot: cannot save settings {}: {e}", path.display());
    }
}

/// Idle window: no media loaded yet. Returns the files to play, or an empty
/// list when the user quit. Open via the O key, the skin's Open button,
/// right-click menu, or drag & drop.
fn run_idle(
    window: &mut WindowSink,
    ui: &mut Ui,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    deadline: Option<Instant>,
) -> Vec<String> {
    ui.set_title(""); // title strip already branded PotMPV; no duplicate
    ui.set_dpi_scale(window.scale_factor() as f32);
    // Right-click opens this menu, exactly like the original and like
    // the playing state; Open File is an item inside it, not the
    // right-click action itself.
    let mut menu = Menu::default();
    let mut last_list_click: Option<(Instant, crate::panels::PlaylistHit)> = None;
    let mut recent_paths: Vec<String> = Vec::new();
    let mut state = SkinState {
        volume: ctl.volume as f32 / 100.0,
        muted: ctl.muted,
        ..SkinState::default()
    };
    let mut dirty = true;
    let (mut last_w, mut last_h) = window.size();
    while window.poll() {
        if deadline.map_or(false, |d| Instant::now() >= d) {
            return Vec::new();
        }
        let dropped: Vec<String> = window
            .drain_dropped()
            .into_iter()
            .filter(|p| p.is_file())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if !dropped.is_empty() {
            return dropped;
        }
        for key in window.drain_keys() {
            if ui.panel_open() {
                let _ = crate::gui_mpv::panel_key(ui, key);
                dirty = true;
                continue;
            }
            match key {
                // Ctrl+V paste-to-play (idle window): a copied link or
                // file path starts playing at once. Panels above keep
                // Ctrl+V for pasting into the panel input.
                Key::Paste if ctl.paste_to_play => {
                    if let Some(media) = crate::gui_mpv::clipboard_media() {
                        return vec![media];
                    }
                    dirty = true;
                }
                Key::Escape if menu.is_open() => {
                    menu.close();
                    dirty = true;
                }
                Key::Q | Key::Escape => return Vec::new(),
                Key::F | Key::F11 => {
                    window.toggle_fullscreen();
                    dirty = true;
                }
                Key::Char('o') | Key::Char('O') => {
                    let files = crate::gui_mpv::pick_files();
                    if !files.is_empty() {
                        return files;
                    }
                    dirty = true;
                }
                Key::M | Key::Char('m') => {
                    ctl.muted = !ctl.muted;
                    state.muted = ctl.muted;
                    dirty = true;
                }
                Key::Tab => {
                    ui.toggle_playlist();
                    dirty = true;
                }
                Key::Backspace if ui.playlist_search_active() => {
                    ui.playlist_search_backspace();
                    dirty = true;
                }
                Key::Char(c) if ui.playlist_search_active() => {
                    ui.playlist_search_push(c);
                    dirty = true;
                }
                _ => {}
            }
        }

        let (w, h) = window.size();
        if (w, h) != (last_w, last_h) {
            last_w = w;
            last_h = h;
            menu.close();
            dirty = true;
        }

        for ev in window.drain_mouse() {
            match ev.kind {
                MouseKind::Move => {
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!(
                            "pot: idle mouse move {:.1},{:.1} hit={:?}",
                            ev.x,
                            ev.y,
                            ui.hit(ev.x, ev.y)
                        );
                    }
                    ui.set_hover(ev.x, ev.y);
                    if menu.is_open() {
                        menu.set_hover(ev.x, ev.y);
                    }
                    dirty = true;
                }
                MouseKind::LeftDown => {
                    if let Some(hit) = ui.panel_hit(ev.x, ev.y) {
                        let _ = crate::gui_mpv::handle_panel_hit(ui, hit);
                        dirty = true;
                        continue;
                    }
                    if menu.is_open() {
                        dirty = true;
                        if let Some(act) = menu.hit(ev.x, ev.y) {
                            if menu.navigate(act) {
                                continue;
                            }
                            menu.close();
                            match apply_idle_menu_action(act, window, ui, ctl, &recent_paths) {
                                IdleAction::None => {}
                                IdleAction::Open(files) => return files,
                                IdleAction::Quit => return Vec::new(),
                            }
                        } else {
                            menu.close();
                        }
                        continue;
                    }
                    // Playlist dock owns clicks in its rectangle.
                    if let Some(ph) = ui.playlist_hit(ev.x, ev.y, w as u32, h as u32, false) {
                        match ph {
                            PlaylistHit::Close => ui.close_playlist(),
                            PlaylistHit::BrowserItem(i) => {
                                let now = Instant::now();
                                let double = last_list_click.map_or(false, |(t, h)| {
                                    h == PlaylistHit::BrowserItem(i)
                                        && now.duration_since(t) < Duration::from_millis(450)
                                });
                                last_list_click = Some((now, PlaylistHit::BrowserItem(i)));
                                if !ui.playlist_browser_is_file(i) || double {
                                    if let Some(path) = ui.playlist_browser_activate(i) {
                                        return vec![path];
                                    }
                                }
                            }
                            PlaylistHit::Add => {
                                let files = crate::gui_mpv::pick_files();
                                if !files.is_empty() {
                                    return files;
                                }
                            }
                            _ => {}
                        }
                        dirty = true;
                        continue;
                    }
                    let hit = ui.hit(ev.x, ev.y);
                    let title_h = ui.title_bar_height();
                    let edge = if title_h > 0.0 {
                        crate::gui_mpv::resize_edge(ev.x, ev.y, w, h)
                    } else {
                        None
                    };
                    if let Some(edge) = edge {
                        window.drag_resize(edge);
                    } else if title_h > 0.0 && ev.y < title_h && hit.is_none() {
                        window.drag();
                    } else {
                        match hit {
                            Some(SkinHit::Command(cmd)) => match cmd.as_str() {
                                "ID_APP_EXIT" => return Vec::new(),
                                "ID_BASE_OPEN" => {
                                    let files = crate::gui_mpv::pick_files();
                                    if !files.is_empty() {
                                        return files;
                                    }
                                    dirty = true;
                                }
                                "ID_PLAYLIST_WINDOW"
                                | "CMD_ATTACH_WINDOW_OPEN"
                                | "CMD_ATTACH_WINDOW_CLOSE"
                                | "CMD_USE_EXPLORER" => {
                                    ui.toggle_playlist();
                                    dirty = true;
                                }
                                "CMD_MAIN_MENU"
                                | "CMD_POPUPMENU_STREAM_SELECT"
                                | "ID_CONTROL_BOX_WINDOW" => {
                                    menu.open_at(
                                        ev.x,
                                        ev.y,
                                        w as u32,
                                        h as u32,
                                        ui.menu_scale(),
                                        idle_menu_state(window, ctl, db, &mut recent_paths),
                                    );
                                    dirty = true;
                                }
                                "CMD_MIN_WINDOW" => window.minimize(),
                                "CMD_TOGGLE_MAX" | "CMD_MAX_WINDOW" => window.toggle_maximize(),
                                "CMD_RESTORE_WINDOW" => window.restore(),
                                "CMD_FULL_WINDOW" => window.toggle_fullscreen(),
                                "ID_AUDIO_MUTE" => {
                                    ctl.muted = !ctl.muted;
                                    state.muted = ctl.muted;
                                    dirty = true;
                                }
                                _ => {}
                            },
                            Some(SkinHit::Volume(v)) => {
                                state.volume = v;
                                ctl.volume = (v * 100.0).round() as i32;
                                ctl.muted = false;
                                state.muted = false;
                                dirty = true;
                            }
                            Some(SkinHit::Seek(_)) | None => {}
                        }
                    }
                }
                MouseKind::RightDown => {
                    if menu.is_open() {
                        menu.close();
                    } else {
                        menu.open_at(
                            ev.x,
                            ev.y,
                            w as u32,
                            h as u32,
                            ui.menu_scale(),
                            idle_menu_state(window, ctl, db, &mut recent_paths),
                        );
                    }
                    dirty = true;
                }
                MouseKind::Wheel(delta) => {
                    if ui.playlist_open() {
                        ui.playlist_scroll(delta as f32, w as u32, h as u32, false);
                        dirty = true;
                        continue;
                    }
                    ctl.volume = (ctl.volume + if delta > 0.0 { 5 } else { -5 }).clamp(0, 100);
                    state.volume = ctl.volume as f32 / 100.0;
                    ctl.muted = false;
                    state.muted = false;
                    dirty = true;
                }
                _ => {}
            }
        }

        if ui.playlist_tick() {
            dirty = true;
        }
        if menu.is_open() && menu.tick() {
            dirty = true;
        }
        if let Some(link) = crate::gui_mpv::take_pending_link() {
            return vec![link];
        }
        if ui.panel_open() {
            crate::gui_mpv::panel_tick(ui);
            dirty = true;
        }
        if dirty {
            let (vw, vh) = ui.video_size(w as u32, h as u32);
            let black = vec![0u32; vw as usize * vh as usize];
            let mut frame = ui.compose(&black, &state, w as u32, h as u32);
            ui.draw_skin_labels(&mut frame, w as u32, h as u32, 0, 0, false);
            ui.draw_playlist(&mut frame, w as u32, h as u32, false);
            ui.draw_panel(&mut frame, w as u32, h as u32);
            menu.blit(&mut frame, w as u32, h as u32);
            window.present(PresentedFrame {
                width: w as u32,
                height: h as u32,
                pixels: frame,
                pts_ms: 0,
                seq: 0,
            });
            dirty = false;
        }
        std::thread::sleep(Duration::from_millis(if menu.animating() { 4 } else { 16 }));
    }
    Vec::new()
}

enum IdleAction {
    None,
    Open(Vec<String>),
    Quit,
}

/// Menu snapshot for the idle window: no tracks/chapters, but recent
/// files and the persisted settings are real.
fn idle_menu_state(
    window: &WindowSink,
    ctl: &Controls,
    db: Option<&pot_db::MediaDb>,
    recent_paths: &mut Vec<String>,
) -> MenuState {
    let recent = match db {
        Some(db) => {
            let entries = db.recent(12).unwrap_or_default();
            *recent_paths = entries.iter().map(|e| e.path.clone()).collect();
            entries
                .iter()
                .map(|e| crate::stream::display_name(&e.path))
                .collect()
        }
        None => {
            recent_paths.clear();
            Vec::new()
        }
    };
    MenuState {
        has_media: false,
        playing: false,
        speed: ctl.speed,
        aspect: match ctl.aspect {
            AspectMode::Fit => "fit",
            AspectMode::Crop => "crop",
            AspectMode::Stretch => "stretch",
            AspectMode::Keep16x9 => "16:9",
        },
        repeat: ctl.repeat.name(),
        on_top: window.is_always_on_top(),
        shuffle: ctl.shuffle,
        cache_secs: ctl.cache_secs,
        rotate: ctl.rotate,
        deinterlace: ctl.deinterlace,
        sub_delay_ms: ctl.sub_delay_ms,
        audio_delay_ms: ctl.audio_delay_ms,
        auto_resize_window: ctl.auto_resize_window,
        paste_to_play: ctl.paste_to_play,
        recent,
        ..MenuState::default()
    }
}

fn apply_idle_menu_action(
    act: MenuAction,
    window: &mut WindowSink,
    ui: &mut Ui,
    ctl: &mut Controls,
    recent_paths: &[String],
) -> IdleAction {
    use MenuAction::*;
    match act {
        OpenFile => {
            let files = crate::gui_mpv::pick_files();
            if files.is_empty() {
                IdleAction::None
            } else {
                IdleAction::Open(files)
            }
        }
        OpenUrl => {
            ui.open_url_panel();
            IdleAction::None
        }
        ShowDownloads => {
            ui.open_downloads_panel();
            crate::gui_mpv::refresh_downloads_panel(ui);
            IdleAction::None
        }
        Recent(i) => match recent_paths.get(i) {
            Some(file) if crate::stream::is_url(file) || std::path::Path::new(file).is_file() => {
                IdleAction::Open(vec![file.clone()])
            }
            _ => IdleAction::None,
        },
        CycleAspect => {
            ctl.aspect = match ctl.aspect {
                AspectMode::Fit => AspectMode::Crop,
                AspectMode::Crop => AspectMode::Stretch,
                AspectMode::Stretch => AspectMode::Keep16x9,
                AspectMode::Keep16x9 => AspectMode::Fit,
            };
            IdleAction::None
        }
        CycleRepeat => {
            ctl.repeat = ctl.repeat.next();
            IdleAction::None
        }
        ToggleShuffle => {
            ctl.shuffle = !ctl.shuffle;
            IdleAction::None
        }
        CycleCache => {
            const STEPS: [u32; 5] = [10, 30, 60, 120, 300];
            ctl.cache_secs = STEPS
                .iter()
                .copied()
                .find(|s| *s > ctl.cache_secs)
                .unwrap_or(STEPS[0]);
            IdleAction::None
        }
        CycleRotate => {
            ctl.rotate = (ctl.rotate + 90) % 360;
            IdleAction::None
        }
        ToggleDeinterlace => {
            ctl.deinterlace = !ctl.deinterlace;
            IdleAction::None
        }
        ToggleAutoResize => {
            ctl.auto_resize_window = !ctl.auto_resize_window;
            IdleAction::None
        }
        TogglePasteToPlay => {
            ctl.paste_to_play = !ctl.paste_to_play;
            IdleAction::None
        }
        SubDelay(d) => {
            ctl.sub_delay_ms += d;
            IdleAction::None
        }
        AudioDelay(d) => {
            ctl.audio_delay_ms += d;
            IdleAction::None
        }
        AlwaysOnTop => {
            window.toggle_always_on_top();
            IdleAction::None
        }
        Fullscreen => {
            window.toggle_fullscreen();
            IdleAction::None
        }
        Exit => IdleAction::Quit,
        _ => IdleAction::None,
    }
}

fn finalize(window: &mut WindowSink, opts: &Options) -> Result<(), String> {
    if !opts.quiet {
        println!("playback finished");
    }
    // Keep the last frame visible for a moment? No: the window closes with
    // the process, which is the expected CLI behaviour.
    let _ = window;
    Ok(())
}

/// Play one file until it ends or the user asks for another track.
fn play_track(
    window: &mut WindowSink,
    ui: &mut Ui,
    path: &str,
    display: &str,
    opts: &Options,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    first_track: bool,
    deadline: Option<Instant>,
) -> Result<Outcome, String> {
    let info = probe(Path::new(path)).map_err(|e| format!("cannot open {path}: {e}"))?;
    let duration_ms = info.duration_ms.unwrap_or(0);
    ui.set_media_info(
        info.video.first().map(|v| v.codec.as_str()).unwrap_or(""),
        info.audio.first().map(|a| a.codec.as_str()).unwrap_or(""),
        info.audio.first().and_then(|a| a.channels).unwrap_or(0) as u32,
        opts.hw != "none",
        false,
    );
    let is_stream = crate::stream::is_url(path);
    if !is_stream {
        if let Some(db) = db {
            let _ = db.record_open(path, duration_ms);
        }
    }
    let resume_at = if !is_stream && opts.resume {
        db.and_then(|db| db.resume_for(path).ok().flatten())
            .filter(|ms| *ms > 3_000 && (duration_ms == 0 || *ms + 10_000 < duration_ms))
    } else {
        None
    };

    let filters = video_filters(opts);
    // The GUI fast path asks FFmpeg for frames already scaled to the video
    // rectangle and converted to BGRA, so the player thread never walks
    // pixels. Decode runs on its own thread, several frames ahead of the
    // master clock, exactly like PotMPV's decoder thread.
    let (win_w, win_h) = window.size();
    let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
    let target = (vw.max(2), vh.max(2));
    let source_dims = info
        .video
        .first()
        .map(|v| (v.width.unwrap_or(1280), v.height.unwrap_or(720)))
        .unwrap_or((1280, 720));
    let mut video = if info.video.is_empty() {
        None
    } else {
        Some(VideoFeed::open(
            Path::new(path),
            &opts.hw,
            &filters,
            rotated_dims(source_dims, &filters),
            ctl.aspect,
            target,
            0,
            info.video.first().and_then(|v| v.fps).unwrap_or(25.0),
        ))
    };

    let subtitle_entries = subtitle_entries(path, opts, &info.subtitle);
    let mut sub_index = initial_subtitle_index(&subtitle_entries, opts);
    let mut subtitles = match sub_index {
        Some(i) => match load_subtitle_entry(&subtitle_entries[i], Path::new(path), opts) {
            Ok(s) => {
                if !opts.quiet {
                    println!("Subtitles: {}", subtitle_entries[i].label);
                }
                s
            }
            Err(e) => {
                eprintln!("pot: subtitles {}: {e}", subtitle_entries[i].label);
                sub_index = None;
                Subtitles::empty()
            }
        },
        None => Subtitles::empty(),
    };

    let audio = if opts.no_audio || info.audio.is_empty() {
        None
    } else {
        let track = opts.audio_track.min(info.audio.len().saturating_sub(1));
        if !opts.quiet {
            let info = &info.audio[track];
            println!(
                "Audio: track {} ({}{})",
                track + 1,
                info.codec,
                info.language
                    .as_deref()
                    .map(|l| format!(", {l}"))
                    .unwrap_or_default()
            );
        }
        Some(AudioThread::spawn(
            Path::new(path),
            track,
            opts.speed,
            ctl.volume,
            ctl.muted,
            opts.audio_device.clone(),
            opts.hw.clone(),
        ))
    };

    let mut clock = MasterClock::new();
    clock.set_rate(ctl.speed);
    if video.is_none() {
        // Audio-only: the master clock runs from the first sample. Video
        // tracks start the clock on the first decoded frame so picture and
        // sound begin together instead of the audio racing ahead.
        clock.start_at(0.0);
    }
    let mut pending: Option<VideoFrame> = None;
    let mut seq = 0u64;
    let mut audio_paused = false;
    let mut shown_placeholder = false;
    let mut subtitles_enabled = !opts.no_sub;
    let mut sub_delay_ms = opts.sub_delay_ms;
    let mut ab_repeat: Option<(u64, Option<u64>)> = None;
    let mut step_request: Option<i32> = None;
    let mut toast: Option<(String, Instant)> = None;
    let mut last_video: Vec<u32> = Vec::new();
    let mut last_click: Option<(Instant, f64, f64)> = None;
    let mut last_present = Instant::now();
    let mut last_db_save = Instant::now();
    let mut size_change_since: Option<Instant> = None;
    let stats_on = std::env::var_os("POT_STATS").is_some();
    let mut stat_at = Instant::now();
    let mut stat_frames = 0u64;
    let mut stat_drops = 0u64;
    let mut stat_compose_ms = 0.0f64;
    let track_start = Instant::now();
    let title = if crate::stream::is_url(display) {
        crate::stream::display_name(display)
    } else {
        Path::new(display)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| display.to_string())
    };

    if let Some(ms) = resume_at {
        toast = Some((
            format!("Resumed at {}", crate::ui::format_time(ms)),
            Instant::now() + Duration::from_millis(2500),
        ));
    }
    let start_at = opts.start_ms.max(resume_at.unwrap_or(0));
    if start_at > 0 {
        seek_to(
            start_at.min(duration_ms.max(1)),
            &mut clock,
            &mut pending,
            &mut video,
            &audio,
        );
    }

    // First frame: skin chrome plus a black video area, so the window never
    // shows an uninitialised surface and the controls work immediately.
    if first_track {
        let (win_w, win_h) = window.size();
        let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
        last_video = vec![0u32; (vw * vh) as usize];
        if present_frame(
            window,
            ui,
            &last_video,
            ctl,
            &title,
            duration_ms,
            0,
            false,
            true,
            None,
            seq,
        ) {
            seq += 1;
        }
    }

    loop {
        if !window.is_open() {
            save_position(db, path, clock.media_time_ms() as u64, duration_ms);
            return Ok(Outcome::Quit);
        }
        if deadline.map_or(false, |d| Instant::now() >= d) {
            save_position(db, path, clock.media_time_ms() as u64, duration_ms);
            return Ok(Outcome::Quit);
        }
        let now = Instant::now();
        if stats_on && now.duration_since(stat_at) >= Duration::from_secs(1) {
            let secs = now.duration_since(stat_at).as_secs_f64().max(0.001);
            eprintln!(
                "pot: present {:.1} fps  dropped {}  compose {:.2} ms  clock {:.0} ms",
                stat_frames as f64 / secs,
                stat_drops,
                if stat_frames > 0 {
                    stat_compose_ms / stat_frames as f64
                } else {
                    0.0
                },
                clock.media_time_ms()
            );
            stat_at = now;
            stat_frames = 0;
            stat_drops = 0;
            stat_compose_ms = 0.0;
        }
        if toast.as_ref().map_or(false, |(_, until)| *until <= now) {
            toast = None;
        }
        let mut commands: Vec<pot_core::commands::Command> = Vec::new();

        // ---- keyboard ----
        for key in window.drain_keys() {
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!("pot: key {key:?}");
            }
            match key {
                Key::Char('g') | Key::Char('G') => {
                    sub_delay_ms -= 100;
                    subtitles.set_delay_ms(sub_delay_ms);
                    toast = Some((
                        format!("Subtitle delay {sub_delay_ms:+} ms"),
                        now + Duration::from_millis(1500),
                    ));
                }
                Key::Char('h') | Key::Char('H') => {
                    sub_delay_ms += 100;
                    subtitles.set_delay_ms(sub_delay_ms);
                    toast = Some((
                        format!("Subtitle delay {sub_delay_ms:+} ms"),
                        now + Duration::from_millis(1500),
                    ));
                }
                other => {
                    if let Some(cmd) = key_to_command(other) {
                        commands.push(cmd);
                    }
                }
            }
        }

        // ---- mouse: skin buttons/sliders, wheel volume, double-click fullscreen ----
        for ev in window.drain_mouse() {
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!("pot: mouse {:?} at {:.1},{:.1}", ev.kind, ev.x, ev.y);
            }
            match ev.kind {
                MouseKind::LeftDown => {
                    let double = last_click.map_or(false, |(t, x, y)| {
                        now.duration_since(t) < Duration::from_millis(400)
                            && (ev.x - x).abs() < 6.0
                            && (ev.y - y).abs() < 6.0
                    });
                    last_click = Some((now, ev.x, ev.y));
                    let title_h = ui.title_bar_height();
                    if double {
                        // PotMPV: double-clicking the skin title bar
                        // maximizes/restores, double-clicking the picture
                        // goes fullscreen.
                        if title_h > 0.0 && ev.y < title_h {
                            window.toggle_maximize();
                        } else {
                            // Clicks on the picture never pause.
                        }
                        last_click = None;
                    } else {
                        let (win_w, win_h) = window.size();
                        let edge = if title_h > 0.0 {
                            resize_edge(ev.x, ev.y, win_w, win_h)
                        } else {
                            None
                        };
                        if let Some(edge) = edge {
                            window.drag_resize(edge);
                        } else if title_h > 0.0 && ev.y < title_h && ui.hit(ev.x, ev.y).is_none() {
                            // Borderless skin: the drawn title bar moves the
                            // window, like PotMPV's own frame.
                            window.drag();
                        } else {
                            let cmd =
                                ui::mouse_command(ui, ev.kind, ev.x, ev.y, duration_ms, ctl.volume);
                            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                                eprintln!("pot: mouse command {cmd:?}");
                            }
                            if let Some(cmd) = cmd {
                                commands.push(cmd);
                            }
                        }
                    }
                }
                MouseKind::Wheel(_) => {
                    let cmd = ui::mouse_command(ui, ev.kind, ev.x, ev.y, duration_ms, ctl.volume);
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!("pot: wheel command {cmd:?}");
                    }
                    if let Some(cmd) = cmd {
                        commands.push(cmd);
                    }
                }
                _ => {}
            }
        }

        use pot_core::commands::Command::*;
        for cmd in commands {
            match cmd {
                TogglePlay => {
                    ctl.paused = !ctl.paused;
                    if ctl.paused {
                        clock.pause();
                    } else {
                        clock.resume();
                    }
                    if let Some(a) = &audio {
                        a.set_paused(ctl.paused);
                    }
                    audio_paused = ctl.paused;
                    if ctl.paused {
                        save_position(db, path, clock.media_time_ms() as u64, duration_ms);
                    }
                    toast = Some((
                        if ctl.paused { "Paused" } else { "Playing" }.to_string(),
                        now + Duration::from_millis(900),
                    ));
                }
                SeekForward => seek_to(
                    (clock.media_time_ms() as u64 + 5_000).min(duration_ms.max(1)),
                    &mut clock,
                    &mut pending,
                    &mut video,
                    &audio,
                ),
                SeekBackward => seek_to(
                    (clock.media_time_ms() - 5_000.0).max(0.0) as u64,
                    &mut clock,
                    &mut pending,
                    &mut video,
                    &audio,
                ),
                SeekRelative { delta_ms } => {
                    let target = (clock.media_time_ms() + delta_ms as f64).max(0.0) as u64;
                    seek_to(
                        target.min(duration_ms.max(1)),
                        &mut clock,
                        &mut pending,
                        &mut video,
                        &audio,
                    );
                    toast = Some((
                        format!(
                            "{} / {}",
                            crate::ui::format_time(target.min(duration_ms.max(1))),
                            crate::ui::format_time(duration_ms)
                        ),
                        now + Duration::from_millis(900),
                    ));
                }
                SeekAbsolute { ms } => seek_to(
                    ms.min(duration_ms.max(1)),
                    &mut clock,
                    &mut pending,
                    &mut video,
                    &audio,
                ),
                SetVolume { percent } => {
                    ctl.volume = percent.clamp(0, 100);
                    if let Some(a) = &audio {
                        a.set_volume(ctl.volume);
                    }
                    toast = Some((
                        format!("Volume {}%", ctl.volume),
                        now + Duration::from_millis(800),
                    ));
                }
                VolumeUp => {
                    ctl.volume = (ctl.volume + 5).min(100);
                    if let Some(a) = &audio {
                        a.set_volume(ctl.volume);
                    }
                    toast = Some((
                        format!("Volume {}%", ctl.volume),
                        now + Duration::from_millis(800),
                    ));
                }
                VolumeDown => {
                    ctl.volume = (ctl.volume - 5).max(0);
                    if let Some(a) = &audio {
                        a.set_volume(ctl.volume);
                    }
                    toast = Some((
                        format!("Volume {}%", ctl.volume),
                        now + Duration::from_millis(800),
                    ));
                }
                ToggleMute => {
                    ctl.muted = !ctl.muted;
                    if let Some(a) = &audio {
                        a.set_muted(ctl.muted);
                    }
                    toast = Some((
                        if ctl.muted { "Muted" } else { "Unmuted" }.to_string(),
                        now + Duration::from_millis(900),
                    ));
                }
                SpeedUp => {
                    set_speed(ctl, &mut clock, &audio, ctl.speed + 0.25);
                    toast = Some((
                        format!("Speed {:.2}x", ctl.speed),
                        now + Duration::from_millis(900),
                    ));
                }
                SpeedDown => {
                    set_speed(ctl, &mut clock, &audio, ctl.speed - 0.25);
                    toast = Some((
                        format!("Speed {:.2}x", ctl.speed),
                        now + Duration::from_millis(900),
                    ));
                }
                Next => return Ok(Outcome::Next),
                Previous => return Ok(Outcome::Previous),
                Exit => {
                    save_position(db, path, clock.media_time_ms() as u64, duration_ms);
                    return Ok(Outcome::Quit);
                }
                Minimize => window.minimize(),
                Maximize => window.maximize(),
                Restore => window.restore(),
                Screenshot => match save_screenshot(window) {
                    Ok(path) => {
                        toast = Some((
                            format!("Saved {}", path.display()),
                            now + Duration::from_secs(2),
                        ));
                    }
                    Err(e) => {
                        toast = Some((
                            format!("Screenshot failed: {e}"),
                            now + Duration::from_secs(2),
                        ));
                    }
                },
                ToggleSubtitle => {
                    if subtitle_entries.is_empty() {
                        toast = Some((
                            "No subtitles available".to_string(),
                            now + Duration::from_millis(1200),
                        ));
                    } else {
                        subtitles_enabled = !subtitles_enabled;
                        // Re-enabling after a failed/empty load should retry
                        // the current source instead of showing nothing.
                        if subtitles_enabled && subtitles.is_empty() {
                            let wanted = sub_index
                                .or_else(|| initial_subtitle_index(&subtitle_entries, opts))
                                .or(Some(0));
                            if let Some(index) = wanted {
                                match load_subtitle_entry(
                                    &subtitle_entries[index],
                                    Path::new(path),
                                    opts,
                                ) {
                                    Ok(s) => {
                                        subtitles = s;
                                        subtitles.set_delay_ms(sub_delay_ms);
                                        sub_index = Some(index);
                                    }
                                    Err(e) => eprintln!(
                                        "pot: subtitles {}: {e}",
                                        subtitle_entries[index].label
                                    ),
                                }
                            }
                        }
                        toast = Some((
                            if subtitles_enabled {
                                "Subtitles on"
                            } else {
                                "Subtitles off"
                            }
                            .to_string(),
                            now + Duration::from_millis(900),
                        ));
                    }
                }
                CycleSubtitle { delta } => {
                    if subtitle_entries.is_empty() {
                        toast = Some((
                            "No subtitles available".to_string(),
                            now + Duration::from_millis(1200),
                        ));
                    } else {
                        let len = subtitle_entries.len();
                        let start = sub_index.unwrap_or(if delta > 0 { len - 1 } else { 0 });
                        let mut loaded = false;
                        for step in 1..=len {
                            let idx = (start as isize + delta as isize * step as isize)
                                .rem_euclid(len as isize)
                                as usize;
                            match load_subtitle_entry(&subtitle_entries[idx], Path::new(path), opts)
                            {
                                Ok(s) => {
                                    subtitles = s;
                                    subtitles.set_delay_ms(sub_delay_ms);
                                    sub_index = Some(idx);
                                    subtitles_enabled = true;
                                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                                        eprintln!(
                                            "pot: subtitle-cycle {} ({}/{})",
                                            subtitle_entries[idx].label,
                                            idx + 1,
                                            len
                                        );
                                    }
                                    toast = Some((
                                        format!(
                                            "Subtitles: {} ({}/{})",
                                            subtitle_entries[idx].label,
                                            idx + 1,
                                            len
                                        ),
                                        now + Duration::from_millis(1600),
                                    ));
                                    loaded = true;
                                    break;
                                }
                                Err(e) => {
                                    eprintln!("pot: subtitles {}: {e}", subtitle_entries[idx].label)
                                }
                            }
                        }
                        if !loaded {
                            toast = Some((
                                "No loadable subtitles".to_string(),
                                now + Duration::from_millis(1400),
                            ));
                        }
                    }
                }
                ToggleAbRepeat => {
                    let pos = clock.media_time_ms().max(0.0) as u64;
                    match ab_repeat {
                        None => {
                            ab_repeat = Some((pos, None));
                            toast = Some((
                                format!(
                                    "A-B repeat: A at {} (press A to set B)",
                                    crate::ui::format_time(pos)
                                ),
                                now + Duration::from_millis(1800),
                            ));
                        }
                        Some((a, None)) => {
                            if pos > a.saturating_add(300) {
                                ab_repeat = Some((a, Some(pos)));
                                toast = Some((
                                    format!(
                                        "A-B repeat {} – {}",
                                        crate::ui::format_time(a),
                                        crate::ui::format_time(pos)
                                    ),
                                    now + Duration::from_millis(1800),
                                ));
                                seek_to(a, &mut clock, &mut pending, &mut video, &audio);
                            } else {
                                toast = Some((
                                    "B must be after A".to_string(),
                                    now + Duration::from_millis(1200),
                                ));
                            }
                        }
                        Some(_) => {
                            ab_repeat = None;
                            toast = Some((
                                "A-B repeat off".to_string(),
                                now + Duration::from_millis(1000),
                            ));
                        }
                    }
                    if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                        eprintln!("pot: ab-repeat {ab_repeat:?}");
                    }
                }
                FrameStep { frames } => {
                    if frames != 0 {
                        if !ctl.paused {
                            ctl.paused = true;
                            clock.pause();
                            if let Some(a) = &audio {
                                a.set_paused(true);
                            }
                            audio_paused = true;
                        }
                        let fps = info
                            .video
                            .first()
                            .and_then(|v| v.fps)
                            .filter(|f| *f > 1.0)
                            .unwrap_or(25.0);
                        let frame_ms = (1000.0 / fps).max(1.0);
                        let current = clock.media_time_ms();
                        let target = (current + frames as f64 * frame_ms)
                            .max(0.0)
                            .min(duration_ms.saturating_sub(1) as f64);
                        seek_to(target as u64, &mut clock, &mut pending, &mut video, &audio);
                        step_request = Some(frames.signum());
                        if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                            eprintln!(
                                "pot: frame-step {frames:+} target={} fps={fps:.3}",
                                target as u64
                            );
                        }
                        toast = Some((
                            format!(
                                "Frame {:+} · {}",
                                frames,
                                crate::ui::format_time(target as u64)
                            ),
                            now + Duration::from_millis(900),
                        ));
                    }
                }
                ToggleFullscreen => window.toggle_fullscreen(),
                AddBookmark => {
                    if let Some(db) = db {
                        let at = clock.media_time_ms() as u64;
                        match db.add_bookmark(path, at, "") {
                            Ok(id) => {
                                toast = Some((
                                    format!("Bookmark #{id} at {}", crate::ui::format_time(at)),
                                    now + Duration::from_millis(1500),
                                ));
                            }
                            Err(e) => {
                                toast = Some((
                                    format!("Bookmark failed: {e}"),
                                    now + Duration::from_secs(2),
                                ));
                            }
                        }
                    }
                    save_position(db, path, clock.media_time_ms() as u64, duration_ms);
                }
                kind @ (NextBookmark | PrevBookmark) => {
                    if let Some(db) = db {
                        let list = db.bookmarks(path).unwrap_or_default();
                        let cur = clock.media_time_ms();
                        let next = if matches!(kind, NextBookmark) {
                            list.iter()
                                .find(|b| b.position_ms as f64 > cur + 500.0)
                                .map(|b| b.position_ms)
                        } else {
                            list.iter()
                                .rev()
                                .find(|b| (b.position_ms as f64) + 500.0 < cur)
                                .map(|b| b.position_ms)
                        };
                        if let Some(ms) = next {
                            seek_to(
                                ms.min(duration_ms.max(1)),
                                &mut clock,
                                &mut pending,
                                &mut video,
                                &audio,
                            );
                            toast = Some((
                                format!("Bookmark {}", crate::ui::format_time(ms)),
                                now + Duration::from_millis(1200),
                            ));
                        } else {
                            toast = Some((
                                "No bookmark in that direction".to_string(),
                                now + Duration::from_millis(1200),
                            ));
                        }
                    }
                }
                ToggleRepeat => {
                    ctl.repeat = ctl.repeat.next();
                    toast = Some((
                        format!("Repeat {}", ctl.repeat.name()),
                        now + Duration::from_millis(1500),
                    ));
                }
                ToggleShuffle => {
                    ctl.shuffle = !ctl.shuffle;
                    toast = Some((
                        if ctl.shuffle {
                            "Shuffle on".to_string()
                        } else {
                            "Shuffle off".to_string()
                        },
                        now + Duration::from_millis(1500),
                    ));
                }
                // mpv-engine features: say so instead of silently ignoring
                // the key in the legacy FFmpeg fallback.
                CycleAudio
                | NextChapter
                | PrevChapter
                | AudioDelayStep { .. }
                | CycleAspect
                | CycleRotate
                | ToggleDeinterlace
                | TogglePlaylist
                | LoadSubtitle => {
                    toast = Some((
                        "Available in the libmpv engine (unset POT_ENGINE)".to_string(),
                        now + Duration::from_millis(1800),
                    ));
                }
                _ => {}
            }
        }

        if ctl.paused {
            audio_paused = true;
            window.poll();
            // Frame stepping: take the next queued frame and present it
            // without resuming the clock.
            if let Some(_direction) = step_request.take() {
                if let Some(feed) = video.as_mut() {
                    let next = match pending.take() {
                        Some(frame) => Some(frame),
                        None => match feed.recv_timeout(Duration::from_millis(3000)) {
                            Ok(FeedMsg::Frame(frame)) => Some(frame),
                            Ok(FeedMsg::Eof) => {
                                toast = Some((
                                    "No more frames".to_string(),
                                    now + Duration::from_millis(1000),
                                ));
                                None
                            }
                            Ok(FeedMsg::Error(e)) => {
                                toast = Some((
                                    format!("Frame step failed: {e}"),
                                    now + Duration::from_millis(1500),
                                ));
                                None
                            }
                            Err(_) => None,
                        },
                    };
                    if let Some(frame) = next {
                        let pts = frame.pts_ms;
                        let FrameData::Bgra32(mut pixels) = frame.data else {
                            return Err("unexpected frame layout".into());
                        };
                        let (win_w, win_h) = window.size();
                        let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
                        if subtitles_enabled
                            && !subtitles.is_empty()
                            && pixels.len() >= (vw * vh) as usize
                        {
                            subtitles.resize(vw, vh);
                            subtitles.blend(&mut pixels, vw as usize, vh as usize, pts);
                        }
                        last_video = pixels;
                        clock.seek(pts as f64);
                        if present_frame(
                            window,
                            ui,
                            &last_video,
                            ctl,
                            &title,
                            duration_ms,
                            pts,
                            true,
                            true,
                            toast.as_ref().map(|(s, _)| s.as_str()),
                            seq,
                        ) {
                            seq += 1;
                        }
                        last_present = Instant::now();
                    }
                }
                continue;
            }
            if last_present.elapsed() >= Duration::from_millis(100) {
                let pos = clock.media_time_ms() as u64;
                if present_frame(
                    window,
                    ui,
                    &last_video,
                    ctl,
                    &title,
                    duration_ms,
                    pos,
                    true,
                    true,
                    toast.as_ref().map(|(s, _)| s.as_str()),
                    seq,
                ) {
                    seq += 1;
                }
                last_present = Instant::now();
            } else {
                thread::sleep(Duration::from_millis(10));
            }
            continue;
        }
        if audio_paused {
            audio_paused = false;
        }

        let pos = clock.media_time_ms();
        // A-B repeat: jump back to A when the playhead reaches B.
        if let Some((a, Some(b))) = ab_repeat {
            if pos >= b as f64 {
                seek_to(a, &mut clock, &mut pending, &mut video, &audio);
                toast = Some((
                    format!(
                        "A-B loop {} – {}",
                        crate::ui::format_time(a),
                        crate::ui::format_time(b)
                    ),
                    now + Duration::from_millis(700),
                ));
                continue;
            }
        }
        if duration_ms > 0 && pos >= duration_ms as f64 {
            save_position(db, path, duration_ms, duration_ms);
            return Ok(Outcome::EndOfTrack);
        }
        if last_db_save.elapsed() >= Duration::from_secs(5) {
            save_position(db, path, pos as u64, duration_ms);
            if let Some(db) = db {
                let _ = db.add_watch_seconds(5);
            }
            last_db_save = Instant::now();
        }

        // A resize changes the video rectangle. Wait for it to settle,
        // then restart the decoder at the current position so FFmpeg scales
        // directly to the new size (no per-frame CPU rescale afterwards).
        if let Some(feed) = video.as_mut() {
            let (win_w, win_h) = window.size();
            let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
            let want = (vw.max(2), vh.max(2));
            if want != feed.target {
                let since = *size_change_since.get_or_insert(now);
                if now.duration_since(since) >= Duration::from_millis(120) {
                    feed.set_target(want, clock.media_time_ms() as u64);
                    pending = None;
                    last_video.clear();
                    size_change_since = None;
                }
            } else {
                size_change_since = None;
            }
        }

        match video.as_mut() {
            Some(feed) => {
                if pending.is_none() {
                    match feed.recv_timeout(Duration::from_millis(2)) {
                        Ok(FeedMsg::Frame(frame)) => pending = Some(frame),
                        Ok(FeedMsg::Eof) => return Ok(Outcome::EndOfTrack),
                        Ok(FeedMsg::Error(e)) => {
                            return Err(format!("video decode: {e}"));
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            window.poll();
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Ok(Outcome::EndOfTrack);
                        }
                    }
                }
                let frame = pending.take().expect("just filled");
                let pos_now = clock.media_time_ms();
                // Before the first frame starts the clock, nothing is late:
                // present it immediately and anchor A/V on its timestamp.
                let late = if clock.is_running() {
                    pos_now - frame.pts_ms as f64
                } else {
                    0.0
                };
                let frame_ms = feed.frame_ms();
                if late > (frame_ms * 1.5 + 15.0).max(45.0) {
                    // Too stale to show; drop it and pick up the newest one.
                    stat_drops += 1;
                    continue;
                }
                // Start composing a little before the frame is due: the
                // FIFO swap chain shows it on the next vblank, and composing
                // after the deadline would push every frame one vblank later
                // until the clock overtakes it (the old judder).
                if late < -20.0 {
                    pending = Some(frame);
                    window.poll();
                    let wait = -late - 17.0;
                    if wait > 1.5 {
                        thread::sleep(Duration::from_millis((wait - 1.0).max(1.0) as u64));
                    } else {
                        thread::yield_now();
                    }
                    continue;
                }
                let pts = frame.pts_ms;
                let FrameData::Bgra32(mut pixels) = frame.data else {
                    return Err("unexpected frame layout".into());
                };
                let (win_w, win_h) = window.size();
                let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
                if subtitles_enabled && !subtitles.is_empty() && pixels.len() >= (vw * vh) as usize
                {
                    subtitles.resize(vw, vh);
                    subtitles.blend(&mut pixels, vw as usize, vh as usize, pts);
                }
                last_video = pixels;
                if !clock.is_running() {
                    // First picture: start the master clock here and let the
                    // gated audio thread begin at the same instant.
                    clock.start_at(pts as f64);
                    if let Some(a) = &audio {
                        a.open_gate();
                    }
                }
                let show_title =
                    ctl.paused || now.duration_since(track_start) < Duration::from_secs(2);
                let compose_at = Instant::now();
                if present_frame(
                    window,
                    ui,
                    &last_video,
                    ctl,
                    &title,
                    duration_ms,
                    pts,
                    false,
                    show_title,
                    toast.as_ref().map(|(s, _)| s.as_str()),
                    seq,
                ) {
                    seq += 1;
                    last_present = Instant::now();
                    stat_frames += 1;
                }
                stat_compose_ms += compose_at.elapsed().as_secs_f64() * 1000.0;
            }
            None => {
                // Audio-only media: keep the window responsive with a
                // static card. Re-present periodically so subtitles/lyrics
                // advance and a late scale-factor resize cannot leave the
                // GPU surface cleared.
                let (win_w, win_h) = window.size();
                let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
                if !shown_placeholder {
                    last_video = vec![0x00141414u32; (vw * vh) as usize];
                    shown_placeholder = true;
                }
                if last_present.elapsed() >= Duration::from_millis(250) {
                    let mut pixels = vec![0x00141414u32; (vw * vh) as usize];
                    if subtitles_enabled && !subtitles.is_empty() {
                        subtitles.resize(vw, vh);
                        subtitles.blend(&mut pixels, vw as usize, vh as usize, pos as u64);
                    }
                    last_video = pixels;
                    if present_frame(
                        window,
                        ui,
                        &last_video,
                        ctl,
                        &title,
                        duration_ms,
                        pos as u64,
                        false,
                        true,
                        toast.as_ref().map(|(s, _)| s.as_str()),
                        seq,
                    ) {
                        seq += 1;
                    }
                    last_present = Instant::now();
                }
                window.poll();
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Persist the current position (ignored for streams and when MediaDB is
/// unavailable).
fn save_position(db: Option<&pot_db::MediaDb>, path: &str, position_ms: u64, duration_ms: u64) {
    if crate::stream::is_url(path) {
        return;
    }
    if let Some(db) = db {
        let _ = db.save_resume(path, position_ms, duration_ms);
    }
}

/// Compose one frame (video -> skin -> OSD) and show it.
#[allow(clippy::too_many_arguments)]
fn present_frame(
    window: &mut WindowSink,
    ui: &mut Ui,
    video: &[u32],
    ctl: &Controls,
    title: &str,
    duration_ms: u64,
    position_ms: u64,
    paused: bool,
    show_title: bool,
    toast: Option<&str>,
    seq: u64,
) -> bool {
    let (win_w, win_h) = window.size();
    let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
    let need = (vw as usize) * (vh as usize);
    let black;
    let src: &[u32] = if video.len() == need {
        video
    } else {
        black = vec![0u32; need];
        &black
    };
    let state = SkinState {
        position: if duration_ms > 0 {
            (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        },
        volume: ctl.volume as f32 / 100.0,
        muted: ctl.muted,
        playing: !paused,
        // Old FFmpeg engine plays local files only: fully buffered.
        buffered: vec![(0.0, 1.0)],
    };
    ui.set_title(title);
    let mut frame = ui.compose(src, &state, win_w as u32, win_h as u32);
    let video_rect = ui.video_rect(win_w as u32, win_h as u32);
    if ui.has_skin_labels() {
        ui.draw_skin_labels(
            &mut frame,
            win_w as u32,
            win_h as u32,
            position_ms,
            duration_ms,
            !paused,
        );
    }
    draw_overlay(
        &mut frame,
        win_w as u32,
        win_h as u32,
        &Overlay {
            position_ms,
            duration_ms,
            speed: ctl.speed,
            title: if ui.is_native() { "" } else { title },
            show_title,
            show_time: !ui.has_skin_labels(),
            toast,
            video: SkinRect {
                x: video_rect.x,
                y: video_rect.y,
                w: video_rect.w,
                h: video_rect.h,
            },
        },
    );
    let presented = PresentedFrame {
        width: win_w as u32,
        height: win_h as u32,
        pixels: frame,
        pts_ms: position_ms,
        seq,
    };
    window.present(presented)
}

/// One selectable subtitle source: an external file or an embedded stream.
#[derive(Clone, Debug)]
enum SubtitleSource {
    File(PathBuf),
    Embedded(usize),
}

#[derive(Clone, Debug)]
struct SubtitleEntry {
    label: String,
    source: SubtitleSource,
}

/// True when a codec can be converted to ASS for libass. Bitmap tracks
/// (PGS/DVD) are skipped so automatic selection never picks a dead track.
fn is_text_subtitle(codec: &str) -> bool {
    let c = codec.to_ascii_lowercase();
    c.contains("subrip")
        || c.contains("ass")
        || c.contains("ssa")
        || c.contains("mov_text")
        || c.contains("webvtt")
        || c.contains("text")
        || c == "srt"
}

fn subtitle_label(index: usize, track: &pot_media::info::SubtitleTrack) -> String {
    format!(
        "Track {} ({}{})",
        index + 1,
        track.codec,
        track
            .language
            .as_deref()
            .map(|l| format!(", {l}"))
            .unwrap_or_default()
    )
}

/// Build the full subtitle list PotMPV would show for a file: the
/// explicit `--sub`, the requested embedded track, every sidecar, then
/// automatically selected text tracks. `C` walks this list.
fn subtitle_entries(
    path: &str,
    opts: &Options,
    tracks: &[pot_media::info::SubtitleTrack],
) -> Vec<SubtitleEntry> {
    let media = Path::new(path);
    let mut out: Vec<SubtitleEntry> = Vec::new();
    if let Some(explicit) = &opts.sub_path {
        out.push(SubtitleEntry {
            label: explicit
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| explicit.display().to_string()),
            source: SubtitleSource::File(explicit.clone()),
        });
    }
    if let Some(index) = opts.sub_track {
        if let Some(track) = tracks.get(index) {
            out.push(SubtitleEntry {
                label: subtitle_label(index, track),
                source: SubtitleSource::Embedded(index),
            });
        }
    }
    for sidecar in find_sidecars(media) {
        if opts
            .sub_path
            .as_ref()
            .map_or(false, |explicit| explicit == &sidecar)
        {
            continue;
        }
        out.push(SubtitleEntry {
            label: sidecar
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| sidecar.display().to_string()),
            source: SubtitleSource::File(sidecar),
        });
    }
    if opts.sub_auto {
        for (index, track) in tracks.iter().enumerate() {
            if !is_text_subtitle(&track.codec) || opts.sub_track == Some(index) {
                continue;
            }
            out.push(SubtitleEntry {
                label: subtitle_label(index, track),
                source: SubtitleSource::Embedded(index),
            });
        }
    }
    out
}

/// Pick the source PotMPV would auto-select: explicit file, explicit
/// embedded track, first sidecar, then the first embedded text track.
fn initial_subtitle_index(entries: &[SubtitleEntry], opts: &Options) -> Option<usize> {
    if opts.no_sub || entries.is_empty() {
        return None;
    }
    if opts.sub_path.is_some() {
        return Some(0);
    }
    if let Some(wanted) = opts.sub_track {
        if let Some(i) = entries
            .iter()
            .position(|e| matches!(e.source, SubtitleSource::Embedded(index) if index == wanted))
        {
            return Some(i);
        }
    }
    if let Some(i) = entries
        .iter()
        .position(|e| matches!(e.source, SubtitleSource::File(_)))
    {
        return Some(i);
    }
    Some(0)
}

fn load_subtitle_entry(
    entry: &SubtitleEntry,
    media: &Path,
    opts: &Options,
) -> Result<Subtitles, String> {
    let mut subs = match &entry.source {
        SubtitleSource::File(path) => Subtitles::load(path)?,
        SubtitleSource::Embedded(index) => {
            let tmp = extract_embedded(media, *index)?;
            Subtitles::load_extracted(&tmp)?
        }
    };
    subs.set_delay_ms(opts.sub_delay_ms);
    subs.set_style(opts.sub_scale / 100.0, opts.sub_bottom / 100.0);
    Ok(subs)
}

/// Build the ffmpeg filter chain for PotMPV-style picture adjustments.
fn video_filters(opts: &Options) -> String {
    let mut filters: Vec<String> = Vec::new();
    if opts.deinterlace {
        filters.push("yadif".to_string());
    }
    let eq = (opts.brightness.abs() > 0.001
        || (opts.contrast - 1.0).abs() > 0.001
        || (opts.saturation - 1.0).abs() > 0.001
        || (opts.gamma - 1.0).abs() > 0.001)
        .then(|| {
            format!(
                "eq=brightness={:.3}:contrast={:.3}:saturation={:.3}:gamma={:.3}",
                opts.brightness, opts.contrast, opts.saturation, opts.gamma
            )
        });
    if let Some(eq) = eq {
        filters.push(eq);
    }
    match opts.rotate {
        90 => filters.push("transpose=1".to_string()),
        180 => filters.push("transpose=1,transpose=1".to_string()),
        270 => filters.push("transpose=2".to_string()),
        _ => {}
    }
    match opts.flip.as_str() {
        "h" => filters.push("hflip".to_string()),
        "v" => filters.push("vflip".to_string()),
        "both" => filters.push("hflip,vflip".to_string()),
        _ => {}
    }
    filters.join(",")
}

fn set_speed(ctl: &mut Controls, clock: &mut MasterClock, audio: &Option<AudioThread>, speed: f64) {
    ctl.speed = speed.clamp(0.25, 4.0);
    clock.set_rate(ctl.speed);
    if let Some(a) = audio {
        a.set_speed(ctl.speed);
    }
}

/// A decoded frame waiting in the feed queue. Errors travel in-band so a
/// failed FFmpeg launch (missing binary, bad codec, lost stream) surfaces on
/// the player thread instead of looking like end-of-file.
enum FeedMsg {
    Frame(VideoFrame),
    Eof,
    Error(String),
}

/// Number of decoded frames kept ahead of the clock. Six frames at 60 fps is
/// 100 ms of slack — enough to absorb a scheduling hiccup without the
/// half-second latency a larger queue would add.
const FEED_DEPTH: usize = 6;

/// Decode-ahead video feed.
///
/// One thread owns the FFmpeg process, reads fully converted BGRA frames and
/// pushes them into a bounded queue. The player thread only pops frames,
/// overlays subtitles/OSD and presents. Seeking and window resizes tear down
/// the old process and start a new one at the requested timestamp; that is
/// the same "flush decoder, restart at keyframe" path PotMPV uses.
struct VideoFeed {
    rx: mpsc::Receiver<FeedMsg>,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
    path: PathBuf,
    hw: String,
    raw_filters: String,
    filter: String,
    source: (u32, u32),
    mode: AspectMode,
    target: (u32, u32),
    fps: f64,
}

impl VideoFeed {
    fn open(
        path: &Path,
        hw: &str,
        raw_filters: &str,
        source: (u32, u32),
        mode: AspectMode,
        target: (u32, u32),
        start_ms: u64,
        fps: f64,
    ) -> Self {
        let filter = aspect_filter_chain(raw_filters, source, target, mode);
        let (rx, stop, join) = Self::spawn(path, hw, &filter, target, start_ms);
        Self {
            rx,
            stop,
            join: Some(join),
            path: path.to_path_buf(),
            hw: hw.to_string(),
            raw_filters: raw_filters.to_string(),
            filter,
            source,
            mode,
            target,
            fps: fps.max(1.0),
        }
    }

    fn spawn(
        path: &Path,
        hw: &str,
        filter: &str,
        target: (u32, u32),
        start_ms: u64,
    ) -> (mpsc::Receiver<FeedMsg>, Arc<AtomicBool>, JoinHandle<()>) {
        let (tx, rx) = mpsc::sync_channel(FEED_DEPTH);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let path = path.to_path_buf();
        let hw = hw.to_string();
        let filter = filter.to_string();
        let join = thread::Builder::new()
            .name("pot-decode".into())
            .spawn(move || {
                let mut src =
                    match ScaledVideo::open(&path, &hw, 0, &filter, start_ms, target.0, target.1) {
                        Ok(src) => src,
                        Err(e) => {
                            let _ = tx.send(FeedMsg::Error(e.to_string()));
                            return;
                        }
                    };
                loop {
                    if stop_thread.load(Ordering::Relaxed) {
                        break;
                    }
                    match src.next_frame() {
                        Ok(Some(frame)) => {
                            if tx.send(FeedMsg::Frame(frame)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = tx.send(FeedMsg::Eof);
                            break;
                        }
                        Err(e) => {
                            let _ = tx.send(FeedMsg::Error(e.to_string()));
                            break;
                        }
                    }
                }
            })
            .expect("spawn decode thread");
        (rx, stop, join)
    }

    /// Stop the decoder and unblock it if it is waiting on a full queue.
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let (tx, rx) = mpsc::sync_channel(0);
        drop(tx);
        let old = std::mem::replace(&mut self.rx, rx);
        drop(old);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }

    fn restart(&mut self, start_ms: u64) {
        self.shutdown();
        let (rx, stop, join) =
            Self::spawn(&self.path, &self.hw, &self.filter, self.target, start_ms);
        self.rx = rx;
        self.stop = stop;
        self.join = Some(join);
    }

    fn seek(&mut self, ms: u64) {
        self.restart(ms);
    }

    /// Reconfigure for a new video-rectangle size, resuming at `pos_ms`.
    fn set_target(&mut self, target: (u32, u32), pos_ms: u64) {
        if target == self.target {
            return;
        }
        self.target = target;
        self.filter = aspect_filter_chain(&self.raw_filters, self.source, target, self.mode);
        self.restart(pos_ms);
    }

    fn recv_timeout(&self, wait: Duration) -> Result<FeedMsg, mpsc::RecvTimeoutError> {
        self.rx.recv_timeout(wait)
    }

    fn frame_ms(&self) -> f64 {
        1000.0 / self.fps
    }
}

impl Drop for VideoFeed {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Dimensions after the user's rotate filter (a quarter turn swaps them).
fn rotated_dims((w, h): (u32, u32), filters: &str) -> (u32, u32) {
    let compact: String = filters.chars().filter(|c| !c.is_whitespace()).collect();
    let turns = compact.matches("transpose=1").count() + compact.matches("transpose=2").count();
    if turns % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    }
}

/// Build the FFmpeg filter chain that ends in exactly `target` BGRA pixels.
///
/// Scaling, aspect handling, padding/cropping and YUV->RGB all happen inside
/// libavfilter (swscale), the same library PotMPV's decoder DLL calls.
/// The player only uploads the resulting words to the GPU.
fn aspect_filter_chain(
    raw_filters: &str,
    source: (u32, u32),
    target: (u32, u32),
    mode: AspectMode,
) -> String {
    let rw = target.0.max(2);
    let rh = target.1.max(2);
    let scale = match mode {
        AspectMode::Fit => format!(
            "scale={rw}:{rh}:flags=bilinear+accurate_rnd:force_original_aspect_ratio=decrease,\
             pad={rw}:{rh}:(ow-iw)/2:(oh-ih)/2:color=black"
        ),
        AspectMode::Crop => format!(
            "scale={rw}:{rh}:flags=bilinear+accurate_rnd:force_original_aspect_ratio=increase,\
             crop={rw}:{rh}"
        ),
        AspectMode::Stretch => format!("scale={rw}:{rh}:flags=bilinear+accurate_rnd"),
        AspectMode::Keep16x9 => {
            // Fit the picture inside a 16:9 box, then letterbox that box in
            // the real video rectangle.
            let (cw, ch) = if rw as f64 / rh as f64 > 16.0 / 9.0 {
                (((rh as f64 * 16.0 / 9.0) as u32).max(2), rh)
            } else {
                (rw, ((rw as f64 * 9.0 / 16.0) as u32).max(2))
            };
            let _ = source;
            format!(
                "scale={cw}:{ch}:flags=bilinear+accurate_rnd:force_original_aspect_ratio=decrease,\
                 pad={cw}:{ch}:(ow-iw)/2:(oh-ih)/2:color=black,\
                 pad={rw}:{rh}:(ow-iw)/2:(oh-ih)/2:color=black"
            )
        }
    };
    let mut chain = if raw_filters.is_empty() {
        scale
    } else {
        format!("{raw_filters},{scale}")
    };
    chain.push_str(",setsar=1,format=bgra");
    chain
}

fn seek_to(
    target_ms: u64,
    clock: &mut MasterClock,
    pending: &mut Option<VideoFrame>,
    video: &mut Option<VideoFeed>,
    audio: &Option<AudioThread>,
) {
    clock.seek(target_ms as f64);
    *pending = None;
    if let Some(v) = video {
        v.seek(target_ms);
    }
    if let Some(a) = audio {
        a.seek(target_ms);
    }
}

/// Borderless-window resize hit zones. Returns the edge under `(x, y)`.
fn resize_edge(x: f64, y: f64, width: usize, height: usize) -> Option<pot_gui::window::ResizeEdge> {
    use pot_gui::window::ResizeEdge::*;
    let w = width as f64;
    let h = height as f64;
    if w < 48.0 || h < 48.0 {
        return None;
    }
    let m = 8.0;
    let left = x < m;
    let right = x >= w - m;
    let top = y < m;
    let bottom = y >= h - m;
    match (left, right, top, bottom) {
        (true, _, true, _) => Some(NW),
        (_, true, true, _) => Some(NE),
        (true, _, _, true) => Some(SW),
        (_, true, _, true) => Some(SE),
        (true, _, _, _) => Some(W),
        (_, true, _, _) => Some(E),
        (_, _, true, _) => Some(N),
        (_, _, _, true) => Some(S),
        _ => None,
    }
}

/// Where PotMPV-style screenshots go: `POT_SCREENSHOT_DIR`, then the
/// user's Pictures folder, then the working directory.
fn screenshot_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("POT_SCREENSHOT_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = std::env::var_os("XDG_PICTURES_DIR") {
        return PathBuf::from(dir).join("PotMPV");
    }
    if let Some(home) = std::env::var_os("HOME") {
        let pictures = PathBuf::from(home).join("Pictures");
        if pictures.is_dir() {
            return pictures.join("PotMPV");
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Save the last presented frame (video + OSD + subtitles) as a PNG.
fn save_screenshot(window: &WindowSink) -> Result<PathBuf, String> {
    let (w, h) = window.size();
    let px = window
        .pixels()
        .ok_or_else(|| "no frame has been presented yet".to_string())?;
    let dir = screenshot_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("PotMPV_{stamp}.png"));
    let mut rgb = Vec::with_capacity(w * h * 3);
    for &p in px.iter().take(w * h) {
        rgb.push(((p >> 16) & 0xff) as u8);
        rgb.push(((p >> 8) & 0xff) as u8);
        rgb.push((p & 0xff) as u8);
    }
    image::save_buffer(&path, &rgb, w as u32, h as u32, image::ColorType::Rgb8)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------

struct AudioCtl {
    stop: AtomicBool,
    paused: AtomicBool,
    /// Closed until the first video frame is ready, so sound and picture
    /// start on the same clock tick instead of audio running ahead.
    gate: AtomicBool,
    volume: AtomicI32,
    muted: AtomicBool,
    speed: Mutex<f64>,
    seek_req: Mutex<Option<u64>>,
}

struct AudioThread {
    ctl: Arc<AudioCtl>,
    join: Option<JoinHandle<()>>,
}

impl AudioThread {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        path: &Path,
        track_index: usize,
        speed: f64,
        volume: i32,
        muted: bool,
        device: Option<String>,
        hw: String,
    ) -> Self {
        let ctl = Arc::new(AudioCtl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            gate: AtomicBool::new(false),
            volume: AtomicI32::new(volume),
            muted: AtomicBool::new(muted),
            speed: Mutex::new(speed),
            seek_req: Mutex::new(None),
        });
        let thread_ctl = Arc::clone(&ctl);
        let path = path.to_path_buf();
        let join = thread::spawn(move || {
            audio_loop(
                path,
                track_index,
                speed,
                volume,
                muted,
                device,
                hw,
                thread_ctl,
            )
        });
        Self {
            ctl,
            join: Some(join),
        }
    }

    fn seek(&self, ms: u64) {
        if let Ok(mut slot) = self.ctl.seek_req.lock() {
            *slot = Some(ms);
        }
    }

    fn set_paused(&self, paused: bool) {
        self.ctl.paused.store(paused, Ordering::Relaxed);
    }

    /// Let the audio thread start writing to the device.
    fn open_gate(&self) {
        self.ctl.gate.store(true, Ordering::Relaxed);
    }

    fn set_volume(&self, volume: i32) {
        self.ctl.volume.store(volume, Ordering::Relaxed);
    }

    fn set_muted(&self, muted: bool) {
        self.ctl.muted.store(muted, Ordering::Relaxed);
    }

    fn set_speed(&self, speed: f64) {
        if let Ok(mut s) = self.ctl.speed.lock() {
            *s = speed;
        }
    }
}

impl Drop for AudioThread {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn audio_loop(
    path: PathBuf,
    map_index: usize,
    speed: f64,
    volume: i32,
    muted: bool,
    device: Option<String>,
    hw: String,
    ctl: Arc<AudioCtl>,
) {
    // Open the device first so the decoder can match its exact rate and
    // channel count. If no device exists (headless box), keep the timing
    // path alive with the null renderer instead of failing playback.
    let (mut sink, is_null): (Box<dyn AudioSink>, bool) =
        match CpalSink::open(device.as_deref(), 48_000, 2) {
            Ok(s) => (Box::new(s), false),
            Err(e) => {
                eprintln!("pot: audio output unavailable ({e}); playing silently");
                (Box::new(NullSink::new(48_000, 2)), true)
            }
        };
    let sink_info = sink.info().clone();
    let rate = sink_info.sample_rate.max(1);
    let channels = sink_info.channels.max(1);

    // The decoder below is forced to exactly this format, so tell the sink
    // not to resample a second time (double conversion changes pitch/speed).
    sink.set_source_format(rate, channels);

    let mut src = match FfmpegAudio::open_for_device(&path, &hw, map_index, speed, rate, channels) {
        Ok(s) => s,
        Err(e) if hw != "auto" && hw != "none" => {
            eprintln!("pot: {hw} audio decode unavailable ({e}); using software decode");
            match FfmpegAudio::open_for_device(&path, "none", map_index, speed, rate, channels) {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("pot: audio decoder unavailable: {e}");
                    return;
                }
            }
        }
        Err(e) => {
            eprintln!("pot: audio decoder unavailable: {e}");
            return;
        }
    };
    let mut last_speed = speed;
    let _ = (volume, muted); // initial values are already in the atomics

    // Keep roughly this much audio queued in front of the device. The ring
    // itself holds 500 ms, so a late wake-up never forces a dropped block.
    let high_water = (rate as usize * 150 / 1000).max(1024);
    // A block partially written when pause/seek interrupts us; it must be
    // resumed rather than thrown away, or audio would click/gap.
    let mut pending: Option<AudioBlock> = None;

    loop {
        if ctl.stop.load(Ordering::Relaxed) {
            break;
        }
        if let Ok(mut slot) = ctl.seek_req.lock() {
            if let Some(ms) = slot.take() {
                let _ = src.seek_ms(ms);
                sink.flush();
                pending = None;
            }
        }
        let speed_now = ctl.speed.lock().map(|s| *s).unwrap_or(last_speed);
        if (speed_now - last_speed).abs() > 1e-3 {
            let _ = src.set_speed(speed_now);
            sink.flush();
            pending = None;
            last_speed = speed_now;
        }

        let paused = ctl.paused.load(Ordering::Relaxed);
        sink.set_paused(paused);
        if paused || !ctl.gate.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(5));
            continue;
        }

        let gain = if ctl.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            ctl.volume.load(Ordering::Relaxed).clamp(0, 100) as f32 / 100.0
        };

        let mut block = match pending.take() {
            Some(b) => b,
            None => match src.next_block() {
                Ok(Some(b)) => b,
                Ok(None) => {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
                Err(_) => {
                    thread::sleep(Duration::from_millis(20));
                    continue;
                }
            },
        };

        if (gain - 1.0).abs() > 1e-3 {
            for s in &mut block.samples {
                *s = (*s * gain).clamp(-1.0, 1.0);
            }
        }

        if is_null {
            // The null sink drains instantly; sleep for the block's real
            // duration so the decoder does not spin a core.
            let frames = block.frames();
            sink.write(&block.samples);
            let ms = frames as f64 * 1000.0 / block.sample_rate as f64;
            thread::sleep(Duration::from_millis(ms.min(200.0) as u64));
            continue;
        }

        // Real device: never decode ahead of the ring. This is the fix for
        // the old "audio runs at several x" bug — the old loop compared the
        // queue against the ring's own capacity, so the condition was never
        // true and ffmpeg raced to EOF, dropping everything that did not fit.
        let mut offset = 0usize;
        while offset < block.samples.len() {
            if ctl.stop.load(Ordering::Relaxed)
                || ctl.paused.load(Ordering::Relaxed)
                || ctl.seek_req.lock().map(|s| s.is_some()).unwrap_or(false)
            {
                break;
            }
            if sink.queued_frames() > high_water {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            let written = sink.write(&block.samples[offset..]);
            if written == 0 {
                thread::sleep(Duration::from_millis(2));
                continue;
            }
            offset += written * channels as usize;
        }
        if offset < block.samples.len() {
            block.samples.drain(..offset);
            pending = Some(block);
        }
    }
    sink.stop();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_chain_letterboxes_inside_the_rect() {
        let chain = aspect_filter_chain("", (1920, 800), (1280, 720), AspectMode::Fit);
        assert!(chain.contains("scale=1280:720"), "{chain}");
        assert!(
            chain.contains("force_original_aspect_ratio=decrease"),
            "{chain}"
        );
        assert!(chain.contains("pad=1280:720"), "{chain}");
        assert!(chain.ends_with("format=bgra"), "{chain}");
    }

    #[test]
    fn crop_chain_fills_the_rect() {
        let chain = aspect_filter_chain("yadif", (1920, 800), (1280, 720), AspectMode::Crop);
        assert!(chain.starts_with("yadif,"), "{chain}");
        assert!(
            chain.contains("force_original_aspect_ratio=increase"),
            "{chain}"
        );
        assert!(chain.contains("crop=1280:720"), "{chain}");
    }

    #[test]
    fn keep_16x9_adds_a_second_pad() {
        let chain = aspect_filter_chain("", (4, 3), (1000, 1000), AspectMode::Keep16x9);
        assert_eq!(chain.matches("pad=").count(), 2, "{chain}");
    }

    #[test]
    fn rotate_swaps_source_dimensions() {
        assert_eq!(rotated_dims((1920, 1080), "transpose=1"), (1080, 1920));
        assert_eq!(
            rotated_dims((1920, 1080), "transpose=1,transpose=1"),
            (1920, 1080)
        );
        assert_eq!(
            rotated_dims((1920, 1080), "yadif,eq=contrast=1.1"),
            (1920, 1080)
        );
    }

    #[test]
    fn bgra_words_keep_rgb_order() {
        // FFmpeg bgra bytes B,G,R,A become 0xAARRGGBB in a little-endian u32,
        // which is exactly the packed layout the skin blitter expects.
        let bytes = [0x33u8, 0x22, 0x11, 0xff];
        let word = u32::from_le_bytes(bytes);
        assert_eq!(word & 0x00ff_ffff, 0x0011_2233);
    }
}
