use crate::codec_fallback::RgbaLz4Decoder;
use crate::traits::*;
use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, MouseButton, VideoCodec};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::slice;
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy)]
struct LRDisplayInfo {
    display_id: u32,
    width: u32,
    height: u32,
    scale_percent: u32,
    refresh_hz: u32,
    is_primary: bool,
    name: [c_char; 128],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LRDisplayMode {
    width: u32,
    height: u32,
    refresh_hz: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LRPrivacyStatus {
    active: bool,
    brightness_dimmed: bool,
    curtain_active: bool,
    local_input_blocked: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LRGpuInfo {
    name: [c_char; 128],
    vendor: [c_char; 32],
    render_node: [c_char; 64],
    is_integrated: bool,
    selected_for_codec: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LRGamepadState {
    index: u8,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_stick_x: i16,
    left_stick_y: i16,
    right_stick_x: i16,
    right_stick_y: i16,
}

type LRAudioPacketCb =
    extern "C" fn(ctx: *mut c_void, pcm_interleaved: *const i16, frames: usize);

#[repr(C)]
struct LRAudioCaptureSession {
    _private: [u8; 0],
}

#[repr(C)]
struct LRAudioPlayer {
    _private: [u8; 0],
}

type LREncodedPacketCb = extern "C" fn(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    pts_us: u64,
    is_keyframe: bool,
    is_hevc: bool,
);

type LRDecodedSurfaceCb = extern "C" fn(
    ctx: *mut c_void,
    cv_pixel_buffer_retained: *mut c_void,
    width: u32,
    height: u32,
    pts_us: u64,
);

type LREmergencyExitCb = extern "C" fn(ctx: *mut c_void);
type LRTrayEventCb = extern "C" fn(ctx: *mut c_void, event_kind: i32);

#[repr(C)]
struct LRTrayHandle {
    _private: [u8; 0],
}

#[cfg(test)]
#[repr(C)]
struct LRH264Encoder {
    _private: [u8; 0],
}

#[repr(C)]
struct LRH264Decoder {
    _private: [u8; 0],
}

#[repr(C)]
struct LRCaptureSession {
    _private: [u8; 0],
}

extern "C" {
    fn lr_macos_list_gpus(out: *mut LRGpuInfo, max_count: i32, gpu_pref: i32) -> i32;
    fn lr_macos_encoder_set_preset(preset: i32);
    fn lr_check_screen_recording_permission() -> bool;
    fn lr_request_screen_recording_permission() -> bool;
    fn lr_check_accessibility_permission() -> bool;
    fn lr_open_privacy_settings(kind: i32);

    fn lr_list_displays(out: *mut LRDisplayInfo, max_count: i32) -> i32;
    fn lr_list_display_modes(display_id: u32, out: *mut LRDisplayMode, max_count: i32) -> i32;
    fn lr_set_display_mode(display_id: u32, width: u32, height: u32, refresh_hz: u32) -> bool;
    fn lr_restore_display_mode(display_id: u32) -> bool;
    fn lr_restore_all_display_modes();

    fn lr_privacy_enable(
        display_id: u32,
        block_local_input: bool,
        emergency_cb: Option<LREmergencyExitCb>,
        ctx: *mut c_void,
    ) -> LRPrivacyStatus;
    fn lr_privacy_disable() -> LRPrivacyStatus;
    fn lr_privacy_status() -> LRPrivacyStatus;
    fn lr_privacy_set_mode(mode: i32);
    fn lr_privacy_get_excluded_window_ids(out: *mut u32, max_count: i32) -> i32;

    fn lr_hotkey_configure(keycode: u16, mod_bits: u32, display_label: *const c_char);
    fn lr_hotkey_start(
        keycode: u16,
        mod_bits: u32,
        display_label: *const c_char,
        cb: LREmergencyExitCb,
        ctx: *mut c_void,
    ) -> bool;
    fn lr_hotkey_stop();

    #[cfg(test)]
    fn lr_h264_encoder_create(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        gpu_pref: i32,
        is_hevc: bool,
        cb: LREncodedPacketCb,
        ctx: *mut c_void,
    ) -> *mut LRH264Encoder;
    #[cfg(test)]
    fn lr_h264_encoder_encode_bgra(
        enc: *mut LRH264Encoder,
        bgra: *const u8,
        width: u32,
        height: u32,
        stride: u32,
        pts_us: u64,
        force_keyframe: bool,
    ) -> bool;
    #[cfg(test)]
    fn lr_h264_encoder_destroy(enc: *mut LRH264Encoder);

    fn lr_h264_decoder_create_nv12(
        gpu_pref: i32,
        is_hevc: bool,
        cb: LRDecodedSurfaceCb,
        ctx: *mut c_void,
    ) -> *mut LRH264Decoder;
    fn lr_h264_decoder_decode_annexb(
        dec: *mut LRH264Decoder,
        data: *const u8,
        len: usize,
        pts_us: u64,
    ) -> bool;
    fn lr_h264_decoder_destroy(dec: *mut LRH264Decoder);

    fn lr_cvpixelbuffer_retain(pb: *mut c_void) -> *mut c_void;
    fn lr_cvpixelbuffer_release(pb: *mut c_void);
    fn lr_cvpixelbuffer_nv12_to_rgba(pb: *mut c_void, out_rgba: *mut u8, out_len: usize) -> bool;
    fn lr_metal_create_nv12_textures(
        mtl_device_ptr: *mut c_void,
        cv_pixel_buffer_ptr: *mut c_void,
        out_y_tex: *mut *mut c_void,
        out_uv_tex: *mut *mut c_void,
    ) -> bool;
    #[cfg(test)]
    fn lr_metal_default_device() -> *mut c_void;
    #[cfg(test)]
    fn lr_metal_release_obj(obj: *mut c_void);

    fn lr_capture_start(
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        excluded_window_ids: *const u32,
        excluded_count: i32,
        gpu_pref: i32,
        is_hevc: bool,
        cb: LREncodedPacketCb,
        ctx: *mut c_void,
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> *mut LRCaptureSession;
    fn lr_capture_reconfigure(
        sess: *mut LRCaptureSession,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        excluded_window_ids: *const u32,
        excluded_count: i32,
    ) -> bool;
    fn lr_capture_request_keyframe(sess: *mut LRCaptureSession);
    fn lr_capture_set_show_cursor(sess: *mut LRCaptureSession, show: bool) -> bool;
    fn lr_capture_set_codec(sess: *mut LRCaptureSession, is_hevc: bool) -> bool;
    fn lr_capture_is_hevc(sess: *mut LRCaptureSession) -> bool;
    fn lr_capture_stop(sess: *mut LRCaptureSession);

    fn lr_input_mouse_move(display_id: u32, norm_x: f32, norm_y: f32) -> bool;
    fn lr_input_mouse_move_relative(display_id: u32, dx: f32, dy: f32) -> bool;
    fn lr_input_mouse_button(
        display_id: u32,
        norm_x: f32,
        norm_y: f32,
        button: i32,
        pressed: bool,
    ) -> bool;
    fn lr_input_mouse_button_relative(button: i32, pressed: bool) -> bool;
    fn lr_input_mouse_wheel(dx: f32, dy: f32) -> bool;
    fn lr_input_key(vk_code: u16, pressed: bool, shift: bool, ctrl: bool, alt: bool, meta: bool)
        -> bool;
    fn lr_input_release_all();

    fn lr_audio_capture_start(
        cb: LRAudioPacketCb,
        ctx: *mut c_void,
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> *mut LRAudioCaptureSession;
    fn lr_audio_capture_stop(sess: *mut LRAudioCaptureSession);

    fn lr_audio_player_create(err_buf: *mut c_char, err_buf_len: i32) -> *mut LRAudioPlayer;
    fn lr_audio_player_push(player: *mut LRAudioPlayer, pcm: *const i16, frames: usize);
    fn lr_audio_player_set_volume(player: *mut LRAudioPlayer, volume: f32);
    fn lr_audio_player_set_muted(player: *mut LRAudioPlayer, muted: bool);
    fn lr_audio_player_destroy(player: *mut LRAudioPlayer);

    fn lr_macos_poll_gamepad(index: i32, out: *mut LRGamepadState) -> bool;

    fn lr_clipboard_change_count() -> u64;
    fn lr_clipboard_read(out_data: *mut *mut u8, out_len: *mut usize) -> i32;
    fn lr_clipboard_free_buffer(buf: *mut u8);
    fn lr_clipboard_write_text(utf8: *const c_char) -> bool;
    fn lr_clipboard_write_png(png_data: *const u8, len: usize) -> bool;
    fn lr_clipboard_write_file_urls(paths: *const *const c_char, count: i32) -> bool;

    fn lr_tray_create(
        icon_png: *const u8,
        icon_len: usize,
        tooltip: *const c_char,
        show_label: *const c_char,
        quit_label: *const c_char,
        cb: LRTrayEventCb,
        ctx: *mut c_void,
    ) -> *mut LRTrayHandle;
    fn lr_tray_set_labels(
        handle: *mut LRTrayHandle,
        tooltip: *const c_char,
        show_label: *const c_char,
        quit_label: *const c_char,
    );
    fn lr_tray_activate_main_window();
    fn lr_tray_destroy(handle: *mut LRTrayHandle);
}

impl From<LRPrivacyStatus> for PrivacyStatus {
    fn from(s: LRPrivacyStatus) -> Self {
        Self {
            active: s.active,
            brightness_dimmed: s.brightness_dimmed,
            curtain_active: s.curtain_active,
            local_input_blocked: s.local_input_blocked,
        }
    }
}

struct PacketCallbackBox {
    cb: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
}

extern "C" fn encoded_packet_trampoline(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    pts_us: u64,
    is_keyframe: bool,
    is_hevc: bool,
) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let holder = unsafe { &*(ctx as *const PacketCallbackBox) };
        let bytes = unsafe { slice::from_raw_parts(data, len) }.to_vec();
        (holder.cb)(EncodedPacket {
            width,
            height,
            pts_us,
            codec: if is_hevc {
                VideoCodec::H265AnnexB
            } else {
                VideoCodec::H264AnnexB
            },
            is_keyframe,
            data: bytes,
        });
    }));
}

/// RAII wrapper around a retained IOSurface-backed NV12 `CVPixelBufferRef`.
#[derive(Debug)]
pub struct MacosNv12Surface {
    pb: *mut c_void,
}

unsafe impl Send for MacosNv12Surface {}
unsafe impl Sync for MacosNv12Surface {}

impl MacosNv12Surface {
    pub fn as_ptr(&self) -> *mut c_void {
        self.pb
    }

    /// Create zero-copy Metal `R8Unorm` (Y) and `RG8Unorm` (UV) textures directly from the IOSurface.
    /// Returned pointers are `+1` retained (`__bridge_retained`) Objective-C `id<MTLTexture>` objects.
    ///
    /// # Safety
    /// `mtl_device_ptr` must be a valid Objective-C `id<MTLDevice>` pointer.
    pub unsafe fn create_metal_nv12_textures(
        &self,
        mtl_device_ptr: *mut c_void,
    ) -> Option<(*mut c_void, *mut c_void)> {
        let mut y_tex: *mut c_void = std::ptr::null_mut();
        let mut uv_tex: *mut c_void = std::ptr::null_mut();
        let ok = lr_metal_create_nv12_textures(mtl_device_ptr, self.pb, &mut y_tex, &mut uv_tex);
        if ok && !y_tex.is_null() && !uv_tex.is_null() {
            Some((y_tex, uv_tex))
        } else {
            None
        }
    }

    /// CPU readback helper (BT.709 NV12 -> RGBA) used by tests and non-wgpu fallbacks.
    pub fn to_rgba(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        let len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        let mut out = vec![0u8; len];
        let ok = unsafe { lr_cvpixelbuffer_nv12_to_rgba(self.pb, out.as_mut_ptr(), out.len()) };
        ok.then_some(out)
    }
}

impl Clone for MacosNv12Surface {
    fn clone(&self) -> Self {
        let retained = unsafe { lr_cvpixelbuffer_retain(self.pb) };
        Self { pb: retained }
    }
}

impl Drop for MacosNv12Surface {
    fn drop(&mut self) {
        if !self.pb.is_null() {
            unsafe { lr_cvpixelbuffer_release(self.pb) };
            self.pb = std::ptr::null_mut();
        }
    }
}

struct DecodeOutputSlot {
    codec: VideoCodec,
    last_frame: Option<DecodedFrame>,
}

extern "C" fn decoded_surface_trampoline(
    ctx: *mut c_void,
    cv_pixel_buffer_retained: *mut c_void,
    width: u32,
    height: u32,
    pts_us: u64,
) {
    if ctx.is_null() || cv_pixel_buffer_retained.is_null() || width == 0 || height == 0 {
        if !cv_pixel_buffer_retained.is_null() {
            unsafe { lr_cvpixelbuffer_release(cv_pixel_buffer_retained) };
        }
        return;
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let slot = unsafe { &mut *(ctx as *mut DecodeOutputSlot) };
        slot.last_frame = Some(DecodedFrame {
            width,
            height,
            pts_us,
            codec: slot.codec,
            data: FramePixelData::MacosNv12(MacosNv12Surface {
                pb: cv_pixel_buffer_retained,
            }),
        });
    }));
    if res.is_err() {
        unsafe { lr_cvpixelbuffer_release(cv_pixel_buffer_retained) };
    }
}

type SharedHotkeyCallback = parking_lot::Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>>;

static EMERGENCY_EXIT_CB: SharedHotkeyCallback = parking_lot::Mutex::new(None);

extern "C" fn emergency_exit_trampoline(_ctx: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cb = EMERGENCY_EXIT_CB.lock().clone();
        if let Some(cb) = cb {
            cb();
        }
    }));
}

// Serializes hotkey start/stop/drop across generations so an older guard cannot race a newer start.
static DISCONNECT_HOTKEY_LIFECYCLE: parking_lot::Mutex<u64> = parking_lot::Mutex::new(0);
static DISCONNECT_HOTKEY_CB: SharedHotkeyCallback = parking_lot::Mutex::new(None);

extern "C" fn disconnect_hotkey_trampoline(_ctx: *mut c_void) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let cb = DISCONNECT_HOTKEY_CB.lock().clone();
        if let Some(cb) = cb {
            cb();
        }
    }));
}

/// Active ScreenCaptureKit + VideoToolbox capture pipeline handle.
pub struct MacosCapturePipeline {
    handle: *mut LRCaptureSession,
    cb_box: *mut PacketCallbackBox,
    codec: VideoCodec,
}

unsafe impl Send for MacosCapturePipeline {}

impl CapturePipeline for MacosCapturePipeline {
    fn codec(&self) -> VideoCodec {
        self.codec
    }

    fn encoder_name(&self) -> &'static str {
        if self.codec == VideoCodec::H265AnnexB {
            "VideoToolbox H.265"
        } else {
            "VideoToolbox H.264"
        }
    }

    fn reconfigure(
        &mut self,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        excluded_window_ids: &[u32],
    ) -> Result<(), PlatformError> {
        if self.handle.is_null() {
            return Err(PlatformError::Capture("capture session already stopped".into()));
        }
        let ok = unsafe {
            lr_capture_reconfigure(
                self.handle,
                display_id,
                width,
                height,
                fps,
                bitrate_kbps,
                excluded_window_ids.as_ptr(),
                excluded_window_ids.len() as i32,
            )
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Capture("SCStream reconfigure failed".into()))
        }
    }

    fn request_keyframe(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_capture_request_keyframe(self.handle) };
        }
    }

    fn set_show_cursor(&mut self, show: bool) {
        if !self.handle.is_null() {
            unsafe {
                let _ = lr_capture_set_show_cursor(self.handle, show);
            }
        }
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), PlatformError> {
        if self.handle.is_null() {
            return Err(PlatformError::Capture("capture session already stopped".into()));
        }
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let ok = unsafe { lr_capture_set_codec(self.handle, is_hevc) };
        if ok {
            let actual_hevc = unsafe { lr_capture_is_hevc(self.handle) };
            self.codec = if actual_hevc {
                VideoCodec::H265AnnexB
            } else {
                VideoCodec::H264AnnexB
            };
            Ok(())
        } else {
            Err(PlatformError::Capture("VideoToolbox set_codec failed".into()))
        }
    }

    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                lr_capture_stop(self.handle);
                self.handle = std::ptr::null_mut();
            }
        }
        if !self.cb_box.is_null() {
            unsafe {
                drop(Box::from_raw(self.cb_box));
                self.cb_box = std::ptr::null_mut();
            }
        }
    }
}

impl Drop for MacosCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Hardware-accelerated VideoToolbox H.264/H.265 decoder.
pub struct MacosH264Decoder {
    handle: *mut LRH264Decoder,
    // Heap-pinned raw pointer avoids Stacked Borrows / noalias invalidation across FFI.
    slot: *mut DecodeOutputSlot,
    codec: VideoCodec,
}

unsafe impl Send for MacosH264Decoder {}

impl MacosH264Decoder {
    pub fn new(codec: VideoCodec, gpu_pref: GpuPreference) -> Result<Self, PlatformError> {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let normalized = if is_hevc {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        let slot_ptr = Box::into_raw(Box::new(DecodeOutputSlot {
            codec: normalized,
            last_frame: None,
        }));
        let handle = unsafe {
            lr_h264_decoder_create_nv12(
                gpu_pref.as_i32(),
                is_hevc,
                decoded_surface_trampoline,
                slot_ptr as *mut c_void,
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(slot_ptr)) };
            return Err(PlatformError::Codec(format!(
                "failed to create VideoToolbox {} decoder",
                if is_hevc { "H.265" } else { "H.264" }
            )));
        }
        Ok(Self {
            handle,
            slot: slot_ptr,
            codec: normalized,
        })
    }
}

impl VideoDecoder for MacosH264Decoder {
    fn decode(
        &mut self,
        codec: VideoCodec,
        _width: u32,
        _height: u32,
        pts_us: u64,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, PlatformError> {
        if codec != self.codec {
            return Err(PlatformError::Codec(format!("unexpected codec {:?}", codec)));
        }
        unsafe { (*self.slot).last_frame = None };
        let ok = unsafe {
            lr_h264_decoder_decode_annexb(self.handle, data.as_ptr(), data.len(), pts_us)
        };
        if !ok {
            return Err(PlatformError::Codec("VideoToolbox decode failed".into()));
        }
        Ok(unsafe { (*self.slot).last_frame.take() })
    }

    fn decoder_name(&self) -> &'static str {
        if self.codec == VideoCodec::H265AnnexB {
            "VideoToolbox H.265"
        } else {
            "VideoToolbox H.264"
        }
    }
}

impl Drop for MacosH264Decoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_h264_decoder_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if !self.slot.is_null() {
            unsafe { drop(Box::from_raw(self.slot)) };
            self.slot = std::ptr::null_mut();
        }
    }
}

/// Native macOS platform backend powered by ScreenCaptureKit, VideoToolbox,
/// CoreGraphics, AppKit, DisplayServices, and NSPasteboard.
#[derive(Default)]
pub struct MacosPlatformBackend;

impl MacosPlatformBackend {
    pub fn new() -> Self {
        Self
    }
}

impl PermissionChecker for MacosPlatformBackend {
    fn status(&self) -> PermissionStatus {
        PermissionStatus {
            screen_recording: unsafe { lr_check_screen_recording_permission() },
            accessibility: unsafe { lr_check_accessibility_permission() },
        }
    }

    fn request_screen_recording(&self) -> bool {
        unsafe { lr_request_screen_recording_permission() }
    }

    fn open_screen_recording_settings(&self) {
        unsafe { lr_open_privacy_settings(0) };
    }

    fn open_accessibility_settings(&self) {
        unsafe { lr_open_privacy_settings(1) };
    }
}

impl DisplayManager for MacosPlatformBackend {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError> {
        let mut buf = [LRDisplayInfo {
            display_id: 0,
            width: 0,
            height: 0,
            scale_percent: 100,
            refresh_hz: 60,
            is_primary: false,
            name: [0; 128],
        }; 16];
        let count = unsafe { lr_list_displays(buf.as_mut_ptr(), buf.len() as i32) };
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for item in buf.iter().take(count.max(0) as usize) {
            let name = unsafe { CStr::from_ptr(item.name.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            out.push(DisplayDescriptor {
                id: item.display_id,
                name,
                width: item.width,
                height: item.height,
                scale_percent: item.scale_percent,
                refresh_hz: item.refresh_hz,
                is_primary: item.is_primary,
            });
        }
        Ok(out)
    }

    fn list_modes(&self, display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError> {
        let mut buf = [LRDisplayMode {
            width: 0,
            height: 0,
            refresh_hz: 60,
        }; 128];
        let count =
            unsafe { lr_list_display_modes(display_id, buf.as_mut_ptr(), buf.len() as i32) };
        let out = buf
            .iter()
            .take(count.max(0) as usize)
            .map(|m| DisplayModeInfo {
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
            })
            .collect();
        Ok(out)
    }

    fn set_mode(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        let ok = unsafe {
            lr_set_display_mode(display_id, width, height, refresh_hz.unwrap_or(0))
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Capture(format!(
                "failed to set display {display_id} mode {width}x{height}"
            )))
        }
    }

    fn restore_mode(&self, display_id: u32) -> Result<(), PlatformError> {
        let _ = unsafe { lr_restore_display_mode(display_id) };
        Ok(())
    }

    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        unsafe { lr_restore_all_display_modes() };
        Ok(())
    }
}

impl PrivacyController for MacosPlatformBackend {
    fn enable(
        &self,
        display_id: u32,
        block_local_input: bool,
        on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        *EMERGENCY_EXIT_CB.lock() = Some(Arc::from(on_emergency_exit));
        let st = unsafe {
            lr_privacy_enable(
                display_id,
                block_local_input,
                Some(emergency_exit_trampoline),
                std::ptr::null_mut(),
            )
        };
        Ok(st.into())
    }

    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        let st = unsafe { lr_privacy_disable() };
        *EMERGENCY_EXIT_CB.lock() = None;
        Ok(st.into())
    }

    fn status(&self) -> PrivacyStatus {
        unsafe { lr_privacy_status() }.into()
    }

    fn excluded_window_ids(&self) -> Vec<u32> {
        let mut ids = [0u32; 16];
        let n = unsafe { lr_privacy_get_excluded_window_ids(ids.as_mut_ptr(), ids.len() as i32) };
        ids[..n.max(0) as usize].to_vec()
    }
}

fn logical_key_to_macos_vk(logical_key: &str) -> Option<u16> {
    let vk = match logical_key {
        "A" => 0,
        "S" => 1,
        "D" => 2,
        "F" => 3,
        "H" => 4,
        "G" => 5,
        "Z" => 6,
        "X" => 7,
        "C" => 8,
        "V" => 9,
        "B" => 11,
        "Q" => 12,
        "W" => 13,
        "E" => 14,
        "R" => 15,
        "Y" => 16,
        "T" => 17,
        "Num1" => 18,
        "Num2" => 19,
        "Num3" => 20,
        "Num4" => 21,
        "Num6" => 22,
        "Num5" => 23,
        "Equals" => 24,
        "Num9" => 25,
        "Num7" => 26,
        "Minus" => 27,
        "Num8" => 28,
        "Num0" => 29,
        "CloseBracket" => 30,
        "O" => 31,
        "U" => 32,
        "OpenBracket" => 33,
        "I" => 34,
        "P" => 35,
        "Enter" => 36,
        "L" => 37,
        "J" => 38,
        "Quote" => 39,
        "K" => 40,
        "Semicolon" => 41,
        "Backslash" => 42,
        "Comma" => 43,
        "Slash" => 44,
        "N" => 45,
        "M" => 46,
        "Period" => 47,
        "Tab" => 48,
        "Space" => 49,
        "Backtick" => 50,
        "Backspace" => 51,
        "Escape" => 53,
        "F5" => 96,
        "F6" => 97,
        "F7" => 98,
        "F3" => 99,
        "F8" => 100,
        "F9" => 101,
        "F11" => 103,
        "F10" => 109,
        "F12" => 111,
        "Home" => 115,
        "PageUp" => 116,
        "Delete" => 117,
        "F4" => 118,
        "End" => 119,
        "F2" => 120,
        "PageDown" => 121,
        "F1" => 122,
        "ArrowLeft" => 123,
        "ArrowRight" => 124,
        "ArrowDown" => 125,
        "ArrowUp" => 126,
        "ShiftLeft" | "Shift" => 56,
        "ShiftRight" => 60,
        "ControlLeft" | "Control" => 59,
        "ControlRight" => 62,
        "AltLeft" | "Alt" => 58,
        "AltRight" => 61,
        "MetaLeft" | "Meta" => 55,
        "MetaRight" => 54,
        "CapsLock" => 57,
        _ => return None,
    };
    Some(vk)
}

impl InputInjector for MacosPlatformBackend {
    fn inject(&self, display_id: u32, event: &InputEvent) -> Result<(), PlatformError> {
        let ok = match event {
            InputEvent::MouseMove { norm_x, norm_y } => unsafe {
                lr_input_mouse_move(display_id, *norm_x, *norm_y)
            },
            InputEvent::MouseMoveRelative { dx, dy } => unsafe {
                lr_input_mouse_move_relative(display_id, *dx, *dy)
            },
            InputEvent::MouseButton {
                norm_x,
                norm_y,
                button,
                pressed,
            } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                };
                unsafe { lr_input_mouse_button(display_id, *norm_x, *norm_y, b, *pressed) }
            }
            InputEvent::MouseButtonRelative { button, pressed } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                };
                unsafe { lr_input_mouse_button_relative(b, *pressed) }
            }
            InputEvent::MouseWheel { dx, dy } => unsafe { lr_input_mouse_wheel(*dx, *dy) },
            InputEvent::Key(ev) => {
                let Some(vk) = logical_key_to_macos_vk(&ev.logical_key).or_else(|| {
                    (ev.logical_key.is_empty() && ev.vk_code < 128).then_some(ev.vk_code)
                }) else {
                    return Ok(());
                };
                unsafe {
                    lr_input_key(
                        vk,
                        ev.pressed,
                        ev.modifiers.shift,
                        ev.modifiers.ctrl,
                        ev.modifiers.alt,
                        ev.modifiers.meta,
                    )
                }
            }
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Input("CGEventPost failed".into()))
        }
    }

    fn release_all(&self) {
        unsafe { lr_input_release_all() };
    }
}

impl ClipboardMonitor for MacosPlatformBackend {
    fn change_count(&self) -> u64 {
        unsafe { lr_clipboard_change_count() }
    }

    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        let kind = unsafe { lr_clipboard_read(&mut ptr, &mut len) };
        if kind == 0 || ptr.is_null() || len == 0 {
            return Ok(None);
        }
        let bytes = unsafe { slice::from_raw_parts(ptr, len) }.to_vec();
        unsafe { lr_clipboard_free_buffer(ptr) };

        match kind {
            1 => {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                Ok(Some(ClipboardContent::Text(text)))
            }
            2 => Ok(Some(ClipboardContent::ImagePng {
                width: 0,
                height: 0,
                png_bytes: bytes,
            })),
            3 => {
                let text = String::from_utf8_lossy(&bytes);
                let paths: Vec<PathBuf> = text
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(PathBuf::from)
                    .collect();
                if paths.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(ClipboardContent::Files(paths)))
                }
            }
            _ => Ok(None),
        }
    }

    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        let ok = match content {
            ClipboardContent::Text(s) => {
                let c = CString::new(s.as_str())
                    .map_err(|e| PlatformError::Clipboard(format!("invalid string: {e}")))?;
                unsafe { lr_clipboard_write_text(c.as_ptr()) }
            }
            ClipboardContent::ImagePng { png_bytes, .. } => unsafe {
                lr_clipboard_write_png(png_bytes.as_ptr(), png_bytes.len())
            },
            ClipboardContent::Files(paths) => {
                let cstrings: Vec<CString> = paths
                    .iter()
                    .filter_map(|p| CString::new(p.to_string_lossy().as_bytes()).ok())
                    .collect();
                let ptrs: Vec<*const c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
                if ptrs.is_empty() {
                    return Ok(());
                }
                unsafe { lr_clipboard_write_file_urls(ptrs.as_ptr(), ptrs.len() as i32) }
            }
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Clipboard("NSPasteboard write failed".into()))
        }
    }
}

impl PlatformBackend for MacosPlatformBackend {
    fn os_name(&self) -> &'static str {
        "macos"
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
        &crate::autostart::OS_AUTOSTART
    }

    fn list_gpus(&self, pref: GpuPreference) -> Vec<GpuAdapterInfo> {
        let mut buf = [LRGpuInfo {
            name: [0; 128],
            vendor: [0; 32],
            render_node: [0; 64],
            is_integrated: false,
            selected_for_codec: false,
        }; 16];
        let count = unsafe { lr_macos_list_gpus(buf.as_mut_ptr(), buf.len() as i32, pref.as_i32()) };
        let mut out = Vec::with_capacity(count.max(0) as usize);
        for item in buf.iter().take(count.max(0) as usize) {
            let name = unsafe { CStr::from_ptr(item.name.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let vendor = unsafe { CStr::from_ptr(item.vendor.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            let render_node = unsafe { CStr::from_ptr(item.render_node.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            out.push(GpuAdapterInfo {
                name,
                vendor,
                is_integrated: item.is_integrated,
                render_node,
                selected_for_codec: item.selected_for_codec,
            });
        }
        out
    }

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
    ) -> Result<Box<dyn CapturePipeline>, PlatformError> {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let cb_box = Box::into_raw(Box::new(PacketCallbackBox { cb: on_packet }));
        let mut err_buf = [0 as c_char; 256];
        let handle = unsafe {
            lr_capture_start(
                display_id,
                width,
                height,
                fps,
                bitrate_kbps,
                excluded_window_ids.as_ptr(),
                excluded_window_ids.len() as i32,
                gpu_pref.as_i32(),
                is_hevc,
                encoded_packet_trampoline,
                cb_box as *mut c_void,
                err_buf.as_mut_ptr(),
                err_buf.len() as i32,
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(cb_box)) };
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(PlatformError::Capture(msg));
        }
        let actual_hevc = unsafe { lr_capture_is_hevc(handle) };
        let active_codec = if actual_hevc {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        Ok(Box::new(MacosCapturePipeline {
            handle,
            cb_box,
            codec: active_codec,
        }))
    }

    fn create_decoder(
        &self,
        codec: VideoCodec,
        gpu_pref: GpuPreference,
    ) -> Result<Box<dyn VideoDecoder>, PlatformError> {
        match codec {
            VideoCodec::H264AnnexB | VideoCodec::H265AnnexB => {
                Ok(Box::new(MacosH264Decoder::new(codec, gpu_pref)?))
            }
            VideoCodec::RgbaLz4 => Ok(Box::new(RgbaLz4Decoder::new())),
        }
    }

    fn start_audio_capture(
        &self,
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError> {
        let cb_box = Box::into_raw(Box::new(AudioCallbackBox { cb: on_pcm }));
        let mut err_buf = [0 as c_char; 256];
        let handle = unsafe {
            lr_audio_capture_start(
                audio_packet_trampoline,
                cb_box as *mut c_void,
                err_buf.as_mut_ptr(),
                err_buf.len() as i32,
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(cb_box)) };
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(PlatformError::Audio(msg));
        }
        Ok(Box::new(MacosAudioCapture { handle, cb_box }))
    }

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        let mut err_buf = [0 as c_char; 256];
        let handle = unsafe { lr_audio_player_create(err_buf.as_mut_ptr(), err_buf.len() as i32) };
        if handle.is_null() {
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(PlatformError::Audio(msg));
        }
        Ok(Box::new(MacosAudioPlayer { handle }))
    }

    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }

    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }

    fn set_privacy_hotkey(&self, hotkey: &DisconnectHotkey) {
        if !hotkey.is_valid() {
            return;
        }
        if let Some(vk) = logical_key_to_macos_vk(&hotkey.key) {
            let label = CString::new(hotkey.display_string()).unwrap_or_default();
            unsafe {
                lr_hotkey_configure(vk, hotkey.mod_bits(), label.as_ptr());
            }
        }
    }

    fn set_privacy_mode(&self, mode: PrivacyDisplayMode) {
        unsafe { lr_privacy_set_mode(mode.as_i32()) };
    }

    fn set_nvenc_config(&self, cfg: NvencConfig) {
        unsafe { lr_macos_encoder_set_preset(cfg.preset.as_i32()) };
    }

    fn start_disconnect_hotkey(
        &self,
        hotkey: &DisconnectHotkey,
        on_trigger: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Option<DisconnectHotkeyGuard> {
        if !hotkey.is_valid() {
            return None;
        }
        let vk = logical_key_to_macos_vk(&hotkey.key)?;
        let label = CString::new(hotkey.display_string()).ok()?;
        let mut gen_guard = DISCONNECT_HOTKEY_LIFECYCLE.lock();
        *gen_guard += 1;
        let my_gen = *gen_guard;
        *DISCONNECT_HOTKEY_CB.lock() = Some(Arc::from(on_trigger));
        let ok = unsafe {
            lr_hotkey_start(
                vk,
                hotkey.mod_bits(),
                label.as_ptr(),
                disconnect_hotkey_trampoline,
                std::ptr::null_mut(),
            )
        };
        if !ok {
            *DISCONNECT_HOTKEY_CB.lock() = None;
            return None;
        }
        drop(gen_guard);
        Some(DisconnectHotkeyGuard::new(move || {
            let gen_guard = DISCONNECT_HOTKEY_LIFECYCLE.lock();
            if *gen_guard == my_gen {
                unsafe { lr_hotkey_stop() };
                *DISCONNECT_HOTKEY_CB.lock() = None;
            }
        }))
    }

    fn create_system_tray(
        &self,
        icon_png: &[u8],
        labels: &TrayLabels,
        on_event: Box<dyn Fn(TrayEvent) + Send + Sync + 'static>,
    ) -> Option<Box<dyn SystemTray>> {
        let tooltip = CString::new(labels.tooltip.as_str()).ok()?;
        let show = CString::new(labels.show_window.as_str()).ok()?;
        let quit = CString::new(labels.quit.as_str()).ok()?;
        let cb_box = Box::into_raw(Box::new(TrayCallbackBox { cb: on_event }));
        let handle = unsafe {
            lr_tray_create(
                icon_png.as_ptr(),
                icon_png.len(),
                tooltip.as_ptr(),
                show.as_ptr(),
                quit.as_ptr(),
                tray_event_trampoline,
                cb_box as *mut c_void,
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(cb_box)) };
            return None;
        }
        Some(Box::new(MacosSystemTray { handle, cb_box }))
    }
}

struct TrayCallbackBox {
    cb: Box<dyn Fn(TrayEvent) + Send + Sync + 'static>,
}

extern "C" fn tray_event_trampoline(ctx: *mut c_void, event_kind: i32) {
    if ctx.is_null() {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let holder = unsafe { &*(ctx as *const TrayCallbackBox) };
        let ev = match event_kind {
            0 => TrayEvent::ShowWindow,
            1 => TrayEvent::Quit,
            _ => return,
        };
        (holder.cb)(ev);
    }));
}

struct MacosSystemTray {
    handle: *mut LRTrayHandle,
    cb_box: *mut TrayCallbackBox,
}

unsafe impl Send for MacosSystemTray {}
unsafe impl Sync for MacosSystemTray {}

impl SystemTray for MacosSystemTray {
    fn set_labels(&self, labels: &TrayLabels) {
        if self.handle.is_null() {
            return;
        }
        let Ok(tooltip) = CString::new(labels.tooltip.as_str()) else {
            return;
        };
        let Ok(show) = CString::new(labels.show_window.as_str()) else {
            return;
        };
        let Ok(quit) = CString::new(labels.quit.as_str()) else {
            return;
        };
        unsafe {
            lr_tray_set_labels(self.handle, tooltip.as_ptr(), show.as_ptr(), quit.as_ptr());
        }
    }

    fn activate_main_window(&self) {
        unsafe { lr_tray_activate_main_window() };
    }
}

impl Drop for MacosSystemTray {
    fn drop(&mut self) {
        // Destroy native tray synchronously on main thread before freeing the Rust callback box.
        if !self.handle.is_null() {
            unsafe { lr_tray_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if !self.cb_box.is_null() {
            unsafe { drop(Box::from_raw(self.cb_box)) };
            self.cb_box = std::ptr::null_mut();
        }
    }
}

type AudioPacketCallback = Box<dyn Fn(&[i16]) + Send + Sync + 'static>;

struct AudioCallbackBox {
    cb: AudioPacketCallback,
}

extern "C" fn audio_packet_trampoline(ctx: *mut c_void, pcm: *const i16, frames: usize) {
    if ctx.is_null() || pcm.is_null() || frames == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let holder = unsafe { &*(ctx as *const AudioCallbackBox) };
        let slice = unsafe { slice::from_raw_parts(pcm, frames * 2) };
        (holder.cb)(slice);
    }));
}

struct MacosAudioCapture {
    handle: *mut LRAudioCaptureSession,
    cb_box: *mut AudioCallbackBox,
}

unsafe impl Send for MacosAudioCapture {}

impl AudioCapture for MacosAudioCapture {
    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                lr_audio_capture_stop(self.handle);
                self.handle = std::ptr::null_mut();
            }
        }
        if !self.cb_box.is_null() {
            unsafe {
                drop(Box::from_raw(self.cb_box));
                self.cb_box = std::ptr::null_mut();
            }
        }
    }
}

impl Drop for MacosAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct MacosAudioPlayer {
    handle: *mut LRAudioPlayer,
}

unsafe impl Send for MacosAudioPlayer {}
unsafe impl Sync for MacosAudioPlayer {}

impl AudioPlayer for MacosAudioPlayer {
    fn push_pcm(&self, pcm_i16: &[i16]) {
        let frames = pcm_i16.len() / 2;
        if frames > 0 && !self.handle.is_null() {
            unsafe { lr_audio_player_push(self.handle, pcm_i16.as_ptr(), frames) };
        }
    }
    fn set_volume(&self, volume: f32) {
        if !self.handle.is_null() {
            unsafe { lr_audio_player_set_volume(self.handle, volume) };
        }
    }
    fn set_muted(&self, muted: bool) {
        if !self.handle.is_null() {
            unsafe { lr_audio_player_set_muted(self.handle, muted) };
        }
    }
}

impl Drop for MacosAudioPlayer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_audio_player_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

impl GamepadReader for MacosPlatformBackend {
    fn poll(&self, index: u8) -> Option<GamepadState> {
        let mut raw = LRGamepadState::default();
        let ok = unsafe { lr_macos_poll_gamepad(index as i32, &mut raw) };
        ok.then_some(GamepadState {
            index: raw.index,
            buttons: raw.buttons,
            left_trigger: raw.left_trigger,
            right_trigger: raw.right_trigger,
            left_stick_x: raw.left_stick_x,
            left_stick_y: raw.left_stick_y,
            right_stick_x: raw.right_stick_x,
            right_stick_y: raw.right_stick_y,
        })
    }
}

impl VirtualGamepad for MacosPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        Err("macOS 作为被控端暂不支持无驱虚拟手柄（可作为控制端透传手柄给 Linux 主机）".into())
    }
    fn update(&self, _state: &GamepadState) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("macOS virtual gamepad".into()))
    }
    fn release_all(&self) {}
}

impl Drop for MacosPlatformBackend {
    fn drop(&mut self) {
        {
            let mut gen_guard = DISCONNECT_HOTKEY_LIFECYCLE.lock();
            *gen_guard += 1;
            unsafe { lr_hotkey_stop() };
            *DISCONNECT_HOTKEY_CB.lock() = None;
        }
        unsafe {
            let _ = lr_privacy_disable();
            lr_restore_all_display_modes();
        }
        *EMERGENCY_EXIT_CB.lock() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn macos_displays_and_permissions_accessible() {
        let backend = MacosPlatformBackend::new();
        let _perm = backend.permissions().status();
        let displays = backend.displays().list_displays().unwrap();
        assert!(!displays.is_empty(), "expected at least one display");
        let modes = backend.displays().list_modes(displays[0].id).unwrap();
        assert!(!modes.is_empty(), "expected at least one display mode");
    }

    fn run_videotoolbox_roundtrip(codec: VideoCodec) {
        type EncodedPacketVec = Vec<(Vec<u8>, u32, u32, u64)>;
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let packets: Arc<Mutex<EncodedPacketVec>> = Arc::new(Mutex::new(Vec::new()));
        let packets_ptr = Arc::as_ptr(&packets) as *mut c_void;

        extern "C" fn capture_pkt(
            ctx: *mut c_void,
            data: *const u8,
            len: usize,
            w: u32,
            h: u32,
            pts: u64,
            _kf: bool,
            _is_hevc: bool,
        ) {
            let arc = unsafe { &*(ctx as *const Mutex<EncodedPacketVec>) };
            let bytes = unsafe { slice::from_raw_parts(data, len) }.to_vec();
            arc.lock().unwrap().push((bytes, w, h, pts));
        }

        let enc = unsafe {
            lr_h264_encoder_create(640, 360, 60, 4000, 0, is_hevc, capture_pkt, packets_ptr)
        };
        assert!(!enc.is_null(), "VideoToolbox encoder creation failed for {codec:?}");

        let make_bgra = |w: u32, h: u32, seed: u8| -> Vec<u8> {
            let mut buf = vec![0u8; (w * h * 4) as usize];
            for y in 0..h {
                for x in 0..w {
                    let i = ((y * w + x) * 4) as usize;
                    buf[i] = ((x + seed as u32) % 256) as u8;
                    buf[i + 1] = ((y + seed as u32) % 256) as u8;
                    buf[i + 2] = 180;
                    buf[i + 3] = 255;
                }
            }
            buf
        };

        // Encode 640x360 frames
        let f1 = make_bgra(640, 360, 10);
        let f2 = make_bgra(640, 360, 40);
        assert!(unsafe { lr_h264_encoder_encode_bgra(enc, f1.as_ptr(), 640, 360, 640 * 4, 0, true) });
        assert!(unsafe { lr_h264_encoder_encode_bgra(enc, f2.as_ptr(), 640, 360, 640 * 4, 16_666, false) });

        // Dynamically switch to 1280x720
        let f3 = make_bgra(1280, 720, 90);
        assert!(unsafe { lr_h264_encoder_encode_bgra(enc, f3.as_ptr(), 1280, 720, 1280 * 4, 33_333, true) });

        // Flush encoder before destroying
        unsafe { lr_h264_encoder_destroy(enc) };

        let encoded = packets.lock().unwrap().clone();
        assert!(encoded.len() >= 3, "expected at least 3 encoded packets, got {}", encoded.len());

        let mtl_dev = unsafe { lr_metal_default_device() };
        assert!(!mtl_dev.is_null(), "expected a Metal device on macOS");

        let mut dec = MacosH264Decoder::new(codec, GpuPreference::PreferIntegrated).unwrap();
        let mut saw_640 = false;
        let mut saw_1280 = false;
        for (bytes, w, h, pts) in encoded {
            if let Some(frame) = dec.decode(codec, w, h, pts, &bytes).unwrap() {
                assert!(frame.is_zero_copy(), "expected zero-copy NV12 CVPixelBuffer");
                if let FramePixelData::MacosNv12(ref surf) = frame.data {
                    let (y_tex, uv_tex) = unsafe { surf.create_metal_nv12_textures(mtl_dev) }
                        .expect("expected zero-copy Metal IOSurface NV12 textures");
                    unsafe {
                        lr_metal_release_obj(y_tex);
                        lr_metal_release_obj(uv_tex);
                    }
                }
                let rgba = frame.to_rgba().expect("NV12->RGBA readback failed");
                assert_eq!(rgba.len(), (frame.width * frame.height * 4) as usize);
                if frame.width == 640 && frame.height == 360 {
                    saw_640 = true;
                } else if frame.width == 1280 && frame.height == 720 {
                    saw_1280 = true;
                }
            }
        }
        unsafe { lr_metal_release_obj(mtl_dev) };
        assert!(saw_640, "decoder did not emit 640x360 frame for {codec:?}");
        assert!(saw_1280, "decoder did not emit 1280x720 frame after dynamic resize for {codec:?}");
    }

    #[test]
    fn videotoolbox_h264_roundtrip_with_resolution_change() {
        run_videotoolbox_roundtrip(VideoCodec::H264AnnexB);
    }

    #[test]
    fn videotoolbox_h265_roundtrip_with_resolution_change() {
        run_videotoolbox_roundtrip(VideoCodec::H265AnnexB);
    }
}
