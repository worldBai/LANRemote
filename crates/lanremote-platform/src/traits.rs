use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, VideoCodec};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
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

/// Backing storage for a decoded video frame (CPU RGBA buffer or zero-copy GPU surface).
#[derive(Debug, Clone)]
pub enum FramePixelData {
    CpuRgba(Vec<u8>),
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
            FramePixelData::CpuRgba(_) => false,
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

    fn start_audio_capture(
        &self,
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError>;

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError>;

    fn gamepad_reader(&self) -> &dyn GamepadReader;
    fn virtual_gamepad(&self) -> &dyn VirtualGamepad;
}
