![PotMPV](assets/banner.svg)

# PotMPV

> **PotMPV is inspired by PotPlayer in UI only; the playback engine is built on [mpv](https://mpv.io/).**

![Beta](https://img.shields.io/badge/status-beta-orange) ![Rust](https://img.shields.io/badge/Rust-000000?logo=rust&logoColor=white) ![Linux](https://img.shields.io/badge/Linux-FCC624?logo=linux&logoColor=black) ![License: MIT](https://img.shields.io/badge/license-MIT-blue)

> [!WARNING]
> **BETA VERSION — full of problems and bugs.**
> PotMPV is under active development and still has a lot of work
> remaining. Expect rough edges, broken features and crashes.
> Use it at your own risk; please report bugs.
>
> **نسخه بتا — پر از مشکل و باگ.**
> PotMPV هنوز در حال توسعه است و کار زیادی دارد. انتظار
> ایراد، فیچر خراب و کرش داشته باشید.

## 🐛 Found a problem? Please tell me! / مشکلی پیدا کردی؟ حتماً بهم بگو!

> **Please report every problem and bug you find through
> [GitHub Issues](https://github.com/MamadRp/PotMPV/issues)** — crashes,
> broken features, rough edges, anything that feels wrong. And to the
> experts and pros out there: I especially want to hear from you. 🙏
> Point out my mistakes, tell me what I'm doing wrong and what could
> be done better — your criticism is exactly how PotMPV becomes great.
> No issue is too small, and honest feedback is always welcome.
>
> **لطفاً هر مشکل و باگی پیدا کردید رو از طریق
> [GitHub Issues](https://github.com/MamadRp/PotMPV/issues) بهم بگید** —
> کرش، فیچر خراب، لبه‌های ناصاف، هر چیزی که حس می‌کنید درست نیست.
> و خفن‌ها و حرفه‌ای‌ها: مخصوصاً منتظر نظر شما هستم. 🙏 ایرادهای من رو
> بگید، بگید کجا اشتباه می‌کنم و چی رو می‌شه بهتر کرد — نقد شما
> دقیقاً همون چیزیه که PotMPV رو عالی می‌کنه. هیچ ایرادی کوچیک نیست
> و بازخورد صادقانه همیشه خوش‌آمده.

A fast, polished Linux media player written in Rust, powered by the
[mpv](https://mpv.io) engine (libmpv + FFmpeg). PotMPV is inspired by
PotPlayer's interface and behaviour.

## Features

- **Real 60 fps playback** — libmpv with hardware decode
  (`hwdec=auto-safe`, VA-API), Vulkan presentation, mpv's audio clock.
- **Streaming** — open a YouTube, Telegram (`t.me/...`) or other web URL
  and play it directly
  (resolved with `yt-dlp` when installed), with a read-ahead cache
  (30 s by default, adjustable 10–300 s).
- **Download while you watch** — save the full stream to a folder you
  pick, with live progress.
- **Buffered seek bar** — the pale buffered range under the seek bar
  shows exactly how much is already downloaded/cached.
- **Network speed readout** — live download rate in the control bar
  while streaming.
- **Playlist & Browser panel** — add/remove/reorder items, click to
  play, drag & drop files, a built-in file browser tab.
- **Codec boxes** — video/audio codec, channel count and H/W vs S/W
  decode shown in the control bar, fed by real engine data.
- **Subtitles** — SRT/VTT/ASS/SSA and embedded tracks via libass,
  including correct Persian/Arabic shaping and RTL. Load an external
  subtitle from the menu or drag & drop it onto the player; it applies
  to the current video immediately.
- **Subtitle style** — text colour presets, font size, outline
  thickness/colour, shadow, background box and border style
  (outline-and-shadow / opaque-box), live via mpv and persisted.
- **Audio/subtitle sync** — menu entries and the classic shortcuts:
  `,`/`.` subtitle sync, `Shift+,`/`Shift+.` audio sync, `/` and
  `Shift+/` reset to zero, with an OSD showing the current delay.
  Delays persist between runs.
- **Audio** — track selection by name/language, delay sync, and
  optional volume normalization (dynaudnorm).
- **Full context menu** — audio/subtitle tracks by name and language,
  chapters, speed, recent files, bookmarks, settings. No dead items.
- **CLI included** — `pot play|info|probe|convert|record|whisper|db|codecs`.

## Build

System dependencies (Debian/Ubuntu names):

```bash
sudo apt install ffmpeg libmpv2 libasound2-dev libxkbcommon-dev \
                 libx11-6 libxfixes3
# optional, for web streaming: yt-dlp
```

Then:

```bash
cargo build --release --workspace
./target/release/pot play --gui movie.mkv
# or stream:
./target/release/pot play --gui "https://www.youtube.com/watch?v=..."
```

## Install

Download the `.deb` package from
[Releases](https://github.com/MamadRp/PotMPV/releases) and install it:

```bash
sudo apt install ./potmpv_0.1.0-beta_amd64.deb
```

Then launch **PotMPV** from your application menu.

## Roadmap

- Polish the interface to a fully solid, native feel
- Harden streaming (YouTube bot-check workarounds)
- Packaging (AppImage / Flatpak / .deb)
- More subtitle/audio controls

## Layout

A Cargo workspace of 9 crates: `pot-core` (state machine, playlist,
config), `pot-media` (probing/decoding), `pot-audio`, `pot-encode`
(ffmpeg transcoding), `pot-gui` (window/presentation), `pot-subs`
(libass), `pot-skin` (interface compositor), `pot-db` (recent
files, bookmarks, resume), and `pot-cli` (the `pot` binary).

## Licence

MIT for PotMPV's own code — see [LICENSE](LICENSE). mpv/libmpv and
FFmpeg keep their own licences (GPL/LGPL family); details in LICENSE.


## Telegram & YouTube via my bot

Forward an episode file to my Telegram bot — or send it a YouTube
link — and it replies with a link. Paste that link into PotMPV
(Open URL) and it plays with buffering and seeking; Save keeps it
in `~/Videos/PotMPV` under its exact title.

No login, no account setup: the bot only sees what you forward to
it. Public `t.me/...` post links also play directly in Open URL.


## YouTube streaming (no login, no cookies)

Paste a YouTube link and it plays. YouTube's bot check rejects plain
yt-dlp from many IPs; PotMPV automatically sets up the open-source
[bgutil PO-token provider](https://github.com/Brainicism/bgutil-ytdlp-pot-provider)
(a small local server on `127.0.0.1:4416`) plus a modern Node runtime
under `~/.local/share/pot`. No account, no cookies, and PotMPV never
touches your browser. If a stream still fails, the window stays open
and shows the real error instead of closing.
