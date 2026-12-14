//! Telegram account playback (QR login + document streaming).
//!
//! Trust model, plainly: this is a normal Telegram client session, the
//! same kind Telegram Desktop creates. It lives ONLY on this computer in
//! `~/.config/pot/telegram.session` (owner-only permissions). PotMPV has
//! no server and no telemetry; nothing is sent anywhere except Telegram's
//! own data centers, exactly like any other Telegram app. The code is
//! open source, so anyone can audit what it does. One click on
//! "Telegram: log out" terminates the session on Telegram's side and
//! deletes the local session file.
//!
//! What the access means, honestly: a logged-in session can do what the
//! account can do. PotMPV only ever reads the message you paste a link
//! to and downloads its media; it never sends messages or reads chats.
//! But the session file itself is a credential — treat it like a
//! password, and log out if this computer is shared.
//!
//! Series episodes and other files are documents, not streamable public
//! videos, so Telegram only serves them to a logged-in account. After
//! QR login, pasting a `t.me/...` link to a document (public or private
//! channel you joined) streams it through a tiny HTTP range server on
//! 127.0.0.1 that feeds mpv, downloading ahead as you watch and
//! honouring seeks. Download stream saves the whole file instead.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use grammers_client::media::Media;
use grammers_client::{tl, Client, InvocationError, SignInError};
use grammers_mtsender::SenderPool;
use grammers_session::types::{
    ChannelState, DcOption, PeerId, PeerInfo, UpdateState, UpdatesState,
};
use grammers_session::{BoxFuture, Session, SessionData};

pub const TRUST_TEXT: &str = "\
Scan this QR code with Telegram on your phone:\n\
Settings → Devices → Link Desktop Device.\n\n\
Your session stays ONLY on this computer\n\
(~/.config/pot/telegram.session, owner-only).\n\
PotMPV has no server and no telemetry — it talks\n\
only to Telegram itself, like Telegram Desktop.\n\
The code is open source; audit it any time.\n\n\
Honestly: a logged-in session can do what your\n\
account can do. PotMPV only reads the message\n\
you paste a link to and downloads its media.\n\
It never sends messages or reads your chats.\n\
Log out any time from the Open menu — that kills\n\
the session on Telegram's side and deletes the file.";

#[derive(Debug, Clone)]
pub struct ApiConfig {
    pub api_id: i32,
    pub api_hash: String,
}

pub fn config_dir() -> PathBuf {
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return PathBuf::from(x).join("pot");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("pot");
    }
    PathBuf::from(".config").join("pot")
}

pub fn session_path() -> PathBuf {
    config_dir().join("telegram.session")
}

pub fn api_config_path() -> PathBuf {
    config_dir().join("telegram-api.toml")
}

/// The user's own Telegram app credentials (from my.telegram.org).
/// PotMPV deliberately ships none: embedding someone else's api_id
/// would impersonate their app and put every user's account at risk.
pub fn load_api_config() -> Option<ApiConfig> {
    if let (Ok(id), Ok(hash)) = (
        std::env::var("POT_TG_API_ID"),
        std::env::var("POT_TG_API_HASH"),
    ) {
        if let Ok(api_id) = id.trim().parse::<i32>() {
            return Some(ApiConfig {
                api_id,
                api_hash: hash.trim().to_string(),
            });
        }
    }
    let text = std::fs::read_to_string(api_config_path()).ok()?;
    let mut api_id = None;
    let mut api_hash = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("api_id") {
            api_id = v.trim_start_matches([' ', '=']).trim().parse::<i32>().ok();
        } else if let Some(v) = line.strip_prefix("api_hash") {
            api_hash = Some(
                v.trim_start_matches([' ', '='])
                    .trim()
                    .trim_matches('"')
                    .to_string(),
            );
        }
    }
    match (api_id, api_hash) {
        (Some(api_id), Some(api_hash)) if !api_hash.is_empty() => {
            Some(ApiConfig { api_id, api_hash })
        }
        _ => None,
    }
}

pub fn save_api_config(cfg: &ApiConfig) -> Result<(), String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    set_mode(&dir, 0o700);
    let path = api_config_path();
    std::fs::write(
        &path,
        format!("api_id = {}\napi_hash = \"{}\"\n", cfg.api_id, cfg.api_hash),
    )
    .map_err(|e| e.to_string())?;
    set_mode(&path, 0o600);
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}
#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

pub fn has_session() -> bool {
    session_path().is_file()
}

/// A parsed t.me message link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TgLink {
    /// t.me/<username>/<id>
    Public { username: String, msg_id: i32 },
    /// t.me/c/<channel_id>/<id> (private channel/group you joined)
    Private { channel_id: i64, msg_id: i32 },
}

pub fn parse_link(url: &str) -> Option<TgLink> {
    if !crate::stream::is_telegram(url) {
        return None;
    }
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let path = rest.splitn(2, '/').nth(1).unwrap_or("");
    let path = path.split(['?', '#']).next().unwrap_or("");
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let parts: &[&str] = if parts.first() == Some(&"s") {
        &parts[1..]
    } else {
        &parts
    };
    if parts.len() < 2 {
        return None;
    }
    // t.me/<user>/<topic>/<id> forum links: last numeric part is the id.
    let msg_id: i32 = parts.last()?.parse().ok()?;
    if parts[0] == "c" {
        let channel_id: i64 = parts[1].parse().ok()?;
        return Some(TgLink::Private { channel_id, msg_id });
    }
    Some(TgLink::Public {
        username: parts[0].to_string(),
        msg_id,
    })
}

/// tg://login URL carried by the QR code (base64url, no padding).
pub fn qr_login_url(token: &[u8]) -> String {
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::from("tg://login?token=");
    for chunk in token.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(B64[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(B64[n as usize & 63] as char);
        }
    }
    out
}

/// Parse an HTTP Range header against a file size.
/// Returns (start, end_inclusive).
pub fn parse_range(header: Option<&str>, size: u64) -> Option<(u64, u64)> {
    let spec = header?.trim().strip_prefix("bytes=")?;
    let (a, b) = spec.split_once('-')?;
    if a.is_empty() {
        // suffix range: last N bytes
        let n: u64 = b.trim().parse().ok()?;
        if n == 0 || size == 0 {
            return None;
        }
        return Some((size.saturating_sub(n), size - 1));
    }
    let start: u64 = a.trim().parse().ok()?;
    if start >= size {
        return None;
    }
    let end = if b.trim().is_empty() {
        size - 1
    } else {
        b.trim().parse::<u64>().ok()?.min(size - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

struct Tg {
    rt: tokio::runtime::Runtime,
    client: Mutex<Option<Client>>,
}

fn tg() -> &'static Tg {
    static TG: OnceLock<Tg> = OnceLock::new();
    TG.get_or_init(|| Tg {
        rt: tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime"),
        client: Mutex::new(None),
    })
}

async fn connect(cfg: &ApiConfig) -> Result<Client, String> {
    let dir = config_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    set_mode(&dir, 0o700);
    let session = Arc::new(FileSession::open(session_path()));
    let SenderPool { runner, handle, .. } = SenderPool::new(session, cfg.api_id);
    tokio::spawn(runner.run());
    Ok(Client::new(handle))
}

/// The shared client, connecting on first use.
fn client(cfg: &ApiConfig) -> Result<Client, String> {
    let mut slot = tg().client.lock().unwrap();
    if let Some(c) = slot.as_ref() {
        return Ok(c.clone());
    }
    let c = tg().rt.block_on(connect(cfg))?;
    *slot = Some(c.clone());
    Ok(c)
}

pub fn is_authorized(cfg: &ApiConfig) -> bool {
    let Ok(c) = client(cfg) else { return false };
    tg().rt
        .block_on(async { c.is_authorized().await.unwrap_or(false) })
}

pub enum LoginEvent {
    /// Show/refresh this QR (tg://login URL).
    Qr(String),
    /// Account has a two-step password; ask the user, send it back.
    PasswordNeeded(Option<String>),
    Done(String),
    Failed(String),
}

/// Run QR login on the shared runtime. `on_event` is called from a
/// background thread; when it returns a password for PasswordNeeded,
/// login continues with it. Returning None cancels.
pub fn qr_login<F>(cfg: ApiConfig, mut on_event: F)
where
    F: FnMut(LoginEvent) -> Option<String> + Send + 'static,
{
    std::thread::spawn(move || {
        let result = tg().rt.block_on(qr_login_async(&cfg, &mut on_event));
        match result {
            Ok(name) => {
                on_event(LoginEvent::Done(name));
            }
            Err(e) => {
                on_event(LoginEvent::Failed(e));
            }
        }
    });
}

async fn qr_login_async<F>(cfg: &ApiConfig, on_event: &mut F) -> Result<String, String>
where
    F: FnMut(LoginEvent) -> Option<String>,
{
    let client = connect(cfg).await?;
    if client.is_authorized().await.unwrap_or(false) {
        let me = client.get_me().await.map_err(|e| e.to_string())?;
        store_client(client);
        return Ok(me.first_name().unwrap_or("Telegram").to_string());
    }
    let mut last_token: Vec<u8> = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    loop {
        if std::time::Instant::now() > deadline {
            return Err("QR login timed out — try again".into());
        }
        let request = tl::functions::auth::ExportLoginToken {
            api_id: cfg.api_id,
            api_hash: cfg.api_hash.clone(),
            except_ids: Vec::new(),
        };
        match client.invoke(&request).await {
            Ok(tl::enums::auth::LoginToken::Token(t)) => {
                if t.token != last_token {
                    last_token = t.token.clone();
                    if on_event(LoginEvent::Qr(qr_login_url(&t.token))).is_none()
                        && last_token.is_empty()
                    {
                        return Err("cancelled".into());
                    }
                }
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            Ok(tl::enums::auth::LoginToken::MigrateTo(m)) => {
                let imported = client
                    .invoke_in_dc(
                        m.dc_id,
                        &tl::functions::auth::ImportLoginToken { token: m.token },
                    )
                    .await;
                match imported {
                    Ok(tl::enums::auth::LoginToken::Success(_)) => break,
                    Ok(_) => continue,
                    Err(e) => return Err(format!("telegram login: {e}")),
                }
            }
            Ok(tl::enums::auth::LoginToken::Success(_)) => break,
            Err(InvocationError::Rpc(e)) if e.name == "SESSION_PASSWORD_NEEDED" => {
                // Two-step verification: fetch password info, ask user.
                let password = client
                    .invoke(&tl::functions::account::GetPassword {})
                    .await
                    .map_err(|e| e.to_string())?;
                let tl::enums::account::Password::Password(p) = password;
                let hint = p.hint.clone();
                let Some(pw) = on_event(LoginEvent::PasswordNeeded(hint)) else {
                    return Err("cancelled".into());
                };
                let token = grammers_client::client::PasswordToken::new(p);
                match client.check_password(token, pw.trim()).await {
                    Ok(_) => break,
                    Err(SignInError::InvalidPassword(_)) => {
                        return Err("wrong two-step password".into())
                    }
                    Err(e) => return Err(format!("telegram login: {e}")),
                }
            }
            Err(e) => return Err(format!("telegram login: {e}")),
        }
    }
    set_mode(&session_path(), 0o600);
    let me = client.get_me().await.map_err(|e| e.to_string())?;
    let name = me.first_name().unwrap_or("Telegram").to_string();
    store_client(client);
    Ok(name)
}

fn store_client(c: Client) {
    *tg().client.lock().unwrap() = Some(c);
}

/// Log out: terminate the session on Telegram's side, delete local file.
pub fn logout(cfg: &ApiConfig) -> Result<(), String> {
    if let Ok(c) = client(cfg) {
        let _ = tg().rt.block_on(async { c.sign_out().await });
        c.disconnect();
    }
    *tg().client.lock().unwrap() = None;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let p = PathBuf::from(format!("{}{}", session_path().display(), suffix));
        let _ = std::fs::remove_file(p);
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct TgFile {
    pub name: String,
    pub size: u64,
    pub mime: String,
}

/// Resolve a t.me link to its media document. Returns the document
/// handle (kept for streaming) plus display metadata.
async fn resolve_document(
    client: &Client,
    link: &TgLink,
) -> Result<(grammers_client::media::Document, TgFile), String> {
    let (peer_ref, msg_id) = match link {
        TgLink::Public { username, msg_id } => {
            let peer = client
                .resolve_username(username)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("no Telegram channel @{username}"))?;
            let peer_ref = peer
                .to_ref()
                .await
                .map_err(|e| e.to_string())?
                .ok_or("channel reference unavailable")?;
            (peer_ref, *msg_id)
        }
        TgLink::Private { channel_id, msg_id } => {
            // Private channels have no username; find the peer among
            // the account's dialogs to get its access hash.
            let mut dialogs = client.iter_dialogs();
            let mut found = None;
            while let Some(dialog) = dialogs.next().await.map_err(|e| e.to_string())? {
                if dialog.peer().id().bare_id_unchecked() == *channel_id {
                    found = dialog.peer().to_ref().await.ok().flatten();
                    break;
                }
            }
            let peer_ref = found.ok_or(
                "private channel not found in your chats — join it first, then paste the link again",
            )?;
            (peer_ref, *msg_id)
        }
    };
    let messages = client
        .get_messages_by_id(peer_ref, &[msg_id])
        .await
        .map_err(|e| e.to_string())?;
    let message = messages
        .into_iter()
        .next()
        .flatten()
        .ok_or("message not found (deleted, or you have no access)")?;
    match message.media() {
        Some(Media::Document(doc)) => {
            let file = TgFile {
                name: doc
                    .name()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("telegram-{msg_id}.mp4")),
                size: doc.size().unwrap_or(0) as u64,
                mime: doc.mime_type().unwrap_or("video/mp4").to_string(),
            };
            Ok((doc, file))
        }
        Some(_) => Err("that post has no video/file attached".into()),
        None => Err("that post has no media attached".into()),
    }
}

struct StreamTarget {
    client: Client,
    doc: grammers_client::media::Document,
    file: TgFile,
}

fn stream_targets() -> &'static Mutex<std::collections::HashMap<String, Arc<StreamTarget>>> {
    static MAP: OnceLock<Mutex<std::collections::HashMap<String, Arc<StreamTarget>>>> =
        OnceLock::new();
    MAP.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

fn random_token() -> String {
    let mut buf = [0u8; 12];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut buf);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Resolve a Telegram link with the logged-in account and start the
/// local range server. Returns (http_url_for_mpv, file metadata).
pub fn stream_url(cfg: &ApiConfig, url: &str) -> Result<(String, TgFile), String> {
    let link = parse_link(url).ok_or("not a Telegram message link")?;
    let client = client(cfg)?;
    if !tg()
        .rt
        .block_on(async { client.is_authorized().await.unwrap_or(false) })
    {
        return Err("not logged in to Telegram".into());
    }
    let (doc, file) = tg().rt.block_on(resolve_document(&client, &link))?;
    let token = random_token();
    let port = ensure_server()?;
    stream_targets().lock().unwrap().insert(
        token.clone(),
        Arc::new(StreamTarget {
            client,
            doc,
            file: file.clone(),
        }),
    );
    Ok((format!("http://127.0.0.1:{port}/{token}"), file))
}

/// Download the linked file whole, into `dir`. Blocking; call on a
/// background thread. Progress goes to the shared download state.
pub fn download(
    cfg: &ApiConfig,
    url: &str,
    dir: &Path,
    state: &crate::stream::SharedDownload,
) -> Result<PathBuf, String> {
    let link = parse_link(url).ok_or("not a Telegram message link")?;
    let client = client(cfg)?;
    let (doc, file) = tg().rt.block_on(resolve_document(&client, &link))?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let dest = dir.join(crate::stream::save_stem(&file.name));
    if let Ok(mut s) = state.lock() {
        s.title = file.name.clone();
        s.dir = dir.display().to_string();
    }
    let part = PathBuf::from(format!("{}.part", dest.display()));
    let total = file.size.max(1);
    let state2 = state.clone();
    tg().rt.block_on(async {
        let mut iter = client.iter_download(&doc);
        let mut out = tokio::fs::File::create(&part)
            .await
            .map_err(|e| e.to_string())?;
        use tokio::io::AsyncWriteExt;
        let mut done: u64 = 0;
        let started = std::time::Instant::now();
        while let Some(chunk) = iter.next().await.map_err(|e| e.to_string())? {
            out.write_all(&chunk).await.map_err(|e| e.to_string())?;
            done += chunk.len() as u64;
            if let Ok(mut s) = state2.lock() {
                s.percent = Some(done as f64 * 100.0 / total as f64);
                let secs = started.elapsed().as_secs_f64();
                if secs > 0.5 {
                    s.speed = crate::stream::format_rate(done as f64 / secs);
                    let remain = total.saturating_sub(done) as f64;
                    let eta = (remain / (done as f64 / secs)) as u64;
                    s.eta = format!("{:02}:{:02}", eta / 60, eta % 60);
                }
            }
        }
        out.flush().await.map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    })?;
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}

fn ensure_server() -> Result<u16, String> {
    static PORT: OnceLock<Result<u16, String>> = OnceLock::new();
    PORT.get_or_init(|| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("telegram stream server: {e}"))?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if let Ok(stream) = conn {
                    std::thread::spawn(move || handle_conn(stream));
                }
            }
        });
        Ok(port)
    })
    .clone()
}

fn handle_conn(mut stream: std::net::TcpStream) {
    let mut buf = [0u8; 8192];
    let n = stream.read(&mut buf).unwrap_or(0);
    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
    let mut lines = req.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path = parts.next().unwrap_or("/").trim_start_matches('/');
    let token = path.split(['?', '/']).next().unwrap_or("");
    let range = req
        .lines()
        .find(|l| l.to_ascii_lowercase().starts_with("range:"))
        .and_then(|l| l.split_once(':'))
        .map(|(_, v)| v.trim().to_string());
    let target = stream_targets().lock().unwrap().get(token).cloned();
    let Some(target) = target else {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let size = target.file.size;
    let (start, end) = parse_range(range.as_deref(), size).unwrap_or((0, size.saturating_sub(1)));
    let len = end + 1 - start;
    let status = if range.is_some() {
        "206 Partial Content"
    } else {
        "200 OK"
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {len}\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{size}\r\nConnection: close\r\n\r\n",
        target.file.mime
    );
    if stream.write_all(head.as_bytes()).is_err() || method == "HEAD" {
        return;
    }
    // Telegram serves 512 KiB chunks at aligned offsets; start at the
    // aligned chunk and slice the head off.
    const CHUNK: u64 = 512 * 1024;
    let aligned = start - (start % CHUNK);
    let skip = (start - aligned) as usize;
    let client = target.client.clone();
    let doc = target.doc.clone();
    let mut remaining = len;
    let mut first_chunk = true;
    let result = tg().rt.block_on(async {
        let mut iter = client
            .iter_download(&doc)
            .skip_chunks((aligned / CHUNK) as i32);
        while remaining > 0 {
            let Some(chunk) = iter.next().await.map_err(|e| e.to_string())? else {
                break;
            };
            let data: &[u8] = if first_chunk {
                first_chunk = false;
                &chunk[skip.min(chunk.len())..]
            } else {
                &chunk
            };
            let take = (remaining as usize).min(data.len());
            if stream.write_all(&data[..take]).is_err() {
                break; // mpv seeked away / closed
            }
            remaining -= take as u64;
        }
        Ok::<(), String>(())
    });
    if let Err(e) = result {
        eprintln!("pot: telegram stream: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_links() {
        assert_eq!(
            parse_link("https://t.me/Jeyran_Filimo/368"),
            Some(TgLink::Public {
                username: "Jeyran_Filimo".into(),
                msg_id: 368
            })
        );
        assert_eq!(
            parse_link("t.me/c/1234567890/42"),
            Some(TgLink::Private {
                channel_id: 1234567890,
                msg_id: 42
            })
        );
        assert_eq!(parse_link("https://example.com/x/1"), None);
        assert_eq!(parse_link("https://t.me/onlychannel"), None);
    }

    #[test]
    fn qr_url_is_base64url() {
        assert_eq!(qr_login_url(&[0xff, 0xef]), "tg://login?token=_-8");
        assert_eq!(qr_login_url(&[1, 2, 3]), "tg://login?token=AQID");
    }

    #[test]
    fn qr_png_renders() {
        let url = qr_login_url(&[7u8; 32]);
        let code = qrcode::QrCode::new(url.as_bytes()).unwrap();
        let img = code
            .render::<image::Luma<u8>>()
            .min_dimensions(320, 320)
            .quiet_zone(true)
            .build();
        assert!(img.width() >= 320 && img.height() >= 320);
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range(Some("bytes=0-99"), 1000), Some((0, 99)));
        assert_eq!(parse_range(Some("bytes=500-"), 1000), Some((500, 999)));
        assert_eq!(parse_range(Some("bytes=-100"), 1000), Some((900, 999)));
        assert_eq!(parse_range(Some("bytes=2000-"), 1000), None);
        assert_eq!(parse_range(None, 1000), None);
        assert_eq!(parse_range(Some("bytes=0-99999"), 1000), Some((0, 999)));
    }
}

/// Session storage: SessionData as JSON in one owner-only file.
/// (grammers' SQLite storage bundles a second SQLite copy that
/// collides with pot-db's at link time; a plain file is also easier
/// for the user to inspect and delete.)
#[derive(serde::Serialize, serde::Deserialize)]
struct StoredSession {
    home_dc: i32,
    dc_options: Vec<DcOption>,
    peer_infos: Vec<PeerInfo>,
    updates_state: UpdatesState,
}

struct FileSession {
    path: PathBuf,
    data: Mutex<SessionData>,
}

impl FileSession {
    fn open(path: PathBuf) -> Self {
        let data = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<StoredSession>(&text).ok())
            .map(|stored| SessionData {
                home_dc: stored.home_dc,
                dc_options: stored.dc_options.into_iter().map(|d| (d.id, d)).collect(),
                peer_infos: stored.peer_infos.into_iter().map(|p| (p.id(), p)).collect(),
                updates_state: stored.updates_state,
            })
            .unwrap_or_default();
        let session = FileSession {
            path,
            data: Mutex::new(data),
        };
        session.persist();
        session
    }

    fn persist(&self) {
        if let Ok(data) = self.data.lock() {
            let stored = StoredSession {
                home_dc: data.home_dc,
                dc_options: data.dc_options.values().cloned().collect(),
                peer_infos: data.peer_infos.values().cloned().collect(),
                updates_state: data.updates_state.clone(),
            };
            if let Ok(text) = serde_json::to_string(&stored) {
                let tmp = PathBuf::from(format!("{}.tmp", self.path.display()));
                if std::fs::write(&tmp, text).is_ok() {
                    set_mode(&tmp, 0o600);
                    let _ = std::fs::rename(&tmp, &self.path);
                    set_mode(&self.path, 0o600);
                }
            }
        }
    }
}

impl Session for FileSession {
    type Error = std::io::Error;

    fn home_dc_id(&self) -> Result<i32, Self::Error> {
        Ok(self.data.lock().unwrap().home_dc)
    }

    fn set_home_dc_id(&self, dc_id: i32) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.data.lock().unwrap().home_dc = dc_id;
            self.persist();
            Ok(())
        })
    }

    fn dc_option(&self, dc_id: i32) -> Result<Option<DcOption>, Self::Error> {
        Ok(self.data.lock().unwrap().dc_options.get(&dc_id).cloned())
    }

    fn set_dc_option(&self, dc_option: &DcOption) -> BoxFuture<'_, Result<(), Self::Error>> {
        let dc_option = dc_option.clone();
        Box::pin(async move {
            self.data
                .lock()
                .unwrap()
                .dc_options
                .insert(dc_option.id, dc_option);
            self.persist();
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>, Self::Error>> {
        Box::pin(async move { Ok(self.data.lock().unwrap().peer_infos.get(&peer).cloned()) })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            self.data
                .lock()
                .unwrap()
                .peer_infos
                .entry(peer.id())
                .or_insert_with(|| peer.clone())
                .extend_info(&peer);
            self.persist();
            Ok(())
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState, Self::Error>> {
        Box::pin(async move { Ok(self.data.lock().unwrap().updates_state.clone()) })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<(), Self::Error>> {
        Box::pin(async move {
            {
                let mut data = self.data.lock().unwrap();
                match update {
                    UpdateState::All(state) => data.updates_state = state,
                    UpdateState::Primary { pts, date, seq } => {
                        data.updates_state.pts = pts;
                        data.updates_state.date = date;
                        data.updates_state.seq = seq;
                    }
                    UpdateState::Secondary { qts } => data.updates_state.qts = qts,
                    UpdateState::Channel { id, pts } => {
                        data.updates_state.channels.retain(|c| c.id != id);
                        data.updates_state.channels.push(ChannelState { id, pts });
                    }
                }
            }
            self.persist();
            Ok(())
        })
    }
}
