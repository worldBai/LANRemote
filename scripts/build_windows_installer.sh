#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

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

if [[ $# -ge 1 ]]; then
  VERSION="$1"
elif [[ -n "${APP_VERSION+x}" ]]; then
  VERSION="$APP_VERSION"
else
  VERSION="$(extract_workspace_version)"
fi

if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[A-Za-z0-9.]+)?$ ]]; then
  echo "Error: invalid VERSION '$VERSION' (expected X.Y.Z or X.Y.Z-prerelease)" >&2
  exit 1
fi
TARGET="x86_64-pc-windows-msvc"
DIST_DIR="$ROOT/dist"
EXE_PATH="$ROOT/target/$TARGET/release/lanremote.exe"
SETUP_PATH="$DIST_DIR/LANRemote-${VERSION}-x64-setup.exe"
PORTABLE_ZIP="$DIST_DIR/LANRemote-${VERSION}-x64-portable.zip"

if [[ -d "/opt/homebrew/opt/llvm/bin" ]]; then
  export PATH="/opt/homebrew/opt/llvm/bin:$PATH"
fi

mkdir -p "$DIST_DIR"

echo "==> Cross-compiling lanremote.exe ($TARGET)"
cargo xwin build --release -p lanremote-app --target "$TARGET"

echo "==> Building NSIS installer (v${VERSION})"
makensis -DAPP_VERSION="$VERSION" "$ROOT/scripts/lanremote.nsi"

echo "==> Building portable zip"
rm -f "$PORTABLE_ZIP"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cp "$EXE_PATH" "$ROOT/README.md" "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-APACHE" "$STAGE/"
(cd "$STAGE" && zip -q -9 "$PORTABLE_ZIP" lanremote.exe README.md LICENSE-MIT LICENSE-APACHE)

echo "==> Artifacts ready:"
ls -lh "$EXE_PATH" "$SETUP_PATH" "$PORTABLE_ZIP"
if command -v shasum >/dev/null 2>&1; then
  shasum -a 256 "$SETUP_PATH" "$PORTABLE_ZIP"
else
  sha256sum "$SETUP_PATH" "$PORTABLE_ZIP"
fi
