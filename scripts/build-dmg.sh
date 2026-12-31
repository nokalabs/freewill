#!/usr/bin/env bash
set -euo pipefail

# Builds signed Freewill.app, drag-to-Applications .dmg, and CLI .tar.gz for macOS.
# Usage: ./scripts/build-dmg.sh [version] [out_dir]
# Optional Apple Developer ID signing env vars:
#   APPLE_SIGN_IDENTITY  (e.g. "Developer ID Application: ...")
#   APPLE_NOTARY_PROFILE (xcrun notarytool keychain profile, optional)

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="${1:-$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"([^"]+)".*/\1/')}"
TAG="v${VERSION#v}"
OUT_DIR="${2:-$ROOT/dist}"
ARCH="$(uname -m)"
if [ "$ARCH" = "arm64" ]; then
  ARCH_LABEL="arm64"
else
  ARCH_LABEL="x64"
fi

mkdir -p "$OUT_DIR"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

echo "==> Building freewill Rust release binary ($TAG, macos-$ARCH_LABEL)..."
cargo build --release --locked

BIN_PATH="$ROOT/target/release/freewill"
APP_PATH="$STAGE/Freewill.app"
APP_DIR="$APP_PATH/Contents"
mkdir -p "$APP_DIR/MacOS" "$APP_DIR/Resources"

cp -f "$BIN_PATH" "$APP_DIR/MacOS/freewill-daemon"

echo "==> Compiling macOS CLI helper (freewill-mac-ui)..."
swiftc -O "$ROOT/macos/FreewillMacUI.swift" \
  -framework AppKit -framework ApplicationServices -framework AVFoundation -framework Vision -framework CoreGraphics \
  -o "$STAGE/freewill-mac-ui"

cat > "$APP_DIR/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>freewill</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.nokalabs.freewill</string>
  <key>CFBundleName</key>
  <string>Freewill</string>
  <key>CFBundleDisplayName</key>
  <string>Freewill</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION#v}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION#v}</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Freewill uses the microphone only while you have the live voice orb open.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Freewill reads your screen only when you ask it to see or click something for you.</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>Freewill controls your browser tabs, Finder windows, Notes, Reminders, Calendar, and Music when you ask.</string>
  <key>NSDesktopFolderUsageDescription</key>
  <string>Freewill organises files on your Desktop when you ask.</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>Freewill reads and organises files in your Documents folder when you ask.</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>Freewill sorts and organises files in your Downloads folder when you ask.</string>
  <key>NSCalendarsFullAccessUsageDescription</key>
  <string>Freewill checks your Calendar schedule when you ask.</string>
  <key>NSRemindersFullAccessUsageDescription</key>
  <string>Freewill lists and adds Reminders when you ask.</string>
</dict>
</plist>
PLIST

echo "==> Rendering AppIcon.icns..."
ICONSET="$STAGE/AppIcon.iconset"
mkdir -p "$ICONSET"
swift "$ROOT/scripts/make-icon.swift" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP_DIR/Resources/AppIcon.icns"

echo "==> Compiling unified Freewill.app binary..."
swiftc -O "$ROOT/macos/FreewillMenuBar.swift" "$ROOT/macos/NativeScreenBridge.swift" \
  -framework AppKit -framework WebKit -framework Carbon -framework Network -framework AVFoundation \
  -framework ApplicationServices -framework ScreenCaptureKit -framework Vision -framework CoreGraphics \
  -o "$APP_DIR/MacOS/freewill"

xattr -cr "$APP_PATH"

CERT_INFO="$("$ROOT/scripts/ensure-macos-cert.sh")"
IFS='|' read -r SIGN_KIND SIGN_ID SIGN_KC <<< "$CERT_INFO"
SIGN_FLAGS=(--force --sign "$SIGN_ID")
if [ -n "$SIGN_KC" ]; then
  SIGN_FLAGS+=(--keychain "$SIGN_KC")
fi
if [ "$SIGN_KIND" = "apple" ]; then
  SIGN_FLAGS+=(--options runtime --timestamp)
fi

echo "==> Code signing Freewill.app ($SIGN_KIND identity: $SIGN_ID)..."
codesign "${SIGN_FLAGS[@]}" --identifier com.nokalabs.freewill.daemon "$APP_DIR/MacOS/freewill-daemon"
codesign "${SIGN_FLAGS[@]}" --identifier com.nokalabs.freewill "$APP_PATH"
codesign --verify --deep --strict "$APP_PATH"

echo "==> Creating DMG image..."
DMG_STAGE="$STAGE/dmg-root"
mkdir -p "$DMG_STAGE"
cp -R "$APP_PATH" "$DMG_STAGE/Freewill.app"
ln -s /Applications "$DMG_STAGE/Applications"

DMG_NAME="Freewill-${TAG}-macos-${ARCH_LABEL}.dmg"
DMG_PATH="$OUT_DIR/$DMG_NAME"
rm -f "$DMG_PATH"
hdiutil create \
  -volname "Freewill" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

if [ "$SIGN_KIND" = "apple" ]; then
  codesign --force --sign "$SIGN_ID" --timestamp "$DMG_PATH"
  if [ -n "${APPLE_NOTARY_PROFILE:-}" ]; then
    echo "==> Notarizing DMG..."
    xcrun notarytool submit "$DMG_PATH" --keychain-profile "$APPLE_NOTARY_PROFILE" --wait
    xcrun stapler staple "$DMG_PATH"
  fi
fi

echo "==> Packaging CLI tarball..."
CLI_STAGE="$STAGE/cli-pkg"
mkdir -p "$CLI_STAGE"
cp -f "$BIN_PATH" "$CLI_STAGE/freewill"
cp -f "$STAGE/freewill-mac-ui" "$CLI_STAGE/freewill-mac-ui"
cp -f "$ROOT/LICENSE" "$CLI_STAGE/LICENSE"
TAR_NAME="freewill-${TAG}-macos-${ARCH_LABEL}.tar.gz"
tar -czf "$OUT_DIR/$TAR_NAME" -C "$CLI_STAGE" freewill freewill-mac-ui LICENSE

echo "==> Built release artifacts:"
ls -lh "$DMG_PATH" "$OUT_DIR/$TAR_NAME"
