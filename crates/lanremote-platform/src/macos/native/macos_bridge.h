#ifndef LANREMOTE_MACOS_BRIDGE_H
#define LANREMOTE_MACOS_BRIDGE_H

#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

// Magic tag placed into kCGEventSourceUserData on remote-injected CGEvents so
// the local privacy input blocker allows remote control while blocking local HID.
#define LR_REMOTE_EVENT_TAG 0x4C414E52454D4F54LL

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t scale_percent;
    uint32_t refresh_hz;
    bool is_primary;
    char name[128];
} LRDisplayInfo;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t refresh_hz;
} LRDisplayMode;

typedef struct {
    bool active;
    bool brightness_dimmed;
    bool curtain_active;
    bool local_input_blocked;
} LRPrivacyStatus;

typedef struct {
    char name[128];
    char vendor[32];
    char render_node[64];
    bool is_integrated;
    bool selected_for_codec;
} LRGpuInfo;

typedef struct {
    uint8_t index;
    uint16_t buttons;
    uint8_t left_trigger;
    uint8_t right_trigger;
    int16_t left_stick_x;
    int16_t left_stick_y;
    int16_t right_stick_x;
    int16_t right_stick_y;
} LRGamepadState;

typedef void (*LRAudioPacketCb)(
    void *ctx,
    const int16_t *pcm_interleaved,
    size_t frames
);

// GPU enumeration (gpu_pref: 0=PreferIntegrated, 1=PreferDiscrete, 2=Auto, 3=SoftwareOnly)
int32_t lr_macos_list_gpus(LRGpuInfo *out, int32_t max_count, int32_t gpu_pref);
void lr_macos_encoder_set_preset(int32_t preset);

typedef void (*LREncodedPacketCb)(
    void *ctx,
    const uint8_t *data,
    size_t len,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us,
    bool is_keyframe,
    bool is_hevc
);

typedef void (*LRDecodedFrameCb)(
    void *ctx,
    const uint8_t *rgba,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us
);

typedef void (*LREmergencyExitCb)(void *ctx);

// Permissions
bool lr_check_screen_recording_permission(void);
bool lr_request_screen_recording_permission(void);
bool lr_check_accessibility_permission(void);
void lr_open_privacy_settings(int32_t kind); // 0 = screen recording, 1 = accessibility

// Displays
int32_t lr_list_displays(LRDisplayInfo *out, int32_t max_count);
int32_t lr_list_display_modes(uint32_t display_id, LRDisplayMode *out, int32_t max_count);
bool lr_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz);
bool lr_restore_display_mode(uint32_t display_id);
void lr_restore_all_display_modes(void);

// Privacy blackout
LRPrivacyStatus lr_privacy_enable(
    uint32_t display_id,
    bool block_local_input,
    LREmergencyExitCb emergency_cb,
    void *ctx
);
LRPrivacyStatus lr_privacy_disable(void);
LRPrivacyStatus lr_privacy_status(void);
void lr_privacy_set_mode(int32_t mode); // 0 = Hint, 1 = FullBlack
int32_t lr_privacy_get_excluded_window_ids(uint32_t *out, int32_t max_count);

// Session-wide global disconnect hotkey (works with or without privacy blackout)
void lr_hotkey_configure(uint16_t keycode, uint32_t mod_bits, const char *display_label);
bool lr_hotkey_start(
    uint16_t keycode,
    uint32_t mod_bits,
    const char *display_label,
    LREmergencyExitCb cb,
    void *ctx
);
void lr_hotkey_stop(void);

// VideoToolbox Hardware H.264 Encoder
typedef struct LRH264Encoder LRH264Encoder;
LRH264Encoder *lr_h264_encoder_create(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LREncodedPacketCb cb,
    void *ctx
);
bool lr_h264_encoder_encode_bgra(
    LRH264Encoder *enc,
    const uint8_t *bgra,
    uint32_t width,
    uint32_t height,
    uint32_t stride,
    uint64_t pts_us,
    bool force_keyframe
);
void lr_h264_encoder_set_bitrate(LRH264Encoder *enc, uint32_t bitrate_kbps);
bool lr_h264_encoder_set_codec(LRH264Encoder *enc, bool is_hevc);
void lr_h264_encoder_request_keyframe(LRH264Encoder *enc);
void lr_h264_encoder_destroy(LRH264Encoder *enc);

// VideoToolbox Hardware H.264/H.265 Decoder
typedef void (*LRDecodedSurfaceCb)(
    void *ctx,
    void *cv_pixel_buffer_retained,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us
);
typedef struct LRH264Decoder LRH264Decoder;
LRH264Decoder *lr_h264_decoder_create(bool is_hevc, LRDecodedFrameCb cb, void *ctx);
LRH264Decoder *lr_h264_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRDecodedSurfaceCb cb,
    void *ctx
);
bool lr_h264_decoder_decode_annexb(
    LRH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
);
void lr_h264_decoder_destroy(LRH264Decoder *dec);

// Zero-copy IOSurface NV12 CVPixelBuffer helpers & Metal texture binding
void *lr_cvpixelbuffer_retain(void *pb);
void lr_cvpixelbuffer_release(void *pb);
bool lr_cvpixelbuffer_nv12_to_rgba(void *pb, uint8_t *out_rgba, size_t out_len);
bool lr_metal_create_nv12_textures(
    void *mtl_device_ptr,
    void *cv_pixel_buffer_ptr,
    void **out_y_tex,
    void **out_uv_tex
);
void *lr_metal_default_device(void);
void lr_metal_release_obj(void *obj);

// Integrated ScreenCaptureKit + VideoToolbox zero-copy capture pipeline
typedef struct LRCaptureSession LRCaptureSession;
LRCaptureSession *lr_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    const uint32_t *excluded_window_ids,
    int32_t excluded_count,
    int32_t gpu_pref,
    bool is_hevc,
    LREncodedPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
);
bool lr_capture_reconfigure(
    LRCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    const uint32_t *excluded_window_ids,
    int32_t excluded_count
);
void lr_capture_request_keyframe(LRCaptureSession *sess);
bool lr_capture_set_show_cursor(LRCaptureSession *sess, bool show);
bool lr_capture_set_codec(LRCaptureSession *sess, bool is_hevc);
bool lr_capture_is_hevc(LRCaptureSession *sess);
void lr_capture_stop(LRCaptureSession *sess);

// Input Injection
bool lr_input_mouse_move(uint32_t display_id, float norm_x, float norm_y);
bool lr_input_mouse_move_relative(uint32_t display_id, float dx, float dy);
bool lr_input_mouse_button(uint32_t display_id, float norm_x, float norm_y, int32_t button, bool pressed);
bool lr_input_mouse_button_relative(int32_t button, bool pressed);
bool lr_input_mouse_wheel(float dx, float dy);
bool lr_input_key(uint16_t vk_code, bool pressed, bool shift, bool ctrl, bool alt, bool meta);
void lr_input_release_all(void);

// System audio capture (ScreenCaptureKit macOS 13+) & playback (AudioQueue)
typedef struct LRAudioCaptureSession LRAudioCaptureSession;
LRAudioCaptureSession *lr_audio_capture_start(
    LRAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
);
void lr_audio_capture_stop(LRAudioCaptureSession *sess);

typedef struct LRAudioPlayer LRAudioPlayer;
LRAudioPlayer *lr_audio_player_create(char *err_buf, int32_t err_buf_len);
void lr_audio_player_push(LRAudioPlayer *player, const int16_t *pcm, size_t frames);
void lr_audio_player_set_volume(LRAudioPlayer *player, float volume);
void lr_audio_player_set_muted(LRAudioPlayer *player, bool muted);
void lr_audio_player_destroy(LRAudioPlayer *player);

// Physical gamepad reader (GameController.framework)
bool lr_macos_poll_gamepad(int32_t index, LRGamepadState *out);

// Clipboard
// Returns kind: 0 = empty/unsupported, 1 = text, 2 = png image, 3 = file URLs (newline separated paths)
uint64_t lr_clipboard_change_count(void);
int32_t lr_clipboard_read(uint8_t **out_data, size_t *out_len);
void lr_clipboard_free_buffer(uint8_t *buf);
bool lr_clipboard_write_text(const char *utf8);
bool lr_clipboard_write_png(const uint8_t *png_data, size_t len);
bool lr_clipboard_write_file_urls(const char *const *paths, int32_t count);

// System tray / menu bar status item & Dock reopen support
typedef void (*LRTrayEventCb)(void *ctx, int32_t event_kind); // 0 = ShowWindow, 1 = Quit
typedef struct LRTrayHandle LRTrayHandle;
LRTrayHandle *lr_tray_create(
    const uint8_t *icon_png,
    size_t icon_len,
    const char *tooltip,
    const char *show_label,
    const char *quit_label,
    LRTrayEventCb cb,
    void *ctx
);
void lr_tray_set_labels(
    LRTrayHandle *handle,
    const char *tooltip,
    const char *show_label,
    const char *quit_label
);
void lr_tray_activate_main_window(void);
void lr_tray_destroy(LRTrayHandle *handle);

#ifdef __cplusplus
}
#endif

#endif // LANREMOTE_MACOS_BRIDGE_H
