#!/usr/bin/env bash
# Download a static ffmpeg for bundling into vendor/ffmpeg/ (ffmpeg or ffmpeg.exe).
#
#   scripts/fetch_ffmpeg.sh                         for this machine's target
#   TARGET_TRIPLE=x86_64-pc-windows-msvc scripts/fetch_ffmpeg.sh
set -euo pipefail
cd "$(dirname "$0")/.."

TRIPLE="${TARGET_TRIPLE:-$(rustc -vV | sed -n 's/^host: //p')}"
OUT="vendor/ffmpeg"
DL="build/downloads"
FFBUILDS="https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download"
mkdir -p "$OUT" "$DL"
echo "› target $TRIPLE"

fetch() {  # fetch <url> <dest>
  echo "› downloading $1"
  curl -fL --retry 3 --retry-delay 2 --progress-bar -o "$2" "$1"
}

fresh_dir() { rm -rf "$1"; mkdir -p "$1"; }

case "$TRIPLE" in
  *-apple-darwin)
    case "$TRIPLE" in aarch64-*) arch=arm64 ;; *) arch=amd64 ;; esac
    fetch "https://ffmpeg.martin-riedl.de/redirect/latest/macos/$arch/release/ffmpeg.zip" "$DL/ffmpeg-mac.zip"
    fresh_dir "$DL/ffmpeg-mac"
    unzip -o -q "$DL/ffmpeg-mac.zip" -d "$DL/ffmpeg-mac"
    cp "$DL/ffmpeg-mac/ffmpeg" "$OUT/ffmpeg"
    xattr -c "$OUT/ffmpeg" 2>/dev/null || true
    ;;
  x86_64-pc-windows-msvc)
    fetch "$FFBUILDS/ffmpeg-master-latest-win64-gpl.zip" "$DL/ffmpeg-win.zip"
    fresh_dir "$DL/ffmpeg-win"
    if command -v unzip >/dev/null 2>&1; then
      unzip -o -q "$DL/ffmpeg-win.zip" -d "$DL/ffmpeg-win"
    else
      7z x -y -o"$DL/ffmpeg-win" "$DL/ffmpeg-win.zip" >/dev/null
    fi
    cp "$(find "$DL/ffmpeg-win" -type f -name ffmpeg.exe | head -n1)" "$OUT/ffmpeg.exe"
    ;;
  x86_64-unknown-linux-gnu)
    fetch "$FFBUILDS/ffmpeg-master-latest-linux64-gpl.tar.xz" "$DL/ffmpeg-linux.tar.xz"
    fresh_dir "$DL/ffmpeg-linux"
    tar -xJf "$DL/ffmpeg-linux.tar.xz" -C "$DL/ffmpeg-linux"
    cp "$(find "$DL/ffmpeg-linux" -type f -name ffmpeg | head -n1)" "$OUT/ffmpeg"
    ;;
  *)
    echo "error: no download recipe for $TRIPLE" >&2
    exit 1
    ;;
esac

chmod +x "$OUT"/ffmpeg* 2>/dev/null || true
echo "› $("$OUT"/ffmpeg* -version | head -n1)"
