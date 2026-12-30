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
  -framework AppKit -framework ApplicationServices -framework Vision -framework CoreGraphics \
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
  <string>0.1.0-dev</string>
  <key>CFBundleVersion</key>
  <string>4</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Freewill uses microphone input for live voice conversation.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Freewill uses speech recognition for hands-free voice prompts.</string>
  <key>NSScreenCaptureUsageDescription</key>
  <string>Freewill uses screen vision so Monitor can see what is on your screen when you ask.</string>
</dict>
</plist>
PLIST

echo "==> Rendering app icon..."
ICONSET="$(mktemp -d)/AppIcon.iconset"
swift "$ROOT/scripts/make-icon.swift" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP_DIR/Resources/AppIcon.icns"

echo "==> Compiling single unified macOS app ($APP_PATH/Contents/MacOS/freewill)..."
swiftc -O "$ROOT/macos/FreewillMenuBar.swift" "$ROOT/macos/NativeScreenBridge.swift" \
  -framework AppKit -framework WebKit -framework Carbon -framework Network \
  -framework Speech -framework AVFoundation \
  -framework ApplicationServices -framework ScreenCaptureKit -framework Vision -framework CoreGraphics \
  -o "$APP_DIR/MacOS/freewill"

# Strip any extended attributes / Finder detritus BEFORE signing so codesign binds Info.plist cleanly
xattr -cr "$APP_PATH"
codesign --force --sign - --identifier com.nokalabs.freewill.daemon "$APP_DIR/MacOS/freewill-daemon"
codesign --force --sign - --identifier com.nokalabs.freewill "$APP_PATH"
codesign --verify --deep --strict "$APP_PATH"

touch "$APP_PATH" "$APP_DIR/Info.plist" "$APP_DIR/Resources/AppIcon.icns"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$APP_PATH" >/dev/null 2>&1 || true
killall iconservicesagent >/dev/null 2>&1 || true
mdimport "$APP_PATH" >/dev/null 2>&1 || true

echo "==> Installed & Verified:"
echo "    CLI: ~/.cargo/bin/freewill"
echo "    App: $APP_PATH (signed as com.nokalabs.freewill)"
