use crate::codec_fallback::RgbaLz4Decoder;
use crate::traits::*;
use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, MouseButton, VideoCodec};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::path::PathBuf;
use std::slice;

#[repr(C)]
#[derive(Clone, Copy)]
struct LRLinuxDisplayInfo {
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
struct LRLinuxDisplayMode {
    width: u32,
    height: u32,
    refresh_hz: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LRLinuxPrivacyStatus {
    active: bool,
    brightness_dimmed: bool,
    curtain_active: bool,
    local_input_blocked: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LRLinuxGpuInfo {
    name: [c_char; 128],
    vendor: [c_char; 32],
    render_node: [c_char; 64],
    is_integrated: bool,
    selected_for_codec: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LRLinuxGamepadState {
    index: u8,
    buttons: u16,
    left_trigger: u8,
    right_trigger: u8,
    left_stick_x: i16,
    left_stick_y: i16,
    right_stick_x: i16,
    right_stick_y: i16,
}

type LRLinuxAudioPacketCb =
    extern "C" fn(ctx: *mut c_void, pcm_interleaved: *const i16, frames: usize);

#[repr(C)]
struct LRLinuxAudioCapture {
    _private: [u8; 0],
}

#[repr(C)]
struct LRLinuxAudioPlayer {
    _private: [u8; 0],
}

type LRLinuxEncodedPacketCb = extern "C" fn(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    pts_us: u64,
    is_keyframe: bool,
    is_hevc: bool,
);

type LRLinuxDecodedFrameCb =
    extern "C" fn(ctx: *mut c_void, rgba: *const u8, width: u32, height: u32, pts_us: u64);

#[repr(C)]
struct LRLinuxH264Encoder {
    _private: [u8; 0],
}

#[repr(C)]
struct LRLinuxH264Decoder {
    _private: [u8; 0],
}

#[repr(C)]
struct LRLinuxCaptureSession {
    _private: [u8; 0],
}

extern "C" {
    fn lr_linux_ensure_x11_env();
    fn lr_linux_ensure_runtime_env();
    fn lr_linux_x11_available() -> bool;
    fn lr_linux_list_gpus(out: *mut LRLinuxGpuInfo, max_count: i32, gpu_pref: i32) -> i32;

    fn lr_linux_list_displays(out: *mut LRLinuxDisplayInfo, max_count: i32) -> i32;
    fn lr_linux_list_display_modes(
        display_id: u32,
        out: *mut LRLinuxDisplayMode,
        max_count: i32,
    ) -> i32;
    fn lr_linux_set_display_mode(
        display_id: u32,
        width: u32,
        height: u32,
        refresh_hz: u32,
    ) -> bool;
    fn lr_linux_restore_display_mode(display_id: u32) -> bool;
    fn lr_linux_restore_all_display_modes();

    fn lr_linux_privacy_enable(display_id: u32) -> LRLinuxPrivacyStatus;
    fn lr_linux_privacy_disable() -> LRLinuxPrivacyStatus;
    fn lr_linux_privacy_status() -> LRLinuxPrivacyStatus;

    #[allow(dead_code)]
    fn lr_linux_h264_encoder_create(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        gpu_pref: i32,
        is_hevc: bool,
        cb: LRLinuxEncodedPacketCb,
        ctx: *mut c_void,
    ) -> *mut LRLinuxH264Encoder;
    #[allow(dead_code)]
    fn lr_linux_h264_encoder_name(enc: *const LRLinuxH264Encoder) -> *const c_char;
    #[allow(dead_code)]
    fn lr_linux_h264_encoder_encode_bgra(
        enc: *mut LRLinuxH264Encoder,
        bgra: *const u8,
        src_width: u32,
        src_height: u32,
        src_stride: u32,
        pts_us: u64,
        force_keyframe: bool,
    ) -> bool;
    #[allow(dead_code)]
    fn lr_linux_h264_encoder_destroy(enc: *mut LRLinuxH264Encoder);

    fn lr_linux_h264_decoder_create(
        gpu_pref: i32,
        is_hevc: bool,
        cb: LRLinuxDecodedFrameCb,
        ctx: *mut c_void,
    ) -> *mut LRLinuxH264Decoder;
    fn lr_linux_h264_decoder_name(dec: *const LRLinuxH264Decoder) -> *const c_char;
    fn lr_linux_h264_decoder_decode_annexb(
        dec: *mut LRLinuxH264Decoder,
        data: *const u8,
        len: usize,
        pts_us: u64,
    ) -> bool;
    fn lr_linux_h264_decoder_destroy(dec: *mut LRLinuxH264Decoder);

    fn lr_linux_capture_start(
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        gpu_pref: i32,
        is_hevc: bool,
        cb: LRLinuxEncodedPacketCb,
        ctx: *mut c_void,
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> *mut LRLinuxCaptureSession;
    fn lr_linux_capture_encoder_name(sess: *const LRLinuxCaptureSession) -> *const c_char;
    fn lr_linux_capture_reconfigure(
        sess: *mut LRLinuxCaptureSession,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> bool;
    fn lr_linux_capture_request_keyframe(sess: *mut LRLinuxCaptureSession);
    fn lr_linux_capture_set_show_cursor(sess: *mut LRLinuxCaptureSession, show: bool);
    fn lr_linux_capture_set_codec(sess: *mut LRLinuxCaptureSession, is_hevc: bool) -> bool;
    fn lr_linux_capture_stop(sess: *mut LRLinuxCaptureSession);

    fn lr_linux_input_mouse_move(display_id: u32, norm_x: f32, norm_y: f32) -> bool;
    fn lr_linux_input_mouse_move_relative(dx: f32, dy: f32) -> bool;
    fn lr_linux_input_mouse_button(
        display_id: u32,
        norm_x: f32,
        norm_y: f32,
        button: i32,
        pressed: bool,
    ) -> bool;
    fn lr_linux_input_mouse_button_relative(button: i32, pressed: bool) -> bool;
    fn lr_linux_input_mouse_wheel(dx: f32, dy: f32) -> bool;
    fn lr_linux_input_key(
        logical_key: *const c_char,
        pressed: bool,
        shift: bool,
        ctrl: bool,
        alt: bool,
        meta: bool,
    ) -> bool;

    fn lr_linux_audio_capture_start(
        cb: LRLinuxAudioPacketCb,
        ctx: *mut c_void,
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> *mut LRLinuxAudioCapture;
    fn lr_linux_audio_capture_stop(sess: *mut LRLinuxAudioCapture);

    fn lr_linux_audio_player_create(
        err_buf: *mut c_char,
        err_buf_len: i32,
    ) -> *mut LRLinuxAudioPlayer;
    fn lr_linux_audio_player_push(
        player: *mut LRLinuxAudioPlayer,
        pcm: *const i16,
        frames: usize,
    );
    fn lr_linux_audio_player_set_volume(player: *mut LRLinuxAudioPlayer, volume: f32);
    fn lr_linux_audio_player_set_muted(player: *mut LRLinuxAudioPlayer, muted: bool);
    fn lr_linux_audio_player_destroy(player: *mut LRLinuxAudioPlayer);

    fn lr_linux_gamepad_poll(index: i32, out: *mut LRLinuxGamepadState) -> bool;
    fn lr_linux_uinput_check(err_buf: *mut c_char, err_buf_len: i32) -> bool;
    fn lr_linux_uinput_update(state: *const LRLinuxGamepadState) -> bool;
    fn lr_linux_uinput_release_all();

    fn lr_linux_clipboard_change_count() -> u64;
    fn lr_linux_clipboard_read(out_data: *mut *mut u8, out_len: *mut usize) -> i32;
    fn lr_linux_clipboard_free_buffer(buf: *mut u8);
    fn lr_linux_clipboard_write_text(utf8: *const c_char) -> bool;
    fn lr_linux_clipboard_write_png(png_data: *const u8, len: usize) -> bool;
    fn lr_linux_clipboard_write_file_urls(paths: *const *const c_char, count: i32) -> bool;
}

impl From<LRLinuxPrivacyStatus> for PrivacyStatus {
    fn from(s: LRLinuxPrivacyStatus) -> Self {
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
}

struct DecodeOutputSlot {
    codec: VideoCodec,
    last_frame: Option<DecodedFrame>,
}

extern "C" fn decoded_frame_trampoline(
    ctx: *mut c_void,
    rgba: *const u8,
    width: u32,
    height: u32,
    pts_us: u64,
) {
    if ctx.is_null() || rgba.is_null() || width == 0 || height == 0 {
        return;
    }
    let slot = unsafe { &mut *(ctx as *mut DecodeOutputSlot) };
    let len = (width as usize) * (height as usize) * 4;
    let buf = unsafe { slice::from_raw_parts(rgba, len) }.to_vec();
    slot.last_frame = Some(DecodedFrame {
        width,
        height,
        pts_us,
        codec: slot.codec,
        data: FramePixelData::CpuRgba(buf),
    });
}

/// Active X11 MIT-SHM + NVENC/x264/x265 capture pipeline.
pub struct LinuxCapturePipeline {
    handle: *mut LRLinuxCaptureSession,
    cb_box: *mut PacketCallbackBox,
    enc_name: &'static str,
    codec: VideoCodec,
}

unsafe impl Send for LinuxCapturePipeline {}

impl CapturePipeline for LinuxCapturePipeline {
    fn codec(&self) -> VideoCodec {
        self.codec
    }

    fn encoder_name(&self) -> &'static str {
        self.enc_name
    }

    fn reconfigure(
        &mut self,
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        _excluded_window_ids: &[u32],
    ) -> Result<(), PlatformError> {
        if self.handle.is_null() {
            return Err(PlatformError::Capture("capture stopped".into()));
        }
        let ok = unsafe {
            lr_linux_capture_reconfigure(self.handle, display_id, width, height, fps, bitrate_kbps)
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Capture("linux capture reconfigure failed".into()))
        }
    }

    fn request_keyframe(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_linux_capture_request_keyframe(self.handle) };
        }
    }

    fn set_show_cursor(&mut self, show: bool) {
        if !self.handle.is_null() {
            unsafe { lr_linux_capture_set_show_cursor(self.handle, show) };
        }
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), PlatformError> {
        if self.handle.is_null() {
            return Err(PlatformError::Capture("capture stopped".into()));
        }
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let ok = unsafe { lr_linux_capture_set_codec(self.handle, is_hevc) };
        if ok {
            self.codec = if is_hevc {
                VideoCodec::H265AnnexB
            } else {
                VideoCodec::H264AnnexB
            };
            Ok(())
        } else {
            Err(PlatformError::Capture("linux capture set_codec failed".into()))
        }
    }

    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                lr_linux_capture_stop(self.handle);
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

impl Drop for LinuxCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Low-delay H.264/H.265 decoder powered by `libavcodec` (iGPU VA-API when available, slice-threaded CPU fallback).
pub struct LinuxH264Decoder {
    handle: *mut LRLinuxH264Decoder,
    slot: Box<DecodeOutputSlot>,
    dec_name: &'static str,
    codec: VideoCodec,
}

unsafe impl Send for LinuxH264Decoder {}

fn static_codec_name(raw: &str) -> &'static str {
    if raw.contains("H.265") {
        if raw.contains("iGPU VAAPI") {
            "iGPU VAAPI H.265"
        } else if raw.contains("iGPU QSV") {
            "iGPU QSV H.265"
        } else if raw.contains("dGPU VAAPI") {
            "dGPU VAAPI H.265"
        } else if raw.contains("NVENC") {
            "dGPU NVENC H.265"
        } else if raw.contains("x265") {
            "CPU x265 H.265"
        } else {
            "FFmpeg H.265"
        }
    } else if raw.contains("iGPU VAAPI") {
        "iGPU VAAPI H.264"
    } else if raw.contains("iGPU QSV") {
        "iGPU QSV H.264"
    } else if raw.contains("dGPU VAAPI") {
        "dGPU VAAPI H.264"
    } else if raw.contains("NVENC") {
        "dGPU NVENC H.264"
    } else if raw.contains("x264") {
        "CPU x264 H.264"
    } else {
        "FFmpeg H.264"
    }
}

impl LinuxH264Decoder {
    pub fn new(codec: VideoCodec, gpu_pref: GpuPreference) -> Result<Self, PlatformError> {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let normalized = if is_hevc {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        let mut slot = Box::new(DecodeOutputSlot {
            codec: normalized,
            last_frame: None,
        });
        let slot_ptr: *mut DecodeOutputSlot = &mut *slot;
        let handle = unsafe {
            lr_linux_h264_decoder_create(
                gpu_pref.as_i32(),
                is_hevc,
                decoded_frame_trampoline,
                slot_ptr as *mut c_void,
            )
        };
        if handle.is_null() {
            return Err(PlatformError::Codec(format!(
                "failed to create libavcodec {} decoder",
                if is_hevc { "H.265" } else { "H.264" }
            )));
        }
        let raw_name = unsafe { CStr::from_ptr(lr_linux_h264_decoder_name(handle)) }
            .to_string_lossy();
        let dec_name = static_codec_name(&raw_name);
        Ok(Self {
            handle,
            slot,
            dec_name,
            codec: normalized,
        })
    }
}

impl VideoDecoder for LinuxH264Decoder {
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
        self.slot.last_frame = None;
        let ok = unsafe {
            lr_linux_h264_decoder_decode_annexb(self.handle, data.as_ptr(), data.len(), pts_us)
        };
        if !ok {
            return Err(PlatformError::Codec("libavcodec decode failed".into()));
        }
        Ok(self.slot.last_frame.take())
    }

    fn decoder_name(&self) -> &'static str {
        self.dec_name
    }
}

impl Drop for LinuxH264Decoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_linux_h264_decoder_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

/// Native Linux X11 platform backend powered by MIT-SHM, XRandR, XFixes,
/// libXtst (dlopen), GNOME D-Bus brightness, and libavcodec (NVENC / x264).
#[derive(Default)]
pub struct LinuxPlatformBackend;

impl LinuxPlatformBackend {
    pub fn new() -> Self {
        unsafe {
            lr_linux_ensure_x11_env();
            lr_linux_ensure_runtime_env();
        }
        Self
    }
}

impl PermissionChecker for LinuxPlatformBackend {
    fn status(&self) -> PermissionStatus {
        let ok = unsafe { lr_linux_x11_available() };
        PermissionStatus {
            screen_recording: ok,
            accessibility: ok,
        }
    }
    fn request_screen_recording(&self) -> bool {
        unsafe { lr_linux_x11_available() }
    }
    fn open_screen_recording_settings(&self) {}
    fn open_accessibility_settings(&self) {}
}

impl DisplayManager for LinuxPlatformBackend {
    fn list_displays(&self) -> Result<Vec<DisplayDescriptor>, PlatformError> {
        let mut buf = [LRLinuxDisplayInfo {
            display_id: 0,
            width: 0,
            height: 0,
            scale_percent: 100,
            refresh_hz: 60,
            is_primary: false,
            name: [0; 128],
        }; 16];
        let count = unsafe { lr_linux_list_displays(buf.as_mut_ptr(), buf.len() as i32) };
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
        let mut buf = [LRLinuxDisplayMode {
            width: 0,
            height: 0,
            refresh_hz: 60,
        }; 128];
        let count =
            unsafe { lr_linux_list_display_modes(display_id, buf.as_mut_ptr(), buf.len() as i32) };
        Ok(buf
            .iter()
            .take(count.max(0) as usize)
            .map(|m| DisplayModeInfo {
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
            })
            .collect())
    }

    fn set_mode(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        let ok = unsafe {
            lr_linux_set_display_mode(display_id, width, height, refresh_hz.unwrap_or(0))
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Capture(format!(
                "XRandR set mode {width}x{height} failed on display {display_id}"
            )))
        }
    }

    fn restore_mode(&self, display_id: u32) -> Result<(), PlatformError> {
        let _ = unsafe { lr_linux_restore_display_mode(display_id) };
        Ok(())
    }

    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        unsafe { lr_linux_restore_all_display_modes() };
        Ok(())
    }
}

impl PrivacyController for LinuxPlatformBackend {
    fn enable(
        &self,
        display_id: u32,
        _block_local_input: bool,
        _on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        Ok(unsafe { lr_linux_privacy_enable(display_id) }.into())
    }

    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        Ok(unsafe { lr_linux_privacy_disable() }.into())
    }

    fn status(&self) -> PrivacyStatus {
        unsafe { lr_linux_privacy_status() }.into()
    }

    fn excluded_window_ids(&self) -> Vec<u32> {
        Vec::new()
    }
}

impl InputInjector for LinuxPlatformBackend {
    fn inject(&self, display_id: u32, event: &InputEvent) -> Result<(), PlatformError> {
        let ok = match event {
            InputEvent::MouseMove { norm_x, norm_y } => unsafe {
                lr_linux_input_mouse_move(display_id, *norm_x, *norm_y)
            },
            InputEvent::MouseMoveRelative { dx, dy } => unsafe {
                lr_linux_input_mouse_move_relative(*dx, *dy)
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
                unsafe { lr_linux_input_mouse_button(display_id, *norm_x, *norm_y, b, *pressed) }
            }
            InputEvent::MouseButtonRelative { button, pressed } => {
                let b = match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                };
                unsafe { lr_linux_input_mouse_button_relative(b, *pressed) }
            }
            InputEvent::MouseWheel { dx, dy } => unsafe { lr_linux_input_mouse_wheel(*dx, *dy) },
            InputEvent::Key(ev) => {
                let ckey = CString::new(ev.logical_key.as_str()).unwrap_or_default();
                unsafe {
                    lr_linux_input_key(
                        ckey.as_ptr(),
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
            Err(PlatformError::Input("XTest input injection failed".into()))
        }
    }
}

impl ClipboardMonitor for LinuxPlatformBackend {
    fn change_count(&self) -> u64 {
        unsafe { lr_linux_clipboard_change_count() }
    }

    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        let kind = unsafe { lr_linux_clipboard_read(&mut ptr, &mut len) };
        if kind == 0 || ptr.is_null() || len == 0 {
            return Ok(None);
        }
        let bytes = unsafe { slice::from_raw_parts(ptr, len) }.to_vec();
        unsafe { lr_linux_clipboard_free_buffer(ptr) };

        match kind {
            1 => Ok(Some(ClipboardContent::Text(
                String::from_utf8_lossy(&bytes).into_owned(),
            ))),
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
                unsafe { lr_linux_clipboard_write_text(c.as_ptr()) }
            }
            ClipboardContent::ImagePng { png_bytes, .. } => unsafe {
                lr_linux_clipboard_write_png(png_bytes.as_ptr(), png_bytes.len())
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
                unsafe { lr_linux_clipboard_write_file_urls(ptrs.as_ptr(), ptrs.len() as i32) }
            }
        };
        if ok {
            Ok(())
        } else {
            Err(PlatformError::Clipboard("X11 clipboard write failed".into()))
        }
    }
}

impl PlatformBackend for LinuxPlatformBackend {
    fn os_name(&self) -> &'static str {
        "linux"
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

    fn list_gpus(&self, pref: GpuPreference) -> Vec<GpuAdapterInfo> {
        let mut buf = [LRLinuxGpuInfo {
            name: [0; 128],
            vendor: [0; 32],
            render_node: [0; 64],
            is_integrated: false,
            selected_for_codec: false,
        }; 16];
        let count = unsafe { lr_linux_list_gpus(buf.as_mut_ptr(), buf.len() as i32, pref.as_i32()) };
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
        _excluded_window_ids: Vec<u32>,
        gpu_pref: GpuPreference,
        codec: VideoCodec,
        on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Box<dyn CapturePipeline>, PlatformError> {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let cb_box = Box::into_raw(Box::new(PacketCallbackBox { cb: on_packet }));
        let mut err_buf = [0 as c_char; 256];
        let handle = unsafe {
            lr_linux_capture_start(
                display_id,
                width,
                height,
                fps,
                bitrate_kbps,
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
        let raw_name = unsafe { CStr::from_ptr(lr_linux_capture_encoder_name(handle)) }
            .to_string_lossy();
        let enc_name = static_codec_name(&raw_name);
        let active_codec = if enc_name.contains("H.265") {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        Ok(Box::new(LinuxCapturePipeline {
            handle,
            cb_box,
            enc_name,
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
                Ok(Box::new(LinuxH264Decoder::new(codec, gpu_pref)?))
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
            lr_linux_audio_capture_start(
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
        Ok(Box::new(LinuxAudioCapture { handle, cb_box }))
    }

    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        let mut err_buf = [0 as c_char; 256];
        let handle =
            unsafe { lr_linux_audio_player_create(err_buf.as_mut_ptr(), err_buf.len() as i32) };
        if handle.is_null() {
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned();
            return Err(PlatformError::Audio(msg));
        }
        Ok(Box::new(LinuxAudioPlayer { handle }))
    }

    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }

    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }
}

struct AudioCallbackBox {
    cb: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
}

extern "C" fn audio_packet_trampoline(ctx: *mut c_void, pcm: *const i16, frames: usize) {
    if ctx.is_null() || pcm.is_null() || frames == 0 {
        return;
    }
    let holder = unsafe { &*(ctx as *const AudioCallbackBox) };
    let slice = unsafe { slice::from_raw_parts(pcm, frames * 2) };
    (holder.cb)(slice);
}

struct LinuxAudioCapture {
    handle: *mut LRLinuxAudioCapture,
    cb_box: *mut AudioCallbackBox,
}

unsafe impl Send for LinuxAudioCapture {}

impl AudioCapture for LinuxAudioCapture {
    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                lr_linux_audio_capture_stop(self.handle);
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

impl Drop for LinuxAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

struct LinuxAudioPlayer {
    handle: *mut LRLinuxAudioPlayer,
}

unsafe impl Send for LinuxAudioPlayer {}
unsafe impl Sync for LinuxAudioPlayer {}

impl AudioPlayer for LinuxAudioPlayer {
    fn push_pcm(&self, pcm_i16: &[i16]) {
        let frames = pcm_i16.len() / 2;
        if frames > 0 && !self.handle.is_null() {
            unsafe { lr_linux_audio_player_push(self.handle, pcm_i16.as_ptr(), frames) };
        }
    }
    fn set_volume(&self, volume: f32) {
        if !self.handle.is_null() {
            unsafe { lr_linux_audio_player_set_volume(self.handle, volume) };
        }
    }
    fn set_muted(&self, muted: bool) {
        if !self.handle.is_null() {
            unsafe { lr_linux_audio_player_set_muted(self.handle, muted) };
        }
    }
}

impl Drop for LinuxAudioPlayer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { lr_linux_audio_player_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

impl GamepadReader for LinuxPlatformBackend {
    fn poll(&self, index: u8) -> Option<GamepadState> {
        let mut raw = LRLinuxGamepadState::default();
        let ok = unsafe { lr_linux_gamepad_poll(index as i32, &mut raw) };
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

impl VirtualGamepad for LinuxPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        let mut err_buf = [0 as c_char; 512];
        let ok = unsafe { lr_linux_uinput_check(err_buf.as_mut_ptr(), err_buf.len() as i32) };
        if ok {
            Ok(())
        } else {
            Err(unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .into_owned())
        }
    }

    fn update(&self, state: &GamepadState) -> Result<(), PlatformError> {
        let raw = LRLinuxGamepadState {
            index: state.index,
            buttons: state.buttons,
            left_trigger: state.left_trigger,
            right_trigger: state.right_trigger,
            left_stick_x: state.left_stick_x,
            left_stick_y: state.left_stick_y,
            right_stick_x: state.right_stick_x,
            right_stick_y: state.right_stick_y,
        };
        if unsafe { lr_linux_uinput_update(&raw) } {
            Ok(())
        } else {
            Err(PlatformError::Gamepad("/dev/uinput 写入失败".into()))
        }
    }

    fn release_all(&self) {
        unsafe { lr_linux_uinput_release_all() };
    }
}

impl Drop for LinuxPlatformBackend {
    fn drop(&mut self) {
        unsafe {
            let _ = lr_linux_privacy_disable();
            lr_linux_restore_all_display_modes();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn linux_displays_and_x11_accessible() {
        let backend = LinuxPlatformBackend::new();
        let displays = backend.displays().list_displays().unwrap();
        assert!(!displays.is_empty(), "expected at least one active XRandR display");
        println!("Linux displays: {:?}", displays);
        let modes = backend.displays().list_modes(displays[0].id).unwrap();
        assert!(!modes.is_empty(), "expected at least one display mode");
    }

    fn run_linux_codec_roundtrip(codec: VideoCodec) {
        let is_hevc = codec == VideoCodec::H265AnnexB;
        let packets: Arc<Mutex<Vec<(Vec<u8>, u32, u32, u64)>>> =
            Arc::new(Mutex::new(Vec::new()));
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
            let arc = unsafe { &*(ctx as *const Mutex<Vec<(Vec<u8>, u32, u32, u64)>>) };
            let bytes = unsafe { slice::from_raw_parts(data, len) }.to_vec();
            arc.lock().unwrap().push((bytes, w, h, pts));
        }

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

        // 640x360 encode
        let enc1 = unsafe {
            lr_linux_h264_encoder_create(640, 360, 60, 4000, 0, is_hevc, capture_pkt, packets_ptr)
        };
        assert!(!enc1.is_null(), "Linux encoder creation failed for {codec:?}");
        let name = unsafe { CStr::from_ptr(lr_linux_h264_encoder_name(enc1)) }
            .to_string_lossy()
            .into_owned();
        println!("Linux encoder selected for {codec:?}: {name}");
        let f1 = make_bgra(640, 360, 10);
        let f2 = make_bgra(640, 360, 40);
        assert!(unsafe {
            lr_linux_h264_encoder_encode_bgra(enc1, f1.as_ptr(), 640, 360, 640 * 4, 0, true)
        });
        assert!(unsafe {
            lr_linux_h264_encoder_encode_bgra(enc1, f2.as_ptr(), 640, 360, 640 * 4, 16_666, false)
        });
        unsafe { lr_linux_h264_encoder_destroy(enc1) };

        // 1280x720 encode (simulates live reconfigure)
        let enc2 = unsafe {
            lr_linux_h264_encoder_create(1280, 720, 60, 8000, 0, is_hevc, capture_pkt, packets_ptr)
        };
        assert!(!enc2.is_null());
        let f3 = make_bgra(1280, 720, 90);
        assert!(unsafe {
            lr_linux_h264_encoder_encode_bgra(enc2, f3.as_ptr(), 1280, 720, 1280 * 4, 33_333, true)
        });
        unsafe { lr_linux_h264_encoder_destroy(enc2) };

        let encoded = packets.lock().unwrap().clone();
        assert!(!encoded.is_empty(), "expected encoded packets");

        let mut dec = LinuxH264Decoder::new(codec, GpuPreference::PreferIntegrated).unwrap();
        let mut saw_640 = false;
        let mut saw_1280 = false;
        for (bytes, w, h, pts) in encoded {
            if let Some(frame) = dec.decode(codec, w, h, pts, &bytes).unwrap() {
                if frame.width == 640 && frame.height == 360 {
                    saw_640 = true;
                } else if frame.width == 1280 && frame.height == 720 {
                    saw_1280 = true;
                }
                let rgba = frame.to_rgba().unwrap();
                assert!(rgba.iter().any(|&b| b != 0 && b != 255));
            }
        }
        assert!(saw_640, "decoder did not emit 640x360 frame");
        assert!(saw_1280, "decoder did not emit 1280x720 frame");
    }

    #[test]
    fn linux_nvenc_h264_roundtrip_with_resolution_change() {
        run_linux_codec_roundtrip(VideoCodec::H264AnnexB);
    }

    #[test]
    fn linux_nvenc_h265_roundtrip_with_resolution_change() {
        run_linux_codec_roundtrip(VideoCodec::H265AnnexB);
    }
}
