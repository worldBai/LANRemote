#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SDK_ROOT="${ANDROID_SDK_ROOT:-${ANDROID_HOME:-$HOME/Library/Android/sdk}}"

NDK_DIR=""
if [[ -d "$SDK_ROOT/ndk/28.2.13676358" ]]; then
  NDK_DIR="$SDK_ROOT/ndk/28.2.13676358"
else
  NDK_DIR="$(ls -d "$SDK_ROOT"/ndk/* 2>/dev/null | sort -V | tail -n 1 || true)"
fi

if [[ -z "$NDK_DIR" || ! -d "$NDK_DIR" ]]; then
  echo "ERROR: Android NDK not found under $SDK_ROOT/ndk" >&2
  exit 1
fi

HOST_OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
HOST_TAG="${HOST_OS}-x86_64"
TOOLCHAIN="$NDK_DIR/toolchains/llvm/prebuilt/$HOST_TAG"
if [[ ! -d "$TOOLCHAIN" ]]; then
  echo "ERROR: NDK toolchain not found at $TOOLCHAIN" >&2
  exit 1
fi

export CC_aarch64_linux_android="$TOOLCHAIN/bin/aarch64-linux-android35-clang"
export CXX_aarch64_linux_android="$TOOLCHAIN/bin/aarch64-linux-android35-clang++"
export AR_aarch64_linux_android="$TOOLCHAIN/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-Wl,-z,max-page-size=16384"

echo "Using NDK: $NDK_DIR"
(cd "$REPO_ROOT" && cargo build --release -p lanremote-android --target aarch64-linux-android)

OUT_DIR="$SCRIPT_DIR/app/src/main/jniLibs/arm64-v8a"
mkdir -p "$OUT_DIR"
cp "$REPO_ROOT/target/aarch64-linux-android/release/liblanremote_android.so" "$OUT_DIR/liblanremote_android.so"

echo "=== Verifying 16KB ELF LOAD alignment ==="
"$TOOLCHAIN/bin/llvm-readelf" -l "$OUT_DIR/liblanremote_android.so" | grep -E "Type|LOAD" | head -n 10
ls -lh "$OUT_DIR/liblanremote_android.so"
