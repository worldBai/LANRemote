use crate::codec_fallback::RgbaLz4Decoder;
use crate::traits::*;
use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, VideoCodec};

/// Windows platform backend adapter.
///
/// Integration points for full native Windows support:
/// - Screen capture: DXGI Desktop Duplication (`IDXGIOutputDuplication`) / Windows.Graphics.Capture
/// - Hardware codec: Media Foundation (`IMFTransform`) / NVENC / Intel QSV H.264
/// - Input injection: `SendInput` with custom `dwExtraInfo` magic tag
/// - Privacy blackout: `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` + DDC/CI brightness + `WH_KEYBOARD_LL`/`WH_MOUSE_LL`
/// - Display modes: `EnumDisplaySettingsW` + `ChangeDisplaySettingsExW`
/// - Clipboard: `GetClipboardSequenceNumber` + `CF_HDROP` / `CF_UNICODETEXT` / `PNG`
#[derive(Default)]
pub struct WindowsPlatformBackend;

impl WindowsPlatformBackend {
    pub fn new() -> Self {
        Self
    }
}

impl PermissionChecker for WindowsPlatformBackend {
    fn status(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: true,
            accessibility: true,
        }
    }
    fn request_screen_recording(&self) -> bool {
        true
    }
    fn open_screen_recording_settings(&self) {}
    fn open_accessibility_settings(&self) {}
}

impl DisplayManager for WindowsPlatformBackend {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError> {
        Err(PlatformError::Unsupported(
            "Windows DXGI display adapter not compiled on this target".into(),
        ))
    }
    fn list_modes(&self, _display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError> {
        Err(PlatformError::Unsupported("Windows display modes".into()))
    }
    fn set_mode(
        &self,
        _display_id: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Windows set display mode".into()))
    }
    fn restore_mode(&self, _display_id: u32) -> Result<(), PlatformError> {
        Ok(())
    }
    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        Ok(())
    }
}

impl PrivacyController for WindowsPlatformBackend {
    fn enable(
        &self,
        _display_id: u32,
        _block_local_input: bool,
        _on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        Err(PlatformError::Unsupported("Windows privacy curtain".into()))
    }
    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        Ok(PrivacyStatus::default())
    }
    fn status(&self) -> PrivacyStatus {
        PrivacyStatus::default()
    }
    fn excluded_window_ids(&self) -> Vec<u32> {
        Vec::new()
    }
}

impl InputInjector for WindowsPlatformBackend {
    fn inject(&self, _display_id: u32, _event: &InputEvent) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Windows SendInput".into()))
    }
}

impl ClipboardMonitor for WindowsPlatformBackend {
    fn change_count(&self) -> u64 {
        0
    }
    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        Ok(None)
    }
    fn write(&self, _content: &ClipboardContent) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Windows clipboard".into()))
    }
}

impl PlatformBackend for WindowsPlatformBackend {
    fn os_name(&self) -> &'static str {
        "windows"
    }
    fn permissions(&self) -> &dyn PermissionChecker {
        self
    }
    fn displays(&self) -> &dyn DisplayManager {
        self
    }
    fn privacy(&self) -> &dyn PrivacyController {
        self
    }
    fn input(&self) -> &dyn InputInjector {
        self
    }
    fn clipboard(&self) -> &dyn ClipboardMonitor {
        self
    }
    fn list_gpus(&self, _pref: GpuPreference) -> Vec<GpuAdapterInfo> {
        Vec::new()
    }
    fn start_capture(
        &self,
        _display_id: u32,
        _width: u32,
        _height: u32,
        _fps: u32,
        _bitrate_kbps: u32,
        _excluded_window_ids: Vec<u32>,
        _gpu_pref: GpuPreference,
        _codec: VideoCodec,
        _on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Box<dyn CapturePipeline>, PlatformError> {
        Err(PlatformError::Unsupported(
            "Windows DXGI capture pipeline".into(),
        ))
    }
    fn create_decoder(
        &self,
        _codec: VideoCodec,
        _gpu_pref: GpuPreference,
    ) -> Result<Box<dyn VideoDecoder>, PlatformError> {
        Ok(Box::new(RgbaLz4Decoder::new()))
    }
    fn start_audio_capture(
        &self,
        _on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError> {
        Err(PlatformError::Unsupported("Windows WASAPI loopback".into()))
    }
    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        Err(PlatformError::Unsupported("Windows WASAPI playback".into()))
    }
    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }
    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }
}

impl GamepadReader for WindowsPlatformBackend {
    fn poll(&self, _index: u8) -> Option<GamepadState> {
        None
    }
}

impl VirtualGamepad for WindowsPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        Err("Windows 虚拟手柄 (ViGEmBus) 尚未编译".into())
    }
    fn update(&self, _state: &GamepadState) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("Windows ViGEmBus".into()))
    }
    fn release_all(&self) {}
}
