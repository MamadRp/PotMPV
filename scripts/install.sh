#!/usr/bin/env bash
# Build PotMPV (Rust) and install the `pot` binary, icon and a desktop
# entry for the current user. No root required.
# Optional: if you drop your own skin at assets/skins/Default.dsf before
# running this, it is installed to ~/.config/pot/Default.dsf. PotMPV
# ships no skin assets; without one it uses its built-in chrome.
set -euo pipefail

cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1; then
    echo "error: cargo not found; install Rust from https://rustup.rs" >&2
    exit 1
fi

cargo build --release --workspace

BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR"

install -m 755 target/release/pot "$BIN_DIR/pot"
install -m 644 assets/logo.png "$ICON_DIR/potmpv.png"

if [ -f assets/skins/Default.dsf ]; then
    mkdir -p "${HOME}/.config/pot"
    install -m 644 assets/skins/Default.dsf "${HOME}/.config/pot/Default.dsf"
    echo "skin:      ${HOME}/.config/pot/Default.dsf (your own file)"
elif [ -f "${HOME}/.config/pot/Default.dsf" ]; then
    echo "skin:      ${HOME}/.config/pot/Default.dsf (existing, kept)"
else
    echo "skin:      none (built-in chrome; put your own .dsf at ~/.config/pot/Default.dsf)"
fi

cat > "$APP_DIR/potmpv.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=PotMPV
Comment=PotMPV — a fast Linux media player powered by mpv
Exec=${BIN_DIR}/pot play --gui %F
Icon=potmpv
Terminal=false
Categories=AudioVideo;Video;Player;
MimeType=video/mp4;video/x-matroska;video/webm;video/mpeg;audio/mpeg;audio/flac;audio/ogg;audio/x-wav;
EOF

# YouTube streaming without login/cookies/browser access: yt-dlp plus
# the bgutil PO-token provider (local server) and a modern Node runtime.
# PotMPV also auto-installs this on first YouTube use if missing.
if [ ! -x "${HOME}/.local/bin/yt-dlp" ]; then
    curl -fsSL https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp -o "${BIN_DIR}/yt-dlp" && chmod +x "${BIN_DIR}/yt-dlp" || true
fi
POT_DIR="${HOME}/.local/share/pot"
mkdir -p "$POT_DIR"
if [ ! -x "$POT_DIR/node-v22.14.0-linux-x64/bin/node" ]; then
    curl -fsSL https://nodejs.org/dist/v22.14.0/node-v22.14.0-linux-x64.tar.xz -o /tmp/pot-node.tar.xz && tar -xJf /tmp/pot-node.tar.xz -C "$POT_DIR" || true
fi
export PATH="$POT_DIR/node-v22.14.0-linux-x64/bin:$PATH"
if [ ! -d "$POT_DIR/bgutil-ytdlp-pot-provider/.git" ]; then
    git clone --depth 1 https://github.com/Brainicism/bgutil-ytdlp-pot-provider.git "$POT_DIR/bgutil-ytdlp-pot-provider" || true
fi
if [ -d "$POT_DIR/bgutil-ytdlp-pot-provider/server" ] && [ ! -f "$POT_DIR/bgutil-ytdlp-pot-provider/server/build/main.js" ]; then
    (cd "$POT_DIR/bgutil-ytdlp-pot-provider/server" && npm install --no-audit --no-fund && npx tsc) || true
fi
mkdir -p "${HOME}/.config/yt-dlp/plugins/bgutil"
cp -r "$POT_DIR/bgutil-ytdlp-pot-provider/plugin/yt_dlp_plugins" "${HOME}/.config/yt-dlp/plugins/bgutil/" 2>/dev/null || true
echo "youtube:   PO-token provider ready (no login, no cookies, no browser access)"

echo "installed: ${BIN_DIR}/pot"
echo "desktop:   ${APP_DIR}/potmpv.desktop"
echo "run:       pot play --gui <file>"
