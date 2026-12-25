#!/usr/bin/env bash
# Package the Windows build: dist/Record-Smithy_<version>_x64-setup.exe (NSIS installer).
# Run after `cargo build --release` and scripts/fetch_ffmpeg.sh (Git Bash on Windows).
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION="${VERSION:-$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)}"
STAGE="build/windows/clip-forge"
OUT="dist/Record-Smithy_${VERSION}_x64-setup.exe"

rm -rf "$STAGE" && mkdir -p "$STAGE" dist
cp target/release/clip-forge.exe "$STAGE/"
cp vendor/ffmpeg/ffmpeg.exe "$STAGE/"
cp README.md LICENSE LICENSE-AGPL "$STAGE/"

bash scripts/check_size.sh "$STAGE"
MAKENSIS="/c/Program Files (x86)/NSIS/makensis.exe"
[ -x "$MAKENSIS" ] || choco install nsis -y --no-progress
root="$(cygpath -w "$PWD")"
rm -f "$OUT"
"$MAKENSIS" -V2 \
  -DVERSION="$VERSION" \
  -DSRC="$root\\build\\windows\\clip-forge" \
  -DICON="$root\\assets\\icon.ico" \
  -DOUT="$root\\dist\\Record-Smithy_${VERSION}_x64-setup.exe" \
  scripts/installer.nsi
bash scripts/check_size.sh "$OUT"
echo "Built $OUT"
