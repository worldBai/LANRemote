#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_SRC="$ROOT/target/release/lanremote"
ICON_SRC="$ROOT/assets/icon.png"
APP_DIR="/Applications/LANRemote.app"
LOCAL_BIN="$HOME/.local/bin/lanremote"

if [[ ! -x "$BIN_SRC" ]]; then
  echo "Error: release binary not found at $BIN_SRC" >&2
  exit 1
fi

echo "==> Installing $APP_DIR"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"
cp "$BIN_SRC" "$APP_DIR/Contents/MacOS/lanremote"
chmod 755 "$APP_DIR/Contents/MacOS/lanremote"

# Build AppIcon.icns from icon.png
if [[ -f "$ICON_SRC" ]]; then
  ICONSET="$(mktemp -d)/AppIcon.iconset"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$APP_DIR/Contents/Resources/AppIcon.icns"
  rm -rf "$(dirname "$ICONSET")"
fi

cat > "$APP_DIR/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>LANRemote</string>
  <key>CFBundleDisplayName</key>
  <string>LANRemote</string>
  <key>CFBundleIdentifier</key>
  <string>com.lanremote.app</string>
  <key>CFBundleExecutable</key>
  <string>lanremote</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>12.3</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key>
  <true/>
  <key>NSScreenCaptureUsageDescription</key>
  <string>LANRemote 需要屏幕录制权限以将被控端画面低延迟传输给局域网内的控制端。</string>
  <key>NSAppleEventsUsageDescription</key>
  <string>LANRemote 需要辅助功能与系统事件权限以注入远程键鼠操作。</string>
</dict>
</plist>
PLIST

echo "==> Ad-hoc signing $APP_DIR"
codesign --force --deep --sign - "$APP_DIR"
codesign --verify --deep --strict "$APP_DIR"

echo "==> Linking CLI to $LOCAL_BIN"
mkdir -p "$HOME/.local/bin"
ln -sf "$APP_DIR/Contents/MacOS/lanremote" "$LOCAL_BIN"

echo "==> macOS install complete!"
