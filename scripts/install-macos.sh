#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

echo "==> Installing freewill Rust binary to ~/.cargo/bin/freewill..."
cargo install --path . --quiet

APP_DIR="$HOME/Applications/Freewill.app/Contents"
mkdir -p "$APP_DIR/MacOS"

echo "==> Compiling native Apple Vision screen-OCR & cursor automation helper (inside Freewill.app + ~/.cargo/bin)..."
swiftc -O "$ROOT/macos/FreewillMacUI.swift" \
  -framework AppKit -framework ApplicationServices -framework Vision -framework CoreGraphics \
  -o "$APP_DIR/MacOS/freewill-mac-ui"
cp -f "$APP_DIR/MacOS/freewill-mac-ui" "$HOME/.cargo/bin/freewill-mac-ui"

cat > "$APP_DIR/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key>
  <string>FreewillMenuBar</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.nokalabs.freewill</string>
  <key>CFBundleName</key>
  <string>freewill</string>
  <key>CFBundleDisplayName</key>
  <string>freewill</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0-dev</string>
  <key>CFBundleVersion</key>
  <string>3</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Freewill uses microphone input for live voice conversation.</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Freewill uses speech recognition for hands-free voice prompts.</string>
</dict>
</plist>
PLIST

echo "==> Rendering app icon..."
mkdir -p "$APP_DIR/Resources"
ICONSET="$(mktemp -d)/AppIcon.iconset"
swift "$ROOT/scripts/make-icon.swift" "$ICONSET"
iconutil -c icns "$ICONSET" -o "$APP_DIR/Resources/AppIcon.icns"

echo "==> Compiling native macOS Menu Bar & Floating Wave HUD app (~/Applications/Freewill.app)..."
swiftc -O "$ROOT/macos/FreewillMenuBar.swift" \
  -framework AppKit -framework WebKit -framework Carbon \
  -o "$APP_DIR/MacOS/FreewillMenuBar"

# Attach the icon directly to the bundle, ad-hoc sign, and flush LaunchServices + IconServices caches
swift -e '
import AppKit
let appPath = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Applications/Freewill.app").path
let icnsPath = appPath + "/Contents/Resources/AppIcon.icns"
if let img = NSImage(contentsOfFile: icnsPath) {
    NSWorkspace.shared.setIcon(img, forFile: appPath, options: [])
}
NSWorkspace.shared.noteFileSystemChanged(appPath)
' >/dev/null 2>&1 || true
codesign --force --deep --sign - "$HOME/Applications/Freewill.app" >/dev/null 2>&1 || true
touch "$HOME/Applications/Freewill.app" "$APP_DIR/Info.plist" "$APP_DIR/Resources/AppIcon.icns"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$HOME/Applications/Freewill.app" >/dev/null 2>&1 || true
killall iconservicesagent >/dev/null 2>&1 || true
mdimport "$HOME/Applications/Freewill.app" >/dev/null 2>&1 || true

echo "==> Installed:"
echo "    CLI:    ~/.cargo/bin/freewill"
echo "    Mac UI: ~/.cargo/bin/freewill-mac-ui"
echo "    App:    ~/Applications/Freewill.app"
