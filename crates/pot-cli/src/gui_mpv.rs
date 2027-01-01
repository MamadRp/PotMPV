//! Windowed playback through libmpv.
//!
//! The skinned frame stays a normal winit/wgpu window; the picture lives in
//! a native X11 child window that libmpv draws into with its Vulkan output.
//! This mirrors PotMPV's own structure (skin frame + native video
//! surface) and keeps decoding, A/V sync, subtitles and GPU presentation in
//! FFmpeg/libmpv instead of a hand-written pipeline.
//!
//! The skin chrome is composed only when it changes (10 Hz), never per video
//! frame, so the 60 fps surface is not coupled to the UI.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pot_core::commands::Command;
use pot_gui::bindings::{key_to_command, Key};
use pot_gui::sink::{FrameSink, PresentedFrame};
use pot_gui::window::{MouseKind, ResizeEdge, WindowSink};
use pot_skin::{Rect as SkinRect, SkinHit, SkinState};

use crate::gui_play::{Controls, Options, Repeat};
use crate::menu::{Menu, MenuAction, MenuChoice, MenuState};
use crate::mpv::{Mpv, MpvEvent};
use crate::panels::PlaylistHit;
use crate::ui::{self, draw_overlay, DownloadView, Overlay, PanelHit, PanelKind, Ui};

/// X11 id of the player window; external dialogs attach to it so the
/// window manager keeps them in front instead of opening behind the
/// player (which made menu clicks look like they did nothing).
static DIALOG_PARENT: AtomicU64 = AtomicU64::new(0);

/// Stream URL -> (original link, exact file title), so the Save button
/// downloads the real source under its real name.
fn save_sources() -> &'static std::sync::Mutex<std::collections::HashMap<String, (String, String)>>
{
    static MAP: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (String, String)>>,
    > = std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn download_views(downloads: &[crate::stream::SharedDownload]) -> Vec<DownloadView> {
    downloads
        .iter()
        .filter_map(|dl| {
            dl.lock().ok().map(|st| DownloadView {
                title: if st.title.is_empty() {
                    crate::stream::display_name(&st.url)
                } else {
                    st.title.clone()
                },
                percent: st.percent,
                speed: st.speed.clone(),
                eta: st.eta.clone(),
                dir: st.dir.clone(),
                file: st.file.clone(),
                error: st.error.clone(),
                finished: st.finished,
            })
        })
        .collect()
}

pub fn global_downloads() -> &'static std::sync::Mutex<Vec<crate::stream::SharedDownload>> {
    static DL: std::sync::OnceLock<std::sync::Mutex<Vec<crate::stream::SharedDownload>>> =
        std::sync::OnceLock::new();
    DL.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}
pub fn add_global_download(dl: crate::stream::SharedDownload) {
    if let Ok(mut v) = global_downloads().lock() {
        v.push(dl);
    }
}
pub fn refresh_downloads_panel(ui: &mut Ui) {
    if let Ok(v) = global_downloads().lock() {
        ui.set_downloads(download_views(&v));
    }
}
pub fn clipboard_text() -> Option<String> {
    // Gtk clipboard via python3-gi (present on Mint/Ubuntu); typing also works.
    let script="import gi;gi.require_version('Gtk','3.0');from gi.repository import Gtk,Gdk;c=Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD);t=c.wait_for_text();print(t or '',end='')";
    let out = std::process::Command::new("python3")
        .args(["-c", script])
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}
/// Ctrl+V paste-to-play: the clipboard as a playable URL/file, if it
/// holds one. Non-media clipboard text returns None (ignored quietly).
pub fn clipboard_media() -> Option<String> {
    clipboard_text().and_then(|t| crate::stream::clipboard_media(&t))
}

pub fn start_panel_download(url: &str) -> Result<String, String> {
    let url = crate::stream::normalize_url(url.trim());
    if url.is_empty() {
        return Err("Paste a link first".into());
    }
    let dir = crate::stream::save_dir();
    add_global_download(crate::stream::start_download(&url, &dir));
    Ok(format!("Downloading to {}", dir.display()))
}

pub fn take_pending_link() -> Option<String> {
    pending_link().lock().unwrap().take()
}
fn pending_link() -> &'static std::sync::Mutex<Option<String>> {
    static P: std::sync::OnceLock<std::sync::Mutex<Option<String>>> = std::sync::OnceLock::new();
    P.get_or_init(|| std::sync::Mutex::new(None))
}
pub fn panel_tick(ui: &mut Ui) {
    if ui.panel_kind() == PanelKind::Downloads {
        refresh_downloads_panel(ui);
    }
}
pub fn panel_primary(ui: &mut Ui) -> Option<String> {
    match ui.panel_kind() {
        PanelKind::Downloads => {
            let url = ui.panel_input().to_string();
            match start_panel_download(&url) {
                Ok(msg) => {
                    ui.panel_input_clear();
                    refresh_downloads_panel(ui);
                    Some(msg)
                }
                Err(e) => Some(e),
            }
        }
        PanelKind::OpenUrl => {
            let url = crate::stream::normalize_url(ui.panel_input());
            if crate::stream::is_url(&url) {
                *pending_link().lock().unwrap() = Some(url);
                ui.close_panel();
                None
            } else {
                Some("Paste a full link first".into())
            }
        }
        PanelKind::None => None,
    }
}
pub fn handle_panel_hit(ui: &mut Ui, hit: PanelHit) -> Option<String> {
    match hit {
        PanelHit::Close => {
            ui.close_panel();
            None
        }
        PanelHit::Paste => match clipboard_text() {
            Some(t) => {
                ui.panel_input_set(&t);
                None
            }
            None => Some("Clipboard is empty".into()),
        },
        PanelHit::Primary => panel_primary(ui),
        PanelHit::OpenFolder(i) => {
            let dir = global_downloads()
                .lock()
                .ok()
                .and_then(|v| {
                    v.get(i).and_then(|dl| {
                        dl.lock().ok().map(|st| {
                            st.file
                                .as_ref()
                                .and_then(|f| {
                                    std::path::Path::new(f)
                                        .parent()
                                        .map(|p| p.display().to_string())
                                })
                                .unwrap_or_else(|| st.dir.clone())
                        })
                    })
                })
                .unwrap_or_else(|| crate::stream::save_dir().display().to_string());
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
            None
        }
        PanelHit::Consumed => None,
    }
}
pub fn panel_key(ui: &mut Ui, key: Key) -> Option<String> {
    match key {
        Key::Escape => {
            ui.close_panel();
            None
        }
        Key::Backspace => {
            ui.panel_input_backspace();
            None
        }
        Key::Enter => panel_primary(ui),
        Key::Paste => handle_panel_hit(ui, PanelHit::Paste),
        Key::Space => {
            ui.panel_input_push(' ');
            None
        }
        Key::Char(c) => {
            ui.panel_input_push(c);
            None
        }
        _ => None,
    }
}

fn sync_downloads(ui: &Ui, overlay: &mut Option<pot_gui::x11::OverlayWindow>) {
    match ui.panel_pixels() {
        Some((pixels, rect)) => {
            if let Some(o) = overlay.as_mut() {
                o.set_rect(rect.x, rect.y, rect.w, rect.h);
                o.set_visible(true);
                let _ = o.present(&pixels, rect.w, rect.h);
                o.raise();
            }
        }
        None => {
            if let Some(o) = overlay.as_mut() {
                o.set_visible(false);
            }
        }
    }
}

/// Start saving the playing stream into ~/Videos/PotMPV under its
/// exact title. With a real-file cache download running, Save copies
/// that already-downloaded file (waiting for the same download if it
/// is still going) — never a second download. Only the direct-stream
/// fallback path downloads again. Returns false if already saving.
fn start_save(
    source: &str,
    title: &str,
    downloads: &mut Vec<crate::stream::SharedDownload>,
    cache: Option<&crate::stream::CacheStream>,
) -> bool {
    if downloads.iter().any(|dl| {
        dl.lock()
            .map_or(false, |st| st.url == source && !st.finished)
    }) {
        return false;
    }
    let dl = match cache {
        Some(cache) if cache.failed().is_none() => {
            pot_log(&format!(
                "pot: save requested for {title:?}; copying cache file, no re-download"
            ));
            cache.request_save(title)
        }
        _ => {
            let dir = crate::stream::save_dir();
            crate::stream::start_download_named(source, &dir, Some(title))
        }
    };
    downloads.push(dl.clone());
    add_global_download(dl);
    true
}

/// Resize the window for the loaded video: percent of natural size
/// (50/100/150/200) or 0 = fit screen. Aspect of the video area is
/// preserved and the window never exceeds the screen, so the whole
/// picture is visible — no cropping, no half display.
fn resize_window_for_video(
    mpv: &mut Mpv,
    window: &WindowSink,
    ui: &Ui,
    percent: u32,
) -> Option<(u32, u32)> {
    if window.is_fullscreen() {
        return None;
    }
    let vw = mpv
        .get_i64("dwidth")
        .or_else(|| mpv.get_i64("video-params/w"))
        .or_else(|| mpv.get_i64("width"))?;
    let vh = mpv
        .get_i64("dheight")
        .or_else(|| mpv.get_i64("video-params/h"))
        .or_else(|| mpv.get_i64("height"))?;
    if vw <= 0 || vh <= 0 {
        return None;
    }
    let (screen_w, screen_h) = window.monitor_size().unwrap_or((1920, 1080));
    let (win_w, win_h) = window.size();
    let rect = ui.video_rect(win_w as u32, win_h as u32);
    let chrome_h = (win_h as u32).saturating_sub(rect.h.max(1));
    let (w, h) = pot_gui::window::percent_window_size(
        vw as u32,
        vh as u32,
        percent,
        screen_w,
        screen_h,
        chrome_h,
    );
    window.resize_to(w, h);
    pot_log(&format!(
        "pot: window sized {w}x{h} for video {vw}x{vh} ({}% , screen {screen_w}x{screen_h})",
        if percent == 0 { "fit".to_string() } else { percent.to_string() }
    ));
    Some((w, h))
}

pub(crate) fn pot_log(msg: &str) {
    if let Some(home) = std::env::var_os("HOME") {
        let dir = std::path::Path::new(&home).join(".config/pot");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("pot.log"))
        {
            use std::io::Write;
            let _ = writeln!(f, "{msg}");
        }
    }
    eprintln!("{msg}");
}

fn zenity_command() -> std::process::Command {
    let mut cmd = std::process::Command::new("zenity");
    // No --modal: a modal transient of a fullscreen/always-on-top player
    // can end up invisible on Cinnamon; --attach alone keeps it in front.
    let parent = DIALOG_PARENT.load(Ordering::Relaxed);
    if parent != 0 {
        cmd.arg(format!("--attach={parent}"));
    }
    cmd
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    None,
    Next,
    Previous,
    End,
    Quit,
    /// Jump to a specific playlist item (clicked in the playlist panel).
    Play(usize),
    /// Append files chosen in the Open dialog, then start the first one.
    OpenFiles(Vec<String>),
    /// The current file/stream failed to load; message for the user.
    Failed(String),
}

/// Play the playlist through libmpv. Returns `Err` only when the engine
/// cannot be initialised, which lets the caller fall back to the legacy
/// FFmpeg pipeline (`POT_ENGINE=ffmpeg`).
#[allow(clippy::too_many_arguments)]
pub fn run(
    window: &mut WindowSink,
    ui: &mut Ui,
    files: &[String],
    originals: &[String],
    opts: &Options,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    deadline: Option<Instant>,
) -> Result<(), String> {
    let mut files: Vec<String> = files
        .iter()
        .map(|f| crate::stream::normalize_url(f))
        .collect();
    let mut originals: Vec<String> = originals
        .iter()
        .map(|f| crate::stream::normalize_url(f))
        .collect();
    if let Some(id) = window.xlib_window() {
        DIALOG_PARENT.store(id, Ordering::Relaxed);
    }
    let parent = window
        .xlib_window()
        .ok_or_else(|| "engine: window has no X11 handle".to_string())?;
    let mut video = pot_gui::x11::VideoWindow::new(parent).map_err(|e| format!("engine: {e}"))?;
    // Optional sibling surface for the menu; playback still works if the
    // server has no XFixes (the menu is then composed into the frame, but
    // hidden behind the native video child until the window is moved).
    let mut overlay = (
        pot_gui::x11::OverlayWindow::new(parent).ok(),
        pot_gui::x11::OverlayWindow::new(parent).ok(),
        pot_gui::x11::OverlayWindow::new(parent).ok(),
    );
    // The surface must already be visible, correctly sized and mapped
    // before libmpv creates its video output, or it never maps its own
    // Vulkan window inside this child.
    let (win_w, win_h) = window.size();
    ui.video_size(win_w as u32, win_h as u32);
    let rect = ui.video_output_rect(win_w as u32, win_h as u32, false);
    video.set_rect(rect.x, rect.y, rect.w, rect.h);
    video.set_visible(true);
    // Present one skin frame and wait until the frame + video child are
    // actually exposed before libmpv creates its Vulkan/EGL surface.
    // Initialising the VO against an unexposed parent is the black-screen
    // race: audio/position advance, picture stays black until a seek.
    {
        let menu = Menu::default();
        let mut black = Vec::new();
        let mut seq = 0u64;
        let title = files
            .first()
            .map(|f| crate::stream::display_name(f))
            .unwrap_or_default();
        present_ui(
            window,
            ui,
            &mut black,
            ctl,
            0,
            0,
            true,
            &title,
            &mut seq,
            false,
            &menu,
            &[],
        );
    }
    video.wait_viewable(Duration::from_secs(2));
    let mut downloads: Vec<crate::stream::SharedDownload> = global_downloads()
        .lock()
        .map(|v| v.clone())
        .unwrap_or_default();
    let mut mpv = Mpv::new().map_err(|e| format!("engine: {e}"))?;
    configure(&mut mpv, video.id(), opts, ctl).map_err(|e| format!("engine: {e}"))?;
    mpv.initialize().map_err(|e| format!("engine: {e}"))?;
    // Initial volume/mute were applied above with OSD disabled; from here on
    // user actions (volume, seek, speed) get the compact OSD.
    let _ = mpv.set_prop("osd-level", "1");
    video.refresh_input_shape();

    let mut index = 0usize;
    let mut first_track = true;
    let mut quit = false;
    let mut failures = 0usize;
    while !quit && index < files.len() {
        if deadline.map_or(false, |d| Instant::now() >= d) {
            break;
        }
        if !opts.quiet {
            println!("Playing: {}", originals[index]);
        }
        let action = play_track(
            &mut mpv,
            &mut video,
            &mut overlay,
            window,
            ui,
            opts,
            ctl,
            db,
            &mut files,
            &mut originals,
            &mut index,
            first_track,
            deadline,
            &mut downloads,
        )?;
        first_track = false;
        match action {
            Action::Quit => quit = true,
            Action::Failed(message) => {
                failures += 1;
                eprintln!("pot: cannot play {}: {message}", originals[index]);
                if failures >= files.len() || index + 1 >= files.len() {
                    let _ = mpv.command(&["quit"]);
                    return Err(format!("cannot play {}: {message}", originals[index]));
                }
                index += 1;
            }
            Action::Play(next) => {
                failures = 0;
                index = next.min(files.len().saturating_sub(1));
            }
            Action::OpenFiles(list) => {
                failures = 0;
                let start = files.len();
                for path in list {
                    let path = crate::stream::normalize_url(&path);
                    if crate::stream::is_url(&path) {
                        // Page URLs go to the mpv ytdl_hook as-is; direct
                        // media URLs play straight through.
                        files.push(path.clone());
                        originals.push(path);
                    } else if std::path::Path::new(&path).is_file() {
                        files.push(path.clone());
                        originals.push(path);
                    }
                }
                if files.len() > start {
                    index = start;
                }
            }
            Action::Previous => {
                failures = 0;
                index = if index == 0 {
                    files.len() - 1
                } else {
                    index - 1
                };
            }
            Action::Next => {
                failures = 0;
                index = next_index(index, files.len(), ctl.shuffle);
            }
            Action::End => match ctl.repeat {
                Repeat::One => {}
                Repeat::All => index = next_index(index, files.len(), ctl.shuffle),
                Repeat::Off => {
                    if ctl.shuffle && files.len() > 1 {
                        index = next_index(index, files.len(), true);
                    } else {
                        index += 1;
                        if index >= files.len() {
                            quit = true;
                        }
                    }
                }
            },
            Action::None => {}
        }
    }
    let _ = mpv.command(&["quit"]);
    Ok(())
}

/// Options are best-effort: libmpv versions differ in which convenience
/// options they expose. `initialize` reports the ones that are fatal.
fn set_opt(mpv: &mut Mpv, name: &str, value: &str) {
    if let Err(e) = mpv.set_option(name, value) {
        if std::env::var_os("POT_DEBUG_MPV").is_some() {
            eprintln!("pot: {e}");
        }
    }
}

fn configure(mpv: &mut Mpv, wid: u64, opts: &Options, ctl: &Controls) -> Result<(), String> {
    // Native video surface: libmpv draws into the skin's child window.
    set_opt(mpv, "wid", &wid.to_string());
    // `gpu` is the classic vo_gpu; `gpu-next` uses libplacebo and has a
    // different VA-API interop path. `POT_MPV_VO` allows testing both.
    let vo = std::env::var("POT_MPV_VO").unwrap_or_else(|_| "gpu".into());
    set_opt(mpv, "vo", &vo);
    // Vulkan is the only output path that reaches a steady 60 fps on the
    // Intel/Mesa stack here; VA-API zero-copy presentation drops frames.
    let gpu_api = std::env::var("POT_MPV_GPU_API").unwrap_or_else(|_| "vulkan".into());
    set_opt(mpv, "gpu-api", &gpu_api);
    // Override the window-system glue (for example `x11` on a nested X
    // server without DRI3, where mpv's default EGL path cannot present).
    if let Ok(context) = std::env::var("POT_MPV_GPU_CONTEXT") {
        set_opt(mpv, "gpu-context", &context);
    }
    // Mesa's X11 FIFO path drops every frame on a child window here, while
    // mailbox still drops ~20/s. `immediate` is the only measured zero-drop
    // mode for the embedded surface; `POT_MPV_SWAP` can override it on
    // drivers where mailbox/FIFO works (top-level windows do).
    let swap = std::env::var("POT_MPV_SWAP").unwrap_or_else(|_| "immediate".into());
    set_opt(mpv, "vulkan-swap-mode", &swap);
    set_opt(mpv, "opengl-swapinterval", "0");
    // Hardware decode is the PotMPV default. `auto-safe` lets libmpv
    // pick VA-API (the Linux equivalent of DXVA2/D3D11VA) and silently
    // falls back to software when the driver cannot decode the stream.
    let hwdec = std::env::var("POT_MPV_HWDEC").unwrap_or_else(|_| match opts.hw.as_str() {
        "none" => "no".into(),
        "vaapi" => "vaapi".into(),
        _ => "auto-safe".into(),
    });
    set_opt(mpv, "hwdec", &hwdec);
    // Hardware decoders deliver frames in bursts; without a decoded-frame
    // queue the VO occasionally misses a vblank and drops a frame even
    // though the GPU is idle. PotMPV buffers decoded frames the same
    // way. One second is enough to absorb VA-API jitter at 1080p60.
    set_opt(mpv, "vd-queue-enable", "yes");
    set_opt(mpv, "vd-queue-max-secs", "1");
    // PotMPV-style read-ahead. mpv's demuxer cache keeps network and
    // slow-disk playback smooth: 30 s / 256 MiB forward, 64 MiB of history
    // for instant backwards seeks, and pause the stream instead of starving
    // when the cache runs dry. Local files also benefit from the queue.
    set_opt(mpv, "cache", "yes");
    // Whole-file buffering like PotPlayer: the demuxer cache spills to
    // disk under ~/.cache/pot, so a stream can buffer from start to end
    // and already-watched parts are kept instead of sliding away.
    if let Some(home) = std::env::var_os("HOME") {
        let dir = std::path::Path::new(&home).join(".cache").join("pot");
        let _ = std::fs::create_dir_all(&dir);
        set_opt(mpv, "cache-on-disk", "yes");
        set_opt(mpv, "demuxer-cache-dir", &dir.display().to_string());
    }
    apply_cache(mpv, ctl.cache_secs);
    set_opt(mpv, "demuxer-max-back-bytes", "64MiB");
    set_opt(mpv, "cache-pause", "yes");
    set_opt(mpv, "cache-pause-wait", "1");
    set_opt(mpv, "stream-buffer-size", "4MiB");
    set_opt(mpv, "keep-open", "yes");
    set_opt(mpv, "idle", "yes");
    set_opt(mpv, "osc", "no");
    // Start with OSD off so setting the initial volume does not paint a
    // large "Volume 100%" over the first frame; the playback loop enables
    // it once the window is live. The style is a compact PotMPV-like
    // dark box in the top-left corner, not raw white text.
    set_opt(mpv, "osd-level", "0");
    set_opt(mpv, "osd-duration", "1200");
    set_opt(mpv, "osd-font-size", "30");
    set_opt(mpv, "osd-font", "DejaVu Sans");
    set_opt(mpv, "osd-back-color", "#90000000");
    set_opt(mpv, "osd-border-color", "#00000000");
    set_opt(mpv, "osd-border-size", "0");
    set_opt(mpv, "osd-shadow-color", "#00000000");
    set_opt(mpv, "osd-shadow-offset", "0");
    set_opt(mpv, "osd-margin-x", "14");
    set_opt(mpv, "osd-margin-y", "14");
    set_opt(mpv, "osd-align-x", "left");
    set_opt(mpv, "osd-align-y", "top");
    // Streaming pages (YouTube etc.): the mpv ytdl_hook resolves them
    // with yt-dlp, merging separate video+audio formats -- a single
    // resolved URL no longer exists on modern YouTube.
    set_opt(mpv, "ytdl", "yes");
    let ytdl_format = match opts.quality.trim().trim_end_matches('p') {
        "best" | "" => "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b".to_string(),
        "worst" => "wv*+wa/w".to_string(),
        q => format!("bv*[height<={q}]+ba/b[height<={q}]/bv*+ba/b"),
    };
    set_opt(mpv, "ytdl-format", &ytdl_format);
    set_opt(
        mpv,
        "script-opts",
        &format!("ytdl_hook-ytdl_path={}", crate::stream::ytdlp_path()),
    );
    // yt-dlp needs a JS runtime for YouTube; point it at our bundled
    // modern Node. The bgutil PO-token plugin (auto-installed, local
    // server on 127.0.0.1:4416) satisfies YouTube's bot check with no
    // login, no cookies and no browser access.
    set_opt(
        mpv,
        "ytdl-raw-options",
        &format!(
            "js-runtimes=node:{},plugin-dirs={}",
            crate::stream::node_path(),
            crate::stream::plugin_dir().display()
        ),
    );
    set_opt(mpv, "input-default-bindings", "no");
    set_opt(mpv, "input-vo-keyboard", "no");
    set_opt(mpv, "terminal", "no");
    set_opt(mpv, "really-quiet", "yes");
    set_opt(mpv, "audio-display", "no");
    set_opt(mpv, "audio-client-name", "PotMPV");
    set_opt(mpv, "background-color", "#000000");
    set_opt(mpv, "sub-auto", if opts.sub_auto { "fuzzy" } else { "no" });
    set_opt(
        mpv,
        "sub-visibility",
        if opts.no_sub { "no" } else { "yes" },
    );
    let aid = if opts.audio_track > 0 {
        (opts.audio_track + 1).to_string()
    } else {
        "auto".to_string()
    };
    set_opt(mpv, "aid", &aid);
    let sid = if opts.no_sub {
        "no".to_string()
    } else if let Some(track) = opts.sub_track {
        (track + 1).to_string()
    } else {
        "auto".to_string()
    };
    set_opt(mpv, "sid", &sid);
    set_opt(
        mpv,
        "sub-delay",
        &format!("{:.3}", ctl.sub_delay_ms as f64 / 1000.0),
    );
    set_opt(
        mpv,
        "audio-delay",
        &format!("{:.3}", ctl.audio_delay_ms as f64 / 1000.0),
    );
    apply_sub_style(mpv, ctl);
    if ctl.audio_normalize {
        set_opt(mpv, "af", "dynaudnorm=f=250:g=15");
    }
    // Warning-level log lines feed the error message when a file or stream
    // fails to load (see drain_events in the playback loop).
    set_opt(mpv, "msg-level", "all=warn");
    set_opt(mpv, "sub-scale", &format!("{:.3}", opts.sub_scale / 100.0));
    set_opt(
        mpv,
        "sub-pos",
        &format!("{:.1}", (100.0 - opts.sub_bottom).clamp(0.0, 100.0)),
    );
    set_opt(mpv, "volume", &ctl.volume.to_string());
    set_opt(mpv, "mute", if ctl.muted { "yes" } else { "no" });
    set_opt(mpv, "speed", &format!("{:.3}", ctl.speed));
    if let Some(device) = &opts.audio_device {
        set_opt(mpv, "audio-device", device);
    }
    if opts.no_audio {
        set_opt(mpv, "audio", "no");
    }
    let (keepaspect, panscan, override_aspect) = aspect_props(ctl.aspect);
    set_opt(mpv, "keepaspect", keepaspect);
    set_opt(mpv, "panscan", panscan);
    set_opt(mpv, "video-aspect-override", override_aspect);
    if ctl.rotate != 0 {
        set_opt(mpv, "video-rotate", &ctl.rotate.to_string());
    }
    if opts.flip != "none" {
        let filter = match opts.flip.as_str() {
            "h" => "hflip",
            "v" => "vflip",
            "both" => "hflip,vflip",
            _ => "",
        };
        if !filter.is_empty() {
            set_opt(mpv, "vf", filter);
        }
    }
    if ctl.deinterlace {
        set_opt(mpv, "deinterlace", "yes");
    }
    set_opt(
        mpv,
        "brightness",
        &format!("{:.1}", opts.brightness * 100.0),
    );
    set_opt(
        mpv,
        "contrast",
        &format!("{:.1}", (opts.contrast - 1.0) * 100.0),
    );
    set_opt(
        mpv,
        "saturation",
        &format!("{:.1}", (opts.saturation - 1.0) * 100.0),
    );
    set_opt(mpv, "gamma", &format!("{:.1}", (opts.gamma - 1.0) * 100.0));
    // Escape hatch for driver-specific tuning without rebuilding, applied
    // last so it can override every default above:
    // `POT_MPV_OPTS="vd-queue-enable=yes;hwdec-extra-frames=16"`.
    if let Ok(extra) = std::env::var("POT_MPV_OPTS") {
        for pair in extra.split(';') {
            if let Some((name, value)) = pair.split_once('=') {
                set_opt(mpv, name.trim(), value.trim());
            }
        }
    }
    Ok(())
}

/// Streaming cache sizing from the user's cache-seconds setting: forward
/// read-ahead in seconds plus a byte cap scaled with it, and a fixed
/// back-buffer so backwards seeks inside the cache are instant.
fn apply_cache(mpv: &mut Mpv, cache_secs: u32) {
    let secs = cache_secs.clamp(5, 600);
    let _ = mpv.set_option("cache-secs", &secs.to_string());
    let _ = mpv.set_option("demuxer-readahead-secs", &secs.to_string());
    let mib = (secs as u64 * 8).clamp(64, 1024);
    let _ = mpv.set_option("demuxer-max-bytes", &format!("{mib}MiB"));
    let _ = mpv.set_option("demuxer-max-back-bytes", "64MiB");
}

fn apply_cache_prop(mpv: &mut Mpv, cache_secs: u32) {
    let secs = cache_secs.clamp(5, 600);
    let _ = mpv.set_prop("cache-secs", &secs.to_string());
    let _ = mpv.set_prop("demuxer-readahead-secs", &secs.to_string());
    let mib = (secs as u64 * 8).clamp(64, 1024);
    let _ = mpv.set_prop("demuxer-max-bytes", &format!("{mib}MiB"));
}

/// Next playlist index, honouring shuffle (never repeats the current item
/// when there is a choice).
fn next_index(current: usize, len: usize, shuffle: bool) -> usize {
    if len <= 1 {
        return 0;
    }
    if !shuffle {
        return (current + 1) % len;
    }
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15);
    let mut pick = (seed % (len as u64 - 1)) as usize;
    if pick >= current {
        pick += 1;
    }
    pick
}

#[allow(clippy::too_many_arguments)]
fn play_track(
    mpv: &mut Mpv,
    video: &mut pot_gui::x11::VideoWindow,
    overlay: &mut (
        Option<pot_gui::x11::OverlayWindow>,
        Option<pot_gui::x11::OverlayWindow>,
        Option<pot_gui::x11::OverlayWindow>,
    ),
    window: &mut WindowSink,
    ui: &mut Ui,
    opts: &Options,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    files: &mut Vec<String>,
    originals: &mut Vec<String>,
    index: &mut usize,
    first_track: bool,
    deadline: Option<Instant>,
    downloads: &mut Vec<crate::stream::SharedDownload>,
) -> Result<Action, String> {
    let track_index = *index;
    let path = files[track_index].clone();
    let display = originals[track_index].clone();
    let path = path.as_str();
    let display = display.as_str();
    ui.set_playlist(originals, track_index);
    if let Some(db) = db {
        ui.set_playlist_watched(originals.iter().map(|p| db.watched_info(p)).collect());
    }
    window.set_title(&format!(
        "PotMPV — {} [{}/{}]",
        crate::stream::display_name(display),
        track_index + 1,
        files.len()
    ));
    let mut display_title = crate::stream::display_name(display);
    if !first_track {
        // Unload the previous track before resolving/buffering this
        // one. With keep-open, mpv otherwise still reports the old
        // file's time-pos/duration/eof-reached while a new stream
        // buffers, so the new video appeared to start at the old
        // position (and could hang or save that position as its own).
        let _ = mpv.command(&["stop"]);
        let _ = mpv.drain_events();
    }
    let is_url = crate::stream::is_url(path);
    let mut probed = false;
    // Codec-box values, merged from probe + live mpv properties; a field
    // is only overwritten by real data, never blanked by a late property.
    let mut meta_codec = String::new();
    let mut meta_audio = String::new();
    let mut meta_channels = 0u32;
    let mut probed_duration_ms: Option<u64> = None;
    if !is_url {
        if let Ok(info) = pot_media::ffmpeg_backend::probe(std::path::Path::new(path)) {
            // Fill the skin's codec boxes from the container even before
            // libmpv's properties settle.
            meta_codec = info
                .video
                .first()
                .map(|v| v.codec.clone())
                .unwrap_or_default();
            meta_audio = info
                .audio
                .first()
                .map(|a| a.codec.clone())
                .unwrap_or_default();
            meta_channels = info.audio.first().and_then(|a| a.channels).unwrap_or(0) as u32;
            probed_duration_ms = info.duration_ms;
            ui.set_media_info(&meta_codec, &meta_audio, meta_channels, false, false);
            probed = true;
        }
    }
    let resume_ms = if !is_url && opts.resume {
        db.and_then(|db| db.resume_for(path).ok().flatten())
    } else {
        None
    };
    let start_ms = decide_start_ms(
        first_track,
        opts.start_ms,
        is_url,
        resume_ms,
        probed_duration_ms,
    );
    // Drop stale events from the previous file so its EndFile cannot be
    // mistaken for this file failing.
    // Whole-file buffering for streams (PotPlayer-style): read ahead to
    // the end and keep everything already buffered, on disk. Local files
    // keep the user cache setting. cache-pause-initial waits for a
    // healthy buffer before first frame instead of stuttering at 0%.
    if is_url {
        let _ = mpv.set_prop("cache-secs", "3600000");
        let _ = mpv.set_prop("demuxer-readahead-secs", "3600000");
        let _ = mpv.set_prop("demuxer-max-bytes", "16GiB");
        let _ = mpv.set_prop("demuxer-max-back-bytes", "16GiB");
        let _ = mpv.set_prop("cache-pause", "yes");
        let _ = mpv.set_prop("cache-pause-initial", "yes");
        let _ = mpv.set_prop("cache-pause-wait", "3");
    } else {
        apply_cache_prop(mpv, ctl.cache_secs);
        let _ = mpv.set_prop("cache-pause-initial", "no");
    }
    ui.set_net_speed("");
    if crate::stream::is_youtube(path) {
        crate::stream::ensure_youtube_support();
    }
    // Real-file buffering: http(s) streams download into a playable
    // .mkv under ~/.cache/pot while playing (PotPlayer cache file).
    // Playback starts from the growing file once a few seconds are on
    // disk; resolve/live/download failure falls back to direct mpv
    // streaming of the original URL in the loop below.
    let mut cache_stream: Option<crate::stream::CacheStream> =
        if is_url && crate::stream::cacheable_url(path) {
            Some(crate::stream::start_cache_stream(path, &opts.quality))
        } else {
            None
        };
    let mut load_issued = cache_stream.is_none();
    let mut using_cache_file = false;
    let mut fell_back_to_direct = false;
    let mut cache_title_applied = false;
    let mut auto_resized = false;
    video.wait_viewable(Duration::from_millis(500));
    let _ = mpv.drain_events();
    let mut track_started = Instant::now();
    // Resume/start position goes into loadfile itself (start=...), so
    // mpv seeks before the first frame is presented. The old flow
    // played from zero and seeked once duration was known — black
    // picture, then a jump to the saved position.
    if load_issued {
        let load_result = match start_ms {
            Some(ms) => {
                let start_opt = format!("start={:.3}", ms as f64 / 1000.0);
                mpv.command(&["loadfile", path, "replace", &start_opt])
            }
            None => mpv.command(&["loadfile", path, "replace", "start=0"]),
        };
        if let Err(e) = load_result {
            return Ok(Action::Failed(e));
        }
    } else {
        show(mpv, "Buffering stream to cache file…");
    }
    video.refresh_input_shape();
    let mut pending_seek: Option<u64> = None;
    if let Some(sub) = &opts.sub_path {
        if let Some(sub) = sub.to_str() {
            let _ = mpv.command(&["sub-add", sub, "select"]);
        }
    }

    let mut duration_ms = 0u64;
    let mut position_ms = start_ms.unwrap_or(0);
    // Seek target beyond the downloaded part of a growing cache file:
    // mpv clamps to the file end and hits EOF, so remember where the
    // user actually wanted to go and resume there once it downloads.
    let mut cache_seek_target: Option<u64> = None;
    let mut meta_set = false;
    let mut was_fullscreen = window.is_fullscreen();
    if was_fullscreen {
        ctl.aspect = pot_core::config::AspectMode::Fit;
        apply_aspect(mpv, pot_core::config::AspectMode::Fit);
    }
    let mut cursor_hidden = false;
    let mut last_motion = Instant::now();
    let mut last_compose = Instant::now() - Duration::from_secs(1);
    let mut last_save = Instant::now();
    let mut last_click: Option<(Instant, f64, f64)> = None;
    let mut last_list_click: Option<(Instant, PlaylistHit)> = None;
    // Slider being dragged: Some(true) = seek bar, Some(false) = volume.
    let mut dragging: Option<bool> = None;
    let mut last_drag = Instant::now();
    let mut last_stats = Instant::now();
    let mut last_shape = Instant::now();
    let stats = std::env::var_os("POT_STATS").is_some();
    let ui_interval = std::env::var("POT_UI_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(Duration::from_millis(16));
    // A-B loop state; the loop itself is mpv's native ab-loop-a/b.
    let mut ab_repeat: Option<(u64, Option<u64>)> = None;
    let _ = mpv.set_prop("ab-loop-a", "no");
    let _ = mpv.set_prop("ab-loop-b", "no");
    let mut loaded = false;
    let mut failed_idle = false;
    let mut saw_start = false;
    let mut last_log = String::new();
    let mut recent_paths: Vec<String> = Vec::new();
    let mut last_buffering = Instant::now() - Duration::from_secs(2);
    let mut last_net = Instant::now() - Duration::from_secs(2);
    // Faint white buffered bar ranges (fractions). Local files are fully
    // "downloaded" by definition; streams poll mpv cache ranges at 4 Hz
    // so the 16 ms UI compose never pays for node parsing.
    let mut buffered: Vec<(f32, f32)> = if is_url { Vec::new() } else { vec![(0.0, 1.0)] };
    let mut last_buffered = Instant::now() - Duration::from_secs(2);
    // Real download rate from on-disk cache growth (all demuxers),
    // smoothed; mpv cache-speed only counts the main demuxer.
    let mut cache_bytes_prev: Option<(Instant, i64)> = None;
    let mut net_rate_smooth: f64 = 0.0;
    let mut last_dl_osd = Instant::now() - Duration::from_secs(2);
    // First-frame redraw nudge: shrink the video child by 2px briefly
    // after load so the VO reconfigures its swapchain and presents.
    let mut nudge_until: Option<Instant> = None;
    // Repeat WM activation for a few seconds after load: the VO
    // surface can stay black until the compositor restacks us, and
    // one activation at FileLoaded can land before the VO is ready.
    let mut activate_until: Option<Instant> = None;
    // Black-screen watchdog: when this track loaded, and whether the
    // one-shot VO recovery already ran for it.
    let mut loaded_at: Option<Instant> = None;
    let mut vo_recovered = false;
    let last_activate = Instant::now() - Duration::from_secs(2);
    let load_timeout = if is_url {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(10)
    };
    let mut black_video: Vec<u32> = Vec::new();
    let mut black_full: Vec<u32> = Vec::new();
    let mut seq = 0u64;
    let mut dirty = true;
    let mut last_paused = false;
    let mut action = Action::None;
    let mut last_meta = Instant::now() - Duration::from_secs(2);
    let mut last_win = (0u32, 0u32);
    let mut menu = Menu::default();
    if let Some(o) = overlay.0.as_mut() {
        o.set_visible(false);
    }
    if let Some(o) = overlay.1.as_mut() {
        o.set_visible(false);
    }
    sync_downloads(ui, &mut overlay.2);
    if !probed {
        ui.set_media_info("", "", 0, false, false);
    }

    while action == Action::None {
        if !window.poll() {
            action = Action::Quit;
            break;
        }
        if deadline.map_or(false, |d| Instant::now() >= d) {
            action = Action::Quit;
            break;
        }

        if ui.playlist_tick() {
            dirty = true;
        }
        if let Some(link) = pending_link().lock().unwrap().take() {
            action = Action::OpenFiles(vec![link]);
            break;
        }
        // Real-file buffering state machine: start playback from the
        // growing cache file when ready, or fall back to direct
        // streaming when resolving/downloading failed or it is live.
        if let Some(cache) = &cache_stream {
            if !cache_title_applied {
                if let Some(title) = cache.title() {
                    display_title = title;
                    window.set_title(&format!("PotMPV — {display_title}"));
                    cache_title_applied = true;
                }
            }
            if !load_issued {
                if let Some(file) = cache.ready_to_play() {
                    let file = file.display().to_string();
                    pot_log(&format!("pot: playing growing cache file {file}"));
                    let load_result = match start_ms {
                        Some(ms) => {
                            let start_opt = format!("start={:.3}", ms as f64 / 1000.0);
                            mpv.command(&["loadfile", &file, "replace", &start_opt])
                        }
                        None => mpv.command(&["loadfile", &file, "replace", "start=0"]),
                    };
                    match load_result {
                        Ok(()) => {
                            load_issued = true;
                            using_cache_file = true;
                            track_started = Instant::now();
                        }
                        Err(e) => {
                            pot_log(&format!(
                                "pot: cache file load failed ({e}); direct streaming fallback"
                            ));
                            fell_back_to_direct = true;
                            load_issued = true;
                            track_started = Instant::now();
                            let _ = mpv.command(&["loadfile", path, "replace", "start=0"]);
                        }
                    }
                } else if track_started.elapsed() > Duration::from_secs(90) {
                    pot_log("pot: cache resolve timed out; direct streaming");
                    fell_back_to_direct = true;
                    load_issued = true;
                    track_started = Instant::now();
                    let _ = mpv.command(&["loadfile", path, "replace", "start=0"]);
                } else if let Some(reason) = cache.failed() {
                    pot_log(&format!(
                        "pot: cache buffering unavailable ({reason}); direct streaming"
                    ));
                    fell_back_to_direct = true;
                    load_issued = true;
                    track_started = Instant::now();
                    let load_result = match start_ms {
                        Some(ms) => {
                            let start_opt = format!("start={:.3}", ms as f64 / 1000.0);
                            mpv.command(&["loadfile", path, "replace", &start_opt])
                        }
                        None => mpv.command(&["loadfile", path, "replace", "start=0"]),
                    };
                    if let Err(e) = load_result {
                        action = Action::Failed(e);
                        break;
                    }
                }
            } else if using_cache_file && !fell_back_to_direct {
                // Download died mid-playback: continue from the same
                // position over direct streaming instead of stopping
                // at the end of the partial file.
                if let Some(reason) = cache.failed() {
                    if !cache.is_finished_ok()
                        && (duration_ms == 0 || position_ms + 2_000 < duration_ms)
                    {
                        pot_log(&format!(
                            "pot: cache download failed mid-stream ({reason}); direct fallback at {}ms",
                            position_ms
                        ));
                        fell_back_to_direct = true;
                        using_cache_file = false;
                        loaded = false;
                        saw_start = false;
                        track_started = Instant::now();
                        let start_opt = format!("start={:.3}", position_ms as f64 / 1000.0);
                        let _ = mpv.command(&["loadfile", path, "replace", &start_opt]);
                    }
                }
            }
        }
        if ui.panel_open() {
            panel_tick(ui);
            sync_downloads(ui, &mut overlay.2);
            dirty = true;
        }
        if menu.is_open() && menu.tick() {
            sync_menu(&menu, overlay);
            dirty = true;
        }
        let (win_w, win_h) = window.size();
        if (win_w as u32, win_h as u32) != last_win {
            last_win = (win_w as u32, win_h as u32);
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!(
                    "pot: size {}x{} video {:?}",
                    win_w,
                    win_h,
                    ui.video_rect(win_w as u32, win_h as u32)
                );
            }
        }
        ui.video_size(win_w as u32, win_h as u32);
        let fullscreen = window.is_fullscreen();
        if fullscreen != was_fullscreen {
            was_fullscreen = fullscreen;
            dirty = true;
            // Fullscreen always letterboxes like VLC/PotPlayer: the whole
            // frame fits the screen, never cropped by a persisted Crop
            // (panscan) aspect. Restore the chosen aspect on exit.
            if fullscreen {
                ctl.aspect = pot_core::config::AspectMode::Fit;
                apply_aspect(mpv, pot_core::config::AspectMode::Fit);
            } else {
                apply_aspect(mpv, if window.is_fullscreen() { pot_core::config::AspectMode::Fit } else { ctl.aspect });
            }
            if !fullscreen {
                window.set_cursor_visible(true);
                cursor_hidden = false;
            }
        }
        {
            let r = ui.video_output_rect(win_w as u32, win_h as u32, fullscreen);
            let shrink = match nudge_until {
                Some(until) if Instant::now() < until => 2,
                Some(_) => {
                    nudge_until = None;
                    0
                }
                None => 0,
            };
            video.set_rect(r.x, r.y, r.w, r.h.saturating_sub(shrink).max(1));
        }
        video.set_visible(true);
        if last_shape.elapsed() >= Duration::from_secs(1) {
            // libmpv creates its Vulkan window asynchronously; keep the
            // whole subtree input-transparent as new children appear.
            video.refresh_input_shape();
            last_shape = Instant::now();
        }

        // libmpv events: load success/failure arrives here, not from the
        // loadfile command (which is asynchronous).
        for event in mpv.drain_events() {
            match event {
                MpvEvent::StartFile => saw_start = true,
                MpvEvent::FileLoaded => {
                    loaded = true;
                    loaded_at = Some(Instant::now());
                    vo_recovered = false;
                    if window.is_fullscreen() {
                        ctl.aspect = pot_core::config::AspectMode::Fit;
                        apply_aspect(mpv, pot_core::config::AspectMode::Fit);
                    }
                    // Every track, not just the first: switching
                    // videos could leave the VO surface black until
                    // a seek, because only track one got the
                    // activation/remap recovery.
                    activate_until = Some(Instant::now() + Duration::from_millis(800));
                    video.raise_parent(first_track);
                    video.raise();
                    video.refresh_input_shape();
                    nudge_until = Some(Instant::now() + Duration::from_millis(180));
                    if is_url {
                        if let Some(title) = mpv.get_string("media-title") {
                            if !title.trim().is_empty() {
                                display_title = title.trim().to_string();
                                window.set_title(&format!("PotMPV — {display_title}"));
                            }
                        }
                    }
                    if ctl.auto_resize_window && !auto_resized {
                        if resize_window_for_video(mpv, window, ui, 100).is_some() {
                            auto_resized = true;
                        }
                    }
                    if let Some(db) = db {
                        let _ = db.record_open(path, duration_ms);
                    }
                    if start_ms.is_some() && !(first_track && opts.start_ms > 0) {
                        if let Some(ms) = start_ms {
                            show(mpv, &format!("Resumed at {}", ui::format_time(ms)));
                        }
                    }
                }
                MpvEvent::PlaybackRestart => {
                    // A frame is being presented; make sure the VO
                    // child is stacked above the skin and shaped.
                    video.raise();
                    video.refresh_input_shape();
                    nudge_until = Some(Instant::now() + Duration::from_millis(180));
                }
                MpvEvent::Log(text) => last_log = text,
                MpvEvent::EndFile { reason, error } => {
                    if saw_start && reason == 4 {
                        let message = if !last_log.is_empty() {
                            last_log.clone()
                        } else if !error.is_empty() {
                            error
                        } else {
                            "failed to load".to_string()
                        };
                        if using_cache_file && !fell_back_to_direct {
                            // Growing cache file would not play: fall
                            // back to direct streaming at this position
                            // before showing any error.
                            pot_log(&format!(
                                "pot: cache file playback failed ({message}); direct streaming fallback"
                            ));
                            fell_back_to_direct = true;
                            using_cache_file = false;
                            failed_idle = false;
                            saw_start = false;
                            loaded = false;
                            track_started = Instant::now();
                            let start_opt =
                                format!("start={:.3}", position_ms as f64 / 1000.0);
                            let _ =
                                mpv.command(&["loadfile", path, "replace", &start_opt]);
                        } else if is_url {
                            // Stream failed: keep the window open with
                            // the real error on screen instead of
                            // exiting like a crash. User can open
                            // another file/URL or quit normally.
                            eprintln!("pot: stream failed: {message}");
                            let friendly = crate::stream::friendly_stream_error(&message);
                            show(mpv, &format!("Stream failed: {friendly}"));
                            failed_idle = true;
                            saw_start = false;
                            loaded = false;
                        } else {
                            action = Action::Failed(message);
                        }
                    } else if saw_start && reason == 0 && loaded {
                        action = Action::End;
                    }
                }
                MpvEvent::Shutdown => action = Action::Quit,
            }
        }
        if action != Action::None {
            break;
        }
        if let Some(until) = activate_until {
            if Instant::now() >= until {
                activate_until = None;
                let _ = last_activate;
                video.remap_parent();
                video.raise();
            }
        }
        // Black-screen watchdog: loaded for over a second but the
        // video output never configured -> remap/raise/nudge once so
        // the compositor restacks the VO surface and it presents.
        if loaded && !vo_recovered {
            if let Some(at) = loaded_at {
                if at.elapsed() > Duration::from_millis(1200)
                    && !mpv.get_flag("vo-configured").unwrap_or(false)
                {
                    vo_recovered = true;
                    pot_log("pot: vo not configured after load; remapping video surface");
                    video.remap_parent();
                    video.raise();
                    video.refresh_input_shape();
                    nudge_until = Some(Instant::now() + Duration::from_millis(250));
                }
            }
        }
        if load_issued && !loaded && !failed_idle && track_started.elapsed() > load_timeout {
            let message = if last_log.is_empty() {
                "timed out loading (bad file or unreachable stream)".to_string()
            } else {
                last_log.clone()
            };
            action = Action::Failed(message);
            break;
        }
        // Buffering indicator, PotMPV-style: mpv pauses for cache and
        // reports how full the cache is.
        if mpv.get_flag("paused-for-cache").unwrap_or(false)
            && last_buffering.elapsed() >= Duration::from_secs(1)
        {
            let pct = mpv.get_i64("cache-buffering-state").unwrap_or(0);
            show(mpv, &format!("Buffering… {pct}%"));
            last_buffering = Instant::now();
        }

        // Buffered-bar ranges for streams, 4 Hz: mpv seekable cache
        // ranges, widened by a same-URL download's progress.
        if is_url && last_buffered.elapsed() >= Duration::from_millis(250) {
            last_buffered = Instant::now();
            if let Some(cache) = &cache_stream {
                if using_cache_file || !load_issued {
                    if let Some(frac) = cache.fraction() {
                        let ranges = vec![(0.0f32, frac)];
                        if ranges != buffered {
                            buffered = ranges;
                            dirty = true;
                        }
                    }
                }
            }
            if duration_ms > 0 && !(using_cache_file && cache_stream.is_some()) {
                let dur = duration_ms as f64 / 1000.0;
                let (cache_ranges, cache_end, cache_bytes) = mpv.cache_state();
                if let Some(bytes) = cache_bytes {
                    let now = Instant::now();
                    if let Some((t, prev)) = cache_bytes_prev {
                        let dt = now.duration_since(t).as_secs_f64();
                        if dt >= 0.2 && bytes >= prev {
                            let rate = (bytes - prev) as f64 / dt;
                            net_rate_smooth = if net_rate_smooth <= 0.0 {
                                rate
                            } else {
                                net_rate_smooth * 0.6 + rate * 0.4
                            };
                        }
                    }
                    cache_bytes_prev = Some((now, bytes));
                }
                let mut ranges: Vec<(f32, f32)> = cache_ranges
                    .into_iter()
                    .map(|(s, e)| {
                        (
                            (s / dur).clamp(0.0, 1.0) as f32,
                            (e / dur).clamp(0.0, 1.0) as f32,
                        )
                    })
                    .filter(|(s, e)| e > s)
                    .collect();
                if let Some(end) = cache_end {
                    let frac = (end / dur).clamp(0.0, 1.0) as f32;
                    if frac > 0.0 {
                        ranges.push((0.0, frac));
                    }
                }
                for dl in downloads.iter() {
                    if let Ok(st) = dl.lock() {
                        if st.url == path {
                            if let Some(pct) = st.percent {
                                ranges.push((0.0, (pct / 100.0).clamp(0.0, 1.0) as f32));
                            }
                        }
                    }
                }
                if ranges != buffered {
                    buffered = ranges;
                    dirty = true;
                }
            }
        }

        // Bottom-bar network speed (skin download-rate box), ~1 Hz.
        // Streams read mpv cache-speed; an active download overrides it.
        if last_net.elapsed() >= Duration::from_secs(1) {
            last_net = Instant::now();
            let mut label = String::new();
            if let Some(cache) = &cache_stream {
                if let Ok(st) = cache.state().lock() {
                    if !st.finished && !st.speed.is_empty() {
                        label = st.speed.clone();
                    }
                }
            }
            if label.is_empty() && is_url {
                if net_rate_smooth > 1024.0 {
                    label = crate::stream::format_rate(net_rate_smooth);
                } else if let Some(speed) = mpv.get_i64("cache-speed") {
                    if speed > 0 {
                        label = crate::stream::format_rate(speed as f64);
                    }
                }
            }
            for dl in downloads.iter() {
                if let Ok(st) = dl.lock() {
                    if !st.finished && !st.speed.is_empty() {
                        label = st.speed.replace("MiB/s", "MB/s").replace("KiB/s", "KB/s");
                    }
                }
            }
            ui.set_net_speed(&label);
            let (src, ttl) = save_sources()
                .lock()
                .ok()
                .and_then(|m| m.get(path).cloned())
                .unwrap_or_else(|| (path.to_string(), display_title.clone()));
            let active = downloads
                .iter()
                .any(|dl| dl.lock().map_or(false, |st| st.url == src && !st.finished));
            let saved = downloads.iter().any(|dl| {
                dl.lock().map_or(false, |st| {
                    st.url == src && st.finished && st.error.is_none()
                })
            });
            ui.set_save_visible(
                is_url && (loaded || cache_stream.is_some()) && !failed_idle && !fullscreen,
                if active {
                    "Saving"
                } else if saved {
                    "Saved"
                } else {
                    "Save"
                },
            );
            let _ = ttl;
            ui.set_downloads(download_views(downloads));
            if ui.downloads_open() {
                sync_downloads(ui, &mut overlay.2);
            }
            dirty = true;
        }
        // Download progress OSD + completion (file joins the playlist).
        if !downloads.is_empty() && last_dl_osd.elapsed() >= Duration::from_secs(1) {
            last_dl_osd = Instant::now();
            let mut finished_files: Vec<String> = Vec::new();
            for dl in downloads.iter() {
                let Ok(mut st) = dl.lock() else { continue };
                if st.finished && !st.notified {
                    st.notified = true;
                    if let Some(err) = &st.error {
                        show(mpv, &format!("Download failed: {err}"));
                    } else if let Some(file) = &st.file {
                        show(
                            mpv,
                            &format!("Download complete: {}", crate::stream::display_name(file)),
                        );
                        finished_files.push(file.clone());
                    }
                } else if !st.finished {
                    if let Some(pct) = st.percent {
                        show(
                            mpv,
                            &format!("Downloading {pct:.1}%  {}  ETA {}", st.speed, st.eta),
                        );
                    }
                }
            }
            for file in finished_files {
                if std::path::Path::new(&file).is_file() && !files.contains(&file) {
                    files.push(file.clone());
                    originals.push(file);
                    ui.set_playlist(originals, track_index);
                }
            }
        }

        // Engine state: libmpv is the authority for position and
        // duration, but only once THIS track has loaded; before that
        // mpv may still describe the previous file.
        if loaded {
            if let Some(d) = mpv.get_double("duration") {
            if d > 0.0 {
                duration_ms = (d * 1000.0).round() as u64;
            }
        }
        if using_cache_file {
            if let Some(cache) = &cache_stream {
                if let Ok(st) = cache.state().lock() {
                    if let Some(d) = st.duration_secs {
                        duration_ms = duration_ms.max((d * 1000.0).round() as u64);
                    }
                }
            }
        }
        // Video params can land after FileLoaded; auto-resize then.
        if ctl.auto_resize_window && !auto_resized && loaded {
            if resize_window_for_video(mpv, window, ui, 100).is_some() {
                auto_resized = true;
            }
        }
            if let Some(p) = mpv.get_double("time-pos") {
                position_ms = (p.max(0.0) * 1000.0).round() as u64;
            }
        }
        if let Some(target) = cache_seek_target {
            if position_ms + 1_500 >= target {
                cache_seek_target = None;
            }
        }
        if let Some(ms) = pending_seek.take() {
            if loaded && duration_ms > 0 {
                seek_abs(mpv, ms.min(duration_ms.saturating_sub(1)));
                position_ms = ms;
            } else {
                pending_seek = Some(ms);
            }
        }
        let paused = mpv.get_flag("pause").unwrap_or(false);
        if paused != last_paused {
            last_paused = paused;
            dirty = true;
        }
        if !meta_set && last_meta.elapsed() >= Duration::from_millis(300) {
            last_meta = Instant::now();
            let codec = mpv.get_string("video-codec").unwrap_or_default();
            let audio = mpv.get_string("audio-codec").unwrap_or_default();
            if !codec.is_empty() {
                meta_codec = codec;
            }
            if !audio.is_empty() {
                meta_audio = audio;
            }
            let channels = mpv
                .get_i64("audio-params/channel-count")
                .or_else(|| mpv.get_i64("audio-out-params/channel-count"))
                .unwrap_or(0) as u32;
            if channels > 0 {
                meta_channels = channels;
            }
            if !meta_codec.is_empty() {
                let hw = mpv
                    .get_string("hwdec-current")
                    .map(|v| !v.is_empty() && v != "no")
                    .unwrap_or(false);
                // Real HDR signal from mpv: PQ/HLG transfer function.
                let hdr = mpv
                    .get_string("video-params/gamma")
                    .map(|g| g == "pq" || g == "hlg")
                    .unwrap_or(false);
                ui.set_media_info(&meta_codec, &meta_audio, meta_channels, hw, hdr);
                dirty = true;
                // Keep polling until audio data lands too (it can lag the
                // video codec by a beat), but give up after 3 s.
                if (!meta_audio.is_empty() && meta_channels > 0)
                    || track_started.elapsed() > Duration::from_secs(3)
                {
                    meta_set = true;
                }
            } else if probed && duration_ms > 0 {
                // Keep the probe-derived labels; mpv exposes no codec names.
                meta_set = true;
            }
        }
        if loaded && mpv.get_flag("eof-reached").unwrap_or(false) {
            let cache_incomplete = cache_stream
                .as_ref()
                .map(|c| using_cache_file && !c.is_finished_ok() && c.failed().is_none())
                .unwrap_or(false);
            if cache_incomplete {
                // Playhead caught up with the growing file. This is
                // buffering, not the end: wait for more media, then
                // seek to the same spot so mpv re-reads past the old
                // EOF and keep playing.
                if last_buffering.elapsed() >= Duration::from_secs(1) {
                    show(mpv, "Buffering…");
                    last_buffering = Instant::now();
                }
                let resume_ms = cache_seek_target.unwrap_or(position_ms);
                let ahead_secs = cache_stream
                    .as_ref()
                    .and_then(|c| {
                        c.state()
                            .lock()
                            .ok()
                            .and_then(|st| st.media_secs)
                    })
                    .unwrap_or(0.0)
                    - resume_ms as f64 / 1000.0;
                if ahead_secs > 5.0 {
                    seek_abs(mpv, resume_ms);
                    cache_seek_target = None;
                    let _ = mpv.set_prop("pause", "no");
                }
            } else {
                action = Action::End;
                break;
            }
        }
        if stats && last_stats.elapsed() >= Duration::from_secs(1) {
            eprintln!(
                "pot: mpv pos={:.2} fps={:.2} display={:.2} drops={} avsync={:+.4}",
                (position_ms as f64) / 1000.0,
                mpv.get_double("estimated-vf-fps").unwrap_or(0.0),
                mpv.get_double("display-fps").unwrap_or(0.0),
                mpv.get_i64("frame-drop-count").unwrap_or(-1),
                mpv.get_double("avsync").unwrap_or(0.0),
            );
            last_stats = Instant::now();
        }

        // Drag & drop: subtitle files load onto the current video, media
        // files append to the playlist and start playing.
        let dropped = window.drain_dropped();
        if !dropped.is_empty() {
            let mut media = Vec::new();
            for file in dropped {
                if is_subtitle_file(&file) {
                    let name = file.to_string_lossy().into_owned();
                    match mpv.command(&["sub-add", &name, "select"]) {
                        Ok(()) => show(
                            mpv,
                            &format!("Subtitle: {}", crate::stream::display_name(&name)),
                        ),
                        Err(e) => show(mpv, &format!("Subtitle failed: {e}")),
                    }
                } else if file.is_file() {
                    media.push(file.to_string_lossy().into_owned());
                }
            }
            if !media.is_empty() {
                action = Action::OpenFiles(media);
                break;
            }
            dirty = true;
        }

        // Input: keys and mouse from the skin window (the child surface is
        // input-transparent, so events never disappear into the video).
        let mut commands: Vec<Command> = Vec::new();
        for key in window.drain_keys() {
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!("pot: key {key:?}");
            }
            if ui.panel_open() {
                if let Some(msg) = panel_key(ui, key) {
                    show(mpv, &msg);
                }
                sync_downloads(ui, &mut overlay.2);
                dirty = true;
                continue;
            }
            if ui.playlist_search_active() {
                match key {
                    Key::Escape => ui.playlist_search_escape(),
                    Key::Backspace => ui.playlist_search_backspace(),
                    Key::Char(c) => ui.playlist_search_push(c),
                    Key::Space => ui.playlist_search_push(' '),
                    _ => {}
                }
                dirty = true;
                continue;
            }
            if key == Key::Paste {
                // Ctrl+V paste-to-play. Panels/search above already
                // consumed Ctrl+V for their inputs; here a copied link
                // or file path starts playing immediately.
                if ctl.paste_to_play {
                    match clipboard_media() {
                        Some(media) => {
                            pot_log(&format!("pot: paste-to-play {media}"));
                            action = Action::OpenFiles(vec![media]);
                            break;
                        }
                        None => show(mpv, "Clipboard has no link or file"),
                    }
                }
                continue;
            }
            if key == Key::Escape {
                if menu.is_open() {
                    menu.close();
                    sync_menu(&menu, overlay);
                    dirty = true;
                } else if ui.downloads_open() {
                    ui.close_panel();
                    sync_downloads(ui, &mut overlay.2);
                    dirty = true;
                } else if ui.playlist_open() {
                    ui.close_playlist();
                    dirty = true;
                } else if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    commands.push(Command::Exit);
                }
                continue;
            }
            if let Some(cmd) = key_to_command(key) {
                if cmd == Command::ShowSettings {
                    // F5 Preferences: open the menu straight at Settings.
                    menu.open_at(
                        win_w as f64 / 2.0,
                        win_h as f64 / 3.0,
                        win_w as u32,
                        win_h as u32,
                        ui.menu_scale(),
                        menu_state(mpv, window, ui, ctl, db, path, paused, &mut recent_paths),
                    );
                    menu.navigate(MenuAction::ShowSettings);
                    sync_menu(&menu, overlay);
                    dirty = true;
                } else {
                    commands.push(cmd);
                }
            }
        }
        for ev in window.drain_mouse() {
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!(
                    "pot: mouse {:?} at {:.1},{:.1} hit={:?} video={:?}",
                    ev.kind,
                    ev.x,
                    ev.y,
                    ui.hit(ev.x, ev.y),
                    ui.video_rect(win_w as u32, win_h as u32)
                );
            }
            if matches!(ev.kind, MouseKind::Move) {
                last_motion = Instant::now();
                if cursor_hidden {
                    window.set_cursor_visible(true);
                    cursor_hidden = false;
                }
                ui.set_hover(ev.x, ev.y);
                dirty = true;
                if menu.is_open() && menu.set_hover(ev.x, ev.y) {
                    sync_menu(&menu, overlay);
                }
                if let Some(seek) = dragging {
                    if last_drag.elapsed() >= Duration::from_millis(60) {
                        if let Some(v) = ui.drag_value(seek, ev.x) {
                            commands.push(slider_command(seek, v, duration_ms));
                            last_drag = Instant::now();
                        }
                    }
                }
                continue;
            }
            if matches!(ev.kind, MouseKind::LeftUp) {
                // Apply the final position, which throttling may have skipped.
                if let Some(seek) = dragging.take() {
                    if let Some(v) = ui.drag_value(seek, ev.x) {
                        commands.push(slider_command(seek, v, duration_ms));
                    }
                }
                continue;
            }
            match ev.kind {
                MouseKind::LeftDown => {
                    // An open menu owns the click. Clicking outside closes it
                    // and is swallowed, exactly like a native popup menu.
                    if menu.is_open() {
                        let hit = menu.hit(ev.x, ev.y);
                        dirty = true;
                        if let Some(act) = hit {
                            if menu.navigate(act) {
                                sync_menu(&menu, overlay);
                                continue;
                            }
                            menu.close();
                            sync_menu(&menu, overlay);
                            let next = apply_menu_action(
                                act,
                                mpv,
                                window,
                                ui,
                                ctl,
                                db,
                                path,
                                position_ms,
                                &recent_paths,
                                downloads,
                            );
                            sync_downloads(ui, &mut overlay.2);
                            if next != Action::None {
                                action = next;
                                break;
                            }
                        } else {
                            menu.close();
                            sync_menu(&menu, overlay);
                        }
                        continue;
                    }
                    if let Some(ph) = ui.panel_hit(ev.x, ev.y) {
                        match ph {
                            PanelHit::Close => {
                                ui.close_panel();
                                sync_downloads(ui, &mut overlay.2);
                            }
                            PanelHit::Paste | PanelHit::Primary => {
                                if let Some(msg) = handle_panel_hit(ui, ph) {
                                    show(mpv, &msg);
                                }
                                sync_downloads(ui, &mut overlay.2);
                            }
                            PanelHit::OpenFolder(i) => {
                                let dir = downloads
                                    .get(i)
                                    .and_then(|dl| {
                                        dl.lock().ok().map(|st| {
                                            st.file
                                                .as_ref()
                                                .and_then(|f| {
                                                    std::path::Path::new(f)
                                                        .parent()
                                                        .map(|p| p.display().to_string())
                                                })
                                                .unwrap_or_else(|| st.dir.clone())
                                        })
                                    })
                                    .unwrap_or_else(|| {
                                        crate::stream::save_dir().display().to_string()
                                    });
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
                            }
                            PanelHit::Consumed => {}
                        }
                        dirty = true;
                        continue;
                    }
                    if ui.save_hit(ev.x, ev.y) && is_url && !window.is_fullscreen() {
                        let (src, ttl) = save_sources()
                            .lock()
                            .ok()
                            .and_then(|m| m.get(path).cloned())
                            .unwrap_or_else(|| (path.to_string(), display_title.clone()));
                        if start_save(&src, &ttl, downloads, cache_stream.as_ref()) {
                            show(
                                mpv,
                                &format!("Saving to {}", crate::stream::save_dir().display()),
                            );
                        }
                        ui.set_downloads(download_views(downloads));
                        ui.set_downloads_open(true);
                        sync_downloads(ui, &mut overlay.2);
                        dirty = true;
                        continue;
                    }
                    if ui.time_hit(ev.x, ev.y) {
                        ctl.time_remaining = !ctl.time_remaining;
                        ui.set_time_remaining(ctl.time_remaining);
                        dirty = true;
                        continue;
                    }
                    // The playlist dock is above the skin and owns clicks in
                    // its rectangle before any skin hit-testing happens.
                    if let Some(ph) = ui.playlist_hit(
                        ev.x,
                        ev.y,
                        win_w as u32,
                        win_h as u32,
                        window.is_fullscreen(),
                    ) {
                        match ph {
                            PlaylistHit::Consumed => {}
                            PlaylistHit::Close => ui.close_playlist(),
                            PlaylistHit::Item(i) => {
                                // Single click selects; double-click plays.
                                let now = Instant::now();
                                let double = last_list_click.map_or(false, |(t, h)| {
                                    h == PlaylistHit::Item(i)
                                        && now.duration_since(t) < Duration::from_millis(450)
                                });
                                last_list_click = Some((now, PlaylistHit::Item(i)));
                                if double && i != *index {
                                    action = Action::Play(i);
                                }
                            }
                            PlaylistHit::ExtraItem(i) => {
                                let now = Instant::now();
                                let double = last_list_click.map_or(false, |(t, h)| {
                                    h == PlaylistHit::ExtraItem(i)
                                        && now.duration_since(t) < Duration::from_millis(450)
                                });
                                last_list_click = Some((now, PlaylistHit::ExtraItem(i)));
                                if double {
                                    if let Some(path) = ui.playlist_extra_path(i) {
                                        action = Action::OpenFiles(vec![path]);
                                    }
                                }
                            }
                            PlaylistHit::Add => {
                                let picked: Vec<String> = pick_files()
                                    .into_iter()
                                    .filter(|f| std::path::Path::new(f).is_file())
                                    .collect();
                                if ui.playlist_extra_active() {
                                    ui.playlist_extra_add(&picked);
                                } else {
                                    for file in picked {
                                        files.push(file.clone());
                                        originals.push(file);
                                    }
                                    ui.set_playlist(originals, *index);
                                    show(mpv, &format!("Playlist: {} items", files.len()));
                                }
                            }
                            PlaylistHit::RemoveCurrent => {
                                if ui.playlist_extra_active() {
                                    ui.playlist_extra_remove_selected();
                                } else if files.len() <= 1 {
                                    action = Action::Quit;
                                } else {
                                    files.remove(*index);
                                    originals.remove(*index);
                                    if *index >= files.len() {
                                        *index = files.len() - 1;
                                    }
                                    action = Action::Play(*index);
                                }
                            }
                            PlaylistHit::MoveCurrentUp => {
                                if ui.playlist_extra_active() {
                                    ui.playlist_extra_move_selected(-1);
                                } else if *index > 0 {
                                    files.swap(*index, *index - 1);
                                    originals.swap(*index, *index - 1);
                                    *index -= 1;
                                    ui.set_playlist(originals, *index);
                                }
                            }
                            PlaylistHit::MoveCurrentDown => {
                                if ui.playlist_extra_active() {
                                    ui.playlist_extra_move_selected(1);
                                } else if *index + 1 < files.len() {
                                    files.swap(*index, *index + 1);
                                    originals.swap(*index, *index + 1);
                                    *index += 1;
                                    ui.set_playlist(originals, *index);
                                }
                            }
                            PlaylistHit::Sort => {
                                if ui.playlist_extra_active() {
                                    ui.playlist_extra_sort();
                                } else {
                                let current_path = originals.get(*index).cloned();
                                let mut pairs: Vec<(String, String)> = files
                                    .iter()
                                    .cloned()
                                    .zip(originals.iter().cloned())
                                    .collect();
                                pairs.sort_by(|a, b| {
                                    crate::stream::display_name(&a.1)
                                        .to_lowercase()
                                        .cmp(&crate::stream::display_name(&b.1).to_lowercase())
                                });
                                *files = pairs.iter().map(|p| p.0.clone()).collect();
                                *originals = pairs.iter().map(|p| p.1.clone()).collect();
                                if let Some(cp) = current_path {
                                    if let Some(pos) = originals.iter().position(|p| *p == cp) {
                                        *index = pos;
                                    }
                                }
                                ui.set_playlist(originals, *index);
                                show(mpv, "Playlist sorted");
                                }
                            }
                            PlaylistHit::BrowserItem(i) => {
                                // Folders navigate on single click (original);
                                // media files need a double-click to play.
                                let now = Instant::now();
                                let double = last_list_click.map_or(false, |(t, h)| {
                                    h == PlaylistHit::BrowserItem(i)
                                        && now.duration_since(t) < Duration::from_millis(450)
                                });
                                last_list_click = Some((now, PlaylistHit::BrowserItem(i)));
                                if !ui.playlist_browser_is_file(i) || double {
                                    if let Some(path) = ui.playlist_browser_activate(i) {
                                        action = Action::OpenFiles(vec![path]);
                                    }
                                }
                            }
                            PlaylistHit::SearchToggle => {}
                        }
                        dirty = true;
                        if action != Action::None {
                            break;
                        }
                        continue;
                    }
                    let now = Instant::now();
                    // The bars are not drawn in fullscreen, so they must not
                    // react to clicks there either.
                    let hit = if window.is_fullscreen() {
                        None
                    } else {
                        ui.hit(ev.x, ev.y)
                    };
                    // Fast clicks on a button are two clicks, not a
                    // double-click on the picture.
                    let double = hit.is_none()
                        && last_click.map_or(false, |(t, x, y)| {
                            now.duration_since(t) < Duration::from_millis(400)
                                && (ev.x - x).abs() < 6.0
                                && (ev.y - y).abs() < 6.0
                        });
                    last_click = Some((now, ev.x, ev.y));
                    let title_h = if window.is_fullscreen() {
                        0.0
                    } else {
                        ui.title_bar_height()
                    };
                    if double {
                        if title_h > 0.0 && ev.y < title_h {
                            window.toggle_maximize();
                        }
                        // Clicks on the picture never pause (user order);
                        // pause is Space / play button only.
                        last_click = None;
                    } else {
                        let edge = if title_h > 0.0 {
                            resize_edge(ev.x, ev.y, win_w, win_h)
                        } else {
                            None
                        };
                        if let Some(edge) = edge {
                            window.drag_resize(edge);
                        } else if title_h > 0.0 && ev.y < title_h && hit.is_none() {
                            window.drag();
                        } else {
                            match hit {
                                Some(SkinHit::Command(c))
                                    if c == "CMD_TOGGLE_MAX" || c == "CMD_MAX_WINDOW" =>
                                {
                                    window.toggle_maximize();
                                }
                                Some(SkinHit::Command(c))
                                    if c == "CMD_MAIN_MENU"
                                        || c == "CMD_POPUPMENU_STREAM_SELECT"
                                        || c == "ID_CONTROL_BOX_WINDOW"
                                        || c == "CMD_POPUPMENU_VOD_QUALITY" =>
                                {
                                    menu.open_at(
                                        ev.x,
                                        ev.y,
                                        win_w as u32,
                                        win_h as u32,
                                        ui.menu_scale(),
                                        menu_state(
                                            mpv,
                                            window,
                                            ui,
                                            ctl,
                                            db,
                                            path,
                                            paused,
                                            &mut recent_paths,
                                        ),
                                    );
                                    sync_menu(&menu, overlay);
                                    dirty = true;
                                }
                                Some(SkinHit::Command(c))
                                    if c == "ID_PLAYLIST_WINDOW"
                                        || c == "CMD_ATTACH_WINDOW_OPEN"
                                        || c == "CMD_ATTACH_WINDOW_CLOSE"
                                        || c == "CMD_USE_EXPLORER" =>
                                {
                                    ui.toggle_playlist();
                                    dirty = true;
                                }
                                Some(SkinHit::Command(c))
                                    if c == "CMD_STOP" || c == "CMD_MEDIA_CLOSE" =>
                                {
                                    commands.push(Command::Pause);
                                    commands.push(Command::SeekAbsolute { ms: 0 });
                                }
                                Some(hit) => {
                                    dragging = match hit {
                                        SkinHit::Seek(_) => Some(true),
                                        SkinHit::Volume(_) => Some(false),
                                        SkinHit::Command(_) => None,
                                    };
                                    if let Some(cmd) = ui::mouse_command(
                                        ui,
                                        ev.kind,
                                        ev.x,
                                        ev.y,
                                        duration_ms,
                                        ctl.volume,
                                    ) {
                                        commands.push(cmd);
                                    }
                                }
                                None => {
                                    // Clicks on the picture never pause.
                                }
                            }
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
                            win_w as u32,
                            win_h as u32,
                            ui.menu_scale(),
                            menu_state(mpv, window, ui, ctl, db, path, paused, &mut recent_paths),
                        );
                    }
                    sync_menu(&menu, overlay);
                    dirty = true;
                }
                MouseKind::Wheel(delta) => {
                    let fs = window.is_fullscreen();
                    let panel = ui.playlist_rect(win_w as u32, win_h as u32, fs);
                    let in_panel = ui.playlist_open()
                        && ev.x >= panel.x as f64
                        && ev.x < (panel.x + panel.w as i32) as f64
                        && ev.y >= panel.y as f64
                        && ev.y < (panel.y + panel.h as i32) as f64;
                    if in_panel {
                        ui.playlist_scroll(delta, win_w as u32, win_h as u32, fs);
                        dirty = true;
                    } else if let Some(cmd) =
                        ui::mouse_command(ui, ev.kind, ev.x, ev.y, duration_ms, ctl.volume)
                    {
                        commands.push(cmd);
                    }
                }
                _ => {}
            }
        }
        for cmd in commands {
            action = apply_command(
                cmd,
                mpv,
                window,
                ui,
                ctl,
                db,
                path,
                duration_ms,
                position_ms,
                &mut ab_repeat,
                &mut cache_seek_target,
            );
            if action != Action::None {
                break;
            }
        }
        if action != Action::None {
            break;
        }

        if loaded && duration_ms > 0 && last_save.elapsed() >= Duration::from_secs(5) {
            save_position(db, path, position_ms, duration_ms);
            last_save = Instant::now();
        }

        if fullscreen && !cursor_hidden && last_motion.elapsed() > Duration::from_millis(1500) {
            window.set_cursor_visible(false);
            cursor_hidden = true;
        }

        if (dirty
            && last_compose.elapsed()
                >= Duration::from_millis(if menu.is_open() || ui.playlist_open() {
                    8
                } else {
                    16
                }))
            || (ui_interval > Duration::ZERO && last_compose.elapsed() >= ui_interval)
        {
            let compose_start = Instant::now();
            if fullscreen {
                if dirty {
                    let need = (win_w * win_h) as usize;
                    black_full.resize(need, 0);
                    black_full.fill(0);
                    ui.draw_playlist(&mut black_full, win_w as u32, win_h as u32, true);
                    menu.blit(&mut black_full, win_w as u32, win_h as u32);
                    present(
                        window,
                        black_full.clone(),
                        win_w as u32,
                        win_h as u32,
                        position_ms,
                        &mut seq,
                    );
                }
            } else {
                present_ui(
                    window,
                    ui,
                    &mut black_video,
                    ctl,
                    duration_ms,
                    position_ms,
                    paused,
                    &display_title,
                    &mut seq,
                    fullscreen,
                    &menu,
                    &buffered,
                );
            }
            last_compose = Instant::now();
            dirty = false;
            if stats {
                eprintln!(
                    "pot: ui compose {:.1} ms",
                    compose_start.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
        std::thread::sleep(Duration::from_millis(4));
    }

    if loaded {
        save_position(db, path, position_ms, duration_ms);
    }
    if let Some(db) = db {
        let _ = db.add_watch_seconds(track_started.elapsed().as_secs());
    }
    // Cache file cleanup on close / next stream, unless saved (the
    // save copy thread owns it then) or repeating this same stream.
    if let Some(cache) = &cache_stream {
        let repeat_same = action == Action::End && ctl.repeat == Repeat::One;
        if !repeat_same {
            cache.cancel_and_cleanup();
        }
    }
    Ok(action)
}

#[allow(clippy::too_many_arguments)]
fn present_ui(
    window: &mut WindowSink,
    ui: &mut Ui,
    black: &mut Vec<u32>,
    ctl: &Controls,
    duration_ms: u64,
    position_ms: u64,
    paused: bool,
    title: &str,
    seq: &mut u64,
    fullscreen: bool,
    menu: &Menu,
    buffered: &[(f32, f32)],
) -> bool {
    let (win_w, win_h) = window.size();
    ui.set_dpi_scale(window.scale_factor() as f32);
    let (vw, vh) = ui.video_size(win_w as u32, win_h as u32);
    // Skin path: mpv's child window covers the video rect, so composing a
    // black video-sized buffer every frame is pure waste during playback.
    if ui.is_native() {
        black.resize((vw as usize) * (vh as usize), 0);
        black.fill(0);
    }
    let state = SkinState {
        position: if duration_ms > 0 {
            (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        },
        volume: ctl.volume as f32 / 100.0,
        muted: ctl.muted,
        playing: !paused,
        buffered: buffered.to_vec(),
    };
    ui.set_title(title);
    let mut frame = ui.compose(
        if ui.is_native() { black } else { &[] },
        &state,
        win_w as u32,
        win_h as u32,
    );
    let r = ui.video_rect(win_w as u32, win_h as u32);
    ui.draw_skin_labels(
        &mut frame,
        win_w as u32,
        win_h as u32,
        position_ms,
        duration_ms,
        !paused,
    );
    draw_overlay(
        &mut frame,
        win_w as u32,
        win_h as u32,
        &Overlay {
            position_ms,
            duration_ms,
            speed: ctl.speed,
            title: if ui.is_native() || ui.has_title_label() {
                ""
            } else {
                title
            },
            show_title: true,
            show_time: !ui.has_skin_labels(),
            toast: None,
            video: SkinRect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            },
        },
    );
    ui.draw_playlist(&mut frame, win_w as u32, win_h as u32, fullscreen);
    menu.blit(&mut frame, win_w as u32, win_h as u32);
    maybe_snapshot(&frame, win_w as u32, win_h as u32, position_ms);
    *seq += 1;
    present(window, frame, win_w as u32, win_h as u32, position_ms, seq)
}

/// Save one fully composed frame (picture + skin + labels + OSD) when
/// `POT_SNAPSHOT` names a PNG path. Used for visual regression checks.
fn maybe_snapshot(frame: &[u32], width: u32, height: u32, position_ms: u64) {
    static SAVED: AtomicBool = AtomicBool::new(false);
    if SAVED.load(Ordering::Relaxed) || position_ms < 2500 {
        return;
    }
    let Some(path) = std::env::var_os("POT_SNAPSHOT") else {
        return;
    };
    SAVED.store(true, Ordering::Relaxed);
    let path = PathBuf::from(path);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut rgb = Vec::with_capacity(frame.len() * 3);
    for &p in frame.iter().take((width as usize) * (height as usize)) {
        rgb.push(((p >> 16) & 0xff) as u8);
        rgb.push(((p >> 8) & 0xff) as u8);
        rgb.push((p & 0xff) as u8);
    }
    match image::save_buffer(&path, &rgb, width, height, image::ColorType::Rgb8) {
        Ok(()) => eprintln!("pot: snapshot {}", path.display()),
        Err(e) => eprintln!("pot: snapshot {}: {e}", path.display()),
    }
}

fn present(
    window: &mut WindowSink,
    pixels: Vec<u32>,
    width: u32,
    height: u32,
    position_ms: u64,
    seq: &mut u64,
) -> bool {
    window.present(PresentedFrame {
        width,
        height,
        pixels,
        pts_ms: position_ms,
        seq: *seq,
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_command(
    cmd: Command,
    mpv: &mut Mpv,
    window: &mut WindowSink,
    ui: &mut Ui,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    path: &str,
    duration_ms: u64,
    position_ms: u64,
    ab_repeat: &mut Option<(u64, Option<u64>)>,
    cache_seek_target: &mut Option<u64>,
) -> Action {
    use Command::*;
    match cmd {
        Open => {
            let files = pick_files();
            if files.is_empty() {
                return Action::None;
            }
            return Action::OpenFiles(files);
        }
        TogglePlay => {
            let paused = mpv.get_flag("pause").unwrap_or(false);
            let _ = mpv.set_prop("pause", if paused { "no" } else { "yes" });
            show(mpv, if paused { "Play" } else { "Pause" });
        }
        Play => {
            let _ = mpv.set_prop("pause", "no");
        }
        Pause => {
            let _ = mpv.set_prop("pause", "yes");
        }
        Stop | CloseMedia => {
            let _ = mpv.set_prop("pause", "yes");
            seek_abs(mpv, 0);
            show(mpv, "Stop");
        }
        SeekForward => {
            if duration_ms == 0 {
                let _ = mpv.command(&["seek", "5", "relative"]);
            } else {
                let target = (position_ms + 5_000).min(duration_ms);
                *cache_seek_target = Some(target);
                seek_abs(mpv, target);
            }
        }
        SeekBackward => {
            if duration_ms == 0 {
                let _ = mpv.command(&["seek", "-5", "relative"]);
            } else {
                seek_abs(mpv, position_ms.saturating_sub(5_000));
            }
        }
        SeekRelative { delta_ms } => {
            let target = (position_ms as i64 + delta_ms).max(0) as u64;
            let target = target.min(duration_ms.max(1));
            *cache_seek_target = Some(target);
            seek_abs(mpv, target);
            show(
                mpv,
                &format!(
                    "{} / {}",
                    ui::format_time(target),
                    ui::format_time(duration_ms)
                ),
            );
        }
        SeekAbsolute { ms } => {
            let target = ms.min(duration_ms.max(1));
            *cache_seek_target = Some(target);
            seek_abs(mpv, target);
        }
        SetVolume { percent } => {
            ctl.volume = percent.clamp(0, 100);
            let _ = mpv.set_prop("volume", &ctl.volume.to_string());
            show(mpv, &format!("Volume {}%", ctl.volume));
        }
        VolumeUp => {
            ctl.volume = (ctl.volume + 5).min(100);
            let _ = mpv.set_prop("volume", &ctl.volume.to_string());
            show(mpv, &format!("Volume {}%", ctl.volume));
        }
        VolumeDown => {
            ctl.volume = (ctl.volume - 5).max(0);
            let _ = mpv.set_prop("volume", &ctl.volume.to_string());
            show(mpv, &format!("Volume {}%", ctl.volume));
        }
        ToggleMute => {
            ctl.muted = !ctl.muted;
            let _ = mpv.set_prop("mute", if ctl.muted { "yes" } else { "no" });
            show(mpv, if ctl.muted { "Muted" } else { "Unmuted" });
        }
        SetSpeed { speed } => set_speed(mpv, ctl, speed),
        SpeedUp => set_speed(mpv, ctl, ctl.speed + 0.25),
        SpeedDown => set_speed(mpv, ctl, ctl.speed - 0.25),
        Next => return Action::Next,
        Previous => return Action::Previous,
        First => seek_abs(mpv, 0),
        Last => {
            let target = duration_ms.saturating_sub(1);
            *cache_seek_target = Some(target);
            seek_abs(mpv, target);
        }
        ToggleFullscreen => window.toggle_fullscreen(),
        Minimize => window.minimize(),
        Maximize => window.maximize(),
        Restore => window.restore(),
        FitScreen => {
            ctl.aspect = pot_core::config::AspectMode::Fit;
            apply_aspect(mpv, if window.is_fullscreen() { pot_core::config::AspectMode::Fit } else { ctl.aspect });
            show(mpv, "Aspect: fit");
        }
        WindowSize { percent } => {
            match resize_window_for_video(mpv, window, ui, percent) {
                Some((w, h)) => show(
                    mpv,
                    &format!(
                        "Window {}: {w}x{h}",
                        if percent == 0 {
                            "fit to screen".to_string()
                        } else {
                            format!("{percent}%")
                        }
                    ),
                ),
                None => show(mpv, "Window size: no video yet"),
            }
        }
        FrameStep { frames } => {
            let _ = mpv.set_prop("pause", "yes");
            let command = if frames < 0 {
                "frame-back-step"
            } else {
                "frame-step"
            };
            for _ in 0..frames.abs() {
                let _ = mpv.command(&[command]);
            }
        }
        CycleAudio => {
            let _ = mpv.command(&["cycle", "aid"]);
            show_track(mpv, "audio", "Audio");
        }
        CycleSubtitle { delta } => {
            let _ = if delta < 0 {
                mpv.command(&["cycle", "sid", "down"])
            } else {
                mpv.command(&["cycle", "sid"])
            };
            show_track(mpv, "sub", "Subtitle");
        }
        ToggleSubtitle => {
            let _ = mpv.command(&["cycle", "sub-visibility"]);
            let on = mpv.get_flag("sub-visibility").unwrap_or(true);
            show(mpv, if on { "Subtitles on" } else { "Subtitles off" });
        }
        LoadSubtitle => load_subtitle_file(mpv),
        SelectAudioTrack { index } => {
            let _ = mpv.set_prop("aid", &format!("{}", index + 1));
            show_track(mpv, "audio", "Audio");
        }
        SelectSubtitleTrack { index } => {
            let value = index
                .map(|i| (i + 1).to_string())
                .unwrap_or_else(|| "no".to_string());
            let _ = mpv.set_prop("sid", &value);
            show_track(mpv, "sub", "Subtitle");
        }
        NextChapter => step_chapter(mpv, 1),
        PrevChapter => step_chapter(mpv, -1),
        SubDelayStep { delta_ms } => {
            ctl.sub_delay_ms = (ctl.sub_delay_ms + delta_ms).clamp(-60_000, 60_000);
            let _ = mpv.set_prop(
                "sub-delay",
                &format!("{:.3}", ctl.sub_delay_ms as f64 / 1000.0),
            );
            show(mpv, &format!("Subtitle delay {:+} ms", ctl.sub_delay_ms));
        }
        AudioDelayStep { delta_ms } => {
            ctl.audio_delay_ms = (ctl.audio_delay_ms + delta_ms).clamp(-60_000, 60_000);
            let _ = mpv.set_prop(
                "audio-delay",
                &format!("{:.3}", ctl.audio_delay_ms as f64 / 1000.0),
            );
            show(mpv, &format!("Audio delay {:+} ms", ctl.audio_delay_ms));
        }
        SubDelayReset => {
            ctl.sub_delay_ms = 0;
            let _ = mpv.set_prop("sub-delay", "0");
            show(mpv, "Subtitle sync: default (0 ms)");
        }
        AudioDelayReset => {
            ctl.audio_delay_ms = 0;
            let _ = mpv.set_prop("audio-delay", "0");
            show(mpv, "Audio sync: default (0 ms)");
        }
        CycleAspect => {
            ctl.aspect = next_aspect(ctl.aspect);
            apply_aspect(mpv, if window.is_fullscreen() { pot_core::config::AspectMode::Fit } else { ctl.aspect });
            show(mpv, &format!("Aspect: {}", aspect_name(ctl.aspect)));
        }
        CycleRotate => {
            ctl.rotate = (ctl.rotate + 90) % 360;
            let _ = mpv.set_prop("video-rotate", &ctl.rotate.to_string());
            show(mpv, &format!("Rotate {}°", ctl.rotate));
        }
        ToggleDeinterlace => {
            ctl.deinterlace = !ctl.deinterlace;
            let _ = mpv.set_prop("deinterlace", if ctl.deinterlace { "yes" } else { "no" });
            show(
                mpv,
                if ctl.deinterlace {
                    "Deinterlace on"
                } else {
                    "Deinterlace off"
                },
            );
        }
        TogglePlaylist => ui.toggle_playlist(),
        Screenshot => match screenshot(mpv) {
            Ok(path) => show(mpv, &format!("Saved {}", path.display())),
            Err(e) => show(mpv, &format!("Screenshot failed: {e}")),
        },
        AddBookmark => match db {
            Some(db) => match db.add_bookmark(path, position_ms, "") {
                Ok(id) => show(
                    mpv,
                    &format!("Bookmark #{id} at {}", ui::format_time(position_ms)),
                ),
                Err(e) => show(mpv, &format!("Bookmark failed: {e}")),
            },
            None => show(mpv, "MediaDB unavailable"),
        },
        NextBookmark | PrevBookmark => {
            let forward = matches!(cmd, NextBookmark);
            match db {
                Some(db) => {
                    let list = db.bookmarks(path).unwrap_or_default();
                    let next = if forward {
                        list.iter()
                            .find(|b| b.position_ms as u64 > position_ms + 500)
                            .map(|b| b.position_ms as u64)
                    } else {
                        list.iter()
                            .rev()
                            .find(|b| (b.position_ms as u64) + 500 < position_ms)
                            .map(|b| b.position_ms as u64)
                    };
                    if let Some(ms) = next {
                        seek_abs(mpv, ms);
                        show(mpv, &format!("Bookmark {}", ui::format_time(ms)));
                    } else {
                        show(mpv, "No bookmark in that direction");
                    }
                }
                None => show(mpv, "MediaDB unavailable"),
            }
        }
        ToggleAbRepeat => match *ab_repeat {
            None => {
                *ab_repeat = Some((position_ms, None));
                let _ = mpv.set_prop("ab-loop-a", &format!("{:.3}", position_ms as f64 / 1000.0));
                show(
                    mpv,
                    &format!(
                        "A-B repeat: A at {} (press A to set B)",
                        ui::format_time(position_ms)
                    ),
                );
            }
            Some((a, None)) => {
                if position_ms > a.saturating_add(300) {
                    *ab_repeat = Some((a, Some(position_ms)));
                    let _ =
                        mpv.set_prop("ab-loop-b", &format!("{:.3}", position_ms as f64 / 1000.0));
                    show(
                        mpv,
                        &format!(
                            "A-B loop {} – {}",
                            ui::format_time(a),
                            ui::format_time(position_ms)
                        ),
                    );
                } else {
                    show(mpv, "B must be after A");
                }
            }
            Some(_) => {
                *ab_repeat = None;
                let _ = mpv.set_prop("ab-loop-a", "no");
                let _ = mpv.set_prop("ab-loop-b", "no");
                show(mpv, "A-B repeat off");
            }
        },
        ToggleRepeat => {
            ctl.repeat = ctl.repeat.next();
            show(mpv, &format!("Repeat {}", ctl.repeat.name()));
        }
        ToggleShuffle => {
            ctl.shuffle = !ctl.shuffle;
            show(
                mpv,
                if ctl.shuffle {
                    "Shuffle on"
                } else {
                    "Shuffle off"
                },
            );
        }
        Unknown(name) if name == "TOGGLE_ON_TOP" => {
            let on = window.toggle_always_on_top();
            show(
                mpv,
                if on {
                    "Always on top: on"
                } else {
                    "Always on top: off"
                },
            );
        }
        OpenUrl => show(
            mpv,
            "Open a URL from the command line: pot play --gui <URL>",
        ),
        // Intercepted at the key handler, which owns the menu.
        ShowSettings => return Action::None,
        Exit => return Action::Quit,
        Unknown(name) => show(mpv, &format!("{name}: not available in this build")),
    }
    Action::None
}

fn step_chapter(mpv: &mut Mpv, delta: i64) {
    let count = mpv.get_i64("chapter-list/count").unwrap_or(0);
    if count <= 0 {
        show(mpv, "No chapters");
        return;
    }
    let current = mpv.get_i64("chapter").unwrap_or(0);
    let next = (current + delta).clamp(0, count - 1);
    let _ = mpv.set_prop("chapter", &next.to_string());
    let title = mpv
        .get_string(&format!("chapter-list/{next}/title"))
        .unwrap_or_default();
    show(
        mpv,
        &format!(
            "Chapter {}/{}{}",
            next + 1,
            count,
            if title.is_empty() {
                String::new()
            } else {
                format!(": {title}")
            }
        ),
    );
}

fn load_subtitle_file(mpv: &mut Mpv) {
    let Some(file) = pick_subtitle_file() else {
        return;
    };
    match mpv.command(&["sub-add", &file, "select"]) {
        Ok(()) => show(
            mpv,
            &format!("Subtitle: {}", crate::stream::display_name(&file)),
        ),
        Err(e) => show(mpv, &format!("Subtitle failed: {e}")),
    }
}

/// Label of the currently selected track of `kind` ("audio"/"sub"), read
/// back from libmpv's track list so the OSD names the real track.
fn show_track(mpv: &mut Mpv, kind: &str, prefix: &str) {
    let label = selected_track_label(mpv, kind);
    show(mpv, &format!("{prefix}: {label}"));
}

fn selected_track_label(mpv: &mut Mpv, kind: &str) -> String {
    for choice in track_choices(mpv, kind) {
        if choice.selected {
            return choice.label;
        }
    }
    "off".to_string()
}

/// Track list for a submenu, straight from libmpv properties.
fn track_choices(mpv: &mut Mpv, kind: &str) -> Vec<MenuChoice> {
    let count = mpv.get_i64("track-list/count").unwrap_or(0);
    let mut out = Vec::new();
    for i in 0..count {
        if mpv.get_string(&format!("track-list/{i}/type")).as_deref() != Some(kind) {
            continue;
        }
        let id = mpv.get_i64(&format!("track-list/{i}/id")).unwrap_or(i + 1);
        let lang = mpv
            .get_string(&format!("track-list/{i}/lang"))
            .unwrap_or_default();
        let title = mpv
            .get_string(&format!("track-list/{i}/title"))
            .unwrap_or_default();
        let codec = mpv
            .get_string(&format!("track-list/{i}/codec"))
            .unwrap_or_default();
        let external = mpv
            .get_flag(&format!("track-list/{i}/external"))
            .unwrap_or(false);
        let mut label = format!("#{id}");
        if !lang.is_empty() && lang != "und" {
            label.push_str(&format!(" {lang}"));
        }
        if !title.is_empty() {
            label.push_str(&format!(" — {title}"));
        }
        if !codec.is_empty() {
            label.push_str(&format!(" ({codec})"));
        }
        if external {
            label.push_str(" [file]");
        }
        out.push(MenuChoice {
            label,
            id,
            selected: mpv
                .get_flag(&format!("track-list/{i}/selected"))
                .unwrap_or(false),
        });
    }
    out
}

fn chapter_choices(mpv: &mut Mpv) -> Vec<MenuChoice> {
    let count = mpv.get_i64("chapter-list/count").unwrap_or(0);
    let current = mpv.get_i64("chapter").unwrap_or(-1);
    (0..count)
        .map(|i| {
            let title = mpv
                .get_string(&format!("chapter-list/{i}/title"))
                .unwrap_or_default();
            let time = mpv
                .get_double(&format!("chapter-list/{i}/time"))
                .unwrap_or(0.0);
            MenuChoice {
                label: format!(
                    "{}  {}",
                    ui::format_time((time.max(0.0) * 1000.0) as u64),
                    if title.is_empty() {
                        format!("Chapter {}", i + 1)
                    } else {
                        title
                    }
                ),
                id: i,
                selected: i == current,
            }
        })
        .collect()
}

/// Snapshot everything the menu shows, at open time.
#[allow(clippy::too_many_arguments)]
fn menu_state(
    mpv: &mut Mpv,
    window: &WindowSink,
    ui: &Ui,
    ctl: &Controls,
    db: Option<&pot_db::MediaDb>,
    path: &str,
    paused: bool,
    recent_paths: &mut Vec<String>,
) -> MenuState {
    let (recent, bookmarks) = match db {
        Some(db) => {
            let entries = db.recent(12).unwrap_or_default();
            *recent_paths = entries.iter().map(|e| e.path.clone()).collect();
            let labels = entries
                .iter()
                .map(|e| crate::stream::display_name(&e.path))
                .collect();
            let marks = db
                .bookmarks(path)
                .unwrap_or_default()
                .into_iter()
                .map(|b| (b.position_ms as u64, b.label))
                .collect();
            (labels, marks)
        }
        None => {
            recent_paths.clear();
            (Vec::new(), Vec::new())
        }
    };
    MenuState {
        has_media: true,
        playing: !paused,
        playlist_open: ui.playlist_open(),
        speed: ctl.speed,
        aspect: aspect_name(ctl.aspect),
        repeat: ctl.repeat.name(),
        on_top: window.is_always_on_top(),
        shuffle: ctl.shuffle,
        cache_secs: ctl.cache_secs,
        rotate: ctl.rotate,
        deinterlace: ctl.deinterlace,
        sub_delay_ms: ctl.sub_delay_ms,
        audio_delay_ms: ctl.audio_delay_ms,
        sub_color: ctl.sub_color.clone(),
        sub_font_size: ctl.sub_font_size,
        sub_border_size: ctl.sub_border_size,
        sub_border_color: ctl.sub_border_color.clone(),
        sub_border_style: ctl.sub_border_style.clone(),
        sub_shadow_offset: ctl.sub_shadow_offset,
        sub_back_color: ctl.sub_back_color.clone(),
        audio_normalize: ctl.audio_normalize,
        filters: ctl.filters,
        auto_resize_window: ctl.auto_resize_window,
        paste_to_play: ctl.paste_to_play,
        audio_tracks: track_choices(mpv, "audio"),
        sub_tracks: track_choices(mpv, "sub"),
        chapters: chapter_choices(mpv),
        recent,
        bookmarks,
    }
}

fn is_subtitle_file(path: &std::path::Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref(),
        Some("srt" | "vtt" | "ass" | "ssa" | "sub" | "sbv")
    )
}

fn sync_menu(
    menu: &Menu,
    overlay: &mut (
        Option<pot_gui::x11::OverlayWindow>,
        Option<pot_gui::x11::OverlayWindow>,
        Option<pot_gui::x11::OverlayWindow>,
    ),
) {
    fn present(
        overlay: &mut Option<pot_gui::x11::OverlayWindow>,
        pixels: &[u32],
        rect: pot_skin::Rect,
    ) {
        let Some(overlay) = overlay.as_mut() else {
            return;
        };
        overlay.set_rect(rect.x, rect.y, rect.w, rect.h);
        // Map BEFORE presenting: XPutImage into an unmapped window is
        // lost, which showed the menu as a black box over playing video.
        overlay.set_visible(true);
        if let Err(e) = overlay.present(pixels, rect.w, rect.h) {
            if std::env::var_os("POT_DEBUG_INPUT").is_some() {
                eprintln!("pot: menu overlay: {e}");
            }
        }
        overlay.raise();
    }
    if !menu.is_open() {
        if let Some(o) = overlay.0.as_mut() {
            o.set_visible(false);
        }
        if let Some(o) = overlay.1.as_mut() {
            o.set_visible(false);
        }
        return;
    }
    present(&mut overlay.0, menu.pixels(), menu.rect());
    match menu.submenu() {
        Some((pixels, rect)) => present(&mut overlay.1, pixels, rect),
        None => {
            if let Some(o) = overlay.1.as_mut() {
                o.set_visible(false);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_menu_action(
    act: MenuAction,
    mpv: &mut Mpv,
    window: &mut WindowSink,
    ui: &mut Ui,
    ctl: &mut Controls,
    db: Option<&pot_db::MediaDb>,
    path: &str,
    position_ms: u64,
    recent_paths: &[String],
    _downloads: &mut Vec<crate::stream::SharedDownload>,
) -> Action {
    use MenuAction::*;
    match act {
        OpenFile => {
            let files = pick_files();
            if files.is_empty() {
                Action::None
            } else {
                Action::OpenFiles(files)
            }
        }
        OpenUrl => {
            ui.open_url_panel();
            Action::None
        }
        ShowDownloads => {
            refresh_downloads_panel(ui);
            ui.open_downloads_panel();
            Action::None
        }
        TogglePlaylist => {
            ui.toggle_playlist();
            Action::None
        }
        PlayPause => {
            let paused = mpv.get_flag("pause").unwrap_or(false);
            let _ = mpv.set_prop("pause", if paused { "no" } else { "yes" });
            show(mpv, if paused { "Play" } else { "Pause" });
            Action::None
        }
        Stop => {
            let _ = mpv.set_prop("pause", "yes");
            seek_abs(mpv, 0);
            show(mpv, "Stop");
            Action::None
        }
        Previous => Action::Previous,
        Next => Action::Next,
        SelectAudio(id) => {
            let _ = mpv.set_prop("aid", &id.to_string());
            show_track(mpv, "audio", "Audio");
            Action::None
        }
        SelectSubtitle(id) => {
            let value = id.map(|i| i.to_string()).unwrap_or_else(|| "no".into());
            let _ = mpv.set_prop("sid", &value);
            if id.is_some() {
                let _ = mpv.set_prop("sub-visibility", "yes");
            }
            show_track(mpv, "sub", "Subtitle");
            Action::None
        }
        LoadSubtitle => {
            load_subtitle_file(mpv);
            Action::None
        }
        Chapter(id) => {
            let _ = mpv.set_prop("chapter", &id.to_string());
            Action::None
        }
        SetSpeed(hundredths) => {
            set_speed(mpv, ctl, hundredths as f64 / 100.0);
            Action::None
        }
        Recent(i) => match recent_paths.get(i) {
            Some(file) if crate::stream::is_url(file) || std::path::Path::new(file).is_file() => {
                Action::OpenFiles(vec![file.clone()])
            }
            _ => {
                show(mpv, "Recent file no longer exists");
                Action::None
            }
        },
        BookmarkSeek(ms) => {
            seek_abs(mpv, ms);
            show(mpv, &format!("Bookmark {}", ui::format_time(ms)));
            Action::None
        }
        AddBookmark => {
            match db {
                Some(db) => match db.add_bookmark(path, position_ms, "") {
                    Ok(id) => show(
                        mpv,
                        &format!("Bookmark #{id} at {}", ui::format_time(position_ms)),
                    ),
                    Err(e) => show(mpv, &format!("Bookmark failed: {e}")),
                },
                None => show(mpv, "MediaDB unavailable"),
            }
            Action::None
        }
        CycleAspect => {
            ctl.aspect = next_aspect(ctl.aspect);
            apply_aspect(mpv, if window.is_fullscreen() { pot_core::config::AspectMode::Fit } else { ctl.aspect });
            show(mpv, &format!("Aspect: {}", aspect_name(ctl.aspect)));
            Action::None
        }
        CycleRepeat => {
            ctl.repeat = ctl.repeat.next();
            show(mpv, &format!("Repeat {}", ctl.repeat.name()));
            Action::None
        }
        ToggleShuffle => {
            ctl.shuffle = !ctl.shuffle;
            show(
                mpv,
                if ctl.shuffle {
                    "Shuffle on"
                } else {
                    "Shuffle off"
                },
            );
            Action::None
        }
        CycleCache => {
            const STEPS: [u32; 5] = [10, 30, 60, 120, 300];
            ctl.cache_secs = STEPS
                .iter()
                .copied()
                .find(|s| *s > ctl.cache_secs)
                .unwrap_or(STEPS[0]);
            apply_cache_prop(mpv, ctl.cache_secs);
            show(mpv, &format!("Buffering cache: {}s", ctl.cache_secs));
            Action::None
        }
        CycleRotate => {
            ctl.rotate = (ctl.rotate + 90) % 360;
            let _ = mpv.set_prop("video-rotate", &ctl.rotate.to_string());
            show(mpv, &format!("Rotate {}°", ctl.rotate));
            Action::None
        }
        ToggleDeinterlace => {
            ctl.deinterlace = !ctl.deinterlace;
            let _ = mpv.set_prop("deinterlace", if ctl.deinterlace { "yes" } else { "no" });
            show(
                mpv,
                if ctl.deinterlace {
                    "Deinterlace on"
                } else {
                    "Deinterlace off"
                },
            );
            Action::None
        }
        SubDelay(delta) => {
            ctl.sub_delay_ms = (ctl.sub_delay_ms + delta).clamp(-60_000, 60_000);
            let _ = mpv.set_prop(
                "sub-delay",
                &format!("{:.3}", ctl.sub_delay_ms as f64 / 1000.0),
            );
            show(mpv, &format!("Subtitle delay {:+} ms", ctl.sub_delay_ms));
            Action::None
        }
        AudioDelay(delta) => {
            ctl.audio_delay_ms = (ctl.audio_delay_ms + delta).clamp(-60_000, 60_000);
            let _ = mpv.set_prop(
                "audio-delay",
                &format!("{:.3}", ctl.audio_delay_ms as f64 / 1000.0),
            );
            show(mpv, &format!("Audio delay {:+} ms", ctl.audio_delay_ms));
            Action::None
        }
        SubDelayReset => {
            ctl.sub_delay_ms = 0;
            let _ = mpv.set_prop("sub-delay", "0");
            show(mpv, "Subtitle sync: default (0 ms)");
            Action::None
        }
        ResetBothSync => {
            ctl.sub_delay_ms = 0;
            ctl.audio_delay_ms = 0;
            let _ = mpv.set_prop("sub-delay", "0");
            let _ = mpv.set_prop("audio-delay", "0");
            show(mpv, "Subtitle/Audio sync: default (0 ms)");
            Action::None
        }
        AudioDelayReset => {
            ctl.audio_delay_ms = 0;
            let _ = mpv.set_prop("audio-delay", "0");
            show(mpv, "Audio sync: default (0 ms)");
            Action::None
        }
        CycleSubColor => {
            ctl.sub_color = next_in(&SUB_COLOURS, &ctl.sub_color).to_string();
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!(
                    "Subtitle colour: {}",
                    crate::menu::colour_name(&ctl.sub_color)
                ),
            );
            Action::None
        }
        CycleSubBorderColor => {
            ctl.sub_border_color = next_in(&SUB_COLOURS, &ctl.sub_border_color).to_string();
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!(
                    "Outline colour: {}",
                    crate::menu::colour_name(&ctl.sub_border_color)
                ),
            );
            Action::None
        }
        SubFontSize(d) => {
            ctl.sub_font_size = (ctl.sub_font_size as i32 + d).clamp(20, 120) as u32;
            apply_sub_style(mpv, ctl);
            show(mpv, &format!("Subtitle font size: {}", ctl.sub_font_size));
            Action::None
        }
        SubBorder(d) => {
            ctl.sub_border_size = (ctl.sub_border_size + d as f32 / 10.0).clamp(0.0, 10.0);
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!("Subtitle outline: {:.1}", ctl.sub_border_size),
            );
            Action::None
        }
        CycleSubStyle => {
            ctl.sub_border_style = if ctl.sub_border_style == "opaque-box" {
                "outline-and-shadow".into()
            } else {
                "opaque-box".into()
            };
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!("Subtitle border style: {}", ctl.sub_border_style),
            );
            Action::None
        }
        SubShadow(d) => {
            ctl.sub_shadow_offset = (ctl.sub_shadow_offset + d as f32 / 10.0).clamp(0.0, 10.0);
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!("Subtitle shadow: {:.1}", ctl.sub_shadow_offset),
            );
            Action::None
        }
        CycleSubBack => {
            ctl.sub_back_color = next_in(&SUB_BACKS, &ctl.sub_back_color).to_string();
            if ctl.sub_back_color != "#00000000" {
                ctl.sub_border_style = "opaque-box".into();
            }
            apply_sub_style(mpv, ctl);
            show(
                mpv,
                &format!(
                    "Subtitle background: {}",
                    crate::menu::back_name(&ctl.sub_back_color)
                ),
            );
            Action::None
        }
        ToggleNormalize => {
            ctl.audio_normalize = !ctl.audio_normalize;
            let _ = mpv.set_prop(
                "af",
                if ctl.audio_normalize {
                    "dynaudnorm=f=250:g=15"
                } else {
                    ""
                },
            );
            show(
                mpv,
                if ctl.audio_normalize {
                    "Normalize volume: on"
                } else {
                    "Normalize volume: off"
                },
            );
            Action::None
        }
        WindowSize(percent) => {
            match resize_window_for_video(mpv, window, ui, percent) {
                Some((w, h)) => show(
                    mpv,
                    &format!(
                        "Window {}: {w}x{h}",
                        if percent == 0 {
                            "fit to screen".to_string()
                        } else {
                            format!("{percent}%")
                        }
                    ),
                ),
                None => show(mpv, "Window size: no video yet"),
            }
            Action::None
        }
        ToggleAutoResize => {
            ctl.auto_resize_window = !ctl.auto_resize_window;
            show(
                mpv,
                &format!(
                    "Auto resize window: {}",
                    if ctl.auto_resize_window { "on" } else { "off" }
                ),
            );
            if ctl.auto_resize_window {
                let _ = resize_window_for_video(mpv, window, ui, 100);
            }
            Action::None
        }
        TogglePasteToPlay => {
            ctl.paste_to_play = !ctl.paste_to_play;
            show(
                mpv,
                &format!(
                    "Paste link to play (Ctrl+V): {}",
                    if ctl.paste_to_play { "on" } else { "off" }
                ),
            );
            Action::None
        }
        AlwaysOnTop => {
            let on = window.toggle_always_on_top();
            show(
                mpv,
                if on {
                    "Always on top: on"
                } else {
                    "Always on top: off"
                },
            );
            Action::None
        }
        Fullscreen => {
            window.toggle_fullscreen();
            Action::None
        }
        Screenshot => {
            match screenshot(mpv) {
                Ok(path) => show(mpv, &format!("Saved {}", path.display())),
                Err(e) => show(mpv, &format!("Screenshot failed: {e}")),
            }
            Action::None
        }
        Exit => Action::Quit,
        AdjustFilter(kind, delta) => {
            const NAMES: [&str; 5] = ["brightness", "contrast", "saturation", "gamma", "hue"];
            let i = (kind as usize).min(4);
            ctl.filters[i] = (ctl.filters[i] + delta).clamp(-100, 100);
            let _ = mpv.set_prop(NAMES[i], &ctl.filters[i].to_string());
            show(mpv, &format!("{}: {}", NAMES[i], ctl.filters[i]));
            Action::None
        }
        ResetFilters => {
            ctl.filters = [0; 5];
            for name in ["brightness", "contrast", "saturation", "gamma", "hue"] {
                let _ = mpv.set_prop(name, "0");
            }
            show(mpv, "Filters reset");
            Action::None
        }
        ShowAbout => {
            show(
                mpv,
                &format!(
                    "PotMPV {} — mpv engine, MIT licence",
                    env!("CARGO_PKG_VERSION")
                ),
            );
            Action::None
        }
        ShowInfo => {
            let codec = mpv.get_string("video-codec").unwrap_or_default();
            let audio = mpv.get_string("audio-codec").unwrap_or_default();
            let w = mpv.get_i64("video-params/w").unwrap_or(0);
            let h = mpv.get_i64("video-params/h").unwrap_or(0);
            show(
                mpv,
                &format!("{codec} {w}x{h} · {audio} · {}", crate::stream::display_name(path)),
            );
            Action::None
        }
        // Navigation actions are handled by Menu::navigate before this.
        ShowAudio | ShowSubtitle | ShowChapters | ShowSpeed | ShowRecent | ShowBookmarks
        | ShowSettings | ShowOpen | ShowTools | ShowAlbum | ShowPlayback | ShowVideo | ShowMisc
        | ShowFilters | ShowSubtitleStyle | Back => Action::None,
    }
}

fn aspect_name(aspect: pot_core::config::AspectMode) -> &'static str {
    use pot_core::config::AspectMode::*;
    match aspect {
        Fit => "fit",
        Crop => "crop",
        Stretch => "stretch",
        Keep16x9 => "16:9",
    }
}

fn next_aspect(aspect: pot_core::config::AspectMode) -> pot_core::config::AspectMode {
    use pot_core::config::AspectMode::*;
    match aspect {
        Fit => Crop,
        Crop => Stretch,
        Stretch => Keep16x9,
        Keep16x9 => Fit,
    }
}

fn apply_aspect(mpv: &mut Mpv, aspect: pot_core::config::AspectMode) {
    // Set all three properties every time so no state leaks between modes
    // (e.g. panscan surviving Crop -> Stretch).
    let (keepaspect, panscan, override_aspect) = aspect_props(aspect);
    let _ = mpv.set_prop("keepaspect", keepaspect);
    let _ = mpv.set_prop("panscan", panscan);
    let _ = mpv.set_prop("video-aspect-override", override_aspect);
}

fn aspect_props(
    aspect: pot_core::config::AspectMode,
) -> (&'static str, &'static str, &'static str) {
    use pot_core::config::AspectMode::*;
    match aspect {
        Fit => ("yes", "0", "no"),
        Crop => ("yes", "1", "no"),
        Stretch => ("no", "0", "no"),
        Keep16x9 => ("yes", "0", "16:9"),
    }
}

/// Zenity is present on GNOME/XFCE/Cinnamon desktops; kdialog covers KDE.
/// Both run synchronously, which is fine: the menu is closed while the
/// modal file picker is up.
pub(crate) fn pick_files() -> Vec<String> {
    if let Ok(out) = zenity_command()
        .args([
            "--file-selection",
            "--multiple",
            "--separator=\n",
            "--title=Open media",
        ])
        .output()
    {
        if out.status.success() {
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
        }
        return Vec::new();
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            ".",
            "Video files (*.mkv *.mp4 *.avi *.webm *.mov *.ts)|All files (*)",
            "--multiple",
            "--separate-output",
        ])
        .output()
    {
        if out.status.success() {
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Paste-a-link dialog for streaming (YouTube etc. via yt-dlp, direct
/// HLS/HTTP straight to mpv).
pub(crate) fn pick_url() -> Option<String> {
    if let Ok(out) = zenity_command()
        .args([
            "--entry",
            "--title=Open URL",
            "--text=Paste a stream or YouTube link:",
            "--width=520",
        ])
        .output()
    {
        if out.status.success() {
            let url = crate::stream::normalize_url(&String::from_utf8_lossy(&out.stdout));
            if crate::stream::is_url(&url) {
                return Some(url);
            }
        }
        return None;
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--inputbox", "Paste a stream or video page URL:"])
        .output()
    {
        if out.status.success() {
            let url = crate::stream::normalize_url(&String::from_utf8_lossy(&out.stdout));
            if crate::stream::is_url(&url) {
                return Some(url);
            }
        }
    }
    None
}

fn pick_subtitle_file() -> Option<String> {
    if let Ok(out) = zenity_command()
        .args([
            "--file-selection",
            "--title=Load subtitle",
            "--file-filter=Subtitles | *.srt *.vtt *.ass *.ssa *.sub",
            "--file-filter=All files | *",
        ])
        .output()
    {
        if out.status.success() {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !path.is_empty() {
                return Some(path);
            }
        }
        return None;
    }
    if let Ok(out) = std::process::Command::new("kdialog")
        .args([
            "--getopenfilename",
            ".",
            "Subtitle files (*.srt *.vtt *.ass *.ssa *.sub)|All files (*)",
        ])
        .output()
    {
        if out.status.success() {
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !path.is_empty() {
                return Some(path);
            }
        }
    }
    None
}

fn slider_command(seek: bool, value: f32, duration_ms: u64) -> Command {
    if seek {
        Command::SeekAbsolute {
            ms: (value as f64 * duration_ms as f64) as u64,
        }
    } else {
        Command::SetVolume {
            percent: (value * 100.0).round() as i32,
        }
    }
}

fn set_speed(mpv: &mut Mpv, ctl: &mut Controls, speed: f64) {
    ctl.speed = speed.clamp(0.25, 4.0);
    let _ = mpv.set_prop("speed", &format!("{:.3}", ctl.speed));
    show(mpv, &format!("Speed {:.2}x", ctl.speed));
}

fn seek_abs(mpv: &mut Mpv, ms: u64) {
    let _ = mpv.command(&[
        "seek",
        &format!("{:.3}", ms as f64 / 1000.0),
        "absolute+exact",
    ]);
}

const SUB_COLOURS: [&str; 7] = [
    "#FFFFFF", "#FFFF00", "#00FFFF", "#00FF00", "#FFC0CB", "#FFA500", "#000000",
];
const SUB_BACKS: [&str; 4] = ["#00000000", "#80000000", "#C0000000", "#FF000000"];

fn next_in<'a>(list: &[&'a str], current: &str) -> &'a str {
    let i = list
        .iter()
        .position(|c| c.eq_ignore_ascii_case(current))
        .unwrap_or(0);
    list[(i + 1) % list.len()]
}

/// Push the persisted subtitle style into mpv, live.
fn apply_sub_style(mpv: &mut Mpv, ctl: &Controls) {
    let _ = mpv.set_prop("sub-color", &ctl.sub_color);
    let _ = mpv.set_prop("sub-font-size", &ctl.sub_font_size.to_string());
    if !ctl.sub_font_family.trim().is_empty() {
        let _ = mpv.set_prop("sub-font", ctl.sub_font_family.trim());
    }
    let _ = mpv.set_prop("sub-border-size", &format!("{:.1}", ctl.sub_border_size));
    let _ = mpv.set_prop("sub-border-color", &ctl.sub_border_color);
    let _ = mpv.set_prop("sub-border-style", &ctl.sub_border_style);
    let _ = mpv.set_prop(
        "sub-shadow-offset",
        &format!("{:.1}", ctl.sub_shadow_offset),
    );
    let _ = mpv.set_prop("sub-back-color", &ctl.sub_back_color);
}

fn show(mpv: &mut Mpv, text: &str) {
    let _ = mpv.command(&["show-text", text, "1400"]);
}

fn screenshot(mpv: &mut Mpv) -> Result<PathBuf, String> {
    let dir = screenshot_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = dir.join(format!("PotMPV_{stamp}.png"));
    let name = path.to_string_lossy().into_owned();
    mpv.command(&["screenshot-to-file", &name, "video"])?;
    // screenshot-to-file completes asynchronously on some builds; only
    // report success once the PNG is actually on disk.
    for _ in 0..50 {
        if std::fs::metadata(&path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
        {
            return Ok(path);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(format!("mpv did not write {}", path.display()))
}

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

fn save_position(db: Option<&pot_db::MediaDb>, path: &str, position_ms: u64, duration_ms: u64) {
    if crate::stream::is_url(path) {
        return;
    }
    if let Some(db) = db {
        let _ = db.save_resume(path, position_ms, duration_ms);
    }
}

/// Borderless resize hit zones. Returns the edge under `(x, y)`.
pub(crate) fn resize_edge(x: f64, y: f64, width: usize, height: usize) -> Option<ResizeEdge> {
    use ResizeEdge::*;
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


/// Where a track starts. Resume applies only to the same local file;
/// a new stream always starts at 0, never at the previous video's
/// position. An explicit --start applies to the first track only.
fn decide_start_ms(
    first_track: bool,
    opts_start_ms: u64,
    is_url: bool,
    resume_ms: Option<u64>,
    probed_duration_ms: Option<u64>,
) -> Option<u64> {
    let start = if first_track && opts_start_ms > 0 {
        Some(opts_start_ms)
    } else if !is_url {
        resume_ms.filter(|ms| *ms > 3_000)
    } else {
        None
    };
    start.and_then(|ms| match probed_duration_ms {
        // Resume at/after the end would EOF instantly; start over.
        Some(dur) if dur > 0 && ms + 1_000 >= dur => None,
        Some(dur) if dur > 0 => Some(ms.min(dur - 1_000)),
        _ => Some(ms),
    })
}

#[cfg(test)]
mod start_tests {
    use super::decide_start_ms;

    #[test]
    fn new_stream_starts_at_zero() {
        // Even with a saved position floating around, a stream (a
        // different video) never inherits it.
        assert_eq!(decide_start_ms(false, 0, true, Some(600_000), None), None);
        assert_eq!(decide_start_ms(true, 0, true, Some(600_000), None), None);
    }

    #[test]
    fn same_local_file_resumes() {
        assert_eq!(
            decide_start_ms(false, 0, false, Some(600_000), Some(3_600_000)),
            Some(600_000)
        );
        // Near the end: start over instead of instant EOF.
        assert_eq!(
            decide_start_ms(false, 0, false, Some(3_599_500), Some(3_600_000)),
            None
        );
        // Tiny positions are not worth resuming.
        assert_eq!(decide_start_ms(false, 0, false, Some(1_000), None), None);
    }

    #[test]
    fn explicit_start_first_track_only() {
        assert_eq!(decide_start_ms(true, 42_000, true, None, None), Some(42_000));
        assert_eq!(decide_start_ms(false, 42_000, false, None, None), None);
    }
}
