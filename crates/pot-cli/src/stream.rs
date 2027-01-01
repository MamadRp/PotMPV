//! Stream URL handling.
//!
//! Plain HTTP(S)/HLS/RTSP URLs go straight to ffmpeg. Web pages from the
//! usual video sites are resolved to a media URL with `yt-dlp` when it is
//! installed (PotMPV shells out to its own download modules for the same
//! job). Direct links never touch yt-dlp.

use std::process::Command;

/// Directory for PotMPV's own streaming helpers (Node runtime, PO-token
/// provider). Everything lives under the user's home; nothing touches
/// the browser, no login and no cookies are ever used.
pub fn pot_data_dir() -> std::path::PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        return std::path::Path::new(&home).join(".local/share/pot");
    }
    std::path::PathBuf::from(".local/share/pot")
}

/// Bundled modern Node (yt-dlp needs a JS runtime; distro Node is often
/// too old for the PO-token provider). Falls back to system `node`.
pub fn node_path() -> String {
    let bundled = pot_data_dir().join("node-v22.14.0-linux-x64/bin/node");
    if bundled.is_file() {
        return bundled.to_string_lossy().into_owned();
    }
    "node".to_string()
}

fn pot_server_up() -> bool {
    use std::io::{Read, Write};
    let addr: std::net::SocketAddr = "127.0.0.1:4416".parse().unwrap();
    if let Ok(mut stream) =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300))
    {
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
        let _ = stream.write_all(b"GET /ping HTTP/1.0\r\n\r\n");
        let mut buf = [0u8; 256];
        if let Ok(n) = stream.read(&mut buf) {
            return String::from_utf8_lossy(&buf[..n]).contains("server_uptime");
        }
    }
    false
}

/// One-time automatic setup of the no-login YouTube stack: modern Node,
/// the bgutil PO-token provider (plugin + local server). YouTube's bot
/// check rejects plain yt-dlp from many IPs; a locally generated PO
/// token satisfies it without any account, cookies or browser access.
/// Runs only when the pieces are missing; failures are non-fatal.
fn install_youtube_support() {
    let dir = pot_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let script = r#"
set -e
DIR="$HOME/.local/share/pot"
mkdir -p "$DIR"
if [ ! -x "$DIR/node-v22.14.0-linux-x64/bin/node" ]; then
  curl -fsSL https://nodejs.org/dist/v22.14.0/node-v22.14.0-linux-x64.tar.xz -o /tmp/pot-node.tar.xz
  tar -xJf /tmp/pot-node.tar.xz -C "$DIR"
fi
export PATH="$DIR/node-v22.14.0-linux-x64/bin:$PATH"
if [ ! -d "$DIR/bgutil-ytdlp-pot-provider/.git" ]; then
  git clone --depth 1 https://github.com/Brainicism/bgutil-ytdlp-pot-provider.git "$DIR/bgutil-ytdlp-pot-provider"
fi
cd "$DIR/bgutil-ytdlp-pot-provider/server"
[ -f build/main.js ] || { npm install --no-audit --no-fund && npx tsc; }
mkdir -p "$HOME/.config/yt-dlp/plugins/bgutil"
cp -r "$DIR/bgutil-ytdlp-pot-provider/plugin/yt_dlp_plugins" "$HOME/.config/yt-dlp/plugins/bgutil/"
"#;
    eprintln!("pot: setting up YouTube streaming support (one time, no login needed)…");
    let _ = Command::new("sh").arg("-c").arg(script).status();
}

/// Make sure the local PO-token server is running before a YouTube
/// stream/download. Installs the stack automatically on first use.
pub fn ensure_youtube_support() {
    if pot_server_up() {
        return;
    }
    let server = pot_data_dir().join("bgutil-ytdlp-pot-provider/server/build/main.js");
    if !server.is_file() {
        install_youtube_support();
    }
    if server.is_file() {
        let _ = Command::new(node_path())
            .arg(&server)
            .args(["--port", "4416"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        for _ in 0..50 {
            if pot_server_up() {
                eprintln!("pot: YouTube PO-token provider ready (no login/cookies)");
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    eprintln!("pot: PO-token provider unavailable; YouTube may block this IP");
}

pub fn plugin_dir() -> std::path::PathBuf {
    if let Some(home) = std::env::var_os("HOME") {
        return std::path::Path::new(&home).join(".config/yt-dlp/plugins/bgutil");
    }
    std::path::PathBuf::from(".config/yt-dlp/plugins/bgutil")
}

pub fn is_youtube(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("youtube.com") || lower.contains("youtu.be")
}

/// Normalise a pasted link (trim whitespace).
pub fn normalize_url(text: &str) -> String {
    text.trim().to_string()
}

/// Schemes the player can hand to ffmpeg without a local file.
pub fn is_url(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "http://", "https://", "rtsp://", "rtmp://", "rtmps://", "udp://", "tcp://", "mms://",
        "mmsh://",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

/// Preferred yt-dlp binary: a user-installed fresh copy beats the
/// distro one (extractors rot fast; YouTube breaks old versions).
pub fn ytdlp_path() -> String {
    if let Ok(tool) = std::env::var("POT_YTDLP") {
        return tool;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local = std::path::Path::new(&home).join(".local/bin/yt-dlp");
        if local.is_file() {
            return local.to_string_lossy().into_owned();
        }
    }
    "yt-dlp".to_string()
}

#[allow(dead_code)]
pub fn needs_extractor(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    [
        "youtube.com",
        "youtu.be",
        "vimeo.com",
        "dailymotion.com",
        "twitch.tv",
        "soundcloud.com",
        "bilibili.com",
        "rumble.com",
        "odysee.com",
        "nicovideo.jp",
        "vk.com/video",
    ]
    .iter()
    .any(|host| lower.contains(host))
}

/// yt-dlp format selector for a requested quality. Single-file formats are
/// preferred so the resolved URL already carries audio; separate video+audio
/// URLs would need ffmpeg merging.
#[allow(dead_code)]
pub fn format_for(quality: &str) -> String {
    let quality = quality.trim().to_ascii_lowercase();
    let quality = quality.strip_suffix('p').unwrap_or(&quality);
    match quality {
        "" | "best" => "b[ext=mp4]/b".to_string(),
        "worst" => "w[ext=mp4]/w".to_string(),
        q if q.chars().all(|c| c.is_ascii_digit()) => {
            format!("b[height<={q}][ext=mp4]/b[height<={q}]/b")
        }
        _ => "b[height<=1080][ext=mp4]/b[height<=1080]/b".to_string(),
    }
}

/// True for the quality names accepted by `--quality`.
pub fn valid_quality(quality: &str) -> bool {
    let q = quality.trim().to_ascii_lowercase();
    let q = q.strip_suffix('p').unwrap_or(&q);
    matches!(q, "best" | "worst")
        || (!q.is_empty() && q.len() <= 4 && q.chars().all(|c| c.is_ascii_digit()))
}

/// Human-readable stream failure. YouTube's bot check is an IP problem,
/// not a player bug — say so plainly instead of mpv's raw log line.
pub fn friendly_stream_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("sign in to confirm") || lower.contains("not a bot")
        || lower.contains("login_required") || lower.contains("po token")
    {
        return "YouTube blocked this IP (bot check). Change VPN/server and try again.".into();
    }
    if lower.contains("unrecognized file format") {
        return "Could not open this stream (unrecognized format or blocked link).".into();
    }
    raw.trim().to_string()
}

/// Resolve a page URL to a direct stream URL. Returns the input unchanged
/// when it is already direct, when yt-dlp is missing, or when extraction
/// fails — ffmpeg then gets its own chance at the URL.
#[allow(dead_code)]
pub fn resolve(url: &str, quality: &str) -> String {
    let normalized = normalize_url(url);
    let url = normalized.as_str();
    if !is_url(url) || !needs_extractor(url) {
        return url.to_string();
    }
    if is_youtube(url) {
        ensure_youtube_support();
    }
    let tool = ytdlp_path();
    let format = std::env::var("POT_YTDLP_FORMAT").unwrap_or_else(|_| format_for(quality));
    let output = Command::new(&tool)
        .args([
            "--no-playlist",
            "--no-warnings",
            "--js-runtimes",
            &format!("node:{}", node_path()),
            "-f",
            &format,
            "-g",
            "--",
            url,
        ])
        .output();
    let Ok(output) = output else {
        eprintln!("pot: yt-dlp not found; passing the URL to ffmpeg directly");
        return url.to_string();
    };
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let line = err.lines().last().unwrap_or("unknown error");
        eprintln!("pot: yt-dlp could not resolve the page ({line}); trying the URL directly");
        return url.to_string();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    match text.lines().map(str::trim).find(|l| !l.is_empty()) {
        Some(direct) => {
            eprintln!("pot: stream resolved via yt-dlp");
            direct.to_string()
        }
        None => url.to_string(),
    }
}

/// A short label for OSD/title use: the original page/file name rather than
/// a resolved CDN URL with tokens and query strings.
pub fn display_name(original: &str) -> String {
    if !is_url(original) {
        return std::path::Path::new(original)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| original.to_string());
    }
    let host = original
        .split("://")
        .nth(1)
        .unwrap_or(original)
        .split('/')
        .next()
        .unwrap_or(original);
    format!("{host} (stream)")
}

/// Live state of a background stream download (yt-dlp writing straight
/// to disk; nothing is buffered in RAM, so multi-GB films are fine and
/// `--continue` resumes the `.part` file after an interruption).
#[derive(Debug, Clone, Default)]
pub struct DownloadState {
    /// Source URL, so the seek bar can show this download's progress
    /// when the same stream is playing.
    pub url: String,
    pub percent: Option<f64>,
    pub speed: String,
    pub eta: String,
    pub file: Option<String>,
    pub error: Option<String>,
    pub finished: bool,
    /// Exact video title (or file stem) shown in the download manager.
    pub title: String,
    /// Destination folder shown in the download manager.
    pub dir: String,
    /// Completion/error already announced in the OSD.
    pub notified: bool,
    /// Real-file cache download (streaming into ~/.cache/pot): bytes of
    /// the growing .mkv written so far.
    pub downloaded_bytes: u64,
    /// Estimated total size when yt-dlp reports one.
    pub total_bytes: Option<u64>,
    /// Media seconds already in the cache file (ffmpeg progress), the
    /// honest buffered-bar fraction when paired with `duration_secs`.
    pub media_secs: Option<f64>,
    pub duration_secs: Option<f64>,
    /// Growing/final cache file path (`.mkv.part` while downloading).
    pub cache_file: Option<String>,
    /// True once yt-dlp resolved the page (title/duration known).
    pub resolved: bool,
    /// Live stream: no real-file buffering, direct playback instead.
    pub live: bool,
}

pub type SharedDownload = std::sync::Arc<std::sync::Mutex<DownloadState>>;

/// Parse one yt-dlp progress line:
/// `[download]  12.3% of  1.40GiB at    2.40MiB/s ETA 08:31`
pub fn parse_progress(line: &str) -> Option<(f64, String, String)> {
    let line = line.trim();
    if !line.starts_with("[download]") || !line.contains('%') {
        return None;
    }
    let pct: f64 = line
        .split('%')
        .next()?
        .rsplit(char::is_whitespace)
        .next()?
        .parse()
        .ok()?;
    let speed = line
        .split(" at ")
        .nth(1)
        .map(|rest| rest.split_whitespace().next().unwrap_or("").to_string())
        .unwrap_or_default();
    let eta = line
        .split(" ETA ")
        .nth(1)
        .map(|rest| rest.split_whitespace().next().unwrap_or("").to_string())
        .unwrap_or_default();
    Some((pct, speed, eta))
}

/// Human network rate for the bottom bar, e.g. `2.4 MB/s`.
pub fn format_rate(bytes_per_sec: f64) -> String {
    if bytes_per_sec >= 1_000_000.0 {
        format!("{:.1} MB/s", bytes_per_sec / 1_000_000.0)
    } else if bytes_per_sec >= 1_000.0 {
        format!("{:.0} KB/s", bytes_per_sec / 1_000.0)
    } else {
        format!("{:.0} B/s", bytes_per_sec.max(0.0))
    }
}

/// Filename-safe exact title: only path separators / NUL are replaced,
/// everything else (spaces, Persian, episode names) is preserved.
pub fn save_stem(title: &str) -> String {
    let stem = title.trim().replace(['/', '\\', '\0'], "-");
    let stem = stem.trim().trim_end_matches('.').trim();
    if stem.is_empty() {
        "video".to_string()
    } else {
        stem.chars().take(180).collect()
    }
}

/// Default Save destination: ~/Videos/PotMPV.
pub fn save_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join("Videos").join("PotMPV")
}

/// Start downloading `url` into `dir` in a background thread. The file
/// name comes from the stream title; progress lands in the shared state.
pub fn start_download(url: &str, dir: &std::path::Path) -> SharedDownload {
    start_download_named(url, dir, None)
}

/// Like `start_download`, but the saved file is named exactly after
/// `title` (the playing video's title). `--continue` resumes a partial
/// `.part`, so Save completes what buffering already fetched.
pub fn start_download_named(
    url: &str,
    dir: &std::path::Path,
    title: Option<&str>,
) -> SharedDownload {
    let normalized = normalize_url(url);
    let url = normalized.as_str();
    let state: SharedDownload = std::sync::Arc::new(std::sync::Mutex::new(DownloadState {
        url: url.to_string(),
        title: title.map(save_stem).unwrap_or_default(),
        dir: dir.display().to_string(),
        ..DownloadState::default()
    }));
    let shared = state.clone();
    let url = url.to_string();
    let dir = dir.to_path_buf();
    let title = title.map(|t| t.to_string());
    std::thread::spawn(move || {
        if is_youtube(&url) {
            ensure_youtube_support();
        }
        let _ = std::fs::create_dir_all(&dir);
        let tool = ytdlp_path();
        let template = match &title {
            // Literal exact title; %% escapes yt-dlp template syntax.
            Some(t) => dir.join(format!("{}.%(ext)s", save_stem(t).replace('%', "%%"))),
            None => dir.join("%(title)s.%(ext)s"),
        }
        .to_string_lossy()
        .into_owned();
        let child = Command::new(&tool)
            .args([
                "--js-runtimes",
                &format!("node:{}", node_path()),
                "--newline",
                "--no-playlist",
                "--continue",
                "--no-warnings",
                "-f",
                "bv*+ba/b",
                "--merge-output-format",
                "mkv",
                "-o",
                &template,
                "--print",
                "after_move:filepath",
                "--",
                &url,
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                let mut st = shared.lock().unwrap();
                st.error = Some(format!("yt-dlp not available: {e}"));
                st.finished = true;
                return;
            }
        };
        // Drain stderr in parallel so a chatty yt-dlp cannot block on a
        // full pipe while we read stdout.
        let err_thread = child.stderr.take().map(|stderr| {
            std::thread::spawn(move || {
                use std::io::Read;
                let mut text = String::new();
                let _ = std::io::BufReader::new(stderr).read_to_string(&mut text);
                text.lines().last().unwrap_or("").to_string()
            })
        });
        if let Some(stdout) = child.stdout.take() {
            use std::io::BufRead;
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let line = line.trim().to_string();
                if line.is_empty() {
                    continue;
                }
                let mut st = shared.lock().unwrap();
                if let Some((pct, speed, eta)) = parse_progress(&line) {
                    st.percent = Some(pct);
                    if !speed.is_empty() {
                        st.speed = speed;
                    }
                    st.eta = eta;
                } else if std::path::Path::new(&line).is_file() {
                    // `--print after_move:filepath` final path.
                    st.file = Some(line);
                } else if let Some(dest) = line.strip_prefix("[download] Destination: ") {
                    st.file = Some(dest.trim().to_string());
                } else if line.contains("has already been downloaded") {
                    if let Some(path) = line.strip_prefix("[download] ") {
                        st.file = Some(
                            path.trim_end_matches(" has already been downloaded")
                                .trim()
                                .to_string(),
                        );
                    }
                    st.percent = Some(100.0);
                }
            }
        }
        let last_err = err_thread.and_then(|t| t.join().ok()).unwrap_or_default();
        let status = child.wait();
        let mut st = shared.lock().unwrap();
        st.finished = true;
        match status {
            Ok(s) if s.success() => {
                st.percent = Some(100.0);
                // Merged output renames .webm/.mp4 parts to .mkv.
                if let Some(file) = st.file.clone() {
                    if !std::path::Path::new(&file).is_file() {
                        let mkv = std::path::Path::new(&file).with_extension("mkv");
                        if mkv.is_file() {
                            st.file = Some(mkv.to_string_lossy().into_owned());
                        }
                    }
                }
            }
            _ => {
                st.error = Some(if last_err.is_empty() {
                    "download failed".to_string()
                } else {
                    last_err
                });
            }
        }
    });
    state
}

// ---------------------------------------------------------------------------
// Real-file buffering: a stream is downloaded into a real, playable .mkv
// under ~/.cache/pot while it plays, like PotPlayer's cache file. The
// growing file is `<title>.mkv.part`; on completion it is renamed to
// `<title>.mkv`, so it can be kept/renamed as a normal video file. Save
// copies this file instead of downloading the stream a second time.
// ---------------------------------------------------------------------------

/// Where stream cache files live: ~/.cache/pot (same folder mpv's
/// demuxer cache already uses). `POT_CACHE_DIR` overrides it for tests.
pub fn cache_dir() -> std::path::PathBuf {
    if let Ok(dir) = std::env::var("POT_CACHE_DIR") {
        if !dir.trim().is_empty() {
            return std::path::PathBuf::from(dir);
        }
    }
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    home.join(".cache").join("pot")
}

/// Only http(s) streams get real-file buffering; rtsp/udp/live camera
/// style sources keep direct playback.
pub fn cacheable_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// yt-dlp selector matching the quality the player was asked for, with
/// separate video+audio allowed (ffmpeg merges them into the cache
/// file). Mirrors the mpv ytdl-format used for direct streaming.
pub fn cache_format_for(quality: &str) -> String {
    match quality.trim().trim_end_matches('p') {
        "best" | "" => "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b".to_string(),
        "worst" => "wv*+wa/w".to_string(),
        q if q.chars().all(|c| c.is_ascii_digit()) => {
            format!("bv*[height<={q}]+ba/b[height<={q}]/bv*+ba/b")
        }
        _ => "bv*[height<=1080]+ba/b[height<=1080]/bv*+ba/b".to_string(),
    }
}

/// What yt-dlp resolved a page/direct URL to.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedStream {
    pub title: String,
    pub duration_secs: Option<f64>,
    pub total_bytes: Option<u64>,
    pub live: bool,
    /// One direct media URL, or two (video, audio) to merge.
    pub urls: Vec<String>,
}

/// Parse the `--print` + `-g` output of the resolve call. The four
/// printed fields come first (title, duration, filesize_approx,
/// is_live), then one direct URL per line. `NA` means unknown.
pub fn parse_resolved(stdout: &str) -> Option<ResolvedStream> {
    let mut fields: Vec<&str> = Vec::new();
    let mut urls: Vec<String> = Vec::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if is_url(line) {
            urls.push(line.to_string());
        } else if fields.len() < 4 {
            fields.push(line);
        }
    }
    if urls.is_empty() || fields.is_empty() {
        return None;
    }
    let num = |i: usize| -> Option<f64> {
        fields
            .get(i)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| *v > 0.0)
    };
    Some(ResolvedStream {
        title: fields[0].to_string(),
        duration_secs: num(1),
        total_bytes: num(2).map(|v| v as u64),
        live: fields
            .get(3)
            .map(|s| s.eq_ignore_ascii_case("true"))
            .unwrap_or(false),
        urls,
    })
}

/// Buffered fraction 0..=1 from media seconds when known, else bytes.
pub fn buffered_fraction(
    media_secs: Option<f64>,
    duration_secs: Option<f64>,
    downloaded: u64,
    total: Option<u64>,
    finished: bool,
) -> Option<f32> {
    if finished {
        return Some(1.0);
    }
    if let (Some(m), Some(d)) = (media_secs, duration_secs) {
        if d > 0.0 {
            return Some((m / d).clamp(0.0, 1.0) as f32);
        }
    }
    if let Some(t) = total {
        if t > 0 {
            return Some((downloaded as f64 / t as f64).clamp(0.0, 1.0) as f32);
        }
    }
    None
}

/// Classify clipboard text for Ctrl+V paste-to-play: a stream/page URL
/// or an existing local file path plays; anything else is ignored.
/// Quotes and a `file://` prefix from file managers are unwrapped.
pub fn clipboard_media(text: &str) -> Option<String> {
    let mut t = text.trim().trim_matches('"').trim_matches('\'').trim();
    if let Some(rest) = t.strip_prefix("file://") {
        t = rest;
    }
    // First line only: copying a link with trailing junk still plays.
    let first = t.lines().next().unwrap_or("").trim();
    if first.is_empty() {
        return None;
    }
    if is_url(first) {
        return Some(first.to_string());
    }
    if std::path::Path::new(first).is_file() {
        return Some(first.to_string());
    }
    None
}

fn stream_log(msg: &str) {
    eprintln!("{msg}");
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
}

/// Disk cap for the stream cache folder: old cache files are pruned
/// oldest-first above this, and one download never grows past it.
const CACHE_CAP_BYTES: u64 = 32 * 1024 * 1024 * 1024;

fn prune_cache_dir(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = Vec::new();
    let mut total = 0u64;
    for e in entries.flatten() {
        let path = e.path();
        let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if !(name.ends_with(".mkv") || name.ends_with(".mkv.part")) {
            continue;
        }
        if let Ok(meta) = e.metadata() {
            total += meta.len();
            files.push((
                meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                meta.len(),
                path,
            ));
        }
    }
    if total <= CACHE_CAP_BYTES {
        return;
    }
    files.sort_by_key(|f| f.0);
    let recent = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
    for (mtime, len, path) in files {
        if total <= CACHE_CAP_BYTES {
            break;
        }
        if mtime > recent {
            continue; // possibly playing in another window
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
            stream_log(&format!("pot: pruned old stream cache {}", path.display()));
        }
    }
}

struct CacheInner {
    state: SharedDownload,
    cancel: std::sync::atomic::AtomicBool,
    save_requested: std::sync::atomic::AtomicBool,
    save_completed: std::sync::atomic::AtomicBool,
    /// Playback left this stream while a Save was still pending: the
    /// download keeps running and the save thread removes the cache file.
    released: std::sync::atomic::AtomicBool,
    child_pid: std::sync::Mutex<Option<u32>>,
}

/// A stream downloading into a real cache file while it plays.
#[derive(Clone)]
pub struct CacheStream {
    inner: std::sync::Arc<CacheInner>,
}

impl CacheStream {
    pub fn state(&self) -> SharedDownload {
        self.inner.state.clone()
    }

    fn snapshot(&self) -> DownloadState {
        self.inner
            .state
            .lock()
            .map(|st| st.clone())
            .unwrap_or_default()
    }

    /// Resolved exact title, once yt-dlp answered.
    pub fn title(&self) -> Option<String> {
        let st = self.snapshot();
        if st.resolved && !st.title.is_empty() {
            Some(st.title)
        } else {
            None
        }
    }

    /// True when playback may start from the growing file: a few
    /// seconds / megabytes are on disk, or the download already ended.
    pub fn ready_to_play(&self) -> Option<std::path::PathBuf> {
        let st = self.snapshot();
        let file = st.cache_file.as_ref()?;
        let enough = st.downloaded_bytes >= 2 * 1024 * 1024
            || st.media_secs.map(|s| s >= 3.0).unwrap_or(false)
            || (st.finished && st.error.is_none() && st.downloaded_bytes > 0);
        if enough && std::path::Path::new(file).is_file() {
            Some(std::path::PathBuf::from(file))
        } else {
            None
        }
    }

    /// Resolve/download failed or the stream is live: caller falls back
    /// to direct mpv streaming of the original URL.
    pub fn failed(&self) -> Option<String> {
        let st = self.snapshot();
        if st.live {
            return Some("live stream".into());
        }
        if st.finished {
            if let Some(err) = st.error {
                return Some(err);
            }
        }
        None
    }

    pub fn is_finished_ok(&self) -> bool {
        let st = self.snapshot();
        st.finished && st.error.is_none()
    }

    pub fn fraction(&self) -> Option<f32> {
        let st = self.snapshot();
        buffered_fraction(
            st.media_secs,
            st.duration_secs,
            st.downloaded_bytes,
            st.total_bytes,
            st.finished && st.error.is_none(),
        )
    }

    /// Stop the download and delete the cache file (close / next
    /// stream), unless a Save copy is still waiting on it — then the
    /// save thread deletes it after copying.
    pub fn cancel_and_cleanup(&self) {
        use std::sync::atomic::Ordering;
        if self.inner.save_requested.load(Ordering::Relaxed)
            && !self.inner.save_completed.load(Ordering::Relaxed)
        {
            // Killing the download here would make the pending Save fail.
            self.inner.released.store(true, Ordering::Relaxed);
            forget_cache_stream(&self.snapshot().url);
            return;
        }
        self.inner.cancel.store(true, Ordering::Relaxed);
        if let Ok(pid) = self.inner.child_pid.lock() {
            if let Some(pid) = *pid {
                let _ = Command::new("kill").arg(pid.to_string()).status();
            }
        }
        if let Some(file) = self.snapshot().cache_file {
            // Give ffmpeg a beat to die so the unlink is clean.
            std::thread::sleep(std::time::Duration::from_millis(60));
            if std::fs::remove_file(&file).is_ok() {
                stream_log(&format!("pot: removed stream cache {file}"));
            }
        }
        forget_cache_stream(&self.snapshot().url);
    }

    /// Save = copy the already-downloaded cache file to
    /// ~/Videos/PotMPV/<exact title>.mkv. No second download: if the
    /// cache download is still running, the copy waits for that same
    /// download to finish. Returns the panel download state.
    pub fn request_save(&self, title: &str) -> SharedDownload {
        use std::sync::atomic::Ordering;
        self.inner.save_requested.store(true, Ordering::Relaxed);
        let dir = save_dir();
        let stem = save_stem(title).trim_end_matches(".mkv").to_string();
        let state: SharedDownload = std::sync::Arc::new(std::sync::Mutex::new(DownloadState {
            url: self.snapshot().url,
            title: stem.clone(),
            dir: dir.display().to_string(),
            ..DownloadState::default()
        }));
        let shared = state.clone();
        let cache = self.clone();
        std::thread::spawn(move || {
            loop {
                let st = cache.snapshot();
                {
                    let mut out = shared.lock().unwrap();
                    out.percent = buffered_fraction(
                        st.media_secs,
                        st.duration_secs,
                        st.downloaded_bytes,
                        st.total_bytes,
                        st.finished && st.error.is_none(),
                    )
                    .map(|f| f as f64 * 100.0);
                    out.speed = st.speed.clone();
                    out.eta = st.eta.clone();
                }
                if st.finished {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            let st = cache.snapshot();
            let mut out = shared.lock().unwrap();
            out.finished = true;
            let Some(src) = st.cache_file.clone() else {
                out.error = Some("cache file missing".into());
                return;
            };
            if let Some(err) = &st.error {
                out.error = Some(format!("stream download failed: {err}"));
                if cache.inner.released.load(Ordering::Relaxed) {
                    let _ = std::fs::remove_file(&src);
                }
                return;
            }
            let _ = std::fs::create_dir_all(&dir);
            let mut dest = dir.join(format!("{stem}.mkv"));
            let mut n = 2;
            while dest.exists()
                && std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0) != st.downloaded_bytes
            {
                dest = dir.join(format!("{stem} ({n}).mkv"));
                n += 1;
            }
            match copy_atomically(&src, &dest) {
                Ok(bytes) => {
                    out.percent = Some(100.0);
                    out.file = Some(dest.display().to_string());
                    stream_log(&format!(
                        "pot: save copied cache file {src} -> {} ({bytes} bytes, no re-download)",
                        dest.display()
                    ));
                }
                Err(e) => {
                    let _ = std::fs::remove_file(dest.with_extension("mkv.part"));
                    out.error = Some(format!("save copy failed: {e}"));
                }
            }
            drop(out);
            cache
                .inner
                .save_completed
                .store(true, std::sync::atomic::Ordering::Relaxed);
            // Playback already moved on: the cache file can go now.
            if cache.inner.released.load(Ordering::Relaxed)
                || cache.inner.cancel.load(Ordering::Relaxed)
            {
                let _ = std::fs::remove_file(&src);
            }
        });
        state
    }
}

fn cache_registry(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, CacheStream>> {
    static REG: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, CacheStream>>,
    > = std::sync::OnceLock::new();
    REG.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn forget_cache_stream(url: &str) {
    if let Ok(mut reg) = cache_registry().lock() {
        reg.remove(url);
    }
}

/// Start (or reuse) the real-file download for a stream URL. Resolving
/// and downloading happen in a background thread; poll `ready_to_play`
/// / `failed`. Reopening the same URL in one session reuses a finished
/// cache file instead of downloading it again.
pub fn start_cache_stream(url: &str, quality: &str) -> CacheStream {
    let url = normalize_url(url);
    if let Ok(reg) = cache_registry().lock() {
        if let Some(existing) = reg.get(&url) {
            let st = existing.snapshot();
            let usable = st.error.is_none()
                && !st.live
                && st
                    .cache_file
                    .as_ref()
                    .map(|f| std::path::Path::new(f).is_file())
                    .unwrap_or(true);
            if usable {
                return existing.clone();
            }
        }
    }
    let state: SharedDownload = std::sync::Arc::new(std::sync::Mutex::new(DownloadState {
        url: url.clone(),
        dir: cache_dir().display().to_string(),
        ..DownloadState::default()
    }));
    let stream = CacheStream {
        inner: std::sync::Arc::new(CacheInner {
            state,
            cancel: std::sync::atomic::AtomicBool::new(false),
            save_requested: std::sync::atomic::AtomicBool::new(false),
            save_completed: std::sync::atomic::AtomicBool::new(false),
            released: std::sync::atomic::AtomicBool::new(false),
            child_pid: std::sync::Mutex::new(None),
        }),
    };
    if let Ok(mut reg) = cache_registry().lock() {
        reg.insert(url.clone(), stream.clone());
    }
    let worker = stream.clone();
    let quality = quality.to_string();
    std::thread::spawn(move || cache_worker(&worker, &url, &quality));
    stream
}

/// ffmpeg can exit 0 when the connection drops mid-download, leaving a
/// truncated file. Only call it complete when the downloaded media
/// duration reaches the resolved video duration (small tolerance for
/// container rounding); unknown durations cannot be judged.
fn download_looks_complete(media_secs: Option<f64>, duration_secs: Option<f64>) -> bool {
    match (media_secs, duration_secs) {
        (Some(media), Some(duration)) if duration > 0.0 => {
            media + (duration * 0.02).max(5.0) >= duration
        }
        _ => true,
    }
}

/// Copy via a `.part` sibling then rename, so closing the app mid-Save
/// never leaves a partial file that looks like a finished .mkv.
fn copy_atomically(src: &str, dest: &std::path::Path) -> std::io::Result<u64> {
    let part = dest.with_extension("mkv.part");
    let bytes = std::fs::copy(src, &part)?;
    std::fs::rename(&part, dest)?;
    Ok(bytes)
}

fn cache_worker(stream: &CacheStream, url: &str, quality: &str) {
    use std::sync::atomic::Ordering;
    let fail = |msg: String| {
        let mut st = stream.inner.state.lock().unwrap();
        st.error = Some(msg);
        st.finished = true;
    };
    if is_youtube(url) {
        ensure_youtube_support();
    }
    if stream.inner.cancel.load(Ordering::Relaxed) {
        return;
    }
    // Resolve page/direct URL to direct media URL(s) + metadata.
    let tool = ytdlp_path();
    let format = std::env::var("POT_YTDLP_FORMAT").unwrap_or_else(|_| cache_format_for(quality));
    let output = Command::new(&tool)
        .args([
            "--no-playlist",
            "--no-warnings",
            "--js-runtimes",
            &format!("node:{}", node_path()),
            "-f",
            &format,
            "--print",
            "%(title)s",
            "--print",
            "%(duration)s",
            "--print",
            "%(filesize_approx)s",
            "--print",
            "%(is_live)s",
            "-g",
            "--",
            url,
        ])
        .output();
    let resolved = match output {
        Ok(out) if out.status.success() => {
            parse_resolved(&String::from_utf8_lossy(&out.stdout))
        }
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let line = err.lines().last().unwrap_or("resolve failed").to_string();
            stream_log(&format!("pot: cache resolve failed ({line}); direct streaming"));
            fail(line);
            return;
        }
        Err(e) => {
            fail(format!("yt-dlp not available: {e}"));
            return;
        }
    };
    let Some(resolved) = resolved else {
        fail("could not resolve stream".into());
        return;
    };
    // Live (or duration-less HLS) cannot be a growing file with an end;
    // direct streaming handles it.
    let hls = url.to_ascii_lowercase().contains(".m3u8");
    if resolved.live || (hls && resolved.duration_secs.is_none()) {
        let mut st = stream.inner.state.lock().unwrap();
        st.title = save_stem(&resolved.title);
        st.resolved = true;
        st.live = true;
        st.finished = true;
        stream_log("pot: live stream; direct playback, no cache file");
        return;
    }
    let dir = cache_dir();
    let _ = std::fs::create_dir_all(&dir);
    prune_cache_dir(&dir);
    let stem = save_stem(&resolved.title).trim_end_matches(".mkv").to_string();
    let mut final_path = dir.join(format!("{stem}.mkv"));
    let mut n = 2;
    while final_path.exists() || final_path.with_extension("mkv.part").exists() {
        // Same title, different video (or a leftover): keep both.
        if final_path.exists() {
            // A finished file with this exact title may be this same
            // video from an earlier session; still do not overwrite it.
        }
        final_path = dir.join(format!("{stem} ({n}).mkv"));
        n += 1;
        if n > 99 {
            break;
        }
    }
    let part_path = final_path.with_extension("mkv.part");
    {
        let mut st = stream.inner.state.lock().unwrap();
        st.title = stem.clone();
        st.resolved = true;
        st.duration_secs = resolved.duration_secs;
        st.total_bytes = resolved.total_bytes;
        st.cache_file = Some(part_path.display().to_string());
    }
    stream_log(&format!(
        "pot: buffering stream to real file {} (title {:?}, duration {:?}s)",
        part_path.display(),
        stem,
        resolved.duration_secs
    ));
    // ffmpeg stream-copies the resolved media into the growing .mkv.
    // No re-encode: the cache file is the original quality, renameable
    // to a normal .mkv at any point after completion.
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"]);
    for media in &resolved.urls {
        cmd.args([
            "-reconnect",
            "1",
            "-reconnect_streamed",
            "1",
            "-reconnect_delay_max",
            "5",
            "-user_agent",
            "Mozilla/5.0 (X11; Linux x86_64) PotMPV",
            "-i",
            media,
        ]);
    }
    if resolved.urls.len() >= 2 {
        cmd.args(["-map", "0:v:0", "-map", "1:a:0"]);
    } else {
        cmd.args(["-map", "0:v?", "-map", "0:a?", "-map", "0:s?"]);
    }
    cmd.args([
        "-c",
        "copy",
        "-f",
        "matroska",
        "-progress",
        "pipe:1",
    ])
    .arg(&part_path)
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            fail(format!("ffmpeg not available: {e}"));
            return;
        }
    };
    if let Ok(mut pid) = stream.inner.child_pid.lock() {
        *pid = Some(child.id());
    }
    let err_thread = child.stderr.take().map(|stderr| {
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let _ = std::io::BufReader::new(stderr).read_to_string(&mut text);
            text.lines().last().unwrap_or("").to_string()
        })
    });
    // ffmpeg -progress blocks: total_size / out_time_us / speed, ended
    // by progress=continue|end. Poll file size too for the real rate.
    let mut last_bytes = 0u64;
    let mut last_at = std::time::Instant::now();
    let mut rate = 0.0f64;
    if let Some(stdout) = child.stdout.take() {
        use std::io::BufRead;
        let mut total_size: Option<u64> = None;
        let mut out_time_us: Option<f64> = None;
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            if stream.inner.cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "total_size" => total_size = value.trim().parse().ok(),
                "out_time_us" | "out_time_ms" => {
                    out_time_us = value.trim().parse::<f64>().ok().filter(|v| *v >= 0.0)
                }
                "progress" => {
                    let file_bytes = std::fs::metadata(&part_path)
                        .map(|m| m.len())
                        .unwrap_or(0);
                    let bytes = total_size.unwrap_or(file_bytes).max(file_bytes);
                    let now = std::time::Instant::now();
                    let dt = now.duration_since(last_at).as_secs_f64();
                    if dt >= 0.5 && bytes >= last_bytes {
                        let instant = (bytes - last_bytes) as f64 / dt;
                        rate = if rate <= 0.0 {
                            instant
                        } else {
                            rate * 0.6 + instant * 0.4
                        };
                        last_bytes = bytes;
                        last_at = now;
                    }
                    let mut st = stream.inner.state.lock().unwrap();
                    st.downloaded_bytes = bytes;
                    if let Some(us) = out_time_us {
                        st.media_secs = Some(us / 1_000_000.0);
                    }
                    st.percent = buffered_fraction(
                        st.media_secs,
                        st.duration_secs,
                        bytes,
                        st.total_bytes,
                        false,
                    )
                    .map(|f| f as f64 * 100.0);
                    if rate > 0.0 {
                        st.speed = format_rate(rate);
                        if let (Some(total), Some(pct)) = (st.total_bytes, st.percent) {
                            if pct > 0.5 && pct < 100.0 {
                                let remain = total.saturating_sub(bytes) as f64 / rate;
                                st.eta = format!("{}:{:02}", (remain / 60.0) as u64, (remain % 60.0) as u64);
                            }
                        }
                    }
                    drop(st);
                    if bytes > CACHE_CAP_BYTES {
                        let _ = child.kill();
                        fail("stream cache size cap reached".into());
                        return;
                    }
                }
                _ => {}
            }
        }
    }
    let last_err = err_thread.and_then(|t| t.join().ok()).unwrap_or_default();
    let status = child.wait();
    if let Ok(mut pid) = stream.inner.child_pid.lock() {
        *pid = None;
    }
    if stream.inner.cancel.load(Ordering::Relaxed) {
        let mut st = stream.inner.state.lock().unwrap();
        st.finished = true;
        if st.error.is_none() {
            st.error = Some("cancelled".into());
        }
        return;
    }
    match status {
        Ok(s) if s.success() => {
            let (media_secs, duration_secs) = {
                let st = stream.inner.state.lock().unwrap();
                (st.media_secs, st.duration_secs)
            };
            if !download_looks_complete(media_secs, duration_secs) {
                let msg = format!(
                    "download ended early ({:.0}s of {:.0}s); connection dropped?",
                    media_secs.unwrap_or(0.0),
                    duration_secs.unwrap_or(0.0)
                );
                stream_log(&format!("pot: cache {msg}; direct streaming fallback"));
                fail(msg);
                return;
            }
            // Rename the growing file to its real .mkv name. Playback
            // from the open file is unaffected on Linux.
            let renamed = std::fs::rename(&part_path, &final_path).is_ok();
            let bytes = std::fs::metadata(if renamed { &final_path } else { &part_path })
                .map(|m| m.len())
                .unwrap_or(0);
            let mut st = stream.inner.state.lock().unwrap();
            st.downloaded_bytes = bytes;
            st.percent = Some(100.0);
            st.speed = String::new();
            st.eta = String::new();
            st.cache_file = Some(
                if renamed { &final_path } else { &part_path }
                    .display()
                    .to_string(),
            );
            st.finished = true;
            stream_log(&format!(
                "pot: stream fully buffered to {} ({bytes} bytes)",
                st.cache_file.clone().unwrap_or_default()
            ));
        }
        _ => {
            let msg = if last_err.is_empty() {
                "cache download failed".to_string()
            } else {
                last_err
            };
            stream_log(&format!("pot: cache download failed ({msg}); direct streaming fallback"));
            fail(msg);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_urls_and_files() {
        assert!(is_url("https://example.com/a.m3u8"));
        assert!(is_url("rtsp://cam/live"));
        assert!(!is_url("/tmp/movie.mkv"));
        assert!(!is_url("C:\\movie.mkv"));
    }

    #[test]
    fn quality_selects_single_file_format() {
        assert_eq!(format_for("best"), "b[ext=mp4]/b");
        assert_eq!(format_for("worst"), "w[ext=mp4]/w");
        assert_eq!(
            format_for("1080"),
            "b[height<=1080][ext=mp4]/b[height<=1080]/b"
        );
        assert_eq!(
            format_for("720p"),
            "b[height<=720][ext=mp4]/b[height<=720]/b"
        );
        assert!(valid_quality("best"));
        assert!(valid_quality("2160"));
        assert!(valid_quality("480p"));
        assert!(!valid_quality("ultra"));
        assert!(!valid_quality(""));
    }

    #[test]
    fn save_stem_keeps_exact_title() {
        assert_eq!(save_stem("Jeyran Ep 12"), "Jeyran Ep 12");
        assert_eq!(save_stem("قسمت ۱۲ جیران"), "قسمت ۱۲ جیران");
        assert_eq!(save_stem("a/b"), "a-b");
        assert!(save_dir().ends_with("Videos/PotMPV"));
    }

    #[test]
    fn parses_ytdlp_progress() {
        let (pct, speed, eta) =
            parse_progress("[download]  12.3% of  1.40GiB at    2.40MiB/s ETA 08:31").unwrap();
        assert!((pct - 12.3).abs() < 0.01);
        assert_eq!(speed, "2.40MiB/s");
        assert_eq!(eta, "08:31");
        assert!(parse_progress("[youtube] Extracting URL").is_none());
        assert_eq!(format_rate(2_400_000.0), "2.4 MB/s");
        assert_eq!(format_rate(850_000.0), "850 KB/s");
    }

    #[test]
    fn normalize_url_trims() {
        assert_eq!(
            normalize_url("  https://example.com/live.m3u8  "),
            "https://example.com/live.m3u8"
        );
    }

    #[test]
    fn friendly_errors_name_the_bot_block() {
        assert!(friendly_stream_error("ERROR: Sign in to confirm you're not a bot")
            .contains("blocked this IP"));
        assert!(friendly_stream_error("unrecognized file format").contains("Could not open"));
        assert_eq!(friendly_stream_error("  network timeout "), "network timeout");
    }

    #[test]
    fn display_name_hides_tokens() {
        assert_eq!(
            display_name("https://cdn.example.com/live.m3u8?token=secret"),
            "cdn.example.com (stream)"
        );
        assert_eq!(display_name("/media/film.mkv"), "film.mkv");
    }

    #[test]
    fn cacheable_only_http() {
        assert!(cacheable_url("https://youtube.com/watch?v=x"));
        assert!(cacheable_url("http://example.com/a.mp4"));
        assert!(!cacheable_url("rtsp://cam/live"));
        assert!(!cacheable_url("/tmp/movie.mkv"));
        assert!(cache_dir().ends_with(".cache/pot") || std::env::var_os("POT_CACHE_DIR").is_some());
    }

    #[test]
    fn parses_resolved_stream() {
        let out = "My Video Title\n212\n12345678\nFalse\nhttps://cdn.example.com/v.mp4\nhttps://cdn.example.com/a.m4a\n";
        let r = parse_resolved(out).unwrap();
        assert_eq!(r.title, "My Video Title");
        assert_eq!(r.duration_secs, Some(212.0));
        assert_eq!(r.total_bytes, Some(12345678));
        assert!(!r.live);
        assert_eq!(r.urls.len(), 2);
        let live = parse_resolved("Live\nNA\nNA\nTrue\nhttps://x/live.m3u8\n").unwrap();
        assert!(live.live);
        assert_eq!(live.duration_secs, None);
        assert!(parse_resolved("no urls here").is_none());
    }

    #[test]
    fn buffered_fraction_prefers_media_seconds() {
        assert_eq!(buffered_fraction(Some(50.0), Some(200.0), 10, Some(1000), false), Some(0.25));
        assert_eq!(buffered_fraction(None, None, 250, Some(1000), false), Some(0.25));
        assert_eq!(buffered_fraction(None, None, 250, None, false), None);
        assert_eq!(buffered_fraction(Some(1.0), Some(200.0), 1, Some(9), true), Some(1.0));
        assert_eq!(buffered_fraction(Some(999.0), Some(200.0), 1, None, false), Some(1.0));
    }

    #[test]
    fn clipboard_media_classifies() {
        assert_eq!(
            clipboard_media("  https://youtube.com/watch?v=abc \n"),
            Some("https://youtube.com/watch?v=abc".to_string())
        );
        assert_eq!(clipboard_media("just some words"), None);
        assert_eq!(clipboard_media(""), None);
        assert_eq!(clipboard_media("/no/such/file.mkv"), None);
        let f = std::env::temp_dir().join("pot-clipboard-test.mkv");
        std::fs::write(&f, b"x").unwrap();
        assert_eq!(
            clipboard_media(&format!("file://{}", f.display())),
            Some(f.display().to_string())
        );
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn pending_save_keeps_download_alive() {
        use std::sync::atomic::Ordering;
        let stream = CacheStream {
            inner: std::sync::Arc::new(CacheInner {
                state: Default::default(),
                cancel: false.into(),
                save_requested: true.into(),
                save_completed: false.into(),
                released: false.into(),
                child_pid: std::sync::Mutex::new(None),
            }),
        };
        stream.cancel_and_cleanup();
        assert!(!stream.inner.cancel.load(Ordering::Relaxed));
        assert!(stream.inner.released.load(Ordering::Relaxed));
    }

    #[test]
    fn truncated_download_is_not_complete() {
        assert!(!download_looks_complete(Some(600.0), Some(1500.0)));
        assert!(download_looks_complete(Some(1498.0), Some(1500.0)));
        assert!(download_looks_complete(Some(60.0), Some(62.0)));
        assert!(download_looks_complete(None, Some(1500.0)));
        assert!(download_looks_complete(Some(600.0), None));
    }

    #[test]
    fn atomic_copy_leaves_no_part_file() {
        let dir = std::env::temp_dir().join(format!("pot-atomic-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let src = dir.join("src.mkv");
        let dest = dir.join("dest.mkv");
        std::fs::write(&src, b"hello").unwrap();
        assert_eq!(copy_atomically(src.to_str().unwrap(), &dest).unwrap(), 5);
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
        assert!(!dest.with_extension("mkv.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_format_matches_quality() {
        assert!(cache_format_for("best").contains("bv*"));
        assert!(cache_format_for("720").contains("height<=720"));
        assert!(cache_format_for("worst").starts_with("wv*"));
    }
}
