use jni::objects::{GlobalRef, JMethodID, JObject, JString, JValue};
use jni::signature::{Primitive, ReturnType};
use jni::{JNIEnv, JavaVM};
use lanremote_platform::{
    AudioCapture, AudioPlayer, CapturePipeline, ClipboardContent, ClipboardMonitor, DecodedFrame,
    DisplayManager, DisplayModeInfo, EncodedPacket, FramePixelData, GamepadReader, GpuAdapterInfo,
    GpuPreference, InputInjector, PermissionChecker, PermissionStatus, PlatformBackend,
    PlatformError, PrivacyController, PrivacyStatus, VideoDecoder, VirtualGamepad,
};
use lanremote_protocol::{
    DisplayDescriptor, GamepadState, InputEvent, KeyEvent, MouseButton, VideoCodec,
};
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy)]
struct CachedMethodId(JMethodID);

// Safety: JNI jmethodIDs remain valid for the lifetime of the loaded class
// (held alive by `bridge_obj: GlobalRef`) and are safe to share across threads.
unsafe impl Send for CachedMethodId {}
unsafe impl Sync for CachedMethodId {}

struct JniBridgeTarget {
    vm: JavaVM,
    bridge_obj: GlobalRef,
    on_video_direct: Option<CachedMethodId>,
    on_audio_direct: Option<CachedMethodId>,
    on_remote_input: Option<CachedMethodId>,
}

static JNI_TARGET: OnceLock<Mutex<Option<Arc<JniBridgeTarget>>>> = OnceLock::new();

fn jni_slot() -> &'static Mutex<Option<Arc<JniBridgeTarget>>> {
    JNI_TARGET.get_or_init(|| Mutex::new(None))
}

const REQUIRED_BRIDGE_CALLBACKS: &[(&str, &str)] = &[
    ("onEventJson", "(Ljava/lang/String;)V"),
    ("onVideoPacket", "([BIIJZ)Z"),
    ("onVideoPacketDirect", "(Ljava/nio/ByteBuffer;IIJZ)Z"),
    ("onAudioPcm", "([S)V"),
    ("onAudioPcmDirect", "(Ljava/nio/ByteBuffer;)V"),
    ("onAudioVolume", "(F)V"),
    ("onAudioMuted", "(Z)V"),
    ("onStartHostCapture", "(IIIIZ)V"),
    ("onReconfigureHostCapture", "(IIIIZ)V"),
    ("onRequestHostKeyframe", "()V"),
    ("onSetHostCodec", "(Z)V"),
    ("onStopHostCapture", "()V"),
    ("onStartHostAudio", "()V"),
    ("onStopHostAudio", "()V"),
    ("onRemoteInput", "(IFFIZFFLjava/lang/String;II)V"),
    ("onSetPrivacyCurtain", "(ZZ)Z"),
    ("onReleaseRemoteInput", "()V"),
    ("onOpenAccessibilitySettings", "()V"),
    ("onReadClipboard", "()Ljava/lang/String;"),
    ("onWriteClipboard", "(Ljava/lang/String;)V"),
];

fn lookup_method_id(
    env: &mut JNIEnv,
    class: &jni::objects::JClass,
    name: &str,
    sig: &str,
) -> Option<CachedMethodId> {
    match env.get_method_id(class, name, sig) {
        Ok(id) => Some(CachedMethodId(id)),
        Err(err) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            tracing::error!("JNI callback verification failed for NativeBridge.{name}{sig}: {err}");
            None
        }
    }
}

/// Register the Kotlin `NativeBridge` singleton object so Rust worker threads can invoke callbacks.
/// Verifies every Rust -> Kotlin callback method signature upfront so R8/ProGuard mismatches fail
/// deterministically during startup rather than crashing mid-session.
pub fn register_jni_bridge(env: &mut JNIEnv, bridge_obj: JObject) -> bool {
    let Ok(vm) = env.get_java_vm() else {
        return false;
    };
    let Ok(global_ref) = env.new_global_ref(&bridge_obj) else {
        return false;
    };
    let cls = match env.get_object_class(&bridge_obj) {
        Ok(cls) => cls,
        Err(err) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            tracing::error!("JNI get_object_class failed for NativeBridge: {err}");
            return false;
        }
    };

    let mut on_video_direct = None;
    let mut on_audio_direct = None;
    let mut on_remote_input = None;

    for &(name, sig) in REQUIRED_BRIDGE_CALLBACKS {
        let Some(mid) = lookup_method_id(env, &cls, name, sig) else {
            return false;
        };
        match name {
            "onVideoPacketDirect" => on_video_direct = Some(mid),
            "onAudioPcmDirect" => on_audio_direct = Some(mid),
            "onRemoteInput" => on_remote_input = Some(mid),
            _ => {}
        }
    }

    *jni_slot().lock() = Some(Arc::new(JniBridgeTarget {
        vm,
        bridge_obj: global_ref,
        on_video_direct,
        on_audio_direct,
        on_remote_input,
    }));
    true
}

/// Execute a closure with an attached `JNIEnv` and the full `JniBridgeTarget` (including cached method IDs).
fn with_bridge_target<R, F>(f: F) -> Option<R>
where
    F: FnOnce(&mut JNIEnv, &JniBridgeTarget) -> jni::errors::Result<R>,
{
    let target = jni_slot().lock().clone()?;
    let mut env = target.vm.attach_current_thread_as_daemon().ok()?;
    match env.with_local_frame(16, |env| f(env, &target)) {
        Ok(val) => Some(val),
        Err(err) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
            tracing::warn!("JNI bridge call failed: {err}");
            None
        }
    }
}

/// Execute a closure with an attached `JNIEnv` and a reference to the Kotlin `NativeBridge` object.
pub fn with_bridge<R, F>(f: F) -> Option<R>
where
    F: FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>,
{
    with_bridge_target(|env, target| f(env, target.bridge_obj.as_obj()))
}

/// Emit a JSON-encoded event string to Kotlin `NativeBridge.onEventJson(String)`.
pub fn emit_event_json(json: &str) {
    let _ = with_bridge(|env, obj| {
        let jstr = env.new_string(json)?;
        env.call_method(obj, "onEventJson", "(Ljava/lang/String;)V", &[JValue::Object(&jstr)])?;
        Ok(())
    });
}

#[derive(Clone)]
struct DisplayState {
    width: u32,
    height: u32,
    refresh_hz: u32,
    scale_percent: u32,
}

struct ActiveHostCaptureSlot {
    cb: Arc<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    codec: VideoCodec,
}

/// Native Android platform backend bridged to Kotlin `MediaCodec`, `MediaProjection`,
/// `AudioTrack`, `AudioPlaybackCapture`, `AccessibilityService`, and `ClipboardManager`.
pub struct AndroidPlatformBackend {
    display: RwLock<DisplayState>,
    privacy: RwLock<PrivacyStatus>,
    accessibility_enabled: AtomicBool,
    screen_capture_granted: AtomicBool,
    clipboard_seq: AtomicU64,
    gamepad: Mutex<[Option<GamepadState>; 4]>,
    host_capture_cb: Arc<Mutex<Option<ActiveHostCaptureSlot>>>,
    host_audio_cb: Arc<Mutex<Option<Arc<dyn Fn(&[i16]) + Send + Sync + 'static>>>>,
    host_enc_codec: Arc<AtomicU32>,
}

impl Default for AndroidPlatformBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl AndroidPlatformBackend {
    pub fn new() -> Self {
        Self {
            display: RwLock::new(DisplayState {
                width: 1080,
                height: 2400,
                refresh_hz: 60,
                scale_percent: 100,
            }),
            privacy: RwLock::new(PrivacyStatus::default()),
            accessibility_enabled: AtomicBool::new(false),
            screen_capture_granted: AtomicBool::new(false),
            clipboard_seq: AtomicU64::new(0),
            gamepad: Mutex::new([None; 4]),
            host_capture_cb: Arc::new(Mutex::new(None)),
            host_audio_cb: Arc::new(Mutex::new(None)),
            host_enc_codec: Arc::new(AtomicU32::new(VideoCodec::H264AnnexB as u32)),
        }
    }

    pub fn update_display_metrics(&self, width: u32, height: u32, refresh_hz: u32, density_dpi: u32) {
        let mut d = self.display.write();
        d.width = width.max(320) & !1;
        d.height = height.max(240) & !1;
        d.refresh_hz = refresh_hz.clamp(30, 240);
        // Approximate percentage relative to mdpi (160 dpi).
        d.scale_percent = ((density_dpi.max(80) * 100) / 160).clamp(50, 500);
    }

    pub fn set_permission_flags(&self, screen_capture: bool, accessibility: bool) {
        self.screen_capture_granted.store(screen_capture, Ordering::Relaxed);
        self.accessibility_enabled.store(accessibility, Ordering::Relaxed);
    }

    pub fn notify_clipboard_changed(&self) {
        self.clipboard_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub fn update_gamepad(&self, state: GamepadState) {
        if (state.index as usize) < 4 {
            self.gamepad.lock()[state.index as usize] = Some(state);
        }
    }

    pub fn clear_gamepad(&self, index: u8) {
        if (index as usize) < 4 {
            self.gamepad.lock()[index as usize] = None;
        }
    }

    /// Clear all 4 gamepad slots, returning `true` if any slot previously held active state.
    pub fn clear_all_gamepads(&self) -> bool {
        let mut slots = self.gamepad.lock();
        let had_active = slots.iter().any(Option::is_some);
        *slots = [None; 4];
        had_active
    }

    pub fn push_encoded_video_packet(
        &self,
        data: Vec<u8>,
        width: u32,
        height: u32,
        pts_us: u64,
        is_keyframe: bool,
        is_hevc: bool,
    ) {
        let cb_opt = self.host_capture_cb.lock().as_ref().map(|s| Arc::clone(&s.cb));
        if let Some(cb) = cb_opt {
            cb(EncodedPacket {
                width,
                height,
                pts_us,
                codec: if is_hevc {
                    VideoCodec::H265AnnexB
                } else {
                    VideoCodec::H264AnnexB
                },
                is_keyframe,
                data,
            });
        }
    }

    pub fn push_captured_audio_pcm(&self, pcm: &[i16]) {
        let cb_opt = self.host_audio_cb.lock().as_ref().cloned();
        if let Some(cb) = cb_opt {
            cb(pcm);
        }
    }
}

impl PermissionChecker for AndroidPlatformBackend {
    fn status(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: self.screen_capture_granted.load(Ordering::Relaxed),
            accessibility: self.accessibility_enabled.load(Ordering::Relaxed),
        }
    }

    fn request_screen_recording(&self) -> bool {
        self.screen_capture_granted.load(Ordering::Relaxed)
    }

    fn open_screen_recording_settings(&self) {}

    fn open_accessibility_settings(&self) {
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onOpenAccessibilitySettings", "()V", &[])?;
            Ok(())
        });
    }
}

impl DisplayManager for AndroidPlatformBackend {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError> {
        let d = self.display.read();
        Ok(vec![DisplayDescriptor {
            id: 0,
            name: "Android Screen".to_string(),
            width: d.width,
            height: d.height,
            scale_percent: d.scale_percent,
            refresh_hz: d.refresh_hz,
            is_primary: true,
        }])
    }

    fn list_modes(&self, _display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError> {
        let d = self.display.read();
        Ok(vec![DisplayModeInfo {
            width: d.width,
            height: d.height,
            refresh_hz: d.refresh_hz,
        }])
    }

    fn set_mode(
        &self,
        _display_id: u32,
        _width: u32,
        _height: u32,
        _refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        // VirtualDisplay encodes at the requested stream resolution without altering physical panel mode.
        Ok(())
    }

    fn restore_mode(&self, _display_id: u32) -> Result<(), PlatformError> {
        Ok(())
    }

    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        Ok(())
    }
}

impl PrivacyController for AndroidPlatformBackend {
    fn enable(
        &self,
        _display_id: u32,
        block_local_input: bool,
        _on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        if !self.accessibility_enabled.load(Ordering::Relaxed) {
            return Err(PlatformError::PermissionDenied(
                "accessibility service disabled".into(),
            ));
        }
        let ok = with_bridge(|env, obj| {
            env.call_method(
                obj,
                "onSetPrivacyCurtain",
                "(ZZ)Z",
                &[JValue::Bool(1), JValue::Bool(u8::from(block_local_input))],
            )?
            .z()
        })
        .unwrap_or(false);
        if !ok {
            return Err(PlatformError::PermissionDenied(
                "failed to show privacy curtain overlay".into(),
            ));
        }
        // Non-root Android MediaProjection composites opaque and FLAG_SECURE overlays as solid
        // black, and touchable overlays intercept dispatchGesture(); use transparent backlight
        // dimming only and report honest status flags.
        let _ = block_local_input;
        let st = PrivacyStatus {
            active: true,
            brightness_dimmed: true,
            curtain_active: false,
            local_input_blocked: false,
        };
        *self.privacy.write() = st;
        Ok(st)
    }

    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        let _ = with_bridge(|env, obj| {
            env.call_method(
                obj,
                "onSetPrivacyCurtain",
                "(ZZ)Z",
                &[JValue::Bool(0), JValue::Bool(0)],
            )?;
            Ok(())
        });
        let st = PrivacyStatus::default();
        *self.privacy.write() = st;
        Ok(st)
    }

    fn status(&self) -> PrivacyStatus {
        *self.privacy.read()
    }

    fn excluded_window_ids(&self) -> Vec<u32> {
        Vec::new()
    }
}

impl InputInjector for AndroidPlatformBackend {
    fn inject(&self, _display_id: u32, event: &InputEvent) -> Result<(), PlatformError> {
        let (kind, nx, ny, btn, pressed, dx, dy, key_str, vk, mods) = match event {
            InputEvent::MouseMove { norm_x, norm_y } => (0, *norm_x, *norm_y, -1, false, 0.0, 0.0, "", 0, 0),
            InputEvent::MouseButton {
                norm_x,
                norm_y,
                button,
                pressed,
            } => (
                1,
                *norm_x,
                *norm_y,
                mouse_btn_code(*button),
                *pressed,
                0.0,
                0.0,
                "",
                0,
                0,
            ),
            InputEvent::MouseWheel { dx, dy } => (2, 0.0, 0.0, -1, false, *dx, *dy, "", 0, 0),
            InputEvent::Key(KeyEvent {
                logical_key,
                vk_code,
                pressed,
                modifiers,
            }) => {
                let m = (u8::from(modifiers.shift) << 0)
                    | (u8::from(modifiers.ctrl) << 1)
                    | (u8::from(modifiers.alt) << 2)
                    | (u8::from(modifiers.meta) << 3);
                (3, 0.0, 0.0, -1, *pressed, 0.0, 0.0, logical_key.as_str(), *vk_code as i32, m as i32)
            }
            InputEvent::MouseMoveRelative { dx, dy } => (4, 0.0, 0.0, -1, false, *dx, *dy, "", 0, 0),
            InputEvent::MouseButtonRelative { button, pressed } => {
                (5, 0.0, 0.0, mouse_btn_code(*button), *pressed, 0.0, 0.0, "", 0, 0)
            }
        };

        let _ = with_bridge_target(|env, target| {
            let obj = target.bridge_obj.as_obj();
            let jkey = env.new_string(key_str)?;
            if let Some(mid) = target.on_remote_input {
                // Safety: signature `(IFFIZFFLjava/lang/String;II)V` matches lookup above.
                unsafe {
                    env.call_method_unchecked(
                        obj,
                        mid.0,
                        ReturnType::Primitive(Primitive::Void),
                        &[
                            JValue::Int(kind).as_jni(),
                            JValue::Float(nx).as_jni(),
                            JValue::Float(ny).as_jni(),
                            JValue::Int(btn).as_jni(),
                            JValue::Bool(u8::from(pressed)).as_jni(),
                            JValue::Float(dx).as_jni(),
                            JValue::Float(dy).as_jni(),
                            JValue::Object(&jkey).as_jni(),
                            JValue::Int(vk).as_jni(),
                            JValue::Int(mods).as_jni(),
                        ],
                    )?;
                }
            } else {
                env.call_method(
                    obj,
                    "onRemoteInput",
                    "(IFFIZFFLjava/lang/String;II)V",
                    &[
                        JValue::Int(kind),
                        JValue::Float(nx),
                        JValue::Float(ny),
                        JValue::Int(btn),
                        JValue::Bool(u8::from(pressed)),
                        JValue::Float(dx),
                        JValue::Float(dy),
                        JValue::Object(&jkey),
                        JValue::Int(vk),
                        JValue::Int(mods),
                    ],
                )?;
            }
            Ok(())
        });
        Ok(())
    }

    fn release_all(&self) {
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onReleaseRemoteInput", "()V", &[])?;
            Ok(())
        });
    }
}

fn mouse_btn_code(b: MouseButton) -> i32 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
    }
}

impl ClipboardMonitor for AndroidPlatformBackend {
    fn change_count(&self) -> u64 {
        self.clipboard_seq.load(Ordering::Relaxed)
    }

    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        let text = with_bridge(|env, obj| {
            let res = env.call_method(obj, "onReadClipboard", "()Ljava/lang/String;", &[])?;
            let jobj = res.l()?;
            if jobj.is_null() {
                return Ok(None);
            }
            let s: String = env.get_string(&JString::from(jobj))?.into();
            Ok(if s.is_empty() { None } else { Some(s) })
        })
        .flatten();
        Ok(text.map(ClipboardContent::Text))
    }

    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        if let ClipboardContent::Text(text) = content {
            let _ = with_bridge(|env, obj| {
                let jstr = env.new_string(text)?;
                env.call_method(
                    obj,
                    "onWriteClipboard",
                    "(Ljava/lang/String;)V",
                    &[JValue::Object(&jstr)],
                )?;
                Ok(())
            });
        }
        Ok(())
    }
}

impl GamepadReader for AndroidPlatformBackend {
    fn poll(&self, index: u8) -> Option<GamepadState> {
        if (index as usize) < 4 {
            self.gamepad.lock()[index as usize]
        } else {
            None
        }
    }
}

impl VirtualGamepad for AndroidPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        Err("Android 作为被控端暂不支持虚拟手柄注入".into())
    }

    fn update(&self, _state: &GamepadState) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("android virtual gamepad".into()))
    }

    fn release_all(&self) {}
}

struct AndroidCapturePipeline {
    slot: Arc<Mutex<Option<ActiveHostCaptureSlot>>>,
    codec: VideoCodec,
    codec_atomic: Arc<AtomicU32>,
    stopped: bool,
}

impl CapturePipeline for AndroidCapturePipeline {
    fn codec(&self) -> VideoCodec {
        self.codec
    }

    fn encoder_name(&self) -> &'static str {
        if self.codec == VideoCodec::H265AnnexB {
            "MediaCodec H.265"
        } else {
            "MediaCodec H.264"
        }
    }

    fn reconfigure(
        &mut self,
        _display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        _excluded_window_ids: &[u32],
    ) -> Result<(), PlatformError> {
        let is_hevc = self.codec == VideoCodec::H265AnnexB;
        let _ = with_bridge(|env, obj| {
            env.call_method(
                obj,
                "onReconfigureHostCapture",
                "(IIIIZ)V",
                &[
                    JValue::Int(width as i32),
                    JValue::Int(height as i32),
                    JValue::Int(fps as i32),
                    JValue::Int(bitrate_kbps as i32),
                    JValue::Bool(u8::from(is_hevc)),
                ],
            )?;
            Ok(())
        });
        Ok(())
    }

    fn request_keyframe(&mut self) {
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onRequestHostKeyframe", "()V", &[])?;
            Ok(())
        });
    }

    fn set_show_cursor(&mut self, _show: bool) {}

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), PlatformError> {
        self.codec = codec;
        self.codec_atomic.store(codec as u32, Ordering::Relaxed);
        if let Some(slot) = self.slot.lock().as_mut() {
            slot.codec = codec;
        }
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let _ = with_bridge(|env, obj| {
            env.call_method(
                obj,
                "onSetHostCodec",
                "(Z)V",
                &[JValue::Bool(u8::from(is_hevc))],
            )?;
            Ok(())
        });
        Ok(())
    }

    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            *self.slot.lock() = None;
            let _ = with_bridge(|env, obj| {
                env.call_method(obj, "onStopHostCapture", "()V", &[])?;
                Ok(())
            });
        }
    }
}

impl Drop for AndroidCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

struct AndroidSurfaceDecoder {
    codec: VideoCodec,
}

impl VideoDecoder for AndroidSurfaceDecoder {
    fn decode(
        &mut self,
        codec: VideoCodec,
        width: u32,
        height: u32,
        pts_us: u64,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, PlatformError> {
        if data.is_empty() {
            return Ok(None);
        }
        self.codec = codec;
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let accepted = with_bridge_target(|env, target| {
            let obj = target.bridge_obj.as_obj();
            if let Some(mid) = target.on_video_direct {
                // Safety: `data` stays alive and unmodified for the entire synchronous JNI call,
                // and Kotlin MUST NOT retain the DirectByteBuffer past return.
                let jbuf = unsafe { env.new_direct_byte_buffer(data.as_ptr() as *mut u8, data.len()) }?;
                let res = unsafe {
                    env.call_method_unchecked(
                        obj,
                        mid.0,
                        ReturnType::Primitive(Primitive::Boolean),
                        &[
                            JValue::Object(&jbuf).as_jni(),
                            JValue::Int(width as i32).as_jni(),
                            JValue::Int(height as i32).as_jni(),
                            JValue::Long(pts_us as i64).as_jni(),
                            JValue::Bool(u8::from(is_hevc)).as_jni(),
                        ],
                    )?
                };
                res.z()
            } else {
                let jbytes = env.byte_array_from_slice(data)?;
                env.call_method(
                    obj,
                    "onVideoPacket",
                    "([BIIJZ)Z",
                    &[
                        JValue::Object(&jbytes),
                        JValue::Int(width as i32),
                        JValue::Int(height as i32),
                        JValue::Long(pts_us as i64),
                        JValue::Bool(u8::from(is_hevc)),
                    ],
                )?
                .z()
            }
        });
        match accepted {
            Some(true) => Ok(Some(DecodedFrame {
                width,
                height,
                pts_us,
                codec,
                #[cfg(target_os = "android")]
                data: FramePixelData::AndroidSurface,
                #[cfg(not(target_os = "android"))]
                data: FramePixelData::CpuRgba(Vec::new()),
            })),
            Some(false) => Err(PlatformError::Codec(
                "android decoder requested keyframe".into(),
            )),
            None => Err(PlatformError::Codec(
                "android bridge unavailable".into(),
            )),
        }
    }

    fn decoder_name(&self) -> &'static str {
        if self.codec == VideoCodec::H265AnnexB {
            "MediaCodec H.265"
        } else {
            "MediaCodec H.264"
        }
    }
}

struct AndroidAudioCapture {
    slot: Arc<Mutex<Option<Arc<dyn Fn(&[i16]) + Send + Sync + 'static>>>>,
    stopped: bool,
}

impl AudioCapture for AndroidAudioCapture {
    fn stop(&mut self) {
        if !self.stopped {
            self.stopped = true;
            *self.slot.lock() = None;
            let _ = with_bridge(|env, obj| {
                env.call_method(obj, "onStopHostAudio", "()V", &[])?;
                Ok(())
            });
        }
    }
}

impl Drop for AndroidAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct AndroidAudioPlayer;

impl AudioPlayer for AndroidAudioPlayer {
    fn push_pcm(&self, pcm_i16: &[i16]) {
        if pcm_i16.is_empty() {
            return;
        }
        let _ = with_bridge_target(|env, target| {
            let obj = target.bridge_obj.as_obj();
            if let Some(mid) = target.on_audio_direct {
                // Safety: `pcm_i16` stays alive for the synchronous JNI call and is read-only on Kotlin side.
                let byte_len = std::mem::size_of_val(pcm_i16);
                let jbuf = unsafe { env.new_direct_byte_buffer(pcm_i16.as_ptr() as *mut u8, byte_len) }?;
                unsafe {
                    env.call_method_unchecked(
                        obj,
                        mid.0,
                        ReturnType::Primitive(Primitive::Void),
                        &[JValue::Object(&jbuf).as_jni()],
                    )?;
                }
            } else {
                let jshorts = env.new_short_array(pcm_i16.len() as i32)?;
                env.set_short_array_region(&jshorts, 0, pcm_i16)?;
                env.call_method(obj, "onAudioPcm", "([S)V", &[JValue::Object(&jshorts)])?;
            }
            Ok(())
        });
    }

    fn set_volume(&self, volume: f32) {
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onAudioVolume", "(F)V", &[JValue::Float(volume)])?;
            Ok(())
        });
    }

    fn set_muted(&self, muted: bool) {
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onAudioMuted", "(Z)V", &[JValue::Bool(u8::from(muted))])?;
            Ok(())
        });
    }
}

impl PlatformBackend for AndroidPlatformBackend {
    fn os_name(&self) -> &'static str {
        "android"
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
        vec![GpuAdapterInfo {
            name: "Android MediaCodec HW".into(),
            vendor: "Android".into(),
            is_integrated: true,
            render_node: "mediacodec".into(),
            selected_for_codec: true,
        }]
    }

    fn start_capture(
        &self,
        _display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        _excluded_window_ids: Vec<u32>,
        _gpu_pref: GpuPreference,
        codec: VideoCodec,
        on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Box<dyn CapturePipeline>, PlatformError> {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        *self.host_capture_cb.lock() = Some(ActiveHostCaptureSlot {
            cb: Arc::from(on_packet),
            codec,
        });
        self.host_enc_codec.store(codec as u32, Ordering::Relaxed);
        let _ = with_bridge(|env, obj| {
            env.call_method(
                obj,
                "onStartHostCapture",
                "(IIIIZ)V",
                &[
                    JValue::Int(width as i32),
                    JValue::Int(height as i32),
                    JValue::Int(fps as i32),
                    JValue::Int(bitrate_kbps as i32),
                    JValue::Bool(u8::from(is_hevc)),
                ],
            )?;
            Ok(())
        });
        Ok(Box::new(AndroidCapturePipeline {
            slot: Arc::clone(&self.host_capture_cb),
            codec,
            codec_atomic: Arc::clone(&self.host_enc_codec),
            stopped: false,
        }))
    }

    fn create_decoder(
        &self,
        codec: VideoCodec,
        _gpu_pref: GpuPreference,
    ) -> Result<Box<dyn VideoDecoder>, PlatformError> {
        Ok(Box::new(AndroidSurfaceDecoder { codec }))
    }

    fn start_audio_capture(
        &self,
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError> {
        *self.host_audio_cb.lock() = Some(Arc::from(on_pcm));
        let _ = with_bridge(|env, obj| {
            env.call_method(obj, "onStartHostAudio", "()V", &[])?;
            Ok(())
        });
        Ok(Box::new(AndroidAudioCapture {
            slot: Arc::clone(&self.host_audio_cb),
            stopped: false,
        }))
    }

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        Ok(Box::new(AndroidAudioPlayer))
    }

    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }

    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }
}
