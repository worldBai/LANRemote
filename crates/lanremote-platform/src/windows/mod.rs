use crate::codec_fallback::RgbaLz4Decoder;
#[cfg(target_os = "windows")]
use crate::codec_fallback::RgbaLz4Encoder;
use crate::traits::*;
use lanremote_protocol::{DisplayDescriptor, GamepadState, InputEvent, VideoCodec};
#[cfg(target_os = "windows")]
use lanremote_protocol::MouseButton;
#[cfg(target_os = "windows")]
use parking_lot::Mutex;
#[cfg(target_os = "windows")]
use std::ffi::{CStr, CString};
#[cfg(target_os = "windows")]
use std::os::raw::{c_char, c_void};
#[cfg(any(target_os = "windows", test))]
use std::sync::Arc;
#[cfg(target_os = "windows")]
use std::sync::Once;

/// Magic 32-bit `dwExtraInfo` tag embedded in synthetic `SendInput` events so privacy
/// low-level hooks allow remote input while blocking local physical input.
/// Must fit in 32 bits because Windows kernel `MOUSE_INPUT_DATA` / `KEYBOARD_INPUT_DATA`
/// stores `ExtraInformation` as a 32-bit `ULONG` and truncates upper bits on 64-bit Windows.
#[cfg(any(target_os = "windows", test))]
pub(crate) const LR_WIN_INPUT_EXTRA_MAGIC: usize = 0x4C52_494E;

/// Convert tight BGRA bytes into opaque RGBA bytes, reusing `out` to avoid per-frame allocations.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn fill_bgra_to_rgba_opaque(bgra: &[u8], out: &mut Vec<u8>) {
    let px_count = bgra.len() / 4;
    out.clear();
    out.reserve(px_count * 4);
    for px in bgra.chunks_exact(4) {
        out.push(px[2]);
        out.push(px[1]);
        out.push(px[0]);
        out.push(255);
    }
}

/// Convert tight BGRA bytes into opaque RGBA bytes for `RgbaLz4Encoder` fallback.
#[cfg(test)]
pub(crate) fn bgra_to_rgba_opaque(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::new();
    fill_bgra_to_rgba_opaque(bgra, &mut rgba);
    rgba
}

/// Negate an `i16` gamepad stick axis without overflowing `-32768`.
#[cfg(test)]
pub(crate) fn neg_stick_i16(v: i16) -> i16 {
    if v == i16::MIN {
        i16::MAX
    } else {
        -v
    }
}

#[cfg(target_os = "windows")]
mod ffi {
    use std::ffi::c_void;
    use std::os::raw::c_char;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct LRWinDisplayInfo {
        pub display_id: u32,
        pub width: u32,
        pub height: u32,
        pub scale_percent: u32,
        pub refresh_hz: u32,
        pub is_primary: bool,
        pub name: [c_char; 128],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct LRWinDisplayMode {
        pub width: u32,
        pub height: u32,
        pub refresh_hz: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct LRWinGpuInfo {
        pub name: [c_char; 128],
        pub vendor: [c_char; 32],
        pub render_node: [c_char; 64],
        pub is_integrated: bool,
        pub selected_for_codec: bool,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct LRWinGamepadState {
        pub index: u8,
        pub buttons: u16,
        pub left_trigger: u8,
        pub right_trigger: u8,
        pub left_stick_x: i16,
        pub left_stick_y: i16,
        pub right_stick_x: i16,
        pub right_stick_y: i16,
    }

    pub type LRWinEncodedPacketCb = extern "C" fn(
        ctx: *mut c_void,
        data: *const u8,
        len: usize,
        width: u32,
        height: u32,
        pts_us: u64,
        is_keyframe: bool,
        codec_id: u8,
    );

    pub type LRWinDecodedNv12Cb = extern "C" fn(
        ctx: *mut c_void,
        y_plane: *const u8,
        y_stride: u32,
        uv_plane: *const u8,
        uv_stride: u32,
        width: u32,
        height: u32,
        pts_us: u64,
    );

    pub type LRWinAudioPacketCb =
        extern "C" fn(ctx: *mut c_void, pcm_interleaved: *const i16, frames: usize);

    pub enum LRWinCaptureSession {}
    pub enum LRWinVideoDecoder {}
    pub enum LRWinAudioCapture {}
    pub enum LRWinAudioPlayer {}

    extern "C" {
        pub fn lr_win_init_dpi_awareness();
        pub fn lr_win_list_gpus(out: *mut LRWinGpuInfo, max_count: i32, gpu_pref: i32) -> i32;
        pub fn lr_win_nvenc_set_preset(preset: i32);

        pub fn lr_win_list_displays(out: *mut LRWinDisplayInfo, max_count: i32) -> i32;
        pub fn lr_win_list_display_modes(
            display_id: u32,
            out: *mut LRWinDisplayMode,
            max_count: i32,
        ) -> i32;
        pub fn lr_win_set_display_mode(
            display_id: u32,
            width: u32,
            height: u32,
            refresh_hz: u32,
        ) -> bool;
        pub fn lr_win_restore_display_mode(display_id: u32) -> bool;
        pub fn lr_win_restore_all_display_modes();
        pub fn lr_win_get_display_rect(
            display_id: u32,
            left: *mut i32,
            top: *mut i32,
            right: *mut i32,
            bottom: *mut i32,
        ) -> bool;

        pub fn lr_win_privacy_dim_brightness(display_id: u32, full_black: bool) -> bool;
        pub fn lr_win_privacy_update_brightness(full_black: bool) -> bool;
        pub fn lr_win_privacy_restore_brightness();

        pub fn lr_win_input_mouse_move(display_id: u32, norm_x: f32, norm_y: f32) -> bool;
        pub fn lr_win_input_mouse_button(
            display_id: u32,
            norm_x: f32,
            norm_y: f32,
            button: i32,
            pressed: bool,
        ) -> bool;
        pub fn lr_win_input_mouse_move_relative(dx: f32, dy: f32) -> bool;
        pub fn lr_win_input_mouse_button_relative(button: i32, pressed: bool) -> bool;
        pub fn lr_win_input_mouse_wheel(dx: f32, dy: f32) -> bool;
        pub fn lr_win_input_key(
            logical_key: *const c_char,
            vk_hint: u16,
            pressed: bool,
            shift: bool,
            ctrl: bool,
            alt: bool,
            meta: bool,
        ) -> bool;
        pub fn lr_win_input_release_all();

        pub fn lr_win_capture_start(
            display_id: u32,
            width: u32,
            height: u32,
            fps: u32,
            bitrate_kbps: u32,
            gpu_pref: i32,
            is_hevc: bool,
            cb: LRWinEncodedPacketCb,
            ctx: *mut c_void,
        ) -> *mut LRWinCaptureSession;
        pub fn lr_win_capture_encoder_name(sess: *const LRWinCaptureSession) -> *const c_char;
        pub fn lr_win_capture_active_codec(sess: *const LRWinCaptureSession) -> u8;
        pub fn lr_win_capture_reconfigure(
            sess: *mut LRWinCaptureSession,
            display_id: u32,
            width: u32,
            height: u32,
            fps: u32,
            bitrate_kbps: u32,
        ) -> bool;
        pub fn lr_win_capture_request_keyframe(sess: *mut LRWinCaptureSession);
        pub fn lr_win_capture_set_show_cursor(sess: *mut LRWinCaptureSession, show: bool);
        pub fn lr_win_capture_set_codec(sess: *mut LRWinCaptureSession, is_hevc: bool) -> bool;
        pub fn lr_win_capture_stop(sess: *mut LRWinCaptureSession) -> bool;

        pub fn lr_win_decoder_create_nv12(
            gpu_pref: i32,
            is_hevc: bool,
            cb: LRWinDecodedNv12Cb,
            ctx: *mut c_void,
        ) -> *mut LRWinVideoDecoder;
        pub fn lr_win_decoder_name(dec: *const LRWinVideoDecoder) -> *const c_char;
        pub fn lr_win_decoder_debug_info(dec: *const LRWinVideoDecoder) -> *const c_char;
        pub fn lr_win_decoder_last_emit_path(dec: *const LRWinVideoDecoder) -> u32;
        pub fn lr_win_decoder_last_copy_us(dec: *const LRWinVideoDecoder) -> u64;
        pub fn lr_win_decoder_decode_annexb(
            dec: *mut LRWinVideoDecoder,
            data: *const u8,
            len: usize,
            pts_us: u64,
        ) -> bool;
        pub fn lr_win_decoder_destroy(dec: *mut LRWinVideoDecoder);

        pub fn lr_win_audio_capture_start(
            cb: LRWinAudioPacketCb,
            ctx: *mut c_void,
        ) -> *mut LRWinAudioCapture;
        pub fn lr_win_audio_capture_stop(cap: *mut LRWinAudioCapture) -> bool;

        pub fn lr_win_audio_player_create() -> *mut LRWinAudioPlayer;
        pub fn lr_win_audio_player_push(
            player: *mut LRWinAudioPlayer,
            pcm: *const i16,
            sample_count: usize,
        );
        pub fn lr_win_audio_player_set_volume(player: *mut LRWinAudioPlayer, volume: f32);
        pub fn lr_win_audio_player_set_muted(player: *mut LRWinAudioPlayer, muted: bool);
        pub fn lr_win_audio_player_destroy(player: *mut LRWinAudioPlayer);

        pub fn lr_win_gamepad_poll(index: i32, out: *mut LRWinGamepadState) -> bool;
        pub fn lr_win_vgamepad_check(err_buf: *mut c_char, err_buf_len: i32) -> bool;
        pub fn lr_win_vgamepad_update(state: *const LRWinGamepadState) -> bool;
        pub fn lr_win_vgamepad_release_all();
    }
}

#[cfg(target_os = "windows")]
fn c_char_buf_to_string(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() }
}

#[cfg(target_os = "windows")]
fn gpu_pref_to_i32(pref: GpuPreference) -> i32 {
    match pref {
        GpuPreference::PreferIntegrated => 0,
        GpuPreference::PreferDiscrete => 1,
        GpuPreference::Auto => 2,
        GpuPreference::SoftwareOnly => 3,
    }
}

#[cfg(target_os = "windows")]
fn mouse_btn_to_i32(btn: MouseButton) -> i32 {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
    }
}

/// Pure clipboard helpers kept cross-platform so they are unit-tested on all OSes.
#[cfg(any(target_os = "windows", test))]
mod clipboard_codec {
    use std::path::PathBuf;

    /// Encode UTF-16 `DROPFILES` payload (`pFiles = 20`, `fWide = 1`) with double-NUL termination.
    pub fn encode_dropfiles_utf16(paths: &[PathBuf]) -> Vec<u8> {
        let mut out = Vec::with_capacity(24 + paths.len() * 64);
        // DROPFILES header (20 bytes): pFiles(u32), pt.x(i32), pt.y(i32), fNC(i32), fWide(i32)
        out.extend_from_slice(&20u32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&1i32.to_le_bytes());
        for p in paths {
            let s = p.to_string_lossy();
            for unit in s.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    /// Decode a UTF-16 `DROPFILES` payload back into filesystem paths.
    pub fn decode_dropfiles_utf16(data: &[u8]) -> Option<Vec<PathBuf>> {
        if data.len() < 22 {
            return None;
        }
        let offset = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
        let f_wide = i32::from_le_bytes([data[16], data[17], data[18], data[19]]);
        if f_wide == 0 || offset >= data.len() {
            return None;
        }
        let mut units = Vec::new();
        for chunk in data[offset..].as_chunks::<2>().0 {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        let mut paths = Vec::new();
        let mut start = 0;
        for (i, &u) in units.iter().enumerate() {
            if u == 0 {
                if i == start {
                    break;
                }
                paths.push(PathBuf::from(String::from_utf16_lossy(&units[start..i])));
                start = i + 1;
            }
        }
        Some(paths)
    }

    /// Convert a PNG byte buffer into a 32-bit bottom-up `BI_RGB` Windows `CF_DIB`.
    pub fn png_to_dib(png_bytes: &[u8]) -> Option<Vec<u8>> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
        dec.set_transformations(
            png::Transformations::EXPAND
                | png::Transformations::ALPHA
                | png::Transformations::STRIP_16,
        );
        let mut reader = dec.read_info().ok()?;
        let meta = reader.info();
        let mw = meta.width as usize;
        let mh = meta.height as usize;
        if mw == 0 || mh == 0 || mw > 16_384 || mh > 16_384 || mw.checked_mul(mh)? > 64_000_000 {
            return None;
        }
        let out_size = reader.output_buffer_size()?;
        if out_size > 256 * 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; out_size];
        let info = reader.next_frame(&mut buf).ok()?;
        let raw = &buf[..info.buffer_size()];
        let w = info.width as usize;
        let h = info.height as usize;
        if w == 0 || h == 0 {
            return None;
        }
        let header_len = 40usize;
        let row_bytes = w.checked_mul(4)?;
        let img_bytes = row_bytes.checked_mul(h)?;
        let mut dib = Vec::with_capacity(header_len.checked_add(img_bytes)?);
        // BITMAPINFOHEADER (40 bytes)
        dib.extend_from_slice(&(header_len as u32).to_le_bytes()); // biSize
        dib.extend_from_slice(&(info.width as i32).to_le_bytes()); // biWidth
        dib.extend_from_slice(&(info.height as i32).to_le_bytes()); // biHeight (bottom-up)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
        dib.extend_from_slice(&(u32::try_from(img_bytes).ok()?).to_le_bytes()); // biSizeImage
        dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
        dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
        dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

        let bpp = match info.color_type {
            png::ColorType::Rgba => 4usize,
            png::ColorType::Rgb => 3usize,
            png::ColorType::GrayscaleAlpha => 2usize,
            png::ColorType::Grayscale => 1usize,
            _ => return None,
        };
        for y in (0..h).rev() {
            let row = &raw[y * w * bpp..(y + 1) * w * bpp];
            for x in 0..w {
                let p = &row[x * bpp..x * bpp + bpp];
                let (r, g, b, a) = match bpp {
                    4 => (p[0], p[1], p[2], p[3]),
                    3 => (p[0], p[1], p[2], 255),
                    2 => (p[0], p[0], p[0], p[1]),
                    _ => (p[0], p[0], p[0], 255),
                };
                // Windows CF_DIB pixel order: B, G, R, A
                dib.extend_from_slice(&[b, g, r, a]);
            }
        }
        Some(dib)
    }

    /// Convert a 24-bit or 32-bit uncompressed Windows `CF_DIB` into lossless RGBA PNG bytes.
    pub fn dib_to_png(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
        if dib.len() < 40 {
            return None;
        }
        let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
        if header_size < 40 || header_size > dib.len() {
            return None;
        }
        let width_i = i32::from_le_bytes([dib[4], dib[5], dib[6], dib[7]]);
        let height_i = i32::from_le_bytes([dib[8], dib[9], dib[10], dib[11]]);
        let bit_count = u16::from_le_bytes([dib[14], dib[15]]);
        let compression = u32::from_le_bytes([dib[16], dib[17], dib[18], dib[19]]);
        if width_i <= 0 || height_i == 0 || (bit_count != 24 && bit_count != 32) {
            return None;
        }
        // Support BI_RGB (0) and BI_BITFIELDS (3 for 32-bit).
        if compression != 0 && !(compression == 3 && bit_count == 32) {
            return None;
        }
        let width = width_i as usize;
        let top_down = height_i < 0;
        let height = height_i.unsigned_abs() as usize;
        if width > 16384 || height > 16384 || width.checked_mul(height)? > 64_000_000 {
            return None;
        }
        let bytes_per_px = (bit_count / 8) as usize;
        let src_stride = width.checked_mul(bytes_per_px)?.checked_add(3)? & !3;
        let mut pixels_off = header_size;
        if compression == 3 && header_size == 40 && dib.len() >= header_size + 12 {
            pixels_off = pixels_off.checked_add(12)?;
        }
        let needed = pixels_off.checked_add(src_stride.checked_mul(height)?)?;
        if needed > dib.len() {
            return None;
        }

        let mut rgba = vec![0u8; width.checked_mul(height)?.checked_mul(4)?];
        let mut any_nonzero_alpha = false;
        for dy in 0..height {
            let sy = if top_down { dy } else { height - 1 - dy };
            let src_row = &dib[pixels_off + sy * src_stride..pixels_off + (sy + 1) * src_stride];
            for dx in 0..width {
                let s = &src_row[dx * bytes_per_px..dx * bytes_per_px + bytes_per_px];
                let d = &mut rgba[(dy * width + dx) * 4..(dy * width + dx + 1) * 4];
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                if bytes_per_px == 4 {
                    d[3] = s[3];
                    if s[3] != 0 {
                        any_nonzero_alpha = true;
                    }
                } else {
                    d[3] = 255;
                }
            }
        }
        // Many Win32 apps leave 32-bit BI_RGB alpha bytes at 0 for opaque screenshots.
        if bytes_per_px == 4 && !any_nonzero_alpha {
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }

        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, width as u32, height as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().ok()?;
            writer.write_image_data(&rgba).ok()?;
        }
        Some((width as u32, height as u32, out))
    }
}

/// Native Windows platform backend adapter (DXGI, Media Foundation, SendInput,
/// Win32 Clipboard, Privacy Curtain + Hooks + DDC/CI, WASAPI, XInput, ViGEmBus).
#[derive(Default)]
pub struct WindowsPlatformBackend;

impl WindowsPlatformBackend {
    pub fn new() -> Self {
        #[cfg(target_os = "windows")]
        {
            static INIT: Once = Once::new();
            INIT.call_once(|| unsafe {
                ffi::lr_win_init_dpi_awareness();
            });
        }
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
        #[cfg(target_os = "windows")]
        {
            let mut buf = [ffi::LRWinDisplayInfo {
                display_id: 0,
                width: 0,
                height: 0,
                scale_percent: 100,
                refresh_hz: 60,
                is_primary: false,
                name: [0; 128],
            }; 16];
            let n = unsafe { ffi::lr_win_list_displays(buf.as_mut_ptr(), buf.len() as i32) };
            let mut out = Vec::with_capacity(n.max(0) as usize);
            for item in &buf[..n.max(0) as usize] {
                out.push(DisplayDescriptor {
                    id: item.display_id,
                    name: c_char_buf_to_string(&item.name),
                    width: item.width,
                    height: item.height,
                    scale_percent: item.scale_percent,
                    refresh_hz: item.refresh_hz,
                    is_primary: item.is_primary,
                });
            }
            return Ok(out);
        }
        #[cfg(not(target_os = "windows"))]
        Err(PlatformError::Unsupported(
            "Windows DXGI display adapter not compiled on this target".into(),
        ))
    }
    fn list_modes(&self, display_id: u32) -> Result<Vec<DisplayModeInfo>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let mut buf = [ffi::LRWinDisplayMode {
                width: 0,
                height: 0,
                refresh_hz: 60,
            }; 128];
            let n = unsafe {
                ffi::lr_win_list_display_modes(display_id, buf.as_mut_ptr(), buf.len() as i32)
            };
            let out = buf[..n.max(0) as usize]
                .iter()
                .map(|m| DisplayModeInfo {
                    width: m.width,
                    height: m.height,
                    refresh_hz: m.refresh_hz,
                })
                .collect();
            return Ok(out);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = display_id;
            Err(PlatformError::Unsupported("Windows display modes".into()))
        }
    }
    fn set_mode(
        &self,
        display_id: u32,
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    ) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let ok = unsafe {
                ffi::lr_win_set_display_mode(display_id, width, height, refresh_hz.unwrap_or(0))
            };
            if ok {
                return Ok(());
            }
            return Err(PlatformError::Capture(format!(
                "ChangeDisplaySettingsExW failed for {width}x{height}"
            )));
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display_id, width, height, refresh_hz);
            Err(PlatformError::Unsupported("Windows set display mode".into()))
        }
    }
    fn restore_mode(&self, display_id: u32) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            unsafe {
                let _ = ffi::lr_win_restore_display_mode(display_id);
            }
        }
        let _ = display_id;
        Ok(())
    }
    fn restore_all_modes(&self) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        unsafe {
            ffi::lr_win_restore_all_display_modes();
        }
        Ok(())
    }
}

impl PrivacyController for WindowsPlatformBackend {
    fn enable(
        &self,
        display_id: u32,
        block_local_input: bool,
        on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return win_privacy::enable(display_id, block_local_input, on_emergency_exit);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display_id, block_local_input, on_emergency_exit);
            Err(PlatformError::Unsupported("Windows privacy curtain".into()))
        }
    }
    fn disable(&self) -> Result<PrivacyStatus, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return Ok(win_privacy::disable());
        }
        #[cfg(not(target_os = "windows"))]
        {
            Ok(PrivacyStatus::default())
        }
    }
    fn status(&self) -> PrivacyStatus {
        #[cfg(target_os = "windows")]
        {
            return win_privacy::status();
        }
        #[cfg(not(target_os = "windows"))]
        {
            PrivacyStatus::default()
        }
    }
    fn excluded_window_ids(&self) -> Vec<u32> {
        Vec::new()
    }
}

impl InputInjector for WindowsPlatformBackend {
    fn inject(&self, display_id: u32, event: &InputEvent) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let ok = unsafe {
                match event {
                    InputEvent::MouseMove { norm_x, norm_y } => {
                        ffi::lr_win_input_mouse_move(display_id, *norm_x, *norm_y)
                    }
                    InputEvent::MouseButton {
                        norm_x,
                        norm_y,
                        button,
                        pressed,
                    } => ffi::lr_win_input_mouse_button(
                        display_id,
                        *norm_x,
                        *norm_y,
                        mouse_btn_to_i32(*button),
                        *pressed,
                    ),
                    InputEvent::MouseMoveRelative { dx, dy } => {
                        ffi::lr_win_input_mouse_move_relative(*dx, *dy)
                    }
                    InputEvent::MouseButtonRelative { button, pressed } => {
                        ffi::lr_win_input_mouse_button_relative(mouse_btn_to_i32(*button), *pressed)
                    }
                    InputEvent::MouseWheel { dx, dy } => ffi::lr_win_input_mouse_wheel(*dx, *dy),
                    InputEvent::Key(ev) => {
                        let key_c = CString::new(ev.logical_key.as_str()).unwrap_or_default();
                        ffi::lr_win_input_key(
                            key_c.as_ptr(),
                            ev.vk_code,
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
                return Ok(());
            }
            return Err(PlatformError::Input("SendInput rejected event".into()));
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display_id, event);
            Err(PlatformError::Unsupported("Windows SendInput".into()))
        }
    }

    fn release_all(&self) {
        #[cfg(target_os = "windows")]
        unsafe {
            ffi::lr_win_input_release_all();
        }
    }
}

impl ClipboardMonitor for WindowsPlatformBackend {
    fn change_count(&self) -> u64 {
        #[cfg(target_os = "windows")]
        {
            return win_clipboard::change_count();
        }
        #[cfg(not(target_os = "windows"))]
        0
    }
    fn read(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return win_clipboard::read();
        }
        #[cfg(not(target_os = "windows"))]
        Ok(None)
    }
    fn write(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return win_clipboard::write(content);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = content;
            Err(PlatformError::Unsupported("Windows clipboard".into()))
        }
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
    fn autostart(&self) -> &dyn AutoStartManager {
        &crate::autostart::OS_AUTOSTART
    }
    fn list_gpus(&self, pref: GpuPreference) -> Vec<GpuAdapterInfo> {
        #[cfg(target_os = "windows")]
        {
            let mut buf = [ffi::LRWinGpuInfo {
                name: [0; 128],
                vendor: [0; 32],
                render_node: [0; 64],
                is_integrated: false,
                selected_for_codec: false,
            }; 16];
            let n = unsafe {
                ffi::lr_win_list_gpus(buf.as_mut_ptr(), buf.len() as i32, gpu_pref_to_i32(pref))
            };
            return buf[..n.max(0) as usize]
                .iter()
                .map(|g| GpuAdapterInfo {
                    name: c_char_buf_to_string(&g.name),
                    vendor: c_char_buf_to_string(&g.vendor),
                    is_integrated: g.is_integrated,
                    render_node: c_char_buf_to_string(&g.render_node),
                    selected_for_codec: g.selected_for_codec,
                })
                .collect();
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = pref;
            Vec::new()
        }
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
        #[cfg(target_os = "windows")]
        {
            return WindowsCapturePipeline::start(
                display_id,
                width,
                height,
                fps,
                bitrate_kbps,
                gpu_pref,
                codec,
                on_packet,
            )
            .map(|p| Box::new(p) as Box<dyn CapturePipeline>);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (display_id, width, height, fps, bitrate_kbps, gpu_pref, codec, on_packet);
            Err(PlatformError::Unsupported(
                "Windows DXGI capture pipeline".into(),
            ))
        }
    }
    fn create_decoder(
        &self,
        codec: VideoCodec,
        gpu_pref: GpuPreference,
    ) -> Result<Box<dyn VideoDecoder>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return Ok(Box::new(WindowsVideoDecoder::new(codec, gpu_pref)));
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (codec, gpu_pref);
            Ok(Box::new(RgbaLz4Decoder::new()))
        }
    }
    fn start_audio_capture(
        &self,
        on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
    ) -> Result<Box<dyn AudioCapture>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return WindowsAudioCapture::start(on_pcm)
                .map(|c| Box::new(c) as Box<dyn AudioCapture>);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = on_pcm;
            Err(PlatformError::Unsupported("Windows WASAPI loopback".into()))
        }
    }
    fn create_audio_player(&self) -> Result<Box<dyn AudioPlayer>, PlatformError> {
        #[cfg(target_os = "windows")]
        {
            return WindowsAudioPlayer::create().map(|p| Box::new(p) as Box<dyn AudioPlayer>);
        }
        #[cfg(not(target_os = "windows"))]
        Err(PlatformError::Unsupported("Windows WASAPI playback".into()))
    }
    fn gamepad_reader(&self) -> &dyn GamepadReader {
        self
    }
    fn virtual_gamepad(&self) -> &dyn VirtualGamepad {
        self
    }

    fn set_nvenc_config(&self, cfg: NvencConfig) {
        #[cfg(target_os = "windows")]
        unsafe {
            ffi::lr_win_nvenc_set_preset(cfg.preset.as_i32());
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = cfg;
        }
    }

    fn set_privacy_hotkey(&self, hotkey: &DisconnectHotkey) {
        #[cfg(target_os = "windows")]
        {
            win_hotkey::set_configured(hotkey);
            win_privacy::set_hotkey_label(&hotkey.display_string());
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = hotkey;
        }
    }

    fn set_privacy_mode(&self, mode: PrivacyDisplayMode) {
        #[cfg(target_os = "windows")]
        {
            win_privacy::set_mode(mode.as_i32());
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = mode;
        }
    }

    fn start_disconnect_hotkey(
        &self,
        hotkey: &DisconnectHotkey,
        on_trigger: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Option<DisconnectHotkeyGuard> {
        #[cfg(target_os = "windows")]
        {
            return win_hotkey::start(hotkey, on_trigger);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (hotkey, on_trigger);
            None
        }
    }

    fn create_system_tray(
        &self,
        icon_png: &[u8],
        labels: &TrayLabels,
        on_event: Box<dyn Fn(TrayEvent) + Send + Sync + 'static>,
    ) -> Option<Box<dyn SystemTray>> {
        #[cfg(target_os = "windows")]
        {
            return win_tray::create(icon_png, labels, on_event);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (icon_png, labels, on_event);
            None
        }
    }
}

#[cfg(target_os = "windows")]
fn match_static_codec_label(raw: &str, fallback: &'static str) -> &'static str {
    const LABELS: &[&str] = &[
        "dGPU NVENC H.265",
        "dGPU NVENC H.264",
        "dGPU NVDEC H.265",
        "dGPU NVDEC H.264",
        "iGPU QSV H.265",
        "iGPU QSV H.264",
        "dGPU AMF H.265",
        "dGPU AMF H.264",
        "dGPU VCN H.265",
        "dGPU VCN H.264",
        "MF SW H.265",
        "MF SW H.264",
        "MF HW H.265",
        "MF HW H.264",
        "RGBA+LZ4",
    ];
    LABELS
        .iter()
        .copied()
        .find(|label| raw.contains(label))
        .unwrap_or(fallback)
}

#[cfg(target_os = "windows")]
mod win32_common {
    use std::ffi::c_void;

    pub type WndProc = Option<unsafe extern "system" fn(*mut c_void, u32, usize, isize) -> isize>;

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    pub struct POINT {
        pub x: i32,
        pub y: i32,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    pub struct RECT {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    pub struct MSG {
        pub hwnd: *mut c_void,
        pub message: u32,
        pub w_param: usize,
        pub l_param: isize,
        pub time: u32,
        pub pt: POINT,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    pub struct WNDCLASSW {
        pub style: u32,
        pub lpfn_wnd_proc: WndProc,
        pub cb_cls_extra: i32,
        pub cb_wnd_extra: i32,
        pub h_instance: *mut c_void,
        pub h_icon: *mut c_void,
        pub h_cursor: *mut c_void,
        pub hbr_background: *mut c_void,
        pub lpsz_menu_name: *const u16,
        pub lpsz_class_name: *const u16,
    }

    pub fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[link(name = "user32")]
    extern "system" {
        pub fn PeekMessageW(
            lp_msg: *mut MSG,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
            w_remove_msg: u32,
        ) -> i32;
        pub fn GetMessageW(
            lp_msg: *mut MSG,
            hwnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        pub fn TranslateMessage(lp_msg: *const MSG) -> i32;
        pub fn DispatchMessageW(lp_msg: *const MSG) -> isize;
        pub fn PostMessageW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> i32;
        pub fn PostThreadMessageW(
            id_thread: u32,
            msg: u32,
            w_param: usize,
            l_param: isize,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetModuleHandleW(lp_module_name: *const u16) -> *mut c_void;
        pub fn GetCurrentThreadId() -> u32;
    }
}

#[cfg(target_os = "windows")]
mod win_hotkey {
    use super::win32_common::{
        GetCurrentThreadId, GetMessageW, GetModuleHandleW, PeekMessageW, PostThreadMessageW, MSG,
    };
    use crate::traits::{DisconnectHotkey, DisconnectHotkeyGuard, HOTKEY_MOD_ALT, HOTKEY_MOD_CTRL, HOTKEY_MOD_SHIFT};
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::mem::zeroed;
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc};
    use std::thread;

    const HOTKEY_ID: i32 = 1;
    const MOD_ALT: u32 = 0x0001;
    const MOD_CONTROL: u32 = 0x0002;
    const MOD_SHIFT: u32 = 0x0004;
    const MOD_NOREPEAT: u32 = 0x4000;
    const WM_QUIT: u32 = 0x0012;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_SYSKEYDOWN: u32 = 0x0104;
    const WM_HOTKEY: u32 = 0x0312;
    const PM_NOREMOVE: u32 = 0x0000;
    const WH_KEYBOARD_LL: i32 = 13;
    const HC_ACTION: i32 = 0;
    const LLKHF_INJECTED: u32 = 0x0000_0010;
    const LLKHF_ALTDOWN: u32 = 0x0000_0020;
    const VK_SHIFT: u32 = 0x10;
    const VK_CONTROL: u32 = 0x11;
    const VK_MENU: u32 = 0x12;
    const VK_LWIN: u32 = 0x5B;
    const VK_RWIN: u32 = 0x5C;
    const VK_LSHIFT: u32 = 0xA0;
    const VK_RSHIFT: u32 = 0xA1;
    const VK_LCONTROL: u32 = 0xA2;
    const VK_RCONTROL: u32 = 0xA3;
    const VK_LMENU: u32 = 0xA4;
    const VK_RMENU: u32 = 0xA5;

    #[repr(C)]
    struct KbdLlHookStruct {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterHotKey(hwnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(hwnd: *mut c_void, id: i32) -> i32;
        fn GetAsyncKeyState(v_key: i32) -> i16;
        fn SetWindowsHookExW(
            id_hook: i32,
            lpfn: HookProc,
            hmod: *mut c_void,
            dw_thread_id: u32,
        ) -> *mut c_void;
        fn UnhookWindowsHookEx(hhk: *mut c_void) -> i32;
        fn CallNextHookEx(hhk: *mut c_void, n_code: i32, w_param: usize, l_param: isize) -> isize;
    }

    static CONFIGURED_HOTKEY_VK: AtomicU32 = AtomicU32::new(0);
    static CONFIGURED_HOTKEY_MODS: AtomicU32 = AtomicU32::new(0);
    static ACTIVE_HOTKEY_VK: AtomicU32 = AtomicU32::new(0);
    static ACTIVE_HOTKEY_MODS: AtomicU32 = AtomicU32::new(0);
    static ACTIVE_HOTKEY_GEN: AtomicU64 = AtomicU64::new(0);
    static FALLBACK_LAST_FIRE_MS: AtomicU64 = AtomicU64::new(0);
    static FALLBACK_HOTKEY_CB: Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>> =
        Mutex::new(None);

    pub fn debounce_hotkey_fire(last_ms: &AtomicU64, window_ms: u64) -> bool {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let now = (START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64).max(1);
        loop {
            let prev = last_ms.load(Ordering::SeqCst);
            if prev != 0 && now.saturating_sub(prev) < window_ms {
                return false;
            }
            if last_ms
                .compare_exchange(prev, now, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return true;
            }
        }
    }

    pub fn set_configured(hotkey: &DisconnectHotkey) {
        if !hotkey.is_valid() {
            return;
        }
        if let Some(vk) = logical_key_to_vk(&hotkey.key) {
            CONFIGURED_HOTKEY_VK.store(vk, Ordering::SeqCst);
            CONFIGURED_HOTKEY_MODS.store(hotkey.mod_bits(), Ordering::SeqCst);
        }
    }

    pub fn active_hotkey() -> (u32, u32) {
        (
            ACTIVE_HOTKEY_VK.load(Ordering::SeqCst),
            ACTIVE_HOTKEY_MODS.load(Ordering::SeqCst),
        )
    }

    pub fn effective_hotkey() -> (u32, u32) {
        let (vk, mods) = active_hotkey();
        if vk != 0 && mods != 0 {
            (vk, mods)
        } else {
            (
                CONFIGURED_HOTKEY_VK.load(Ordering::SeqCst),
                CONFIGURED_HOTKEY_MODS.load(Ordering::SeqCst),
            )
        }
    }

    pub unsafe fn modifiers_match(hk_mods: u32, kb_flags: u32) -> bool {
        let is_down = |vk: u32| (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0;
        let ctrl_down = is_down(VK_CONTROL) || is_down(VK_LCONTROL) || is_down(VK_RCONTROL);
        let shift_down = is_down(VK_SHIFT) || is_down(VK_LSHIFT) || is_down(VK_RSHIFT);
        let alt_down = (kb_flags & LLKHF_ALTDOWN) != 0
            || is_down(VK_MENU)
            || is_down(VK_LMENU)
            || is_down(VK_RMENU);
        let win_down = is_down(VK_LWIN) || is_down(VK_RWIN);
        let need_ctrl = (hk_mods & HOTKEY_MOD_CTRL) != 0;
        let need_shift = (hk_mods & HOTKEY_MOD_SHIFT) != 0;
        let need_alt = (hk_mods & HOTKEY_MOD_ALT) != 0;
        !win_down && ctrl_down == need_ctrl && shift_down == need_shift && alt_down == need_alt
    }

    unsafe extern "system" fn fallback_kb_hook_proc(
        code: i32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if code == HC_ACTION
                && l_param != 0
                && (w_param == WM_KEYDOWN as usize || w_param == WM_SYSKEYDOWN as usize)
            {
                let kb = &*(l_param as *const KbdLlHookStruct);
                let is_remote = (kb.flags & LLKHF_INJECTED) != 0
                    && (kb.dw_extra_info as u32) == (super::LR_WIN_INPUT_EXTRA_MAGIC as u32);
                if !is_remote {
                    let (hk_vk, hk_mods) = active_hotkey();
                    if hk_vk != 0
                        && hk_mods != 0
                        && kb.vk_code == hk_vk
                        && modifiers_match(hk_mods, kb.flags)
                    {
                        if debounce_hotkey_fire(&FALLBACK_LAST_FIRE_MS, 250) {
                            if let Some(cb) = FALLBACK_HOTKEY_CB.lock().clone() {
                                thread::spawn(move || {
                                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                                        || cb(),
                                    ));
                                });
                            }
                        }
                        return 1;
                    }
                }
            }
            CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param)
        }))
        .unwrap_or_else(|_| CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param))
    }

    pub fn logical_key_to_vk(key: &str) -> Option<u32> {
        let bytes = key.as_bytes();
        if bytes.len() == 1 && bytes[0].is_ascii_uppercase() {
            return Some(bytes[0] as u32);
        }
        if bytes.len() == 4 && &bytes[..3] == b"Num" && bytes[3].is_ascii_digit() {
            return Some(bytes[3] as u32);
        }
        let vk = match key {
            "Escape" => 0x1B,
            "Enter" => 0x0D,
            "Tab" => 0x09,
            "Space" => 0x20,
            "Backspace" => 0x08,
            "Delete" => 0x2E,
            "Insert" => 0x2D,
            "Home" => 0x24,
            "End" => 0x23,
            "PageUp" => 0x21,
            "PageDown" => 0x22,
            "ArrowLeft" => 0x25,
            "ArrowUp" => 0x26,
            "ArrowRight" => 0x27,
            "ArrowDown" => 0x28,
            "F1" => 0x70,
            "F2" => 0x71,
            "F3" => 0x72,
            "F4" => 0x73,
            "F5" => 0x74,
            "F6" => 0x75,
            "F7" => 0x76,
            "F8" => 0x77,
            "F9" => 0x78,
            "F10" => 0x79,
            "F11" => 0x7A,
            "F12" => 0x7B,
            "Semicolon" => 0xBA,
            "Equals" => 0xBB,
            "Comma" => 0xBC,
            "Minus" => 0xBD,
            "Period" => 0xBE,
            "Slash" => 0xBF,
            "Backtick" => 0xC0,
            "OpenBracket" => 0xDB,
            "Backslash" => 0xDC,
            "CloseBracket" => 0xDD,
            "Quote" => 0xDE,
            _ => return None,
        };
        Some(vk)
    }

    pub fn start(
        hotkey: &DisconnectHotkey,
        on_trigger: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Option<DisconnectHotkeyGuard> {
        if !hotkey.is_valid() {
            return None;
        }
        set_configured(hotkey);
        let vk = logical_key_to_vk(&hotkey.key)?;
        let bits = hotkey.mod_bits();
        let display = hotkey.display_string();
        let cb_arc: Arc<dyn Fn() + Send + Sync + 'static> = Arc::from(on_trigger);
        let mut mods = MOD_NOREPEAT;
        if (bits & HOTKEY_MOD_CTRL) != 0 {
            mods |= MOD_CONTROL;
        }
        if (bits & HOTKEY_MOD_SHIFT) != 0 {
            mods |= MOD_SHIFT;
        }
        if (bits & HOTKEY_MOD_ALT) != 0 {
            mods |= MOD_ALT;
        }

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<(u32, std::thread::ThreadId, u64)>>(1);
        let handle = thread::Builder::new()
            .name("lanremote-win-hotkey".into())
            .spawn(move || unsafe {
                let mut msg: MSG = zeroed();
                // Ensure the thread message queue exists before returning thread id.
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                let registered = RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, mods, vk) != 0;
                let mut fallback_hook: *mut c_void = std::ptr::null_mut();
                if !registered {
                    eprintln!(
                        "[lanremote-win-hotkey] RegisterHotKey failed for {}, falling back to WH_KEYBOARD_LL",
                        display
                    );
                    *FALLBACK_HOTKEY_CB.lock() = Some(Arc::clone(&cb_arc));
                    let hinst = GetModuleHandleW(std::ptr::null());
                    fallback_hook = SetWindowsHookExW(WH_KEYBOARD_LL, fallback_kb_hook_proc, hinst, 0);
                    if fallback_hook.is_null() {
                        *FALLBACK_HOTKEY_CB.lock() = None;
                        let _ = ready_tx.send(None);
                        return;
                    }
                }
                let gen = ACTIVE_HOTKEY_GEN
                    .fetch_add(1, Ordering::SeqCst)
                    .wrapping_add(1);
                let tid = GetCurrentThreadId();
                FALLBACK_LAST_FIRE_MS.store(0, Ordering::SeqCst);
                ACTIVE_HOTKEY_VK.store(vk, Ordering::SeqCst);
                ACTIVE_HOTKEY_MODS.store(bits, Ordering::SeqCst);
                let _ = ready_tx.send(Some((tid, thread::current().id(), gen)));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    if msg.message == WM_HOTKEY && msg.w_param == HOTKEY_ID as usize {
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            cb_arc();
                        }));
                    }
                }
                if registered {
                    UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
                }
                if !fallback_hook.is_null() {
                    UnhookWindowsHookEx(fallback_hook);
                }
                if ACTIVE_HOTKEY_GEN.load(Ordering::SeqCst) == gen {
                    *FALLBACK_HOTKEY_CB.lock() = None;
                }
            })
            .ok()?;

        let Some((tid, rust_tid, gen)) = ready_rx.recv().ok().flatten() else {
            let _ = handle.join();
            return None;
        };
        Some(DisconnectHotkeyGuard::new(move || {
            if ACTIVE_HOTKEY_GEN.load(Ordering::SeqCst) == gen {
                ACTIVE_HOTKEY_VK.store(0, Ordering::SeqCst);
                ACTIVE_HOTKEY_MODS.store(0, Ordering::SeqCst);
                *FALLBACK_HOTKEY_CB.lock() = None;
            }
            unsafe {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
            if thread::current().id() != rust_tid {
                let _ = handle.join();
            }
        }))
    }
}

impl GamepadReader for WindowsPlatformBackend {
    fn poll(&self, index: u8) -> Option<GamepadState> {
        #[cfg(target_os = "windows")]
        {
            let mut st = ffi::LRWinGamepadState::default();
            let ok = unsafe { ffi::lr_win_gamepad_poll(index as i32, &mut st) };
            if ok {
                return Some(GamepadState {
                    index: st.index,
                    buttons: st.buttons,
                    left_trigger: st.left_trigger,
                    right_trigger: st.right_trigger,
                    left_stick_x: st.left_stick_x,
                    left_stick_y: st.left_stick_y,
                    right_stick_x: st.right_stick_x,
                    right_stick_y: st.right_stick_y,
                });
            }
            return None;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = index;
            None
        }
    }
}

impl VirtualGamepad for WindowsPlatformBackend {
    fn check_support(&self) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let mut err_buf = [0 as c_char; 512];
            let ok =
                unsafe { ffi::lr_win_vgamepad_check(err_buf.as_mut_ptr(), err_buf.len() as i32) };
            if ok {
                return Ok(());
            }
            return Err(c_char_buf_to_string(&err_buf));
        }
        #[cfg(not(target_os = "windows"))]
        Err("Windows 虚拟手柄 (ViGEmBus) 尚未编译".into())
    }
    fn update(&self, state: &GamepadState) -> Result<(), PlatformError> {
        #[cfg(target_os = "windows")]
        {
            let raw = ffi::LRWinGamepadState {
                index: state.index,
                buttons: state.buttons,
                left_trigger: state.left_trigger,
                right_trigger: state.right_trigger,
                left_stick_x: state.left_stick_x,
                left_stick_y: state.left_stick_y,
                right_stick_x: state.right_stick_x,
                right_stick_y: state.right_stick_y,
            };
            let ok = unsafe { ffi::lr_win_vgamepad_update(&raw) };
            if ok {
                return Ok(());
            }
            return Err(PlatformError::Gamepad("ViGEmBus update failed".into()));
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = state;
            Err(PlatformError::Unsupported("Windows ViGEmBus".into()))
        }
    }
    fn release_all(&self) {
        #[cfg(target_os = "windows")]
        unsafe {
            ffi::lr_win_vgamepad_release_all();
        }
    }
}

impl Drop for WindowsPlatformBackend {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            let _ = win_privacy::disable();
            unsafe {
                ffi::lr_win_restore_all_display_modes();
                ffi::lr_win_input_release_all();
                ffi::lr_win_vgamepad_release_all();
            }
        }
    }
}

#[cfg(target_os = "windows")]
mod win_clipboard {
    use super::clipboard_codec;
    use crate::traits::{ClipboardContent, PlatformError};
    use std::ffi::c_void;
    use std::thread;
    use std::time::Duration;

    const CF_UNICODETEXT: u32 = 13;
    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const GMEM_ZEROINIT: u32 = 0x0040;

    #[link(name = "user32")]
    extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
        fn OpenClipboard(hwnd_new_owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn GetClipboardData(u_format: u32) -> *mut c_void;
        fn SetClipboardData(u_format: u32, h_mem: *mut c_void) -> *mut c_void;
        fn RegisterClipboardFormatW(lpsz_format: *const u16) -> u32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
        fn GlobalLock(h_mem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(h_mem: *mut c_void) -> i32;
        fn GlobalSize(h_mem: *mut c_void) -> usize;
        fn GlobalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    struct ClipboardGuard;
    impl ClipboardGuard {
        fn open() -> Option<Self> {
            for _ in 0..5 {
                if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                    return Some(Self);
                }
                thread::sleep(Duration::from_millis(5));
            }
            None
        }
    }
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    fn png_format_id() -> u32 {
        let name: Vec<u16> = "PNG".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { RegisterClipboardFormatW(name.as_ptr()) }
    }

    const MAX_CLIPBOARD_BYTES: usize = 64 * 1024 * 1024;

    unsafe fn read_hglobal_bytes(handle: *mut c_void) -> Option<Vec<u8>> {
        if handle.is_null() {
            return None;
        }
        let sz = GlobalSize(handle);
        if sz == 0 || sz > MAX_CLIPBOARD_BYTES {
            return None;
        }
        let ptr = GlobalLock(handle) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, sz);
        let out = slice.to_vec();
        let _ = GlobalUnlock(handle);
        Some(out)
    }

    unsafe fn write_hglobal(fmt: u32, bytes: &[u8]) -> Result<(), PlatformError> {
        let hmem = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len());
        if hmem.is_null() {
            return Err(PlatformError::Clipboard("GlobalAlloc failed".into()));
        }
        let dst = GlobalLock(hmem) as *mut u8;
        if dst.is_null() {
            let _ = GlobalFree(hmem);
            return Err(PlatformError::Clipboard("GlobalLock failed".into()));
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(hmem);
        if SetClipboardData(fmt, hmem).is_null() {
            let _ = GlobalFree(hmem);
            return Err(PlatformError::Clipboard("SetClipboardData failed".into()));
        }
        Ok(())
    }

    pub fn change_count() -> u64 {
        unsafe { GetClipboardSequenceNumber() as u64 }
    }

    pub fn read() -> Result<Option<ClipboardContent>, PlatformError> {
        let Some(_guard) = ClipboardGuard::open() else {
            return Ok(None);
        };
        unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) != 0 {
                if let Some(raw) = read_hglobal_bytes(GetClipboardData(CF_HDROP)) {
                    if let Some(paths) = clipboard_codec::decode_dropfiles_utf16(&raw) {
                        if !paths.is_empty() {
                            return Ok(Some(ClipboardContent::Files(paths)));
                        }
                    }
                }
            }

            let png_fmt = png_format_id();
            if png_fmt != 0 && IsClipboardFormatAvailable(png_fmt) != 0 {
                if let Some(png_bytes) = read_hglobal_bytes(GetClipboardData(png_fmt)) {
                    if let Some((w, h)) = png_dimensions(&png_bytes) {
                        return Ok(Some(ClipboardContent::ImagePng {
                            width: w,
                            height: h,
                            png_bytes,
                        }));
                    }
                }
            }

            if IsClipboardFormatAvailable(CF_DIB) != 0 {
                if let Some(dib) = read_hglobal_bytes(GetClipboardData(CF_DIB)) {
                    if let Some((w, h, png_bytes)) = clipboard_codec::dib_to_png(&dib) {
                        return Ok(Some(ClipboardContent::ImagePng {
                            width: w,
                            height: h,
                            png_bytes,
                        }));
                    }
                }
            }

            if IsClipboardFormatAvailable(CF_UNICODETEXT) != 0 {
                if let Some(raw) = read_hglobal_bytes(GetClipboardData(CF_UNICODETEXT)) {
                    let mut units = Vec::with_capacity(raw.len() / 2);
                    for ch in raw.chunks_exact(2) {
                        let u = u16::from_le_bytes([ch[0], ch[1]]);
                        if u == 0 {
                            break;
                        }
                        units.push(u);
                    }
                    let text = String::from_utf16_lossy(&units);
                    return Ok(Some(ClipboardContent::Text(text)));
                }
            }
        }
        Ok(None)
    }

    fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
        let dec = png::Decoder::new(std::io::Cursor::new(bytes));
        let reader = dec.read_info().ok()?;
        let info = reader.info();
        Some((info.width, info.height))
    }

    pub fn write(content: &ClipboardContent) -> Result<(), PlatformError> {
        let Some(_guard) = ClipboardGuard::open() else {
            return Err(PlatformError::Clipboard("OpenClipboard failed".into()));
        };
        unsafe {
            if EmptyClipboard() == 0 {
                return Err(PlatformError::Clipboard("EmptyClipboard failed".into()));
            }
            match content {
                ClipboardContent::Text(text) => {
                    let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
                    for u in text.encode_utf16() {
                        bytes.extend_from_slice(&u.to_le_bytes());
                    }
                    bytes.extend_from_slice(&0u16.to_le_bytes());
                    write_hglobal(CF_UNICODETEXT, &bytes)?;
                }
                ClipboardContent::ImagePng { png_bytes, .. } => {
                    let png_fmt = png_format_id();
                    if png_fmt != 0 {
                        let _ = write_hglobal(png_fmt, png_bytes);
                    }
                    if let Some(dib) = clipboard_codec::png_to_dib(png_bytes) {
                        write_hglobal(CF_DIB, &dib)?;
                    }
                }
                ClipboardContent::Files(paths) => {
                    let payload = clipboard_codec::encode_dropfiles_utf16(paths);
                    write_hglobal(CF_HDROP, &payload)?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
const LR_WIN_CODEC_H264: u8 = 1;
#[cfg(target_os = "windows")]
const LR_WIN_CODEC_RAW_BGRA: u8 = 2;
#[cfg(target_os = "windows")]
const LR_WIN_CODEC_H265: u8 = 3;

#[cfg(target_os = "windows")]
struct CaptureCtx {
    on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    lz4_state: Mutex<(RgbaLz4Encoder, Vec<u8>)>,
}

#[cfg(target_os = "windows")]
extern "C" fn capture_packet_trampoline(
    ctx: *mut c_void,
    data: *const u8,
    len: usize,
    width: u32,
    height: u32,
    pts_us: u64,
    is_keyframe: bool,
    codec_id: u8,
) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = unsafe { &*(ctx as *const CaptureCtx) };
        let slice = unsafe { std::slice::from_raw_parts(data, len) };
        if codec_id == LR_WIN_CODEC_RAW_BGRA {
            let expected = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4);
            if expected == 0 || slice.len() < expected {
                return;
            }
            let pkt = {
                let mut guard = state.lz4_state.lock();
                let (ref mut enc, ref mut rgba_scratch) = *guard;
                fill_bgra_to_rgba_opaque(&slice[..expected], rgba_scratch);
                enc.encode_rgba(width, height, pts_us, rgba_scratch)
            };
            if let Ok(pkt) = pkt {
                (state.on_packet)(pkt);
            }
            return;
        }
        let codec = if codec_id == LR_WIN_CODEC_H265 {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        (state.on_packet)(EncodedPacket {
            width,
            height,
            pts_us,
            codec,
            is_keyframe,
            data: slice.to_vec(),
        });
    }));
}

#[cfg(target_os = "windows")]
pub struct WindowsCapturePipeline {
    handle: *mut ffi::LRWinCaptureSession,
    ctx: *mut CaptureCtx,
    codec: VideoCodec,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsCapturePipeline {}

#[cfg(target_os = "windows")]
impl WindowsCapturePipeline {
    #[allow(clippy::too_many_arguments)]
    fn start(
        display_id: u32,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        gpu_pref: GpuPreference,
        codec: VideoCodec,
        on_packet: Box<dyn Fn(EncodedPacket) + Send + Sync + 'static>,
    ) -> Result<Self, PlatformError> {
        let ctx = Box::into_raw(Box::new(CaptureCtx {
            on_packet,
            lz4_state: Mutex::new((RgbaLz4Encoder::new(), Vec::new())),
        }));
        let is_hevc = matches!(codec, VideoCodec::H265AnnexB);
        let handle = unsafe {
            ffi::lr_win_capture_start(
                display_id,
                width,
                height,
                fps,
                bitrate_kbps,
                gpu_pref_to_i32(gpu_pref),
                is_hevc,
                capture_packet_trampoline,
                ctx.cast(),
            )
        };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(ctx)) };
            return Err(PlatformError::Capture(
                "failed to start Windows DXGI/MF capture session".into(),
            ));
        }
        Ok(Self {
            handle,
            ctx,
            codec: if is_hevc {
                VideoCodec::H265AnnexB
            } else {
                VideoCodec::H264AnnexB
            },
        })
    }
}

#[cfg(target_os = "windows")]
impl CapturePipeline for WindowsCapturePipeline {
    fn codec(&self) -> VideoCodec {
        if !self.handle.is_null() {
            match unsafe { ffi::lr_win_capture_active_codec(self.handle) } {
                LR_WIN_CODEC_H265 => VideoCodec::H265AnnexB,
                LR_WIN_CODEC_RAW_BGRA => VideoCodec::RgbaLz4,
                LR_WIN_CODEC_H264 => VideoCodec::H264AnnexB,
                _ => self.codec,
            }
        } else {
            self.codec
        }
    }

    fn encoder_name(&self) -> &'static str {
        if self.handle.is_null() {
            return "MF H.264";
        }
        let ptr = unsafe { ffi::lr_win_capture_encoder_name(self.handle) };
        if ptr.is_null() {
            return "MF H.264";
        }
        let raw = unsafe { CStr::from_ptr(ptr).to_string_lossy() };
        match_static_codec_label(&raw, if raw.contains("H.265") { "MF HW H.265" } else { "MF HW H.264" })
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
        if !self.handle.is_null() {
            unsafe {
                let _ = ffi::lr_win_capture_reconfigure(
                    self.handle,
                    display_id,
                    width,
                    height,
                    fps,
                    bitrate_kbps,
                );
            }
        }
        Ok(())
    }

    fn request_keyframe(&mut self) {
        if !self.handle.is_null() {
            unsafe { ffi::lr_win_capture_request_keyframe(self.handle) };
        }
    }

    fn set_show_cursor(&mut self, show: bool) {
        if !self.handle.is_null() {
            unsafe { ffi::lr_win_capture_set_show_cursor(self.handle, show) };
        }
    }

    fn set_codec(&mut self, codec: VideoCodec) -> Result<(), PlatformError> {
        let want_hevc = matches!(codec, VideoCodec::H265AnnexB);
        if !self.handle.is_null() {
            unsafe {
                let _ = ffi::lr_win_capture_set_codec(self.handle, want_hevc);
            }
        }
        self.codec = if want_hevc {
            VideoCodec::H265AnnexB
        } else {
            VideoCodec::H264AnnexB
        };
        Ok(())
    }

    fn stop(&mut self) {
        let mut joined = true;
        if !self.handle.is_null() {
            joined = unsafe { ffi::lr_win_capture_stop(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if joined && !self.ctx.is_null() {
            unsafe { drop(Box::from_raw(self.ctx)) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsCapturePipeline {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(any(target_os = "windows", test))]
pub(crate) fn copy_plane_aligned(
    src: &[u8],
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
    dst: &mut Vec<u8>,
    dst_stride: usize,
) {
    let needed = dst_stride.saturating_mul(rows);
    if dst.len() != needed {
        dst.resize(needed, 0);
    }
    if src_stride == dst_stride {
        dst[..needed].copy_from_slice(&src[..needed]);
        return;
    }
    for r in 0..rows {
        let s_off = r * src_stride;
        let d_off = r * dst_stride;
        dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
    }
}

#[cfg(any(target_os = "windows", test))]
const NV12_POOL_CAP: usize = 3;

#[cfg(any(target_os = "windows", test))]
fn fill_nv12_from_pool(
    pool: &mut Vec<Arc<CpuNv12Frame>>,
    y_plane: &[u8],
    y_stride: u32,
    uv_plane: &[u8],
    uv_stride: u32,
    width: u32,
    height: u32,
) -> Option<Arc<CpuNv12Frame>> {
    if width == 0 || height == 0 {
        return None;
    }
    let uv_w_bytes = (width as usize).div_ceil(2).checked_mul(2)?;
    let uv_h = (height as usize).div_ceil(2);
    let y_src_s = y_stride as usize;
    let uv_src_s = uv_stride as usize;
    if y_src_s < width as usize || uv_src_s < uv_w_bytes {
        return None;
    }
    let y_src_needed = y_src_s.checked_mul(height as usize)?;
    let uv_src_needed = uv_src_s.checked_mul(uv_h)?;
    if y_plane.len() < y_src_needed || uv_plane.len() < uv_src_needed {
        return None;
    }

    // Match D3D12_TEXTURE_DATA_PITCH_ALIGNMENT (256) so wgpu DX12 uploads without repacking.
    let out_y_stride = (width as usize).checked_next_multiple_of(256)?;
    let out_uv_stride = uv_w_bytes.checked_next_multiple_of(256)?;
    let out_y_bytes = out_y_stride.checked_mul(height as usize)?;
    let out_uv_bytes = out_uv_stride.checked_mul(uv_h)?;
    let out_y_s_u32 = u32::try_from(out_y_stride).ok()?;
    let out_uv_s_u32 = u32::try_from(out_uv_stride).ok()?;

    if let Some(pos) = pool.iter().position(|slot| Arc::strong_count(slot) == 1) {
        let mut slot = pool.swap_remove(pos);
        if let Some(frame) = Arc::get_mut(&mut slot) {
            copy_plane_aligned(
                y_plane,
                y_src_s,
                width as usize,
                height as usize,
                &mut frame.y_plane,
                out_y_stride,
            );
            copy_plane_aligned(
                uv_plane,
                uv_src_s,
                uv_w_bytes,
                uv_h,
                &mut frame.uv_plane,
                out_uv_stride,
            );
            frame.y_stride = out_y_s_u32;
            frame.uv_stride = out_uv_s_u32;
            let ret = Arc::clone(&slot);
            pool.push(slot);
            return Some(ret);
        }
        // Unexpected concurrent clone: return slot untouched and allocate a fresh buffer.
        pool.push(slot);
    }

    let mut y_vec = Vec::with_capacity(out_y_bytes);
    copy_plane_aligned(y_plane, y_src_s, width as usize, height as usize, &mut y_vec, out_y_stride);
    let mut uv_vec = Vec::with_capacity(out_uv_bytes);
    copy_plane_aligned(uv_plane, uv_src_s, uv_w_bytes, uv_h, &mut uv_vec, out_uv_stride);
    let frame = Arc::new(CpuNv12Frame {
        y_plane: y_vec,
        uv_plane: uv_vec,
        y_stride: out_y_s_u32,
        uv_stride: out_uv_s_u32,
    });
    if pool.len() < NV12_POOL_CAP {
        pool.push(Arc::clone(&frame));
    }
    Some(frame)
}

#[cfg(target_os = "windows")]
struct DecoderCtx {
    codec: VideoCodec,
    latest: Option<DecodedFrame>,
    pool: Vec<Arc<CpuNv12Frame>>,
}

#[cfg(target_os = "windows")]
extern "C" fn decoder_nv12_trampoline(
    ctx: *mut c_void,
    y_plane: *const u8,
    y_stride: u32,
    uv_plane: *const u8,
    uv_stride: u32,
    width: u32,
    height: u32,
    pts_us: u64,
) {
    if ctx.is_null() || y_plane.is_null() || uv_plane.is_null() || width == 0 || height == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = unsafe { &mut *(ctx as *mut DecoderCtx) };
        let Some(y_bytes) = (y_stride as usize).checked_mul(height as usize) else {
            return;
        };
        let Some(uv_bytes) = (uv_stride as usize).checked_mul((height as usize).div_ceil(2)) else {
            return;
        };
        let y_src = unsafe { std::slice::from_raw_parts(y_plane, y_bytes) };
        let uv_src = unsafe { std::slice::from_raw_parts(uv_plane, uv_bytes) };
        let Some(nv12) = fill_nv12_from_pool(
            &mut state.pool,
            y_src,
            y_stride,
            uv_src,
            uv_stride,
            width,
            height,
        ) else {
            return;
        };
        state.latest = Some(DecodedFrame {
            width,
            height,
            pts_us,
            codec: state.codec,
            data: FramePixelData::CpuNv12(nv12),
        });
    }));
}

#[cfg(target_os = "windows")]
pub struct WindowsVideoDecoder {
    handle: *mut ffi::LRWinVideoDecoder,
    ctx: *mut DecoderCtx,
    codec: VideoCodec,
    gpu_pref: GpuPreference,
    fallback: RgbaLz4Decoder,
    failed: bool,
    last_logged_path: u32,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsVideoDecoder {}

#[cfg(target_os = "windows")]
impl WindowsVideoDecoder {
    fn new(codec: VideoCodec, gpu_pref: GpuPreference) -> Self {
        let ctx = Box::into_raw(Box::new(DecoderCtx {
            codec,
            latest: None,
            pool: Vec::with_capacity(NV12_POOL_CAP),
        }));
        // Defer Media Foundation creation until the first decode() so COM/D3D11
        // initializes on the worker thread rather than the caller thread.
        Self {
            handle: std::ptr::null_mut(),
            ctx,
            codec,
            gpu_pref,
            fallback: RgbaLz4Decoder::new(),
            failed: false,
            last_logged_path: 0,
        }
    }

    fn ensure_codec(&mut self, codec: VideoCodec) {
        if self.codec == codec && (!self.handle.is_null() || self.failed) {
            return;
        }
        if !self.handle.is_null() {
            unsafe { ffi::lr_win_decoder_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        self.codec = codec;
        unsafe { (*self.ctx).codec = codec };
        self.failed = false;
        if matches!(codec, VideoCodec::H264AnnexB | VideoCodec::H265AnnexB) {
            self.handle = unsafe {
                ffi::lr_win_decoder_create_nv12(
                    gpu_pref_to_i32(self.gpu_pref),
                    matches!(codec, VideoCodec::H265AnnexB),
                    decoder_nv12_trampoline,
                    self.ctx.cast(),
                )
            };
            if self.handle.is_null() {
                self.failed = true;
            } else {
                if std::env::var_os("LANREMOTE_VIDEO_STATS").is_some() {
                    let dptr = unsafe { ffi::lr_win_decoder_debug_info(self.handle) };
                    let info = if !dptr.is_null() {
                        unsafe { CStr::from_ptr(dptr).to_string_lossy().into_owned() }
                    } else {
                        String::new()
                    };
                    eprintln!(
                        "windows decoder opened: codec={:?} gpu_pref={:?} {}",
                        codec,
                        self.gpu_pref,
                        info
                    );
                }
                self.last_logged_path = 0;
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl VideoDecoder for WindowsVideoDecoder {
    fn decode(
        &mut self,
        codec: VideoCodec,
        width: u32,
        height: u32,
        pts_us: u64,
        data: &[u8],
    ) -> Result<Option<DecodedFrame>, PlatformError> {
        if codec == VideoCodec::RgbaLz4 {
            return self.fallback.decode(codec, width, height, pts_us, data);
        }
        self.ensure_codec(codec);
        if self.handle.is_null() {
            return Err(PlatformError::Codec("no Media Foundation decoder available".into()));
        }
        unsafe { (*self.ctx).latest = None };
        let ok = unsafe {
            ffi::lr_win_decoder_decode_annexb(self.handle, data.as_ptr(), data.len(), pts_us)
        };
        if !ok {
            return Err(PlatformError::Codec("MF decode_annexb failed".into()));
        }
        let frame = unsafe { (*self.ctx).latest.take() };
        if let Some(ref f) = frame {
            let emit_path = unsafe { ffi::lr_win_decoder_last_emit_path(self.handle) };
            if emit_path != 0 && emit_path != self.last_logged_path {
                self.last_logged_path = emit_path;
                let copy_us = unsafe { ffi::lr_win_decoder_last_copy_us(self.handle) };
                let (ys, uvs) = match &f.data {
                    FramePixelData::CpuNv12(n) => (n.y_stride, n.uv_stride),
                    _ => (0, 0),
                };
                let pname = match emit_path {
                    1 => "DXGI_STAGING",
                    2 => "LOCK2D",
                    3 => "LINEAR",
                    _ => "UNKNOWN",
                };
                if std::env::var_os("LANREMOTE_VIDEO_STATS").is_some() {
                    eprintln!(
                        "windows decoder first frame: path={} {}x{} y_stride={} uv_stride={} copy_map_us={}",
                        pname,
                        f.width,
                        f.height,
                        ys,
                        uvs,
                        copy_us
                    );
                }
            }
        }
        Ok(frame)
    }

    fn decoder_name(&self) -> &'static str {
        if self.handle.is_null() {
            return self.fallback.decoder_name();
        }
        let ptr = unsafe { ffi::lr_win_decoder_name(self.handle) };
        if ptr.is_null() {
            return "MF H.264";
        }
        let raw = unsafe { CStr::from_ptr(ptr).to_string_lossy() };
        match_static_codec_label(&raw, if raw.contains("H.265") { "MF HW H.265" } else { "MF HW H.264" })
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsVideoDecoder {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { ffi::lr_win_decoder_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if !self.ctx.is_null() {
            unsafe { drop(Box::from_raw(self.ctx)) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
struct AudioCapCtx {
    on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>,
}

#[cfg(target_os = "windows")]
extern "C" fn audio_packet_trampoline(ctx: *mut c_void, pcm: *const i16, frames: usize) {
    if ctx.is_null() || pcm.is_null() || frames == 0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = unsafe { &*(ctx as *const AudioCapCtx) };
        let Some(samples_len) = frames.checked_mul(2) else {
            return;
        };
        let samples = unsafe { std::slice::from_raw_parts(pcm, samples_len) };
        (state.on_pcm)(samples);
    }));
}

#[cfg(target_os = "windows")]
pub struct WindowsAudioCapture {
    handle: *mut ffi::LRWinAudioCapture,
    ctx: *mut AudioCapCtx,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsAudioCapture {}

#[cfg(target_os = "windows")]
impl WindowsAudioCapture {
    fn start(on_pcm: Box<dyn Fn(&[i16]) + Send + Sync + 'static>) -> Result<Self, PlatformError> {
        let ctx = Box::into_raw(Box::new(AudioCapCtx { on_pcm }));
        let handle = unsafe { ffi::lr_win_audio_capture_start(audio_packet_trampoline, ctx.cast()) };
        if handle.is_null() {
            unsafe { drop(Box::from_raw(ctx)) };
            return Err(PlatformError::Audio(
                "failed to start WASAPI loopback capture".into(),
            ));
        }
        Ok(Self { handle, ctx })
    }
}

#[cfg(target_os = "windows")]
impl AudioCapture for WindowsAudioCapture {
    fn stop(&mut self) {
        let mut joined = true;
        if !self.handle.is_null() {
            joined = unsafe { ffi::lr_win_audio_capture_stop(self.handle) };
            self.handle = std::ptr::null_mut();
        }
        if joined && !self.ctx.is_null() {
            unsafe { drop(Box::from_raw(self.ctx)) };
            self.ctx = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsAudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(target_os = "windows")]
pub struct WindowsAudioPlayer {
    handle: Mutex<*mut ffi::LRWinAudioPlayer>,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsAudioPlayer {}
#[cfg(target_os = "windows")]
unsafe impl Sync for WindowsAudioPlayer {}

#[cfg(target_os = "windows")]
impl WindowsAudioPlayer {
    fn create() -> Result<Self, PlatformError> {
        let handle = unsafe { ffi::lr_win_audio_player_create() };
        if handle.is_null() {
            return Err(PlatformError::Audio(
                "failed to create WASAPI audio player".into(),
            ));
        }
        Ok(Self {
            handle: Mutex::new(handle),
        })
    }
}

#[cfg(target_os = "windows")]
impl AudioPlayer for WindowsAudioPlayer {
    fn push_pcm(&self, pcm_i16: &[i16]) {
        let h = *self.handle.lock();
        if !h.is_null() {
            unsafe { ffi::lr_win_audio_player_push(h, pcm_i16.as_ptr(), pcm_i16.len()) };
        }
    }

    fn set_volume(&self, volume: f32) {
        let h = *self.handle.lock();
        if !h.is_null() {
            unsafe { ffi::lr_win_audio_player_set_volume(h, volume) };
        }
    }

    fn set_muted(&self, muted: bool) {
        let h = *self.handle.lock();
        if !h.is_null() {
            unsafe { ffi::lr_win_audio_player_set_muted(h, muted) };
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for WindowsAudioPlayer {
    fn drop(&mut self) {
        let mut guard = self.handle.lock();
        if !guard.is_null() {
            unsafe { ffi::lr_win_audio_player_destroy(*guard) };
            *guard = std::ptr::null_mut();
        }
    }
}

#[cfg(target_os = "windows")]
mod win_privacy {
    use crate::traits::{PlatformError, PrivacyStatus};
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, OnceLock};
    use std::thread::{self, JoinHandle};

    const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;
    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const LWA_ALPHA: u32 = 0x0000_0002;
    const SW_HIDE: i32 = 0;
    const SW_SHOWNOACTIVATE: i32 = 4;

    const WM_DESTROY: u32 = 0x0002;
    const WM_PAINT: u32 = 0x000F;
    const WM_CLOSE: u32 = 0x0010;
    const WM_QUIT: u32 = 0x0012;
    const WM_SETCURSOR: u32 = 0x0020;
    const WM_MOUSEACTIVATE: u32 = 0x0021;
    const WM_DISPLAYCHANGE: u32 = 0x007E;
    const WM_NCHITTEST: u32 = 0x0084;
    const WM_MOUSEMOVE: u32 = 0x0200;
    const WM_LBUTTONDOWN: u32 = 0x0201;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_MOUSELEAVE: u32 = 0x02A3;
    const HTTRANSPARENT: isize = -1;
    const MA_NOACTIVATE: isize = 3;
    const MA_NOACTIVATEANDEAT: isize = 4;
    const WM_PRIVACY_EMERGENCY_EXIT: u32 = 0x8001;
    const PM_NOREMOVE: u32 = 0x0000;
    const WH_KEYBOARD_LL: i32 = 13;
    const WH_MOUSE_LL: i32 = 14;
    const HC_ACTION: i32 = 0;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const SWP_FRAMECHANGED: u32 = 0x0020;
    const SWP_SHOWWINDOW: u32 = 0x0040;
    const HWND_TOPMOST: isize = -1;
    const LLMHF_INJECTED: u32 = 0x0000_0001;
    const LLKHF_INJECTED: u32 = 0x0000_0010;

    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;

    const TME_LEAVE: u32 = 0x0000_0002;
    const TRANSPARENT_BK: i32 = 1;
    const DT_CENTER: u32 = 0x0001;
    const DT_VCENTER: u32 = 0x0004;
    const DT_SINGLELINE: u32 = 0x0020;
    const PS_SOLID: i32 = 0;
    const FW_NORMAL: i32 = 400;
    const FW_MEDIUM: i32 = 500;
    const FW_SEMIBOLD: i32 = 600;
    const FW_BOLD: i32 = 700;
    const DEFAULT_CHARSET: u32 = 1;
    const CLEARTYPE_QUALITY: u32 = 5;
    const IDC_HAND: usize = 32649;

    const fn rgb(r: u8, g: u8, b: u8) -> u32 {
        (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
    }

    const COLOR_BACKDROP: u32 = rgb(0x0B, 0x0E, 0x14);
    const COLOR_CARD_BG: u32 = rgb(0x15, 0x1A, 0x24);
    const COLOR_BORDER: u32 = rgb(0x33, 0x41, 0x55);
    const COLOR_AMBER: u32 = rgb(0xF5, 0x9E, 0x0B);
    const COLOR_TITLE: u32 = rgb(0xF8, 0xFA, 0xFC);
    const COLOR_SUBTITLE: u32 = rgb(0xCB, 0xD5, 0xE1);
    const COLOR_PILL_BG: u32 = rgb(0x1E, 0x29, 0x3B);
    const COLOR_PILL_TEXT: u32 = rgb(0xE2, 0xE8, 0xF0);
    const COLOR_BTN_NORMAL: u32 = rgb(0xEF, 0x44, 0x44);
    const COLOR_BTN_HOVER: u32 = rgb(0xF8, 0x71, 0x71);
    const COLOR_BTN_BORDER: u32 = rgb(0xFC, 0xA5, 0xA5);
    const COLOR_WHITE: u32 = rgb(0xFF, 0xFF, 0xFF);

    use super::win32_common::{
        to_wide, DispatchMessageW, GetCurrentThreadId, GetMessageW, GetModuleHandleW,
        PeekMessageW, PostMessageW, PostThreadMessageW, TranslateMessage, MSG, POINT, RECT,
        WNDCLASSW,
    };

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct PAINTSTRUCT {
        hdc: *mut c_void,
        f_erase: i32,
        rc_paint: RECT,
        f_restore: i32,
        f_inc_update: i32,
        rgb_reserved: [u8; 32],
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct TRACKMOUSEEVENT {
        cb_size: u32,
        dw_flags: u32,
        hwnd_track: *mut c_void,
        dw_hover_time: u32,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct KBDLLHOOKSTRUCT {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct MSLLHOOKSTRUCT {
        pt: POINT,
        mouse_data: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    type HookProc = unsafe extern "system" fn(i32, usize, isize) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WNDCLASSW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn ShowWindowAsync(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn UpdateWindow(hwnd: *mut c_void) -> i32;
        fn InvalidateRect(hwnd: *mut c_void, lp_rect: *const RECT, b_erase: i32) -> i32;
        fn BeginPaint(hwnd: *mut c_void, lp_paint: *mut PAINTSTRUCT) -> *mut c_void;
        fn EndPaint(hwnd: *mut c_void, lp_paint: *const PAINTSTRUCT) -> i32;
        fn GetSystemMetrics(n_index: i32) -> i32;
        fn SetWindowDisplayAffinity(hwnd: *mut c_void, dw_affinity: u32) -> i32;
        fn SetLayeredWindowAttributes(
            hwnd: *mut c_void,
            cr_key: u32,
            b_alpha: u8,
            dw_flags: u32,
        ) -> i32;
        fn TrackMouseEvent(lp_event_track: *mut TRACKMOUSEEVENT) -> i32;
        fn DrawTextW(
            hdc: *mut c_void,
            lpch_text: *const u16,
            cch_text: i32,
            lprc: *mut RECT,
            format: u32,
        ) -> i32;
        fn FillRect(hdc: *mut c_void, lprc: *const RECT, hbr: *mut c_void) -> i32;
        fn LoadCursorW(h_instance: *mut c_void, lp_cursor_name: *const u16) -> *mut c_void;
        fn SetCursor(h_cursor: *mut c_void) -> *mut c_void;
        fn SetWindowPos(
            hwnd: *mut c_void,
            hwnd_insert_after: *mut c_void,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            u_flags: u32,
        ) -> i32;
        fn GetWindowRect(hwnd: *mut c_void, lp_rect: *mut RECT) -> i32;
        fn SetWindowsHookExW(
            id_hook: i32,
            lpfn: HookProc,
            hmod: *mut c_void,
            dw_thread_id: u32,
        ) -> *mut c_void;
        fn UnhookWindowsHookEx(hhk: *mut c_void) -> i32;
        fn CallNextHookEx(hhk: *mut c_void, n_code: i32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageExtraInfo() -> usize;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> *mut c_void;
        fn CreatePen(i_style: i32, c_width: i32, color: u32) -> *mut c_void;
        fn RoundRect(
            hdc: *mut c_void,
            left: i32,
            top: i32,
            right: i32,
            bottom: i32,
            width: i32,
            height: i32,
        ) -> i32;
        fn Ellipse(hdc: *mut c_void, left: i32, top: i32, right: i32, bottom: i32) -> i32;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
        fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
        fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
        fn CreateFontW(
            c_height: i32,
            c_width: i32,
            c_escapement: i32,
            c_orientation: i32,
            c_weight: i32,
            b_italic: u32,
            b_underline: u32,
            b_strike_out: u32,
            i_char_set: u32,
            i_out_precision: u32,
            i_clip_precision: u32,
            i_quality: u32,
            i_pitch_and_family: u32,
            psz_face_name: *const u16,
        ) -> *mut c_void;
    }

    struct WinPrivacyState {
        active: bool,
        brightness_dimmed: bool,
        local_input_blocked: bool,
        thread_id: u32,
        thread: Option<JoinHandle<()>>,
        curtain_hwnd: isize,
        button_hwnd: isize,
    }

    static PRIVACY_OP_LOCK: Mutex<()> = Mutex::new(());
    static PRIVACY_STATE: Mutex<WinPrivacyState> = Mutex::new(WinPrivacyState {
        active: false,
        brightness_dimmed: false,
        local_input_blocked: false,
        thread_id: 0,
        thread: None,
        curtain_hwnd: 0,
        button_hwnd: 0,
    });
    static EMERGENCY_EXIT_CB: Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>> =
        Mutex::new(None);
    static HOTKEY_LABEL: OnceLock<Mutex<String>> = OnceLock::new();
    static BTN_HOVERED: AtomicBool = AtomicBool::new(false);
    static BTN_LOCAL_DOWN: AtomicBool = AtomicBool::new(false);
    static BTN_CLICK_THROUGH: AtomicBool = AtomicBool::new(false);
    static PRIVACY_MODE: AtomicI32 = AtomicI32::new(0);
    static PRIVACY_DISPLAY_ID: AtomicI32 = AtomicI32::new(0);
    static CURTAIN_HWND_ATOMIC: AtomicIsize = AtomicIsize::new(0);
    static BUTTON_HWND_ATOMIC: AtomicIsize = AtomicIsize::new(0);
    static KB_HOOK_ATOMIC: AtomicIsize = AtomicIsize::new(0);
    static MOUSE_HOOK_ATOMIC: AtomicIsize = AtomicIsize::new(0);
    static PRIVACY_EXIT_LAST_FIRE_MS: AtomicU64 = AtomicU64::new(0);

    fn trigger_emergency_exit() {
        let cb = EMERGENCY_EXIT_CB.lock().take();
        thread::spawn(move || {
            let _ = disable();
            if let Some(f) = cb {
                f();
            }
        });
    }

    unsafe fn target_monitor_rect(display_id: u32) -> (i32, i32, i32, i32) {
        let mut l = 0i32;
        let mut t = 0i32;
        let mut r = 0i32;
        let mut b = 0i32;
        if super::ffi::lr_win_get_display_rect(display_id, &mut l, &mut t, &mut r, &mut b)
            && r > l
            && b > t
        {
            return (l, t, r - l, b - t);
        }
        (0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    }

    unsafe extern "system" fn ll_keyboard_proc(code: i32, w_param: usize, l_param: isize) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if code == HC_ACTION && l_param != 0 {
                let kb = &*(l_param as *const KBDLLHOOKSTRUCT);
                // Allow synthetic remote input injected via SendInput (compare 32-bit truncated tag
                // AND injected flag because Windows kernel truncates ExtraInformation to ULONG).
                let is_remote = (kb.flags & LLKHF_INJECTED) != 0
                    && (kb.dw_extra_info as u32) == (super::LR_WIN_INPUT_EXTRA_MAGIC as u32);
                if is_remote {
                    return CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param);
                }
                // Handle active/configured global disconnect hotkey directly so host user can always exit.
                let (hk_vk, hk_mods) = super::win_hotkey::effective_hotkey();
                if hk_vk != 0
                    && kb.vk_code == hk_vk
                    && super::win_hotkey::modifiers_match(hk_mods, kb.flags)
                {
                    if (w_param == 0x0100 /* WM_KEYDOWN */ || w_param == 0x0104 /* WM_SYSKEYDOWN */)
                        && super::win_hotkey::debounce_hotkey_fire(&PRIVACY_EXIT_LAST_FIRE_MS, 250)
                    {
                        let c_hwnd = CURTAIN_HWND_ATOMIC.load(Ordering::SeqCst);
                        if c_hwnd != 0 {
                            let _ = PostMessageW(
                                c_hwnd as *mut c_void,
                                WM_PRIVACY_EMERGENCY_EXIT,
                                0,
                                0,
                            );
                        } else {
                            trigger_emergency_exit();
                        }
                    }
                    return 1;
                }
                // Allow modifier keys themselves so global hotkey combinations register cleanly.
                if matches!(kb.vk_code, 0x10 | 0x11 | 0x12 | 0xA0..=0xA5) {
                    return CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param);
                }
                return 1;
            }
            CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param)
        }))
        .unwrap_or_else(|_| CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param))
    }

    unsafe extern "system" fn ll_mouse_proc(code: i32, w_param: usize, l_param: isize) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if code == HC_ACTION && l_param != 0 {
                let ms = &*(l_param as *const MSLLHOOKSTRUCT);
                // Allow synthetic remote input injected via SendInput (compare 32-bit truncated tag
                // AND injected flag because Windows kernel truncates ExtraInformation to ULONG).
                let is_remote = (ms.flags & LLMHF_INJECTED) != 0
                    && (ms.dw_extra_info as u32) == (super::LR_WIN_INPUT_EXTRA_MAGIC as u32);
                if is_remote {
                    return CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param);
                }
                // In Hint mode, allow local cursor hover and clicks on the "Exit Control" button.
                if PRIVACY_MODE.load(Ordering::SeqCst) == 0 {
                    let b_hwnd = BUTTON_HWND_ATOMIC.load(Ordering::SeqCst);
                    let mut in_btn = false;
                    if b_hwnd != 0 {
                        let mut rc = RECT {
                            left: 0,
                            top: 0,
                            right: 0,
                            bottom: 0,
                        };
                        if GetWindowRect(b_hwnd as *mut c_void, &mut rc) != 0
                            && ms.pt.x >= rc.left
                            && ms.pt.x < rc.right
                            && ms.pt.y >= rc.top
                            && ms.pt.y < rc.bottom
                        {
                            in_btn = true;
                        }
                    }
                    if BTN_CLICK_THROUGH.load(Ordering::SeqCst) {
                        match w_param as u32 {
                            WM_MOUSEMOVE => {
                                if BTN_HOVERED.swap(in_btn, Ordering::SeqCst) != in_btn
                                    && b_hwnd != 0
                                {
                                    InvalidateRect(b_hwnd as *mut c_void, std::ptr::null(), 0);
                                }
                                return CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param);
                            }
                            WM_LBUTTONDOWN => {
                                if in_btn {
                                    BTN_LOCAL_DOWN.store(true, Ordering::SeqCst);
                                }
                                return 1;
                            }
                            WM_LBUTTONUP => {
                                if BTN_LOCAL_DOWN.swap(false, Ordering::SeqCst) && in_btn {
                                    if b_hwnd != 0 {
                                        let _ = PostMessageW(
                                            b_hwnd as *mut c_void,
                                            WM_PRIVACY_EMERGENCY_EXIT,
                                            0,
                                            0,
                                        );
                                    } else {
                                        trigger_emergency_exit();
                                    }
                                }
                                return 1;
                            }
                            _ => return 1,
                        }
                    }
                    if w_param == WM_MOUSEMOVE as usize || in_btn {
                        return CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param);
                    }
                }
                return 1;
            }
            CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param)
        }))
        .unwrap_or_else(|_| CallNextHookEx(std::ptr::null_mut(), code, w_param, l_param))
    }

    fn hotkey_label_lock() -> &'static Mutex<String> {
        HOTKEY_LABEL.get_or_init(|| Mutex::new("Ctrl + Shift + Alt + Esc".to_string()))
    }

    unsafe fn draw_round_box(
        hdc: *mut c_void,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        radius: i32,
        fill_color: u32,
        border_color: u32,
    ) {
        let brush = CreateSolidBrush(fill_color);
        let pen = CreatePen(PS_SOLID, 1, border_color);
        let old_brush = SelectObject(hdc, brush);
        let old_pen = SelectObject(hdc, pen);
        RoundRect(hdc, left, top, right, bottom, radius * 2, radius * 2);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);
        DeleteObject(brush);
        DeleteObject(pen);
    }

    unsafe fn draw_label(
        hdc: *mut c_void,
        text: &str,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        height_px: i32,
        weight: i32,
        color: u32,
    ) {
        let face = to_wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -height_px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            0,
            0,
            CLEARTYPE_QUALITY,
            0,
            face.as_ptr(),
        );
        let old_font = if !font.is_null() {
            SelectObject(hdc, font)
        } else {
            std::ptr::null_mut()
        };
        SetBkMode(hdc, TRANSPARENT_BK);
        SetTextColor(hdc, color);
        let wide = to_wide(text);
        let mut rc = RECT {
            left,
            top,
            right,
            bottom,
        };
        DrawTextW(
            hdc,
            wide.as_ptr(),
            -1,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !font.is_null() {
            SelectObject(hdc, old_font);
            DeleteObject(font);
        }
    }

    unsafe extern "system" fn curtain_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
            WM_NCHITTEST => HTTRANSPARENT,
            WM_MOUSEACTIVATE => MA_NOACTIVATEANDEAT,
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let w = ps.rc_paint.right.max(GetSystemMetrics(SM_CXSCREEN));
                let h = ps.rc_paint.bottom.max(GetSystemMetrics(SM_CYSCREEN));
                if PRIVACY_MODE.load(Ordering::SeqCst) == 1 {
                    let black = CreateSolidBrush(rgb(0, 0, 0));
                    let full_rc = RECT {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    };
                    FillRect(hdc, &full_rc, black);
                    DeleteObject(black);
                    EndPaint(hwnd, &ps);
                    return 0;
                }
                let full_bg = CreateSolidBrush(COLOR_BACKDROP);
                let full_rc = RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                };
                FillRect(hdc, &full_rc, full_bg);
                DeleteObject(full_bg);

                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let did = PRIVACY_DISPLAY_ID.load(Ordering::SeqCst).max(0) as u32;
                let (ml, mt, mw, mh) = target_monitor_rect(did);

                let card_w = 460;
                let card_h = 250;
                let card_x = (ml - vx) + (mw - card_w) / 2;
                let card_y = (mt - vy) + (mh - card_h) / 2;
                draw_round_box(
                    hdc,
                    card_x,
                    card_y,
                    card_x + card_w,
                    card_y + card_h,
                    18,
                    COLOR_CARD_BG,
                    COLOR_BORDER,
                );

                // Amber status dot (10x10)
                let dot_brush = CreateSolidBrush(COLOR_AMBER);
                let dot_pen = CreatePen(PS_SOLID, 1, COLOR_AMBER);
                let old_b = SelectObject(hdc, dot_brush);
                let old_p = SelectObject(hdc, dot_pen);
                let dot_cx = card_x + card_w / 2;
                let dot_cy = card_y + 31;
                Ellipse(hdc, dot_cx - 5, dot_cy - 5, dot_cx + 5, dot_cy + 5);
                SelectObject(hdc, old_b);
                SelectObject(hdc, old_p);
                DeleteObject(dot_brush);
                DeleteObject(dot_pen);

                draw_label(
                    hdc,
                    "正在被远程控制",
                    card_x + 20,
                    card_y + 46,
                    card_x + card_w - 20,
                    card_y + 80,
                    24,
                    FW_SEMIBOLD,
                    COLOR_TITLE,
                );
                draw_label(
                    hdc,
                    "隐私黑屏已开启 · 远端无法看到此遮罩",
                    card_x + 20,
                    card_y + 86,
                    card_x + card_w - 20,
                    card_y + 108,
                    14,
                    FW_NORMAL,
                    COLOR_SUBTITLE,
                );

                let pill_w = 360;
                let pill_h = 30;
                let pill_x = card_x + (card_w - pill_w) / 2;
                let pill_y = card_y + 120;
                draw_round_box(
                    hdc,
                    pill_x,
                    pill_y,
                    pill_x + pill_w,
                    pill_y + pill_h,
                    8,
                    COLOR_PILL_BG,
                    COLOR_BORDER,
                );
                let label = hotkey_label_lock().lock().clone();
                let shortcut_text = format!("快捷键：{label}");
                draw_label(
                    hdc,
                    &shortcut_text,
                    pill_x + 8,
                    pill_y,
                    pill_x + pill_w - 8,
                    pill_y + pill_h,
                    13,
                    FW_MEDIUM,
                    COLOR_PILL_TEXT,
                );

                EndPaint(hwnd, &ps);
                0
            }
            WM_DISPLAYCHANGE => {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(GetSystemMetrics(SM_CXSCREEN));
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(GetSystemMetrics(SM_CYSCREEN));
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    vx,
                    vy,
                    vw,
                    vh,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
                let b_hwnd = BUTTON_HWND_ATOMIC.load(Ordering::SeqCst);
                if b_hwnd != 0 {
                    let did = PRIVACY_DISPLAY_ID.load(Ordering::SeqCst).max(0) as u32;
                    let (ml, mt, mw, mh) = target_monitor_rect(did);
                    let btn_w = 196;
                    let btn_h = 46;
                    let btn_x = ml + (mw - btn_w) / 2;
                    let btn_y = mt + (mh - 250) / 2 + 250 - 26 - btn_h;
                    SetWindowPos(
                        b_hwnd as *mut c_void,
                        std::ptr::null_mut(),
                        btn_x,
                        btn_y,
                        btn_w,
                        btn_h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }))
        .unwrap_or(0)
    }

    unsafe extern "system" fn button_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
            WM_NCHITTEST => {
                if BTN_CLICK_THROUGH.load(Ordering::SeqCst) {
                    return HTTRANSPARENT;
                }
                DefWindowProcW(hwnd, msg, w_param, l_param)
            }
            WM_MOUSEACTIVATE => MA_NOACTIVATE,
            WM_PRIVACY_EMERGENCY_EXIT => {
                trigger_emergency_exit();
                0
            }
            WM_SETCURSOR => {
                let cursor = LoadCursorW(std::ptr::null_mut(), IDC_HAND as *const u16);
                if !cursor.is_null() {
                    SetCursor(cursor);
                }
                1
            }
            WM_MOUSEMOVE => {
                if !BTN_HOVERED.swap(true, Ordering::SeqCst) {
                    let mut tme = TRACKMOUSEEVENT {
                        cb_size: size_of::<TRACKMOUSEEVENT>() as u32,
                        dw_flags: TME_LEAVE,
                        hwnd_track: hwnd,
                        dw_hover_time: 0,
                    };
                    TrackMouseEvent(&mut tme);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_MOUSELEAVE => {
                if BTN_HOVERED.swap(false, Ordering::SeqCst) {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                0
            }
            WM_LBUTTONDOWN => {
                // Ignore synthetic remote clicks so only the local user can exit privacy mode.
                if (GetMessageExtraInfo() as u32) == (super::LR_WIN_INPUT_EXTRA_MAGIC as u32) {
                    return 0;
                }
                BTN_LOCAL_DOWN.store(true, Ordering::SeqCst);
                0
            }
            WM_LBUTTONUP => {
                if (GetMessageExtraInfo() as u32) == (super::LR_WIN_INPUT_EXTRA_MAGIC as u32) {
                    BTN_LOCAL_DOWN.store(false, Ordering::SeqCst);
                    return 0;
                }
                if !BTN_LOCAL_DOWN.swap(false, Ordering::SeqCst) {
                    return 0;
                }
                trigger_emergency_exit();
                0
            }
            WM_PAINT => {
                let mut ps: PAINTSTRUCT = zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                let fill = if BTN_HOVERED.load(Ordering::SeqCst) {
                    COLOR_BTN_HOVER
                } else {
                    COLOR_BTN_NORMAL
                };
                draw_round_box(hdc, 0, 0, 196, 46, 23, fill, COLOR_BTN_BORDER);
                draw_label(hdc, "退出被控", 0, 0, 196, 46, 16, FW_BOLD, COLOR_WHITE);
                EndPaint(hwnd, &ps);
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }))
        .unwrap_or(0)
    }

    pub fn set_hotkey_label(label: &str) {
        let mut slot = hotkey_label_lock().lock();
        slot.clear();
        slot.push_str(if label.is_empty() {
            "Ctrl + Shift + Alt + Esc"
        } else {
            label
        });
        drop(slot);
        let hwnd = CURTAIN_HWND_ATOMIC.load(Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                InvalidateRect(hwnd as *mut c_void, std::ptr::null(), 0);
            }
        }
    }

    pub fn set_mode(mode: i32) {
        let normalized = if mode == 1 { 1 } else { 0 };
        let prev = PRIVACY_MODE.swap(normalized, Ordering::SeqCst);
        if prev == normalized {
            return;
        }
        if normalized == 1 {
            BTN_LOCAL_DOWN.store(false, Ordering::SeqCst);
            BTN_HOVERED.store(false, Ordering::SeqCst);
        }
        let c_hwnd = CURTAIN_HWND_ATOMIC.load(Ordering::SeqCst);
        if c_hwnd != 0 {
            unsafe {
                InvalidateRect(c_hwnd as *mut c_void, std::ptr::null(), 0);
            }
        }
        let b_hwnd = BUTTON_HWND_ATOMIC.load(Ordering::SeqCst);
        if b_hwnd != 0 {
            unsafe {
                ShowWindowAsync(
                    b_hwnd as *mut c_void,
                    if normalized == 1 {
                        SW_HIDE
                    } else {
                        SW_SHOWNOACTIVATE
                    },
                );
            }
        }
        // Offload backlight adjustment off the UI thread and adjust already-saved handles/WMI
        // instances without restoring/re-sampling original brightness values.
        if c_hwnd != 0 {
            let _ = thread::Builder::new()
                .name("lanremote-win-bright".into())
                .spawn(move || {
                    let _op_guard = PRIVACY_OP_LOCK.lock();
                    if CURTAIN_HWND_ATOMIC.load(Ordering::SeqCst) == 0 {
                        return;
                    }
                    let full_black = PRIVACY_MODE.load(Ordering::SeqCst) == 1;
                    let dimmed = unsafe { super::ffi::lr_win_privacy_update_brightness(full_black) };
                    PRIVACY_STATE.lock().brightness_dimmed = dimmed;
                });
        }
    }

    pub fn enable(
        display_id: u32,
        block_local_input: bool,
        on_emergency_exit: Box<dyn Fn() + Send + Sync + 'static>,
    ) -> Result<PrivacyStatus, PlatformError> {
        let _op_guard = PRIVACY_OP_LOCK.lock();
        let _ = disable_locked();
        *EMERGENCY_EXIT_CB.lock() = Some(Arc::from(on_emergency_exit));
        PRIVACY_EXIT_LAST_FIRE_MS.store(0, Ordering::SeqCst);
        BTN_HOVERED.store(false, Ordering::SeqCst);
        PRIVACY_DISPLAY_ID.store(display_id as i32, Ordering::SeqCst);

        let full_black = PRIVACY_MODE.load(Ordering::SeqCst) == 1;
        let brightness_dimmed =
            unsafe { super::ffi::lr_win_privacy_dim_brightness(display_id, full_black) };

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<(u32, isize, isize, bool)>>(1);
        let handle = thread::Builder::new()
            .name("lanremote-win-privacy".into())
            .spawn(move || unsafe {
                super::ffi::lr_win_init_dpi_awareness();
                let mut msg: MSG = zeroed();
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);

                let hinst = GetModuleHandleW(std::ptr::null());

                // Install low-level hooks before creating the exit button so we know whether
                // button_hwnd can be made click-through for remote input while local clicks are
                // hit-tested inside ll_mouse_proc.
                let mut kb_hook = std::ptr::null_mut();
                let mut mouse_hook = std::ptr::null_mut();
                if block_local_input {
                    kb_hook = SetWindowsHookExW(WH_KEYBOARD_LL, ll_keyboard_proc, hinst, 0);
                    mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, ll_mouse_proc, hinst, 0);
                    KB_HOOK_ATOMIC.store(kb_hook as isize, Ordering::SeqCst);
                    MOUSE_HOOK_ATOMIC.store(mouse_hook as isize, Ordering::SeqCst);
                }
                let input_blocked = !kb_hook.is_null() || !mouse_hook.is_null();
                let btn_click_through = block_local_input && !mouse_hook.is_null();
                BTN_CLICK_THROUGH.store(btn_click_through, Ordering::SeqCst);

                let curtain_cls = to_wide("LANRemotePrivacyCurtain");
                let button_cls = to_wide("LANRemotePrivacyExitBtn");

                let wc_curtain = WNDCLASSW {
                    style: 0,
                    lpfn_wnd_proc: Some(curtain_wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: std::ptr::null_mut(),
                    h_cursor: std::ptr::null_mut(),
                    hbr_background: std::ptr::null_mut(),
                    lpsz_menu_name: std::ptr::null(),
                    lpsz_class_name: curtain_cls.as_ptr(),
                };
                let wc_btn = WNDCLASSW {
                    style: 0,
                    lpfn_wnd_proc: Some(button_wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: std::ptr::null_mut(),
                    h_cursor: std::ptr::null_mut(),
                    hbr_background: std::ptr::null_mut(),
                    lpsz_menu_name: std::ptr::null(),
                    lpsz_class_name: button_cls.as_ptr(),
                };
                let _ = RegisterClassW(&wc_curtain);
                let _ = RegisterClassW(&wc_btn);

                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(GetSystemMetrics(SM_CXSCREEN));
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(GetSystemMetrics(SM_CYSCREEN));

                let empty_title = to_wide("");
                let curtain_hwnd = CreateWindowExW(
                    WS_EX_TOPMOST
                        | WS_EX_TOOLWINDOW
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT
                        | WS_EX_NOACTIVATE,
                    curtain_cls.as_ptr(),
                    empty_title.as_ptr(),
                    WS_POPUP,
                    vx,
                    vy,
                    vw,
                    vh,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null_mut(),
                );
                if curtain_hwnd.is_null() {
                    if !kb_hook.is_null() {
                        UnhookWindowsHookEx(kb_hook);
                    }
                    if !mouse_hook.is_null() {
                        UnhookWindowsHookEx(mouse_hook);
                    }
                    KB_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                    MOUSE_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                    BTN_CLICK_THROUGH.store(false, Ordering::SeqCst);
                    let _ = ready_tx.send(None);
                    return;
                }
                SetLayeredWindowAttributes(curtain_hwnd, 0, 255, LWA_ALPHA);
                if SetWindowDisplayAffinity(curtain_hwnd, WDA_EXCLUDEFROMCAPTURE) == 0 {
                    DestroyWindow(curtain_hwnd);
                    if !kb_hook.is_null() {
                        UnhookWindowsHookEx(kb_hook);
                    }
                    if !mouse_hook.is_null() {
                        UnhookWindowsHookEx(mouse_hook);
                    }
                    KB_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                    MOUSE_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                    BTN_CLICK_THROUGH.store(false, Ordering::SeqCst);
                    let _ = ready_tx.send(None);
                    return;
                }
                SetWindowPos(
                    curtain_hwnd,
                    HWND_TOPMOST as *mut c_void,
                    vx,
                    vy,
                    vw,
                    vh,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
                );
                UpdateWindow(curtain_hwnd);

                let (ml, mt, mw, mh) = target_monitor_rect(display_id);
                let btn_w = 196;
                let btn_h = 46;
                let btn_x = ml + (mw - btn_w) / 2;
                let btn_y = mt + (mh - 250) / 2 + 250 - 26 - btn_h;
                let mut btn_ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
                if btn_click_through {
                    btn_ex |= WS_EX_LAYERED | WS_EX_TRANSPARENT;
                }
                let button_hwnd = CreateWindowExW(
                    btn_ex,
                    button_cls.as_ptr(),
                    empty_title.as_ptr(),
                    WS_POPUP,
                    btn_x,
                    btn_y,
                    btn_w,
                    btn_h,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null_mut(),
                );
                if !button_hwnd.is_null() {
                    if btn_click_through {
                        SetLayeredWindowAttributes(button_hwnd, 0, 255, LWA_ALPHA);
                    }
                    SetWindowDisplayAffinity(button_hwnd, WDA_EXCLUDEFROMCAPTURE);
                    if PRIVACY_MODE.load(Ordering::SeqCst) == 0 {
                        SetWindowPos(
                            button_hwnd,
                            HWND_TOPMOST as *mut c_void,
                            btn_x,
                            btn_y,
                            btn_w,
                            btn_h,
                            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
                        );
                        UpdateWindow(button_hwnd);
                    }
                }

                CURTAIN_HWND_ATOMIC.store(curtain_hwnd as isize, Ordering::SeqCst);
                BUTTON_HWND_ATOMIC.store(button_hwnd as isize, Ordering::SeqCst);
                let tid = GetCurrentThreadId();
                let _ = ready_tx.send(Some((
                    tid,
                    curtain_hwnd as isize,
                    button_hwnd as isize,
                    input_blocked,
                )));

                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if !kb_hook.is_null() {
                    UnhookWindowsHookEx(kb_hook);
                }
                if !mouse_hook.is_null() {
                    UnhookWindowsHookEx(mouse_hook);
                }
                KB_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                MOUSE_HOOK_ATOMIC.store(0, Ordering::SeqCst);
                CURTAIN_HWND_ATOMIC.store(0, Ordering::SeqCst);
                BUTTON_HWND_ATOMIC.store(0, Ordering::SeqCst);
                BTN_HOVERED.store(false, Ordering::SeqCst);
                BTN_LOCAL_DOWN.store(false, Ordering::SeqCst);
                BTN_CLICK_THROUGH.store(false, Ordering::SeqCst);
            })
            .map_err(|e| PlatformError::Privacy(format!("failed to spawn privacy thread: {e}")))?;

        let Some((tid, c_hwnd, b_hwnd, input_blocked)) = ready_rx.recv().ok().flatten() else {
            let _ = handle.join();
            *EMERGENCY_EXIT_CB.lock() = None;
            unsafe {
                super::ffi::lr_win_privacy_restore_brightness();
            }
            return Err(PlatformError::Privacy(
                "failed to create Windows privacy curtain".into(),
            ));
        };

        let mut st = PRIVACY_STATE.lock();
        st.active = true;
        st.brightness_dimmed = brightness_dimmed;
        st.local_input_blocked = input_blocked;
        st.thread_id = tid;
        st.thread = Some(handle);
        st.curtain_hwnd = c_hwnd;
        st.button_hwnd = b_hwnd;
        Ok(PrivacyStatus {
            active: true,
            brightness_dimmed,
            curtain_active: true,
            local_input_blocked: input_blocked,
        })
    }

    pub fn disable() -> PrivacyStatus {
        let _op_guard = PRIVACY_OP_LOCK.lock();
        disable_locked()
    }

    fn disable_locked() -> PrivacyStatus {
        let (tid, c_hwnd, b_hwnd, handle) = {
            let mut st = PRIVACY_STATE.lock();
            st.active = false;
            st.brightness_dimmed = false;
            st.local_input_blocked = false;
            let tid = st.thread_id;
            let c = st.curtain_hwnd;
            let b = st.button_hwnd;
            st.thread_id = 0;
            st.curtain_hwnd = 0;
            st.button_hwnd = 0;
            (tid, c, b, st.thread.take())
        };
        *EMERGENCY_EXIT_CB.lock() = None;
        CURTAIN_HWND_ATOMIC.store(0, Ordering::SeqCst);
        BUTTON_HWND_ATOMIC.store(0, Ordering::SeqCst);
        BTN_HOVERED.store(false, Ordering::SeqCst);
        BTN_LOCAL_DOWN.store(false, Ordering::SeqCst);
        BTN_CLICK_THROUGH.store(false, Ordering::SeqCst);

        unsafe {
            if b_hwnd != 0 {
                PostMessageW(b_hwnd as *mut c_void, WM_CLOSE, 0, 0);
            }
            if c_hwnd != 0 {
                PostMessageW(c_hwnd as *mut c_void, WM_CLOSE, 0, 0);
            }
            if tid != 0 {
                PostThreadMessageW(tid, WM_QUIT, 0, 0);
            }
        }
        if let Some(h) = handle {
            let _ = h.join();
        }
        unsafe {
            super::ffi::lr_win_privacy_restore_brightness();
        }
        PrivacyStatus::default()
    }

    pub fn status() -> PrivacyStatus {
        let st = PRIVACY_STATE.lock();
        PrivacyStatus {
            active: st.active,
            brightness_dimmed: st.brightness_dimmed,
            curtain_active: st.active,
            local_input_blocked: st.local_input_blocked,
        }
    }
}

#[cfg(target_os = "windows")]
mod win_tray {
    use crate::traits::{SystemTray, TrayEvent, TrayLabels};
    use parking_lot::Mutex;
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::{mpsc, Arc, OnceLock};
    use std::thread;

    const WM_APP: u32 = 0x8000;
    const WM_TRAYICON: u32 = WM_APP + 101;
    const WM_TRAY_UPDATE_TIP: u32 = WM_APP + 102;
    pub(super) const WM_TRAY_ACTIVATE: u32 = WM_APP + 103;
    pub(super) const TRAY_WINDOW_CLASS: &str = "LANRemoteTrayWindow";
    pub(super) const TRAY_WINDOW_TITLE: &str = "LANRemote Tray";
    const MSGFLT_ALLOW: u32 = 1;
    const WM_CLOSE: u32 = 0x0010;
    const WM_DESTROY: u32 = 0x0002;
    const WM_QUIT: u32 = 0x0012;
    const WM_CANCELMODE: u32 = 0x001F;
    const WM_COMMAND: u32 = 0x0111;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_LBUTTONDBLCLK: u32 = 0x0203;
    const WM_RBUTTONUP: u32 = 0x0205;
    const WM_CONTEXTMENU: u32 = 0x007B;
    const PM_NOREMOVE: u32 = 0x0000;

    const NIM_ADD: u32 = 0x0000_0000;
    const NIM_MODIFY: u32 = 0x0000_0001;
    const NIM_DELETE: u32 = 0x0000_0002;
    const NIF_MESSAGE: u32 = 0x0000_0001;
    const NIF_ICON: u32 = 0x0000_0002;
    const NIF_TIP: u32 = 0x0000_0004;

    const MF_STRING: u32 = 0x0000_0000;
    const MF_SEPARATOR: u32 = 0x0000_0800;
    const TPM_BOTTOMALIGN: u32 = 0x0020;
    const TPM_LEFTALIGN: u32 = 0x0000;
    const TPM_RIGHTBUTTON: u32 = 0x0002;

    const IMAGE_ICON: u32 = 1;
    const LR_DEFAULTSIZE: u32 = 0x0040;
    const IDI_APPLICATION: *const u16 = 32512 as *const u16;
    const IDM_SHOW: usize = 1001;
    const IDM_QUIT: usize = 1002;
    const TRAY_ICON_ID: u32 = 1;

    const SW_SHOW: i32 = 5;
    const SW_SHOWNOACTIVATE: i32 = 4;
    const SW_RESTORE: i32 = 9;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOOLWINDOW: i32 = 0x0000_0080;
    const GW_OWNER: u32 = 4;
    const WM_NULL: u32 = 0x0000;

    use super::win32_common::{
        to_wide, DispatchMessageW, GetCurrentThreadId, GetMessageW, GetModuleHandleW,
        PeekMessageW, PostMessageW, PostThreadMessageW, TranslateMessage, MSG, POINT, WNDCLASSW,
    };
    type EnumWindowsProc = unsafe extern "system" fn(*mut c_void, isize) -> i32;

    #[allow(clippy::upper_case_acronyms)]
    #[repr(C)]
    struct NOTIFYICONDATAW {
        cb_size: u32,
        h_wnd: *mut c_void,
        u_id: u32,
        u_flags: u32,
        u_callback_message: u32,
        h_icon: *mut c_void,
        sz_tip: [u16; 128],
        dw_state: u32,
        dw_state_mask: u32,
        sz_info: [u16; 256],
        u_timeout_or_version: u32,
        sz_info_title: [u16; 64],
        dw_info_flags: u32,
        guid_item: [u8; 16],
        h_balloon_icon: *mut c_void,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(dw_message: u32, lp_data: *const NOTIFYICONDATAW) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn RegisterClassW(lp_wnd_class: *const WNDCLASSW) -> u16;
        fn CreateWindowExW(
            dw_ex_style: u32,
            lp_class_name: *const u16,
            lp_window_name: *const u16,
            dw_style: u32,
            x: i32,
            y: i32,
            n_width: i32,
            n_height: i32,
            h_wnd_parent: *mut c_void,
            h_menu: *mut c_void,
            h_instance: *mut c_void,
            lp_param: *mut c_void,
        ) -> *mut c_void;
        fn DestroyWindow(hwnd: *mut c_void) -> i32;
        fn DefWindowProcW(hwnd: *mut c_void, msg: u32, w_param: usize, l_param: isize) -> isize;
        fn CreatePopupMenu() -> *mut c_void;
        fn AppendMenuW(
            h_menu: *mut c_void,
            u_flags: u32,
            u_id_new_item: usize,
            lp_new_item: *const u16,
        ) -> i32;
        fn TrackPopupMenu(
            h_menu: *mut c_void,
            u_flags: u32,
            x: i32,
            y: i32,
            n_reserved: i32,
            h_wnd: *mut c_void,
            prc_rect: *const c_void,
        ) -> i32;
        fn DestroyMenu(h_menu: *mut c_void) -> i32;
        fn GetCursorPos(lp_point: *mut POINT) -> i32;
        fn SetForegroundWindow(hwnd: *mut c_void) -> i32;
        fn ShowWindowAsync(hwnd: *mut c_void, n_cmd_show: i32) -> i32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn IsIconic(hwnd: *mut c_void) -> i32;
        fn EnumWindows(lp_enum_func: EnumWindowsProc, l_param: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn GetClassNameW(hwnd: *mut c_void, lp_class_name: *mut u16, n_max_count: i32) -> i32;
        fn GetWindowLongW(hwnd: *mut c_void, n_index: i32) -> i32;
        fn GetWindow(hwnd: *mut c_void, u_cmd: u32) -> *mut c_void;
        fn GetWindowTextLengthW(hwnd: *mut c_void) -> i32;
        fn LoadImageW(
            h_inst: *mut c_void,
            name: *const u16,
            r#type: u32,
            cx: i32,
            cy: i32,
            fu_load: u32,
        ) -> *mut c_void;
        fn LoadIconW(h_instance: *mut c_void, lp_icon_name: *const u16) -> *mut c_void;
        fn CreateIconFromResourceEx(
            presbits: *const u8,
            dw_res_size: u32,
            f_icon: i32,
            dw_ver: u32,
            cx_desired: i32,
            cy_desired: i32,
            flags: u32,
        ) -> *mut c_void;
        fn DestroyIcon(h_icon: *mut c_void) -> i32;
        fn ChangeWindowMessageFilterEx(
            hwnd: *mut c_void,
            message: u32,
            action: u32,
            p_change_filter_struct: *mut c_void,
        ) -> i32;
    }

    type TrayCb = Arc<dyn Fn(TrayEvent) + Send + Sync + 'static>;

    static TRAY_CB: Mutex<Option<TrayCb>> = Mutex::new(None);
    static TRAY_LABELS: OnceLock<Mutex<TrayLabels>> = OnceLock::new();
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TRAY_HICON: AtomicIsize = AtomicIsize::new(0);

    fn labels_lock() -> &'static Mutex<TrayLabels> {
        TRAY_LABELS.get_or_init(|| {
            Mutex::new(TrayLabels {
                tooltip: "LANRemote".into(),
                show_window: "Show Window".into(),
                quit: "Quit".into(),
            })
        })
    }

    fn copy_tip(buf: &mut [u16; 128], text: &str) {
        buf.fill(0);
        for (dst, ch) in buf.iter_mut().take(127).zip(text.encode_utf16()) {
            *dst = ch;
        }
    }

    unsafe extern "system" fn find_main_window_cb(hwnd: *mut c_void, l_param: isize) -> i32 {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid != GetCurrentProcessId() {
                return 1;
            }
            let mut cls = [0u16; 128];
            let len = GetClassNameW(hwnd, cls.as_mut_ptr(), cls.len() as i32);
            if len > 0 {
                let name = String::from_utf16_lossy(&cls[..len as usize]);
                if matches!(
                    name.as_str(),
                    "LANRemotePrivacyCurtain" | "LANRemotePrivacyExitBtn" | TRAY_WINDOW_CLASS
                ) {
                    return 1;
                }
            }
            if !GetWindow(hwnd, GW_OWNER).is_null() {
                return 1;
            }
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if (ex_style & WS_EX_TOOLWINDOW) == 0 && GetWindowTextLengthW(hwnd) > 0 {
                let out = l_param as *mut isize;
                *out = hwnd as isize;
                return 0;
            }
            1
        }))
        .unwrap_or(1)
    }

    fn find_main_window() -> *mut c_void {
        let mut found: isize = 0;
        unsafe {
            EnumWindows(find_main_window_cb, &mut found as *mut isize as isize);
        }
        found as *mut c_void
    }

    pub fn activate_main_window_win() {
        let hwnd = find_main_window();
        if !hwnd.is_null() {
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindowAsync(hwnd, SW_RESTORE);
                } else {
                    ShowWindowAsync(hwnd, SW_SHOW);
                }
                SetForegroundWindow(hwnd);
            }
        }
    }

    fn wake_main_window_for_quit_win() {
        // winit on Windows relies on WM_PAINT to drive eframe updates, which Windows omits for hidden windows.
        let hwnd = find_main_window();
        if !hwnd.is_null() {
            unsafe {
                if IsWindowVisible(hwnd) == 0 {
                    ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE);
                }
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
    }

    fn make_nid(hwnd: *mut c_void, hicon: *mut c_void, tip: &str, flags: u32) -> NOTIFYICONDATAW {
        let mut nid: NOTIFYICONDATAW = unsafe { zeroed() };
        nid.cb_size = size_of::<NOTIFYICONDATAW>() as u32;
        nid.h_wnd = hwnd;
        nid.u_id = TRAY_ICON_ID;
        nid.u_flags = flags;
        nid.u_callback_message = WM_TRAYICON;
        nid.h_icon = hicon;
        copy_tip(&mut nid.sz_tip, tip);
        nid
    }

    unsafe fn show_context_menu(hwnd: *mut c_void) {
        let labels = labels_lock().lock().clone();
        let hmenu = CreatePopupMenu();
        if hmenu.is_null() {
            return;
        }
        let show_w = to_wide(&labels.show_window);
        let quit_w = to_wide(&labels.quit);
        AppendMenuW(hmenu, MF_STRING, IDM_SHOW, show_w.as_ptr());
        AppendMenuW(hmenu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(hmenu, MF_STRING, IDM_QUIT, quit_w.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        // Win32 KB135788: ensure the popup menu dismisses cleanly when clicking outside.
        PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(hmenu);
    }

    unsafe extern "system" fn tray_wnd_proc(
        hwnd: *mut c_void,
        msg: u32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match msg {
            WM_TRAYICON => {
                let ev = (l_param as u32) & 0xFFFF;
                if ev == WM_LBUTTONUP || ev == WM_LBUTTONDBLCLK {
                    activate_main_window_win();
                    if let Some(cb) = TRAY_CB.lock().clone() {
                        cb(TrayEvent::ShowWindow);
                    }
                } else if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU {
                    show_context_menu(hwnd);
                }
                0
            }
            WM_COMMAND => {
                let cmd = w_param & 0xFFFF;
                if cmd == IDM_SHOW {
                    activate_main_window_win();
                    if let Some(cb) = TRAY_CB.lock().clone() {
                        cb(TrayEvent::ShowWindow);
                    }
                } else if cmd == IDM_QUIT {
                    if let Some(cb) = TRAY_CB.lock().clone() {
                        cb(TrayEvent::Quit);
                    }
                    wake_main_window_for_quit_win();
                }
                0
            }
            WM_TRAY_ACTIVATE => {
                activate_main_window_win();
                if let Some(cb) = TRAY_CB.lock().clone() {
                    cb(TrayEvent::ShowWindow);
                }
                0
            }
            WM_TRAY_UPDATE_TIP => {
                let tip = labels_lock().lock().tooltip.clone();
                let nid = make_nid(hwnd, std::ptr::null_mut(), &tip, NIF_TIP);
                Shell_NotifyIconW(NIM_MODIFY, &nid);
                0
            }
            WM_CLOSE => {
                let nid = make_nid(hwnd, std::ptr::null_mut(), "", 0);
                Shell_NotifyIconW(NIM_DELETE, &nid);
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => 0,
            _ => DefWindowProcW(hwnd, msg, w_param, l_param),
        }))
        .unwrap_or(0)
    }

    struct WindowsSystemTray {
        thread_id: u32,
        hwnd: isize,
        hicon: isize,
        owns_icon: bool,
        thread: Option<thread::JoinHandle<()>>,
    }

    impl SystemTray for WindowsSystemTray {
        fn set_labels(&self, labels: &TrayLabels) {
            *labels_lock().lock() = labels.clone();
            if self.hwnd != 0 {
                unsafe {
                    PostMessageW(self.hwnd as *mut c_void, WM_TRAY_UPDATE_TIP, 0, 0);
                }
            }
        }

        fn activate_main_window(&self) {
            activate_main_window_win();
        }
    }

    impl Drop for WindowsSystemTray {
        fn drop(&mut self) {
            *TRAY_CB.lock() = None;
            TRAY_HWND.store(0, Ordering::SeqCst);
            TRAY_HICON.store(0, Ordering::SeqCst);
            unsafe {
                if self.hwnd != 0 {
                    let nid = make_nid(self.hwnd as *mut c_void, std::ptr::null_mut(), "", 0);
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    // Dismiss any open popup menu before tearing down the tray thread.
                    PostMessageW(self.hwnd as *mut c_void, WM_CANCELMODE, 0, 0);
                    PostMessageW(self.hwnd as *mut c_void, WM_CLOSE, 0, 0);
                }
                if self.thread_id != 0 {
                    PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
                }
            }
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
            if self.owns_icon && self.hicon != 0 {
                unsafe { DestroyIcon(self.hicon as *mut c_void) };
                self.hicon = 0;
            }
        }
    }

    pub fn create(
        icon_png: &[u8],
        labels: &TrayLabels,
        on_event: Box<dyn Fn(TrayEvent) + Send + Sync + 'static>,
    ) -> Option<Box<dyn SystemTray>> {
        *labels_lock().lock() = labels.clone();
        *TRAY_CB.lock() = Some(Arc::from(on_event));
        let png_owned = icon_png.to_vec();
        let initial_tip = labels.tooltip.clone();

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<(u32, isize, isize, bool)>>(1);
        let handle = thread::Builder::new()
            .name("lanremote-win-tray".into())
            .spawn(move || unsafe {
                let mut msg: MSG = zeroed();
                PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);

                let hinst = GetModuleHandleW(std::ptr::null());
                let cls = to_wide(TRAY_WINDOW_CLASS);
                let wc = WNDCLASSW {
                    style: 0,
                    lpfn_wnd_proc: Some(tray_wnd_proc),
                    cb_cls_extra: 0,
                    cb_wnd_extra: 0,
                    h_instance: hinst,
                    h_icon: std::ptr::null_mut(),
                    h_cursor: std::ptr::null_mut(),
                    hbr_background: std::ptr::null_mut(),
                    lpsz_menu_name: std::ptr::null(),
                    lpsz_class_name: cls.as_ptr(),
                };
                let _ = RegisterClassW(&wc);

                let title = to_wide(TRAY_WINDOW_TITLE);
                let hwnd = CreateWindowExW(
                    0,
                    cls.as_ptr(),
                    title.as_ptr(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    hinst,
                    std::ptr::null_mut(),
                );
                if hwnd.is_null() {
                    let _ = ready_tx.send(None);
                    return;
                }
                // Allow a non-elevated second launch to wake an elevated running instance.
                let _ = ChangeWindowMessageFilterEx(
                    hwnd,
                    WM_TRAY_ACTIVATE,
                    MSGFLT_ALLOW,
                    std::ptr::null_mut(),
                );

                // Prefer the embedded EXE icon resource ("IDI_ICON1" from build.rs).
                let mut owns_icon = true;
                let icon_name = to_wide("IDI_ICON1");
                let mut hicon = LoadImageW(
                    hinst,
                    icon_name.as_ptr(),
                    IMAGE_ICON,
                    0,
                    0,
                    LR_DEFAULTSIZE,
                );
                if hicon.is_null() && !png_owned.is_empty() {
                    hicon = CreateIconFromResourceEx(
                        png_owned.as_ptr(),
                        png_owned.len() as u32,
                        1,
                        0x0003_0000,
                        0,
                        0,
                        LR_DEFAULTSIZE,
                    );
                }
                if hicon.is_null() {
                    hicon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
                    owns_icon = false;
                }

                let nid = make_nid(
                    hwnd,
                    hicon,
                    &initial_tip,
                    NIF_MESSAGE | NIF_ICON | NIF_TIP,
                );
                if Shell_NotifyIconW(NIM_ADD, &nid) == 0 {
                    if owns_icon && !hicon.is_null() {
                        DestroyIcon(hicon);
                    }
                    DestroyWindow(hwnd);
                    let _ = ready_tx.send(None);
                    return;
                }

                let tid = GetCurrentThreadId();
                TRAY_HWND.store(hwnd as isize, Ordering::SeqCst);
                TRAY_HICON.store(hicon as isize, Ordering::SeqCst);
                let _ = ready_tx.send(Some((tid, hwnd as isize, hicon as isize, owns_icon)));

                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            })
            .ok()?;

        let Some((thread_id, hwnd, hicon, owns_icon)) = ready_rx.recv().ok().flatten() else {
            let _ = handle.join();
            *TRAY_CB.lock() = None;
            return None;
        };

        Some(Box::new(WindowsSystemTray {
            thread_id,
            hwnd,
            hicon,
            owns_icon,
            thread: Some(handle),
        }))
    }
}

#[cfg(target_os = "windows")]
mod win_single_instance {
    use super::win32_common::{to_wide, PostMessageW};
    use super::win_tray;
    use std::ffi::c_void;
    use std::time::Duration;

    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_ALREADY_EXISTS: u32 = 183;
    // Session-local namespace keeps one GUI instance per interactive/RDP user session.
    const SINGLE_INSTANCE_MUTEX: &str = "Local\\LANRemote_SingleInstance_GUI_v1";

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *mut c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> *mut c_void;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, lpdw_process_id: *mut u32) -> u32;
        fn AllowSetForegroundWindow(dw_process_id: u32) -> i32;
    }

    /// RAII handle keeping the per-session GUI single-instance mutex alive for the process lifetime.
    pub struct WinSingleInstanceGuard {
        handle: isize,
    }

    impl Drop for WinSingleInstanceGuard {
        fn drop(&mut self) {
            if self.handle != 0 {
                unsafe {
                    let _ = CloseHandle(self.handle as *mut c_void);
                }
                self.handle = 0;
            }
        }
    }

    fn notify_existing_gui_instance() {
        let cls = to_wide(win_tray::TRAY_WINDOW_CLASS);
        let title = to_wide(win_tray::TRAY_WINDOW_TITLE);
        for _ in 0..50 {
            let hwnd = unsafe { FindWindowW(cls.as_ptr(), title.as_ptr()) };
            if !hwnd.is_null() {
                let mut pid = 0u32;
                unsafe {
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    if pid != 0 {
                        let _ = AllowSetForegroundWindow(pid);
                    }
                    let _ = PostMessageW(hwnd, win_tray::WM_TRAY_ACTIVATE, 0, 0);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Acquire the Windows GUI single-instance mutex.
    /// Returns `None` if another GUI instance is already running (after signaling it to activate).
    pub fn acquire_gui_single_instance() -> Option<WinSingleInstanceGuard> {
        let name = to_wide(SINGLE_INSTANCE_MUTEX);
        let handle = unsafe { CreateMutexW(std::ptr::null_mut(), 0, name.as_ptr()) };
        let err = unsafe { GetLastError() };
        if !handle.is_null() && err != ERROR_ALREADY_EXISTS {
            return Some(WinSingleInstanceGuard {
                handle: handle as isize,
            });
        }
        if err == ERROR_ALREADY_EXISTS || (handle.is_null() && err == ERROR_ACCESS_DENIED) {
            if !handle.is_null() {
                unsafe {
                    let _ = CloseHandle(handle);
                }
            }
            notify_existing_gui_instance();
            return None;
        }
        // Fail open on unexpected OS error so the app remains launchable.
        Some(WinSingleInstanceGuard { handle: 0 })
    }
}

#[cfg(target_os = "windows")]
pub use win_single_instance::{acquire_gui_single_instance, WinSingleInstanceGuard};

#[cfg(test)]
mod tests {
    use super::clipboard_codec::{
        decode_dropfiles_utf16, dib_to_png, encode_dropfiles_utf16, png_to_dib,
    };
    use super::{bgra_to_rgba_opaque, neg_stick_i16, LR_WIN_INPUT_EXTRA_MAGIC};
    use crate::codec_fallback::{RgbaLz4Decoder, RgbaLz4Encoder};
    use crate::traits::VideoDecoder;
    use lanremote_protocol::VideoCodec;
    use std::path::PathBuf;

    #[test]
    fn dropfiles_utf16_roundtrips_unicode_paths() {
        let paths = vec![
            PathBuf::from(r"C:\Users\bai\Desktop\测试文档.txt"),
            PathBuf::from(r"D:\Media\clip 01.mp4"),
        ];
        let encoded = encode_dropfiles_utf16(&paths);
        assert_eq!(&encoded[0..4], &20u32.to_le_bytes());
        assert_eq!(&encoded[16..20], &1i32.to_le_bytes());
        let decoded = decode_dropfiles_utf16(&encoded).expect("valid DROPFILES");
        assert_eq!(decoded, paths);
    }

    #[test]
    fn png_and_cf_dib_roundtrip_preserves_rgba() {
        let src_rgba: Vec<u8> = vec![
            255, 0, 0, 255,   0, 255, 0, 255,
            0, 0, 255, 255,   128, 64, 32, 200,
        ];
        let mut src_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut src_png, 2, 2);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().unwrap();
            writer.write_image_data(&src_rgba).unwrap();
        }
        let dib = png_to_dib(&src_png).expect("png_to_dib");
        let (w, h, out_png) = dib_to_png(&dib).expect("dib_to_png");
        assert_eq!((w, h), (2, 2));

        let dec = png::Decoder::new(std::io::Cursor::new(&out_png));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], src_rgba.as_slice());
    }

    #[test]
    fn dib_to_png_fixes_zero_alpha_opaque_screenshots() {
        // 1x1 32-bit bottom-up BI_RGB pixel with alpha=0 (typical Win32 screenshot)
        let mut dib = Vec::with_capacity(44);
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&32u16.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&4u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        dib.extend_from_slice(&[0x11, 0x22, 0x33, 0x00]); // B, G, R, A=0

        let (w, h, out_png) = dib_to_png(&dib).expect("dib_to_png");
        assert_eq!((w, h), (1, 1));
        let dec = png::Decoder::new(std::io::Cursor::new(&out_png));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!(&buf[..info.buffer_size()], &[0x33, 0x22, 0x11, 0xFF]);
    }

    #[test]
    fn stick_inversion_handles_min_without_overflow() {
        assert_eq!(neg_stick_i16(i16::MIN), i16::MAX);
        assert_eq!(neg_stick_i16(i16::MAX), -i16::MAX);
        assert_eq!(neg_stick_i16(0), 0);
        assert_eq!(neg_stick_i16(-12345), 12345);
        assert_ne!(LR_WIN_INPUT_EXTRA_MAGIC, 0);
        assert!(LR_WIN_INPUT_EXTRA_MAGIC <= u32::MAX as usize);
    }

    #[test]
    fn nv12_pool_packs_256_aligned_strides_and_reuses_buffers() {
        use super::{fill_nv12_from_pool, NV12_POOL_CAP};
        use crate::traits::CpuNv12Frame;
        use std::sync::Arc;

        let mut pool: Vec<Arc<CpuNv12Frame>> = Vec::new();
        let w = 10u32;
        let h = 4u32;
        let src_y_stride = 16u32;
        let src_uv_stride = 16u32;
        let mut src_y = vec![0u8; (src_y_stride * h) as usize];
        let mut src_uv = vec![0u8; (src_uv_stride * (h / 2)) as usize];
        for r in 0..h as usize {
            for c in 0..w as usize {
                src_y[r * src_y_stride as usize + c] = (r * 16 + c + 1) as u8;
            }
        }
        for r in 0..(h / 2) as usize {
            for c in 0..w as usize {
                src_uv[r * src_uv_stride as usize + c] = (100 + r * 16 + c) as u8;
            }
        }

        let f1 = fill_nv12_from_pool(&mut pool, &src_y, src_y_stride, &src_uv, src_uv_stride, w, h)
            .expect("first frame");
        assert_eq!(f1.y_stride, 256);
        assert_eq!(f1.uv_stride, 256);
        assert_eq!(f1.y_plane[0..w as usize], src_y[0..w as usize]);
        assert_eq!(
            f1.y_plane[256..256 + w as usize],
            src_y[src_y_stride as usize..src_y_stride as usize + w as usize]
        );
        assert_eq!(f1.uv_plane[0..w as usize], src_uv[0..w as usize]);

        // Release consumer handle so slot 0 becomes recyclable.
        let p1 = Arc::as_ptr(&f1);
        drop(f1);
        let f2 = fill_nv12_from_pool(&mut pool, &src_y, src_y_stride, &src_uv, src_uv_stride, w, h)
            .expect("reused frame");
        assert_eq!(Arc::as_ptr(&f2), p1);

        // Hold multiple frames alive to verify bounded pool growth.
        let f3 = fill_nv12_from_pool(&mut pool, &src_y, src_y_stride, &src_uv, src_uv_stride, w, h)
            .expect("second slot");
        let f4 = fill_nv12_from_pool(&mut pool, &src_y, src_y_stride, &src_uv, src_uv_stride, w, h)
            .expect("third slot");
        let f5 = fill_nv12_from_pool(&mut pool, &src_y, src_y_stride, &src_uv, src_uv_stride, w, h)
            .expect("overflow fresh allocation");
        assert_eq!(pool.len(), NV12_POOL_CAP);
        assert!(!Arc::ptr_eq(&f2, &f3));
        assert!(!Arc::ptr_eq(&f3, &f4));
        assert!(!Arc::ptr_eq(&f4, &f5));
    }

    #[test]
    fn bgra_to_rgba_and_lz4_fallback_roundtrip() {
        let bgra = vec![
            10, 20, 30, 0,   // B, G, R, A=0 -> R=30, G=20, B=10, A=255
            200, 100, 50, 128,
            0, 0, 255, 255,
            255, 0, 0, 0,
        ];
        let rgba = bgra_to_rgba_opaque(&bgra);
        assert_eq!(
            rgba,
            vec![
                30, 20, 10, 255,
                50, 100, 200, 255,
                255, 0, 0, 255,
                0, 0, 255, 255,
            ]
        );
        let pkt = RgbaLz4Encoder::new()
            .encode_rgba(2, 2, 42, &rgba)
            .expect("lz4 encode");
        assert_eq!(pkt.codec, VideoCodec::RgbaLz4);
        let decoded = RgbaLz4Decoder::new()
            .decode(pkt.codec, pkt.width, pkt.height, pkt.pts_us, &pkt.data)
            .expect("lz4 decode")
            .expect("lz4 frame");
        assert_eq!(decoded.to_rgba().as_deref(), Some(rgba.as_slice()));
    }
}
