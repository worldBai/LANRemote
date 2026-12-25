# LANRemote Architecture

## Overview

LANRemote is a low-latency, cross-platform LAN remote control application written in pure Rust with a native GPU-accelerated UI (`eframe` / `egui` over `wgpu`) and a macOS Objective-C native bridge (`ScreenCaptureKit`, `VideoToolbox`, `CoreGraphics`, `AppKit`, `DisplayServices`, `NSPasteboard`).

## Workspace Layout

- `crates/lanremote-protocol`: Shared wire protocol types, postcard length-prefixed framing, video GOP header codec, clipboard/file transfer messages, and auth payloads.
- `crates/lanremote-platform`: OS-agnostic traits (`ScreenCapturer`, `VideoEncoder`, `VideoDecoder`, `InputInjector`, `DisplayManager`, `PrivacyController`, `ClipboardMonitor`, `PermissionChecker`, `PlatformBackend`), pure-Rust `RgbaLz4` fallback codec, deterministic `MockPlatformBackend`, full macOS native implementation via `macos_bridge.m`, and Windows/Linux adapter skeletons.
- `crates/lanremote-core`: Async QUIC (`quinn` + `rustls` TLS 1.3) transport, persistent self-signed cert & SHA-256 fingerprint pinning (TOFU), mDNS (`_lanremote._udp.local.`) discovery, dual auth (6-digit PIN approval + Argon2id unattended password), chunked SHA-256 file/directory transfer, clipboard sync engine, `LanRemoteHost`, and `LanRemoteClient`.
- `crates/lanremote-app`: Native GPU UI (`eframe`/`egui`/`wgpu`) with CJK font fallback, host management, mDNS device discovery list, manual direct connect, fullscreen remote viewport with host/client/preset/custom resolution controls, privacy blackout toggle, clipboard/files side drawer, drag-and-drop upload, and `--host-only` headless daemon mode.

## QUIC Multiplexed Streams

1. **`0x01` Control (Bidi)**: Auth handshake, ping/pong RTT telemetry, resolution negotiation, display selection, keyframe requests, privacy blackout control, input events, clipboard notifications.
2. **`0x02` VideoGop (Uni, Host → Client)**: Each IDR keyframe opens a fresh unidirectional stream and closes the previous GOP stream to prevent stale frame head-of-line blocking without corrupting P-frames.
3. **`0x03` FileTransfer (Bidi)**: Parallel chunked streaming (256 KiB chunks) with running SHA-256 verification and strict path traversal sanitization.

## Safety & Restore Guarantees

- Privacy blackout dims physical display backlight (`DisplayServicesSetBrightness` / `IODisplaySetFloatParameter`), displays a borderless black `NSWindow` excluded from `SCContentFilter` with `ignoresMouseEvents = YES`, and optionally suppresses non-tagged local HID events via `CGEventTap`.
- Remote injected events carry `kCGEventSourceUserData = 0x4C414E52454D4F54` so they bypass local input suppression.
- Emergency hotkey `Ctrl+Opt+Cmd+Esc` exits privacy mode immediately on the host.
- RAII `Drop` guards, disconnect cleanup, and `SIGINT`/`SIGTERM` handlers restore display brightness, curtain windows, input tap, and original display mode.
