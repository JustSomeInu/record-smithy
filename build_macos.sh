#!/usr/bin/env bash
# Build "Record Smithy.app" and a .dmg for Apple Silicon into dist/.
#   ./build_macos.sh            downloads a static ffmpeg into vendor/ffmpeg if missing
#   FFMPEG=/path/to/ffmpeg ./build_macos.sh
set -euo pipefail
cd "$(dirname "$0")"

command -v cargo >/dev/null || { echo "cargo not found (https://rustup.rs)"; exit 1; }

TARGET=aarch64-apple-darwin
NAME="Record Smithy"
VERSION="${VERSION:-$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)}"
DIST=dist
APP="$DIST/$NAME.app"
DMG="$DIST/Record-Smithy_${VERSION}_aarch64.dmg"

if [ -z "${FFMPEG:-}" ]; then
  [ -x vendor/ffmpeg/ffmpeg ] || TARGET_TRIPLE=$TARGET bash scripts/fetch_ffmpeg.sh
  FFMPEG=vendor/ffmpeg/ffmpeg
fi
# A dynamically linked ffmpeg (e.g. Homebrew's) would not run on other Macs.
if otool -L "$FFMPEG" | tail -n +2 | grep -qvE '/usr/lib/|/System/Library/'; then
  echo "error: $FFMPEG links non-system libraries; use a static build" >&2
  exit 1
fi

rustup target add "$TARGET" >/dev/null 2>&1 || true
cargo build --release --target "$TARGET"

rm -rf "$APP" "$DMG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "target/$TARGET/release/clip-forge" "$APP/Contents/MacOS/clip-forge"
cp "$FFMPEG" "$APP/Contents/Resources/ffmpeg"
cp LICENSE LICENSE-AGPL "$APP/Contents/Resources/"
cp assets/icon.icns "$APP/Contents/Resources/icon.icns"
chmod +x "$APP/Contents/MacOS/clip-forge" "$APP/Contents/Resources/ffmpeg"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>io.github.justsomeinu.clip-forge</string>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>clip-forge</string>
  <key>CFBundleIconFile</key><string>icon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.video</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Record Smithy records your microphone when Mic is on.</string>
  <key>NSCameraUsageDescription</key><string>Record Smithy shows your camera in a corner of the recording when Camera is on.</string>
  <key>NSAudioCaptureUsageDescription</key><string>Record Smithy records desktop audio when Sys Audio is on.</string>
</dict>
</plist>
PLIST

# Languages of the system's own dialogs, and the permission texts in German.
mkdir -p "$APP/Contents/Resources/en.lproj" "$APP/Contents/Resources/de.lproj"
cat > "$APP/Contents/Resources/en.lproj/InfoPlist.strings" <<STRINGS
"CFBundleDisplayName" = "$NAME";
STRINGS
cat > "$APP/Contents/Resources/de.lproj/InfoPlist.strings" <<STRINGS
"NSMicrophoneUsageDescription" = "Record Smithy nimmt das Mikrofon auf, wenn es eingeschaltet ist.";
"NSAudioCaptureUsageDescription" = "Record Smithy nimmt den Ton des Computers auf, wenn Systemton eingeschaltet ist.";
"NSCameraUsageDescription" = "Record Smithy zeigt die Kamera in einer Ecke der Aufnahme, wenn sie eingeschaltet ist.";
STRINGS

# Ad-hoc signature so macOS remembers the Screen Recording / Microphone permissions.
codesign --force --sign - "$APP/Contents/Resources/ffmpeg"
codesign --force --sign - "$APP"

STAGE="build/dmg"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
hdiutil create -volname "$NAME" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null

bash scripts/check_size.sh "$APP" "$DMG"
echo
echo "Built:"
echo "  $APP"
echo "  $DMG"
