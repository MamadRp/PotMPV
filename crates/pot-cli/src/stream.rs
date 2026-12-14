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

/// True for Telegram post links (t.me / telegram.me / telegram.dog).
pub fn is_telegram(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let rest = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
        .unwrap_or(&lower);
    let host = rest.split('/').next().unwrap_or("");
    matches!(
        host,
        "t.me"
            | "www.t.me"
            | "telegram.me"
            | "www.telegram.me"
            | "telegram.dog"
            | "www.telegram.dog"
    )
}

/// Normalise a pasted link: bare `t.me/channel/123` gets a scheme, and
/// Telegram variants (telegram.me, /s/ preview, ?single, ?embed=1) all
/// become the canonical `https://t.me/<channel>/<id>` that yt-dlp's
/// telegram:embed extractor understands. Public posts need no login,
/// no cookies and no browser access. Private `t.me/c/...` links are
/// left untouched (they cannot work without an account).
pub fn normalize_url(text: &str) -> String {
    let text = text.trim();
    if is_telegram(text) {
        let rest = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))
            .unwrap_or(text);
        let path = rest.splitn(2, '/').nth(1).unwrap_or("");
        let path = path.split(['?', '#']).next().unwrap_or("");
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let parts: &[&str] = if parts.first() == Some(&"s") {
            &parts[1..]
        } else {
            &parts
        };
        if parts.len() >= 2 && parts[0] != "c" && parts[1].chars().all(|c| c.is_ascii_digit()) {
            return format!("https://t.me/{}/{}", parts[0], parts[1]);
        }
        return format!("https://t.me/{path}");
    }
    text.to_string()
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
        "t.me/",
        "telegram.me/",
        "telegram.dog/",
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
    if is_telegram(original) {
        let norm = normalize_url(original);
        let tail = norm.strip_prefix("https://t.me/").unwrap_or(&norm);
        return format!("Telegram @{tail}");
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
    fn telegram_links_normalise() {
        assert!(is_telegram("https://t.me/europa_press/613"));
        assert!(is_telegram("t.me/europa_press/613"));
        assert!(!is_telegram("https://example.com/t.me/x/1"));
        assert_eq!(
            normalize_url("t.me/europa_press/613"),
            "https://t.me/europa_press/613"
        );
        assert_eq!(
            normalize_url("https://telegram.me/s/europa_press/613?single"),
            "https://t.me/europa_press/613"
        );
        assert_eq!(
            normalize_url("https://t.me/europa_press/613?embed=1"),
            "https://t.me/europa_press/613"
        );
        assert!(needs_extractor("https://t.me/europa_press/613"));
        assert_eq!(
            display_name("https://t.me/europa_press/613"),
            "Telegram @europa_press/613"
        );
    }

    #[test]
    fn display_name_hides_tokens() {
        assert_eq!(
            display_name("https://cdn.example.com/live.m3u8?token=secret"),
            "cdn.example.com (stream)"
        );
        assert_eq!(display_name("/media/film.mkv"), "film.mkv");
    }
}
