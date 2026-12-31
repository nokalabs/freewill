#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "==> Installing freewill Rust binary to ~/.cargo/bin/freewill..."
cargo install --path . --quiet

if [ -w "/Applications" ]; then
  APP_PATH="/Applications/Freewill.app"
  # Remove any stale user-local duplicate so macOS TCC never sees two copies of Freewill.app
  rm -rf "$HOME/Applications/Freewill.app"
else
  APP_PATH="$HOME/Applications/Freewill.app"
fi
APP_DIR="$APP_PATH/Contents"
mkdir -p "$APP_DIR/MacOS" "$APP_DIR/Resources"

# Remove legacy helper binaries & Finder Icon\r detritus that previously broke codesign and created duplicate TCC entries
rm -f "$APP_DIR/MacOS/FreewillMenuBar" "$APP_DIR/MacOS/freewill-mac-ui" "$APP_PATH/Icon"$'\r'

# Bundle the daemon inside Freewill.app so all processes live under one signed app bundle
cp -f "$HOME/.cargo/bin/freewill" "$APP_DIR/MacOS/freewill-daemon"

# Also keep CLI helper for headless terminal usage
echo "==> Compiling CLI fallback helper (~/.cargo/bin/freewill-mac-ui)..."
swiftc -O "$ROOT/macos/FreewillMacUI.swift" \
  -framework AppKit -framework ApplicationServices -framework AVFoundation -framework Vision -framework CoreGraphics \
  -o "$HOME/.cargo/bin/freewill-mac-ui"

cat > "$APP_DIR/Info.plist" <<'PLIST'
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
  <string>0.1.0-beta.1</string>
  <key>CFBundleVersion</key>
  <string>0.1.0-beta.1</string>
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

echo "==> Rendering app icon..."
ICONSET="$(mktemp -d)/AppIcon.iconset"
swift "$ROOT/scripts/make-icon.swift" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP_DIR/Resources/AppIcon.icns"

echo "==> Compiling single unified macOS app ($APP_PATH/Contents/MacOS/freewill)..."
swiftc -O "$ROOT/macos/FreewillMenuBar.swift" "$ROOT/macos/NativeScreenBridge.swift" \
  -framework AppKit -framework WebKit -framework Carbon -framework Network -framework AVFoundation \
  -framework ApplicationServices -framework ScreenCaptureKit -framework Vision -framework CoreGraphics \
  -o "$APP_DIR/MacOS/freewill"

VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')"
sed -i '' "s|<string>0.1.0-beta.1</string>|<string>${VERSION}</string>|g" "$APP_DIR/Info.plist" 2>/dev/null || true

# Strip any extended attributes / Finder detritus BEFORE signing so codesign binds Info.plist cleanly
xattr -cr "$APP_PATH"

CERT_INFO="$("$ROOT/scripts/ensure-macos-cert.sh")"
IFS='|' read -r SIGN_KIND SIGN_ID SIGN_KC <<< "$CERT_INFO"
SIGN_ARGS=(--force --sign "$SIGN_ID")
if [ -n "$SIGN_KC" ]; then
  SIGN_ARGS+=(--keychain "$SIGN_KC")
fi
if [ "$SIGN_KIND" = "apple" ]; then
  SIGN_ARGS+=(--options runtime --timestamp)
fi

echo "==> Signing Freewill.app ($SIGN_KIND identity: $SIGN_ID)..."
codesign "${SIGN_ARGS[@]}" --identifier com.nokalabs.freewill.daemon "$APP_DIR/MacOS/freewill-daemon"
codesign "${SIGN_ARGS[@]}" --identifier com.nokalabs.freewill "$APP_PATH"
codesign --verify --deep --strict "$APP_PATH"

touch "$APP_PATH" "$APP_DIR/Info.plist" "$APP_DIR/Resources/AppIcon.icns"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_PATH" >/dev/null 2>&1 || true
killall iconservicesagent >/dev/null 2>&1 || true
mdimport "$APP_PATH" >/dev/null 2>&1 || true

echo "==> Installed & Verified:"
echo "    CLI: ~/.cargo/bin/freewill"
echo "    App: $APP_PATH (signed as com.nokalabs.freewill)"
