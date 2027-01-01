#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN_SRC="$ROOT/target/release/lanremote"
ICON_SRC="$ROOT/assets/icon.png"
APP_DIR="/Applications/LANRemote.app"
LOCAL_BIN="$HOME/.local/bin/lanremote"
BUNDLE_ID="com.lanremote.app"

extract_workspace_version() {
  awk '
    /^\[workspace\.package\][[:space:]]*$/ { in_sec = 1; next }
    /^\[/ { in_sec = 0 }
    in_sec && /^[[:space:]]*version[[:space:]]*=/ {
      sub(/^[^"]*"/, "")
      sub(/".*$/, "")
      print
      exit
    }
  ' "$ROOT/Cargo.toml"
}

if [[ -z "${APP_VERSION+x}" ]]; then
  APP_VERSION="$(extract_workspace_version)"
fi
if [[ ! "$APP_VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.]+)?$ ]]; then
  echo "Error: invalid APP_VERSION '$APP_VERSION' (expected X.Y.Z or X.Y.Z-prerelease)" >&2
  exit 1
fi

RESET_TCC=false
BUNDLE_ONLY_OUT=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --reset-tcc)
      RESET_TCC=true
      shift
      ;;
    --bundle-only)
      BUNDLE_ONLY_OUT="${2:-}"
      if [[ -z "$BUNDLE_ONLY_OUT" ]]; then
        echo "Error: --bundle-only requires an output .app path" >&2
        exit 1
      fi
      shift 2
      ;;
    *)
      shift
      ;;
  esac
done

if [[ ! -x "$BIN_SRC" ]]; then
  echo "Error: release binary not found at $BIN_SRC" >&2
  exit 1
fi

# Inspect any existing bundle signature so we can reset stale TCC entries when
# migrating away from an invalid, ad-hoc, or differently signed build.
PREV_SIGN_KIND="none"
PREV_AUTHORITY=""
if [[ -d "$APP_DIR" ]]; then
  if ! codesign --verify --deep --strict "$APP_DIR" >/dev/null 2>&1; then
    PREV_SIGN_KIND="invalid"
  else
    PREV_INFO="$(codesign -dv --verbose=2 "$APP_DIR" 2>&1 || true)"
    if grep -q '^Signature=adhoc$' <<<"$PREV_INFO"; then
      PREV_SIGN_KIND="adhoc"
    else
      PREV_AUTHORITY="$(sed -n 's/^Authority=//p' <<<"$PREV_INFO" | head -n 1)"
      if [[ -n "$PREV_AUTHORITY" ]]; then
        PREV_SIGN_KIND="cert"
      else
        PREV_SIGN_KIND="adhoc"
      fi
    fi
  fi
fi

# Prefer a stable certificate (selected by SHA-1 hash to avoid CN ambiguity)
# so TCC permissions persist across rebuilds. Respect CODESIGN_IDENTITY override.
SIGN_IDENTITY_EXPLICIT=false
SIGN_IDENTITY="${CODESIGN_IDENTITY:-}"
if [[ -n "$SIGN_IDENTITY" ]]; then
  SIGN_IDENTITY_EXPLICIT=true
else
  IDENTITIES="$(security find-identity -v -p codesigning 2>/dev/null || true)"
  SIGN_IDENTITY="$(awk '/"Developer ID Application:/{print $2; exit}' <<<"$IDENTITIES")"
  if [[ -z "$SIGN_IDENTITY" ]]; then
    SIGN_IDENTITY="$(awk '/"Apple Development:/{print $2; exit}' <<<"$IDENTITIES")"
  fi
fi
if [[ -z "$SIGN_IDENTITY" ]]; then
  SIGN_IDENTITY="-"
fi

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT
STAGE_APP="$STAGE_DIR/LANRemote.app"

echo "==> Staging $STAGE_APP"
mkdir -p "$STAGE_APP/Contents/MacOS" "$STAGE_APP/Contents/Resources"
cp "$BIN_SRC" "$STAGE_APP/Contents/MacOS/lanremote"
chmod 755 "$STAGE_APP/Contents/MacOS/lanremote"

# Build AppIcon.icns from icon.png
if [[ -f "$ICON_SRC" ]]; then
  ICONSET="$STAGE_DIR/AppIcon.iconset"
  mkdir -p "$ICONSET"
  for sz in 16 32 128 256 512; do
    sips -z "$sz" "$sz" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}.png" >/dev/null
    sz2=$((sz * 2))
    sips -z "$sz2" "$sz2" "$ICON_SRC" --out "$ICONSET/icon_${sz}x${sz}@2x.png" >/dev/null
  done
  iconutil -c icns "$ICONSET" -o "$STAGE_APP/Contents/Resources/AppIcon.icns"
fi

cat > "$STAGE_APP/Contents/Info.plist" <<PLIST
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
  <string>${APP_VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${APP_VERSION%%-*}</string>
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

# Do not enable Hardened Runtime (--options runtime) because macos_bridge.m
# dynamically loads private frameworks (DisplayServices.framework) via dlopen.
ACTUAL_SIGN_KIND="adhoc"
if [[ "$SIGN_IDENTITY" != "-" ]]; then
  echo "==> Signing $STAGE_APP with identity $SIGN_IDENTITY"
  if codesign --force --deep --sign "$SIGN_IDENTITY" "$STAGE_APP"; then
    ACTUAL_SIGN_KIND="cert"
  elif [[ "$SIGN_IDENTITY_EXPLICIT" == "true" ]]; then
    echo "Error: failed to sign with explicit CODESIGN_IDENTITY=$SIGN_IDENTITY" >&2
    exit 1
  else
    echo "Warning: failed to sign with $SIGN_IDENTITY; falling back to ad-hoc signing" >&2
    codesign --force --deep --sign - "$STAGE_APP"
    ACTUAL_SIGN_KIND="adhoc"
  fi
else
  echo "==> Ad-hoc signing $STAGE_APP (no valid signing certificate found)"
  codesign --force --deep --sign - "$STAGE_APP"
  ACTUAL_SIGN_KIND="adhoc"
fi

codesign --verify --deep --strict "$STAGE_APP"
SIGN_INFO="$(codesign -dv --verbose=2 "$STAGE_APP" 2>&1)"
SIGN_IDENTIFIER="$(sed -n 's/^Identifier=//p' <<<"$SIGN_INFO" | head -n 1)"
if [[ "$SIGN_IDENTIFIER" != "$BUNDLE_ID" ]]; then
  echo "Error: expected signed identifier $BUNDLE_ID, got ${SIGN_IDENTIFIER:-<empty>}" >&2
  exit 1
fi
NEW_AUTHORITY="$(sed -n 's/^Authority=//p' <<<"$SIGN_INFO" | head -n 1)"

if [[ -n "$BUNDLE_ONLY_OUT" ]]; then
  mkdir -p "$(dirname "$BUNDLE_ONLY_OUT")"
  rm -rf "$BUNDLE_ONLY_OUT"
  mv "$STAGE_APP" "$BUNDLE_ONLY_OUT"
  echo "==> Staged signed bundle at $BUNDLE_ONLY_OUT"
  exit 0
fi

echo "==> Installing $APP_DIR"
BACKUP_APP=""
if [[ -d "$APP_DIR" ]]; then
  BACKUP_APP="$APP_DIR.bak.$$"
  mv "$APP_DIR" "$BACKUP_APP"
fi
rollback_app() {
  if [[ -n "$BACKUP_APP" && -d "$BACKUP_APP" && ! -d "$APP_DIR" ]]; then
    mv "$BACKUP_APP" "$APP_DIR" || true
  fi
  rm -rf "$STAGE_DIR"
}
trap rollback_app EXIT
mv "$STAGE_APP" "$APP_DIR"
if [[ -n "$BACKUP_APP" && -d "$BACKUP_APP" ]]; then
  rm -rf "$BACKUP_APP"
  BACKUP_APP=""
fi

NEED_TCC_RESET=false
if [[ "$RESET_TCC" == "true" ]]; then
  NEED_TCC_RESET=true
elif [[ "$ACTUAL_SIGN_KIND" == "cert" && ( "$PREV_SIGN_KIND" == "invalid" || "$PREV_SIGN_KIND" == "adhoc" ) ]]; then
  NEED_TCC_RESET=true
elif [[ "$ACTUAL_SIGN_KIND" == "cert" && "$PREV_SIGN_KIND" == "cert" && "$PREV_AUTHORITY" != "$NEW_AUTHORITY" ]]; then
  NEED_TCC_RESET=true
fi

if [[ "$NEED_TCC_RESET" == "true" ]]; then
  echo "==> Resetting stale TCC entries for $BUNDLE_ID (previous=$PREV_SIGN_KIND, current=$ACTUAL_SIGN_KIND)"
  tccutil reset ScreenCapture "$BUNDLE_ID" || true
  tccutil reset Accessibility "$BUNDLE_ID" || true
  echo "Note: Please grant Screen Recording and Accessibility once in System Settings for $APP_DIR."
  if [[ "$ACTUAL_SIGN_KIND" == "cert" ]]; then
    echo "      Future rebuilds signed with the same certificate will preserve these permissions."
  fi
elif [[ "$ACTUAL_SIGN_KIND" == "adhoc" ]]; then
  echo "Warning: Ad-hoc signing binds TCC permissions to CDHash, so rebuilds invalidate them." >&2
  echo "         If macOS still denies permission after toggling it on, run:" >&2
  echo "           tccutil reset ScreenCapture $BUNDLE_ID && tccutil reset Accessibility $BUNDLE_ID" >&2
fi

echo "==> Linking CLI to $LOCAL_BIN"
mkdir -p "$HOME/.local/bin"
ln -sf "$APP_DIR/Contents/MacOS/lanremote" "$LOCAL_BIN"

echo "==> macOS install complete!"
