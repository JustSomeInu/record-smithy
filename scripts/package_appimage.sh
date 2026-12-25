#!/usr/bin/env bash
# Package the Linux build as dist/Record-Smithy_<version>_amd64.AppImage.
# Run after `cargo build --release` and scripts/fetch_ffmpeg.sh. Needs linuxdeploy and appimagetool
# (downloaded into build/tools when missing).
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="${VERSION:-$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)}"
APPDIR="build/AppDir"
TOOLS="build/tools"
OUT="dist/Record-Smithy_${VERSION}_amd64.AppImage"
export APPIMAGE_EXTRACT_AND_RUN=1 NO_STRIP=true

mkdir -p "$TOOLS" dist
fetch_tool() {  # fetch_tool <name> <url>
  [ -x "$TOOLS/$1" ] || { curl -fL --retry 3 -o "$TOOLS/$1" "$2"; chmod +x "$TOOLS/$1"; }
}
fetch_tool linuxdeploy https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
fetch_tool appimagetool https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage

rm -rf "$APPDIR"
mkdir -p "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/256x256/apps"
cat > "$APPDIR/usr/share/applications/clip-forge.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Record Smithy
Comment=Screen, window and region recorder
Exec=clip-forge
Icon=clip-forge
Categories=AudioVideo;Video;Recorder;
Terminal=false
DESKTOP
cp assets/icon_256.png "$APPDIR/usr/share/icons/hicolor/256x256/apps/clip-forge.png"

# Bundle the shared libraries the binary links against.
"$TOOLS/linuxdeploy" --appdir "$APPDIR" \
  --executable target/release/clip-forge \
  --desktop-file "$APPDIR/usr/share/applications/clip-forge.desktop" \
  --icon-file "$APPDIR/usr/share/icons/hicolor/256x256/apps/clip-forge.png"

# Static ffmpeg, added after linuxdeploy so it is not patched; found via ../lib/clip-forge/ffmpeg.
mkdir -p "$APPDIR/usr/lib/clip-forge"
cp LICENSE LICENSE-AGPL "$APPDIR/usr/lib/clip-forge/"
cp vendor/ffmpeg/ffmpeg "$APPDIR/usr/lib/clip-forge/ffmpeg"
chmod +x "$APPDIR/usr/lib/clip-forge/ffmpeg"

bash scripts/check_size.sh "$APPDIR"
rm -f "$OUT"
ARCH=x86_64 "$TOOLS/appimagetool" "$APPDIR" "$OUT"
bash scripts/check_size.sh "$OUT"
echo "Built $OUT"
