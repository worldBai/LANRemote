use crate::codec_fallback::{RgbaLz4Decoder, RgbaLz4Encoder};
use crate::traits::*;
use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, VideoCodec};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Inspectable shared state exposed by `MockPlatformBackend` for deterministic tests.
#[derive(Debug, Default)]
pub struct MockSharedState {
    pub injected_inputs: Vec<(u32, InputEvent)>,
    pub privacy_enable_calls: usize,
    pub privacy_disable_calls: usize,
    pub active_mode: (u32, u32),
    pub original_mode: (u32, u32),
    pub mode_restored: bool,
    pub capture_width: u32,
    pub capture_height: u32,
    pub excluded_windows_seen: Vec<u32>,
    pub clipboard: Option<ClipboardContent>,
    pub audio_samples_played: usize,
    pub last_gamepad: Option<GamepadState>,
    pub gamepad_released: bool,
    pub input_released: bool,
    pub mock_gamepad_input: Option<GamepadState>,
}

type EmergencyExitCallback = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync + 'static>>>>;

/// Deterministic in-memory platform backend for headless tests and non-macOS smoke runs.
pub struct MockPlatformBackend {
    pub shared: Arc<Mutex<MockSharedState>>,
    privacy_status: Arc<Mutex<PrivacyStatus>>,
    // Mirror real macOS backend retention so strong sender leaks fail E2E tests.
    emergency_exit_cb: EmergencyExitCallback,
    clipboard_seq: Arc<AtomicU64>,
    autostart_mgr: crate::autostart::MockAutoStartManager,
    default_width: u32,
    default_height: u32,
}

impl MockPlatformBackend {
    pub fn new(width: u32, height: u32) -> Self {
        let shared = MockSharedState {
            active_mode: (width, height),
            original_mode: (width, height),
            capture_width: width,
            capture_height: height,
            ..Default::default()
        };
        Self {
            shared: Arc::new(Mutex::new(shared)),
            privacy_status: Arc::new(Mutex::new(PrivacyStatus::default())),
            emergency_exit_cb: Arc::new(Mutex::new(None)),
            clipboard_seq: Arc::new(AtomicU64::new(0)),
            autostart_mgr: crate::autostart::MockAutoStartManager::default(),
            default_width: width,
            default_height: height,
        }
    }
}

impl PermissionChecker for MockPlatformBackend {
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

impl DisplayManager for MockPlatformBackend {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError> {
        let (w, h) = self.shared.lock().active_mode;
        Ok(vec![DisplayDescriptor {
            id: 1,
            name: "Mock Display".into(),
            width: w,
            height: h,
            scale_percent: 100,
            refresh_hz: 60,
            is_primary: true,
        }])
    }

    fn list_modes(&self, _display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError> {
        Ok(vec![
            DisplayModeInfo {
                width: self.default_width,
                height: self.default_height,
                refresh_hz: 60,
            },
            DisplayModeInfo {
                width: 1280,
                height: 720,
                refresh_hz: 60,
            },
            DisplayModeInfo {
                width: 960,
                height: 540,
                refresh_hz: 60,
            },
        ])
    }

    fn set_mode(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        _refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        if display_id != 1 {
            return Err(PlatformError::DisplayNotFound(display_id));
        }
        let mut s = self.shared.lock();
        s.active_mode = (width, height);
        s.mode_restored = false;
        Ok(())
    }

    fn restore_mode(&self, display_id: u32) -> Result<(), PlatformError> {
        if display_id != 1 {
            return Err(PlatformError::DisplayNotFound(display_id));
        }
        let mut s = self.shared.lock();
        s.active_mode = s.original_mode;
        s.mode_restored = true;
        Ok(())
    }

    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        self.restore_mode(1)
    }
}

impl PrivacyController for MockPlatformBackend {
    fn enable(
        &self,
        _display_id: u32,
        block_local_input: bool,
        on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        *self.emergency_exit_cb.lock() = Some(on_emergency_exit);
        self.shared.lock().privacy_enable_calls += 1;
        let st = PrivacyStatus {
            active: true,
            brightness_dimmed: true,
            curtain_active: true,
            local_input_blocked: block_local_input,
        };
        *self.privacy_status.lock() = st;
        Ok(st)
    }

    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        *self.emergency_exit_cb.lock() = None;
        self.shared.lock().privacy_disable_calls += 1;
        let st = PrivacyStatus::default();
        *self.privacy_status.lock() = st;
        Ok(st)
    }

    fn status(&self) -> PrivacyStatus {
        *self.privacy_status.lock()
    }

    fn excluded_window_ids(&self) -> Vec<u32> {
        if self.privacy_status.lock().active {
            vec![9901]
        } else {
            Vec::new()
        }
    }
}

impl InputInjector for MockPlatformBackend {
    fn inject(&self, display_id: u32, event: &InputEvent) -> Result<(), PlatformError> {
        self.shared
            .lock()
            .injected_inputs
            .push((display_id, event.clone()));
        Ok(())
    }

    fn release_all(&self) {
        self.shared.lock().input_released = true;
    }
}

impl ClipboardMonitor for MockPlatformBackend {
    fn change_count(&self) -> u64 {
        self.clipboard_seq.load(Ordering::Relaxed)
    }

    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        Ok(self.shared.lock().clipboard.clone())
    }

    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        self.shared.lock().clipboard = Some(content.clone());
        self.clipboard_seq.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct MockCapturePipeline {
    stop_flag: Arc<AtomicBool>,
    dims: Arc<AtomicU64>,
    fps: Arc<AtomicU32>,
    shared: Arc<Mutex<MockSharedState>>,
    worker: Option<JoinHandle<()>>,
}

fn pack_dims(w: u32, h: u32) -> u64 {
    ((w as u64) << 32) | (h as u64)
}

fn unpack_dims(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

impl CapturePipeline for MockCapturePipeline {
    fn codec(&self) -> VideoCodec {
        VideoCodec::RgbaLz4
    }

    fn encoder_name(&self) -> &'static str {
        "Mock RGBA+LZ4"
    }

    fn reconfigure(
        &mut self,
        _display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        _bitrate_kbps: u32,
        excluded_window_ids: &[u32],
    ) -> Result<(), PlatformError> {
        self.dims.store(pack_dims(width, height), Ordering::Release);
        if fps > 0 {
            self.fps.store(fps.clamp(1, 240), Ordering::Relaxed);
        }
        let mut s = self.shared.lock();
        s.capture_width = width;
        s.capture_height = height;
        s.excluded_windows_seen = excluded_window_ids.to_vec();
        Ok(())
    }

    fn request_keyframe(&mut self) {}

    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for MockCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

impl PlatformBackend for MockPlatformBackend {
    fn os_name(&self) -> &'static str {
        "mock"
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

    fn autostart(&self) -> &dyn AutoStartManager {
        &self.autostart_mgr
    }

    fn list_gpus(&self, pref: GpuPreference) -> Vec<GpuAdapterInfo> {
        let pick_igpu = matches!(pref, GpuPreference::PreferIntegrated | GpuPreference::Auto);
        let pick_dgpu = matches!(pref, GpuPreference::PreferDiscrete);
        vec![
            GpuAdapterInfo {
                name: "Mock Integrated GPU".into(),
                vendor: "Intel".into(),
                is_integrated: true,
                render_node: "mock://igpu".into(),
                selected_for_codec: pick_igpu,
            },
            GpuAdapterInfo {
                name: "Mock Discrete GPU".into(),
                vendor: "NVIDIA".into(),
                is_integrated: false,
                render_node: "mock://dgpu".into(),
                selected_for_codec: pick_dgpu,
            },
        ]
    }

    fn start_capture(
        &self,
        _display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        _bitrate_kbps: u32,
        excluded_window_ids: Vec<u32>,
        _gpu_pref: GpuPreference,
        _codec: VideoCodec,
        on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Box<dyn CapturePipeline>, PlatformError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let cur_dims = Arc::new(AtomicU64::new(pack_dims(width, height)));
        let cur_fps = Arc::new(AtomicU32::new(fps.clamp(1, 240)));
        {
            let mut s = self.shared.lock();
            s.capture_width = width;
            s.capture_height = height;
            s.excluded_windows_seen = excluded_window_ids;
        }

        let stop_clone = Arc::clone(&stop_flag);
        let dims_clone = Arc::clone(&cur_dims);
        let fps_clone = Arc::clone(&cur_fps);

        let worker = std::thread::spawn(move || {
            let mut encoder = RgbaLz4Encoder::new();
            let start = Instant::now();
            let mut frame_idx = 0u64;
            while !stop_clone.load(Ordering::Relaxed) {
                let (w, h) = unpack_dims(dims_clone.load(Ordering::Acquire));
                let Some(buf_len) = (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|v| v.checked_mul(4))
                else {
                    break;
                };
                let mut rgba = vec![0u8; buf_len];
                let shift = (frame_idx * 7) as u32;
                for y in 0..h {
                    let row = (y as usize) * (w as usize) * 4;
                    let g = ((y.wrapping_add(shift)) % 256) as u8;
                    for x in 0..w {
                        let idx = row + (x as usize) * 4;
                        rgba[idx] = ((x.wrapping_add(shift)) % 256) as u8;
                        rgba[idx + 1] = g;
                        rgba[idx + 2] = 160;
                        rgba[idx + 3] = 255;
                    }
                }
                let pts_us = start.elapsed().as_micros() as u64;
                if let Ok(pkt) = encoder.encode_rgba(w, h, pts_us, &rgba) {
                    on_packet(pkt);
                }
                frame_idx += 1;
                let cur_f = fps_clone.load(Ordering::Relaxed).max(1);
                std::thread::sleep(Duration::from_micros(1_000_000 / cur_f as u64));
            }
        });

        Ok(Box::new(MockCapturePipeline {
            stop_flag,
            dims: cur_dims,
            fps: cur_fps,
            shared: Arc::clone(&self.shared),
            worker: Some(worker),
        }))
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
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let worker = std::thread::spawn(move || {
            let mut phase = 0.0f32;
            let frames = lanremote_protocol::AUDIO_FRAME_SAMPLES;
            let mut buf = vec![0i16; frames * 2];
            while !stop_clone.load(Ordering::Relaxed) {
                for i in 0..frames {
                    let s = ((phase * std::f32::consts::TAU).sin() * 4000.0) as i16;
                    buf[i * 2] = s;
                    buf[i * 2 + 1] = s;
                    phase = (phase + 440.0 / 48_000.0).fract();
                }
                on_pcm(&buf);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(Box::new(MockAudioCapture {
            stop_flag,
            worker: Some(worker),
        }))
    }

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        Ok(Box::new(MockAudioPlayer {
            shared: Arc::clone(&self.shared),
            muted: AtomicBool::new(false),
        }))
    }

    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }

    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }
}

struct MockAudioCapture {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AudioCapture for MockAudioCapture {
    fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

impl Drop for MockAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct MockAudioPlayer {
    shared: Arc<Mutex<MockSharedState>>,
    muted: AtomicBool,
}

impl AudioPlayer for MockAudioPlayer {
    fn push_pcm(&self, pcm_i16: &[i16]) {
        if !self.muted.load(Ordering::Relaxed) {
            self.shared.lock().audio_samples_played += pcm_i16.len();
        }
    }
    fn set_volume(&self, _volume: f32) {}
    fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

impl GamepadReader for MockPlatformBackend {
    fn poll(&self, _index: u8) -> Option<GamepadState> {
        self.shared.lock().mock_gamepad_input
    }
}

impl VirtualGamepad for MockPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        Ok(())
    }
    fn update(&self, state: &GamepadState) -> Result<(), PlatformError> {
        let mut s = self.shared.lock();
        s.last_gamepad = Some(*state);
        s.gamepad_released = false;
        Ok(())
    }
    fn release_all(&self) {
        self.shared.lock().gamepad_released = true;
    }
}
