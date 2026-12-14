#!/usr/bin/env bash
# Build a .deb package for PotMPV (beta) for GitHub Releases.
# Usage: scripts/build-deb.sh [version]   (default: 0.1.0-beta)
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="${1:-0.1.0-beta}"
ARCH="$(dpkg --print-architecture)"
cargo build --release --workspace
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/DEBIAN" "$STAGE/usr/bin" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/icons/hicolor/scalable/apps" \
  "$STAGE/usr/share/doc/potmpv"
install -m 755 target/release/pot "$STAGE/usr/bin/pot"
install -m 644 assets/logo.svg "$STAGE/usr/share/icons/hicolor/scalable/apps/potmpv.svg"
# Icon sizes from the 512px master (Pillow if available, else 512 only).
python3 - "$STAGE" <<'PY' || install -m 644 assets/logo.png "$STAGE/usr/share/icons/hicolor/512x512/apps/potmpv.png" 2>/dev/null || true
import sys, os
from PIL import Image
stage = sys.argv[1]
img = Image.open("assets/logo.png")
for n in (16, 24, 32, 48, 64, 128, 256, 512):
    d = os.path.join(stage, f"usr/share/icons/hicolor/{n}x{n}/apps")
    os.makedirs(d, exist_ok=True)
    img.resize((n, n), Image.LANCZOS).save(os.path.join(d, "potmpv.png"))
PY
mkdir -p "$STAGE/usr/share/icons/hicolor/512x512/apps"
[ -f "$STAGE/usr/share/icons/hicolor/512x512/apps/potmpv.png" ] || install -m 644 assets/logo.png "$STAGE/usr/share/icons/hicolor/512x512/apps/potmpv.png"
cat > "$STAGE/usr/share/applications/potmpv.desktop" <<'DESK'
[Desktop Entry]
Type=Application
Name=PotMPV
Comment=PotMPV — a fast Linux media player powered by mpv (beta)
Exec=pot play --gui %F
Icon=potmpv
Terminal=false
Categories=AudioVideo;Video;Player;
StartupWMClass=potmpv
MimeType=video/mp4;video/x-matroska;video/webm;video/mpeg;audio/mpeg;audio/flac;audio/ogg;audio/x-wav;
DESK
install -m 644 LICENSE README.md "$STAGE/usr/share/doc/potmpv/"
cat > "$STAGE/DEBIAN/control" <<CTRL
Package: potmpv
Version: ${VERSION}
Section: video
Priority: optional
Architecture: ${ARCH}
Depends: libmpv2, libasound2, libx11-6, libxfixes3, libc6, libgcc-s1
Recommends: yt-dlp, ffmpeg, python3-gi
Maintainer: MamadRp
Homepage: https://github.com/MamadRp/PotMPV
Description: PotMPV — Linux media player powered by mpv (beta)
 A fast, polished Linux media player written in Rust, powered by the
 mpv engine (libmpv + FFmpeg), inspired by PotPlayer's interface.
 .
 BETA VERSION — full of problems and bugs. Under active development.
CTRL
cat > "$STAGE/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database -q /usr/share/applications 2>/dev/null || true
POST
cat > "$STAGE/DEBIAN/postrm" <<'POST'
#!/bin/sh
set -e
gtk-update-icon-cache -q /usr/share/icons/hicolor 2>/dev/null || true
update-desktop-database -q /usr/share/applications 2>/dev/null || true
POST
chmod 755 "$STAGE/DEBIAN/postinst" "$STAGE/DEBIAN/postrm"
mkdir -p dist
OUT="dist/potmpv_${VERSION}_${ARCH}.deb"
dpkg-deb --build --root-owner-group "$STAGE" "$OUT"
echo "built: $OUT ($(du -h "$OUT" | cut -f1))"
