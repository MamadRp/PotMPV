![PotMPV](assets/banner.svg)

# PotMPV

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

A fast, polished Linux media player written in Rust, powered by the
[mpv](https://mpv.io) engine (libmpv + FFmpeg). PotMPV is inspired by
PotPlayer's interface and behaviour; the code, artwork and logo here
are original, and no third-party skin or icon assets are included.

## Features

- **Real 60 fps playback** — libmpv with hardware decode
  (`hwdec=auto-safe`, VA-API), Vulkan presentation, mpv's audio clock.
- **Streaming** — open a YouTube or other web URL and play it directly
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
- **Optional `.dsf` skins** — PotMPV renders classic `.dsf` skin
  packages if you supply your own (see below); otherwise it uses its
  clean built-in chrome. The title bar always brands itself PotMPV.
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

```bash
./scripts/install.sh
```

Installs `pot` to `~/.local/bin`, the PotMPV icon, and a desktop
entry. No root needed.

## Optional skin

PotMPV ships no skin artwork. If you have a `.dsf` skin file of your
own, put it at:

```
~/.config/pot/Default.dsf
```

(or point `$POT_SKIN` at any `.dsf` file, or pass `--skin <file>`).
Without one, PotMPV uses its built-in chrome.

## Roadmap

- Polish the interface to a fully solid, native feel
- Harden streaming (YouTube bot-check workarounds)
- Packaging (AppImage / Flatpak / .deb)
- More subtitle/audio controls

## Layout

A Cargo workspace of 9 crates: `pot-core` (state machine, playlist,
config), `pot-media` (probing/decoding), `pot-audio`, `pot-encode`
(ffmpeg transcoding), `pot-gui` (window/presentation), `pot-subs`
(libass), `pot-skin` (`.dsf` reader/compositor), `pot-db` (recent
files, bookmarks, resume), and `pot-cli` (the `pot` binary).

## Licence

MIT for PotMPV's own code — see [LICENSE](LICENSE). mpv/libmpv and
FFmpeg keep their own licences (GPL/LGPL family); details in LICENSE.


## YouTube streaming (no login, no cookies)

Paste a YouTube link and it plays. YouTube's bot check rejects plain
yt-dlp from many IPs; PotMPV automatically sets up the open-source
[bgutil PO-token provider](https://github.com/Brainicism/bgutil-ytdlp-pot-provider)
(a small local server on `127.0.0.1:4416`) plus a modern Node runtime
under `~/.local/share/pot`. No account, no cookies, and PotMPV never
touches your browser. If a stream still fails, the window stays open
and shows the real error instead of closing.
