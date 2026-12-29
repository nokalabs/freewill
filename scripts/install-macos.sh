#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "==> Installing freewill Rust binary to ~/.cargo/bin/freewill..."
cargo install --path . --quiet

APP_DIR="$HOME/Applications/Freewill.app/Contents"
mkdir -p "$APP_DIR/MacOS"

cat > "$APP_DIR/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>FreewillMenuBar</string>
  <key>CFBundleIdentifier</key>
  <string>com.nokalabs.freewill</string>
  <key>CFBundleName</key>
  <string>Freewill</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0-dev</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Freewill uses microphone input for voice-activated conversation.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Freewill uses speech recognition for hands-free voice prompts.</string>
</dict>
</plist>
PLIST

echo "==> Compiling native macOS Menu Bar app (~/Applications/Freewill.app)..."
swiftc -O "$ROOT/macos/FreewillMenuBar.swift" \
  -framework AppKit -framework WebKit \
  -o "$APP_DIR/MacOS/FreewillMenuBar"

echo "==> Installed:"
echo "    CLI: ~/.cargo/bin/freewill"
echo "    App: ~/Applications/Freewill.app"
