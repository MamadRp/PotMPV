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

echo "installed: ${BIN_DIR}/pot"
echo "desktop:   ${APP_DIR}/potmpv.desktop"
echo "run:       pot play --gui <file>"
