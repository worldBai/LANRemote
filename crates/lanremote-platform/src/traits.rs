use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, VideoCodec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::Arc;
use thiserror::Error;

/// Hardware GPU selection strategy for video encode/decode pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum GpuPreference {
    /// Prefer integrated GPU (iGPU / Media Engine) so discrete GPU stays free for games.
    #[default]
    PreferIntegrated,
    /// Prefer discrete GPU (e.g., NVENC / dGPU VA-API).
    PreferDiscrete,
    /// Automatically pick the best low-power hardware codec (iGPU first, then dGPU, then CPU).
    Auto,
    /// Force CPU software encoding/decoding.
    SoftwareOnly,
}

impl GpuPreference {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::PreferIntegrated => 0,
            Self::PreferDiscrete => 1,
            Self::Auto => 2,
            Self::SoftwareOnly => 3,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::PreferIntegrated => "核显优先 (推荐)",
            Self::PreferDiscrete => "独显优先",
            Self::Auto => "自动",
            Self::SoftwareOnly => "仅 CPU",
        }
    }
}

/// Encoding quality/latency tier for NVIDIA NVENC hardware encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum NvencPreset {
    /// P1 + ULL + multipass disabled + AQ off (lowest latency, best for 4K 120fps).
    #[default]
    UltraLowLatency,
    /// P2 + ULL + multipass disabled + AQ off.
    Performance,
    /// P4 + LL + quarter-res multipass + spatial AQ.
    Balanced,
    /// P6 + LL + full-res multipass + spatial AQ (+ temporal AQ on H.264).
    Quality,
}

impl NvencPreset {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::UltraLowLatency => 0,
            Self::Performance => 1,
            Self::Balanced => 2,
            Self::Quality => 3,
        }
    }
}

/// Dedicated NVIDIA NVENC encoder preset configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvencConfig {
    #[serde(default)]
    pub preset: NvencPreset,
}

impl Default for NvencConfig {
    fn default() -> Self {
        Self {
            preset: NvencPreset::UltraLowLatency,
        }
    }
}

/// Metadata describing a GPU adapter detected on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterInfo {
    pub name: String,
    pub vendor: String,
    pub is_integrated: bool,
    pub render_node: String,
    pub selected_for_codec: bool,
}

/// Unified error type returned by platform adapters.
#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("not supported on this platform: {0}")]
    Unsupported(String),
    #[error("display not found: {0}")]
    DisplayNotFound(u32),
    #[error("capture error: {0}")]
    Capture(String),
    #[error("codec error: {0}")]
    Codec(String),
    #[error("input injection error: {0}")]
    Input(String),
    #[error("privacy blackout error: {0}")]
    Privacy(String),
    #[error("clipboard error: {0}")]
    Clipboard(String),
    #[error("audio error: {0}")]
    Audio(String),
    #[error("gamepad error: {0}")]
    Gamepad(String),
}

/// Supported display mode reported by the OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayModeInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

/// Raw captured video frame buffer in tight RGBA layout.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub rgba: Vec<u8>,
}

/// Encoded video packet emitted by an encoder.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

/// Tight or strided 8-bit NV12 frame stored in CPU memory for direct GPU YUV→RGB upload.
#[derive(Debug, Clone)]
pub struct CpuNv12Frame {
    pub y_plane: Vec<u8>,
    pub uv_plane: Vec<u8>,
    pub y_stride: u32,
    pub uv_stride: u32,
}

/// Backing storage for a decoded video frame (CPU RGBA/NV12 buffer or zero-copy GPU surface).
#[derive(Debug, Clone)]
pub enum FramePixelData {
    CpuRgba(Vec<u8>),
    CpuNv12(Arc<CpuNv12Frame>),
    #[cfg(target_os = "macos")]
    MacosNv12(crate::macos::MacosNv12Surface),
    #[cfg(target_os = "android")]
    AndroidSurface,
}

/// Decoded frame ready for GPU texture upload or zero-copy GPU binding.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub pts_us: u64,
    pub codec: VideoCodec,
    pub data: FramePixelData,
}

impl DecodedFrame {
    /// Whether this frame is backed by a zero-copy GPU surface (no CPU pixel readback).
    pub fn is_zero_copy(&self) -> bool {
        match &self.data {
            FramePixelData::CpuRgba(_) | FramePixelData::CpuNv12(_) => false,
            #[cfg(target_os = "macos")]
            FramePixelData::MacosNv12(_) => true,
            #[cfg(target_os = "android")]
            FramePixelData::AndroidSurface => true,
        }
    }

    /// Convert to tight RGBA bytes (for CPU textures, tests, or fallback renderers).
    pub fn to_rgba(&self) -> Option<Vec<u8>> {
        match &self.data {
            FramePixelData::CpuRgba(v) => Some(v.clone()),
            FramePixelData::CpuNv12(nv12) => {
                let w = self.width as usize;
                let h = self.height as usize;
                if w == 0 || h == 0 {
                    return None;
                }
                let ys = nv12.y_stride as usize;
                let uvs = nv12.uv_stride as usize;
                let uv_w = w.div_ceil(2) * 2;
                let uv_h = h.div_ceil(2);
                if ys < w || uvs < uv_w {
                    return None;
                }
                let y_needed = (h - 1).checked_mul(ys)?.checked_add(w)?;
                let uv_needed = (uv_h - 1).checked_mul(uvs)?.checked_add(uv_w)?;
                if nv12.y_plane.len() < y_needed || nv12.uv_plane.len() < uv_needed {
                    return None;
                }
                let out_len = w.checked_mul(h)?.checked_mul(4)?;
                let mut out = vec![0u8; out_len];
                for y in 0..h {
                    let y_row = &nv12.y_plane[y * ys..y * ys + w];
                    let uv_row_off = (y / 2) * uvs;
                    for (x, &y_val) in y_row.iter().enumerate() {
                        let c = y_val as i32 - 16;
                        let uv_off = uv_row_off + (x & !1);
                        let d = nv12.uv_plane[uv_off] as i32 - 128;
                        let e = nv12.uv_plane[uv_off + 1] as i32 - 128;
                        let r = (298 * c + 459 * e + 128) >> 8;
                        let g = (298 * c - 55 * d - 136 * e + 128) >> 8;
                        let b = (298 * c + 541 * d + 128) >> 8;
                        let dst = (y * w + x) * 4;
                        out[dst] = r.clamp(0, 255) as u8;
                        out[dst + 1] = g.clamp(0, 255) as u8;
                        out[dst + 2] = b.clamp(0, 255) as u8;
                        out[dst + 3] = 255;
                    }
                }
                Some(out)
            }
            #[cfg(target_os = "macos")]
            FramePixelData::MacosNv12(surf) => surf.to_rgba(self.width, self.height),
            #[cfg(target_os = "android")]
            FramePixelData::AndroidSurface => None,
        }
    }
}

/// OS clipboard payload snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(String),
    ImagePng {
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
    },
    Files(Vec<PathBuf>),
}

impl ClipboardContent {
    /// Deterministic SHA-256 fingerprint used for clipboard sync loop prevention.
    pub fn content_hash(&self) -> [u8; 32] {
        let mut hasher = Sha256::new();
        match self {
            Self::Text(s) => {
                hasher.update([1u8]);
                hasher.update(s.as_bytes());
            }
            Self::ImagePng { png_bytes, .. } => {
                hasher.update([2u8]);
                hasher.update(png_bytes);
            }
            Self::Files(paths) => {
                hasher.update([3u8]);
                for p in paths {
                    hasher.update(p.to_string_lossy().as_bytes());
                    hasher.update([0u8]);
                }
            }
        }
        hasher.finalize().into()
    }
}

/// OS privacy permission status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PermissionStatus {
    pub screen_recording: bool,
    pub accessibility: bool,
}

/// Cross-platform modifier bitmask used across native hotkey bridges.
pub const HOTKEY_MOD_CTRL: u32 = 1 << 0;
pub const HOTKEY_MOD_SHIFT: u32 = 1 << 1;
pub const HOTKEY_MOD_ALT: u32 = 1 << 2;

/// Cross-platform global hotkey used on the host side to disconnect remote control.
/// Intentionally restricts modifiers to `Ctrl` / `Shift` / `Alt` (no OS-specific `Cmd`/`Super`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisconnectHotkey {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Canonical logical key name (e.g. `"Escape"`, `"Q"`, `"F12"`, `"Num1"`).
    pub key: String,
}

impl Default for DisconnectHotkey {
    fn default() -> Self {
        Self {
            ctrl: true,
            shift: true,
            alt: true,
            key: "Escape".to_string(),
        }
    }
}

impl DisconnectHotkey {
    /// Returns true if the shortcut has at least one cross-platform modifier and a non-empty key.
    pub fn is_valid(&self) -> bool {
        (self.ctrl || self.shift || self.alt) && !self.key.trim().is_empty()
    }

    pub fn mod_bits(&self) -> u32 {
        let mut bits = 0u32;
        if self.ctrl {
            bits |= HOTKEY_MOD_CTRL;
        }
        if self.shift {
            bits |= HOTKEY_MOD_SHIFT;
        }
        if self.alt {
            bits |= HOTKEY_MOD_ALT;
        }
        bits
    }

    pub fn display_key(key: &str) -> &str {
        match key {
            "Escape" => "Esc",
            "Num0" => "0",
            "Num1" => "1",
            "Num2" => "2",
            "Num3" => "3",
            "Num4" => "4",
            "Num5" => "5",
            "Num6" => "6",
            "Num7" => "7",
            "Num8" => "8",
            "Num9" => "9",
            "Minus" => "-",
            "Equals" => "=",
            "OpenBracket" => "[",
            "CloseBracket" => "]",
            "Backslash" => "\\",
            "Semicolon" => ";",
            "Quote" => "'",
            "Comma" => ",",
            "Period" => ".",
            "Slash" => "/",
            "Backtick" => "`",
            "ArrowLeft" => "Left",
            "ArrowRight" => "Right",
            "ArrowUp" => "Up",
            "ArrowDown" => "Down",
            "PageUp" => "PgUp",
            "PageDown" => "PgDn",
            "Backspace" => "Backspace",
            "Delete" => "Del",
            "Insert" => "Ins",
            other => other,
        }
    }

    pub fn display_string(&self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.alt {
            parts.push("Alt");
        }
        parts.push(Self::display_key(&self.key));
        parts.join(" + ")
    }
}

/// RAII guard that unregisters an active global disconnect hotkey when dropped.
pub struct DisconnectHotkeyGuard {
    on_drop: Option<Box<dyn FnOnce() + Send>>,
}

impl DisconnectHotkeyGuard {
    pub fn new(on_drop: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_drop: Some(Box::new(on_drop)),
        }
    }
}

impl Drop for DisconnectHotkeyGuard {
    fn drop(&mut self) {
        if let Some(f) = self.on_drop.take() {
            f();
        }
    }
}

/// Visual style used when host privacy blackout is enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PrivacyDisplayMode {
    /// Show a dimmed curtain with status card, shortcut hint, and "Exit Control" button.
    #[default]
    Hint,
    /// Pure pitch-black screen with minimum backlight and no UI overlay (exit via hotkey).
    FullBlack,
}

impl PrivacyDisplayMode {
    pub fn as_i32(self) -> i32 {
        match self {
            Self::Hint => 0,
            Self::FullBlack => 1,
        }
    }
}

/// Current state of the privacy blackout feature on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrivacyStatus {
    pub active: bool,
    pub brightness_dimmed: bool,
    pub curtain_active: bool,
    pub local_input_blocked: bool,
}

/// Permission inspection & prompt helper.
pub trait PermissionChecker: Send + Sync {
    fn status(&self) -> PermissionStatus;
    fn request_screen_recording(&self) -> bool;
    fn open_screen_recording_settings(&self);
    fn open_accessibility_settings(&self);
}

/// Display enumeration & mode switching.
pub trait DisplayManager: Send + Sync {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError>;
    fn list_modes(&self, display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError>;
    /// Switch the host display mode, saving the original mode for later restoration.
    fn set_mode(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError>;
    /// Restore the host display mode saved before remote control modified it.
    fn restore_mode(&self, display_id: u32) -> Result<(), PlatformError>;
    /// Restore all modified display modes.
    fn restore_all_modes(&self) -> Result<(), PlatformError>;
}

/// Privacy blackout controller (dims backlight, covers screen with curtain, optional input lock).
pub trait PrivacyController: Send + Sync {
    fn enable(
        &self,
        display_id: u32,
        block_local_input: bool,
        on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError>;
    fn disable(&self) -> Result<PrivacyStatus, PlatformError>;
    fn status(&self) -> PrivacyStatus;
    /// Window IDs that capture pipelines should exclude so remote viewers still see the desktop.
    fn excluded_window_ids(&self) -> Vec<u32>;
}

/// Remote input injection into the OS window server.
pub trait InputInjector: Send + Sync {
    fn inject(&self, display_id: u32, event: &InputEvent) -> Result<(), PlatformError>;
    /// Clear any transient remote input state or overlays (e.g., Android cursor overlay).
    fn release_all(&self) {}
}

/// OS clipboard reader/writer with cheap change counter polling.
pub trait ClipboardMonitor: Send + Sync {
    fn change_count(&self) -> u64;
    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError>;
    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError>;
}

/// Active screen capture + encoding pipeline feeding encoded packets into a callback.
pub trait CapturePipeline: Send {
    fn codec(&self) -> VideoCodec;
    fn encoder_name(&self) -> &'static str;
    fn reconfigure(
        &mut self,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        excluded_window_ids: &[u32],
    ) -> Result<(), PlatformError>;
    fn request_keyframe(&mut self);
    fn set_show_cursor(&mut self, _show: bool) {}
    fn set_codec(&mut self, _codec: VideoCodec) -> Result<(), PlatformError> {
        Ok(())
    }
    fn stop(&mut self);
}

/// Hardware or fallback video decoder producing tight RGBA frames.
pub trait VideoDecoder: Send {
    fn decode(
        &mut self,
        codec: VideoCodec,
        width: u32,
        height: u32,
        pts_us: u64,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, PlatformError>;
    fn decoder_name(&self) -> &'static str;
}

/// Active system audio loopback capture handle emitting 48kHz stereo i16 PCM chunks.
pub trait AudioCapture: Send {
    fn stop(&mut self);
}

/// Low-latency stereo 48kHz i16 PCM audio playback handle.
pub trait AudioPlayer: Send + Sync {
    fn push_pcm(&self, pcm_i16: &[i16]);
    fn set_volume(&self, volume: f32);
    fn set_muted(&self, muted: bool);
}

/// Physical controller polling interface on the client side.
pub trait GamepadReader: Send + Sync {
    fn poll(&self, index: u8) -> Option<GamepadState>;
}

/// Virtual Xbox-360-style controller injection interface on the host side.
pub trait VirtualGamepad: Send + Sync {
    fn check_support(&self) -> Result<(), String>;
    fn update(&self, state: &GamepadState) -> Result<(), PlatformError>;
    fn release_all(&self);
}

/// Events emitted by the OS system tray / menu bar icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    ShowWindow,
    Quit,
}

/// Localized labels shown by the OS system tray icon and context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayLabels {
    pub tooltip: String,
    pub show_window: String,
    pub quit: String,
}

/// Handle to a native OS system tray / menu bar icon.
pub trait SystemTray: Send + Sync {
    fn set_labels(&self, labels: &TrayLabels);
    fn activate_main_window(&self) {}
}

/// Login-item / desktop autostart manager querying OS state directly to prevent config drift.
pub trait AutoStartManager: Send + Sync {
    fn is_supported(&self) -> bool;
    fn is_enabled(&self) -> Result<bool, PlatformError>;
    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError>;
}

/// Top-level factory bundling all platform services.
pub trait PlatformBackend: Send + Sync {
    fn os_name(&self) -> &'static str;
    fn permissions(&self) -> &dyn PermissionChecker;
    fn displays(&self) -> &dyn DisplayManager;
    fn privacy(&self) -> &dyn PrivacyController;
    fn input(&self) -> &dyn InputInjector;
    fn clipboard(&self) -> &dyn ClipboardMonitor;
    fn list_gpus(&self, pref: GpuPreference) -> Vec<GpuAdapterInfo>;

    #[allow(clippy::too_many_arguments)]
    fn start_capture(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        excluded_window_ids: Vec<u32>,
        gpu_pref: GpuPreference,
        codec: VideoCodec,
        on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Box<dyn CapturePipeline>, PlatformError>;

    fn create_decoder(
        &self,
        codec: VideoCodec,
        gpu_pref: GpuPreference,
    ) -> Result<Box<dyn VideoDecoder>, PlatformError>;

    #[allow(clippy::type_complexity)]
    fn start_audio_capture(
        &self,
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError>;

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError>;

    fn gamepad_reader(&self) -> &dyn GamepadReader;
    fn virtual_gamepad(&self) -> &dyn VirtualGamepad;

    /// Update the hotkey displayed and handled by the privacy blackout curtain.
    fn set_privacy_hotkey(&self, _hotkey: &DisconnectHotkey) {}

    /// Update the privacy screen style (`Hint` vs `FullBlack`).
    fn set_privacy_mode(&self, _mode: PrivacyDisplayMode) {}

    /// Update the dedicated NVIDIA NVENC enable toggle and encoding preset tier.
    fn set_nvenc_config(&self, _cfg: NvencConfig) {}

    /// Start a session-wide global hotkey listener that fires even when privacy blackout is off.
    fn start_disconnect_hotkey(
        &self,
        _hotkey: &DisconnectHotkey,
        _on_trigger: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Option<DisconnectHotkeyGuard> {
        None
    }

    /// Create a native OS system tray / menu bar icon if supported on this platform.
    fn create_system_tray(
        &self,
        _icon_png: &[u8],
        _labels: &TrayLabels,
        _on_event: Box<dyn Fn(TrayEvent) + Send + Sync + 'static>,
    ) -> Option<Box<dyn SystemTray>> {
        None
    }

    /// Access login-item / autostart controller for this platform.
    fn autostart(&self) -> &dyn AutoStartManager {
        &crate::autostart::UNSUPPORTED_AUTOSTART
    }
}
