#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_SRC="$ROOT/target/release/lanremote"
ICON_SRC="$ROOT/assets/icon.png"
LOCAL_BIN="$HOME/.local/bin/lanremote"
ICON_DST="$HOME/.local/share/icons/hicolor/512x512/apps/lanremote.png"
DESKTOP_DST="$HOME/.local/share/applications/lanremote.desktop"

if [[ ! -x "$BIN_SRC" ]]; then
  echo "Error: release binary not found at $BIN_SRC" >&2
  exit 1
fi

echo "==> Installing binary to $LOCAL_BIN"
mkdir -p "$HOME/.local/bin" "$(dirname "$ICON_DST")" "$(dirname "$DESKTOP_DST")"
TMP_BIN="$(mktemp "$HOME/.local/bin/.lanremote.XXXXXX")"
trap 'rm -f "$TMP_BIN"' EXIT
cp "$BIN_SRC" "$TMP_BIN"
chmod 755 "$TMP_BIN"
mv -f "$TMP_BIN" "$LOCAL_BIN"

if [[ -f "$ICON_SRC" ]]; then
  cp "$ICON_SRC" "$ICON_DST"
fi

cat > "$DESKTOP_DST" <<EOF
[Desktop Entry]
Type=Application
Name=LANRemote
Comment=低延迟跨平台局域网远程控制
Exec="$LOCAL_BIN"
Icon=lanremote
Terminal=false
Categories=Network;RemoteAccess;Utility;
StartupWMClass=LANRemote
EOF
chmod 644 "$DESKTOP_DST"

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$HOME/.local/share/applications" || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" >/dev/null 2>&1 || true

echo "==> Linux install complete!"
