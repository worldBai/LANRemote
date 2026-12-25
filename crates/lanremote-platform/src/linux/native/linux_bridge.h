#ifndef LANREMOTE_LINUX_BRIDGE_H
#define LANREMOTE_LINUX_BRIDGE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t scale_percent;
    uint32_t refresh_hz;
    bool is_primary;
    char name[128];
} LRLinuxDisplayInfo;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t refresh_hz;
} LRLinuxDisplayMode;

typedef struct {
    bool active;
    bool brightness_dimmed;
    bool curtain_active;
    bool local_input_blocked;
} LRLinuxPrivacyStatus;

typedef struct {
    char name[128];
    char vendor[32];
    char render_node[64];
    bool is_integrated;
    bool selected_for_codec;
} LRLinuxGpuInfo;

typedef struct {
    uint8_t index;
    uint16_t buttons;
    uint8_t left_trigger;
    uint8_t right_trigger;
    int16_t left_stick_x;
    int16_t left_stick_y;
    int16_t right_stick_x;
    int16_t right_stick_y;
} LRLinuxGamepadState;

typedef void (*LRLinuxAudioPacketCb)(
    void *ctx,
    const int16_t *pcm_interleaved,
    size_t frames
);

typedef void (*LRLinuxEncodedPacketCb)(
    void *ctx,
    const uint8_t *data,
    size_t len,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us,
    bool is_keyframe,
    bool is_hevc
);

typedef void (*LRLinuxDecodedFrameCb)(
    void *ctx,
    const uint8_t *rgba,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us
);

typedef void (*LRLinuxDecodedNv12Cb)(
    void *ctx,
    const uint8_t *y_plane,
    uint32_t y_stride,
    const uint8_t *uv_plane,
    uint32_t uv_stride,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us
);

// Environment & X11 initialization
void lr_linux_ensure_x11_env(void);
void lr_linux_ensure_runtime_env(void);
bool lr_linux_x11_available(void);

// GPU enumeration (gpu_pref: 0=PreferIntegrated, 1=PreferDiscrete, 2=Auto, 3=SoftwareOnly)
int32_t lr_linux_list_gpus(LRLinuxGpuInfo *out, int32_t max_count, int32_t gpu_pref);

// Dedicated NVIDIA NVENC preset configuration (preset: 0=P1/ULL, 1=P2/Fast, 2=P4/Balanced, 3=P6/Quality)
void lr_linux_nvenc_set_preset(int32_t preset);

// Displays (XRandR)
int32_t lr_linux_list_displays(LRLinuxDisplayInfo *out, int32_t max_count);
int32_t lr_linux_list_display_modes(uint32_t display_id, LRLinuxDisplayMode *out, int32_t max_count);
bool lr_linux_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz);
bool lr_linux_restore_display_mode(uint32_t display_id);
void lr_linux_restore_all_display_modes(void);

// Session-wide X11 global disconnect hotkey & privacy emergency exit callback
typedef void (*LRLinuxHotkeyCb)(void *ctx);

// Privacy blackout (gentle GNOME backlight dim + high-contrast X11 curtain excluded from capture)
LRLinuxPrivacyStatus lr_linux_privacy_enable(
    uint32_t display_id,
    bool block_local_input,
    LRLinuxHotkeyCb emergency_cb,
    void *ctx
);
LRLinuxPrivacyStatus lr_linux_privacy_disable(void);
LRLinuxPrivacyStatus lr_linux_privacy_status(void);
void lr_linux_privacy_set_mode(int32_t mode); // 0 = Hint, 1 = FullBlack
int32_t lr_linux_privacy_get_excluded_window_ids(uint32_t *out, int32_t max_count);

void lr_linux_hotkey_configure(const char *display_label);
bool lr_linux_hotkey_start(const char *logical_key, uint32_t mod_bits, LRLinuxHotkeyCb cb, void *ctx);
void lr_linux_hotkey_stop(void);

// Hardware / software H.264 encoder (iGPU VA-API / QSV -> dGPU NVENC -> libx264 fallback)
typedef struct LRLinuxH264Encoder LRLinuxH264Encoder;
LRLinuxH264Encoder *lr_linux_h264_encoder_create(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx
);
const char *lr_linux_h264_encoder_name(const LRLinuxH264Encoder *enc);
bool lr_linux_h264_encoder_encode_bgra(
    LRLinuxH264Encoder *enc,
    const uint8_t *bgra,
    uint32_t src_width,
    uint32_t src_height,
    uint32_t src_stride,
    uint64_t pts_us,
    bool force_keyframe
);
void lr_linux_h264_encoder_destroy(LRLinuxH264Encoder *enc);

// H.264/H.265 decoder (iGPU VA-API / dGPU CUDA NVDEC -> FF_THREAD_SLICE CPU fallback)
typedef struct LRLinuxH264Decoder LRLinuxH264Decoder;
LRLinuxH264Decoder *lr_linux_h264_decoder_create(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedFrameCb cb,
    void *ctx
);
LRLinuxH264Decoder *lr_linux_h264_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedNv12Cb nv12_cb,
    void *ctx
);
const char *lr_linux_h264_decoder_name(const LRLinuxH264Decoder *dec);
bool lr_linux_h264_decoder_decode_annexb(
    LRLinuxH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
);
void lr_linux_h264_decoder_destroy(LRLinuxH264Decoder *dec);

// Integrated X11 MIT-SHM capture + H.264 encode pipeline
typedef struct LRLinuxCaptureSession LRLinuxCaptureSession;
LRLinuxCaptureSession *lr_linux_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
);
const char *lr_linux_capture_encoder_name(const LRLinuxCaptureSession *sess);
void lr_linux_capture_get_encoder_name(const LRLinuxCaptureSession *sess, char *buf, size_t buf_len);
bool lr_linux_capture_reconfigure(
    LRLinuxCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps
);
void lr_linux_capture_request_keyframe(LRLinuxCaptureSession *sess);
void lr_linux_capture_set_show_cursor(LRLinuxCaptureSession *sess, bool show);
bool lr_linux_capture_set_codec(LRLinuxCaptureSession *sess, bool is_hevc);
void lr_linux_capture_stop(LRLinuxCaptureSession *sess);

// Input injection (libXtst.so.6 via dlopen)
bool lr_linux_input_mouse_move(uint32_t display_id, float norm_x, float norm_y);
bool lr_linux_input_mouse_move_relative(float dx, float dy);
bool lr_linux_input_mouse_button(uint32_t display_id, float norm_x, float norm_y, int32_t button, bool pressed);
bool lr_linux_input_mouse_button_relative(int32_t button, bool pressed);
bool lr_linux_input_mouse_wheel(float dx, float dy);
bool lr_linux_input_key(const char *logical_key, bool pressed, bool shift, bool ctrl, bool alt, bool meta);
void lr_linux_input_release_all(void);

// Low-latency audio capture & playback (libpulse-simple.so.0 via dlopen)
typedef struct LRLinuxAudioCapture LRLinuxAudioCapture;
LRLinuxAudioCapture *lr_linux_audio_capture_start(
    LRLinuxAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
);
void lr_linux_audio_capture_stop(LRLinuxAudioCapture *sess);

typedef struct LRLinuxAudioPlayer LRLinuxAudioPlayer;
LRLinuxAudioPlayer *lr_linux_audio_player_create(char *err_buf, int32_t err_buf_len);
void lr_linux_audio_player_push(LRLinuxAudioPlayer *player, const int16_t *pcm, size_t frames);
void lr_linux_audio_player_set_volume(LRLinuxAudioPlayer *player, float volume);
void lr_linux_audio_player_set_muted(LRLinuxAudioPlayer *player, bool muted);
void lr_linux_audio_player_destroy(LRLinuxAudioPlayer *player);

// Gamepad reader (/dev/input/js*) & virtual Xbox 360 gamepad (/dev/uinput)
bool lr_linux_gamepad_poll(int32_t index, LRLinuxGamepadState *out);
bool lr_linux_uinput_check(char *err_buf, int32_t err_buf_len);
bool lr_linux_uinput_update(const LRLinuxGamepadState *state);
void lr_linux_uinput_release_all(void);

// Native X11 Clipboard (XFixes change notification + selection owner thread)
// kind: 0 = empty, 1 = text, 2 = png image, 3 = file URLs (newline separated paths)
uint64_t lr_linux_clipboard_change_count(void);
int32_t lr_linux_clipboard_read(uint8_t **out_data, size_t *out_len);
void lr_linux_clipboard_free_buffer(uint8_t *buf);
bool lr_linux_clipboard_write_text(const char *utf8);
bool lr_linux_clipboard_write_png(const uint8_t *png_data, size_t len);
bool lr_linux_clipboard_write_file_urls(const char *const *paths, int32_t count);

// System tray (AppIndicator3 via dlopen, with X11 GtkStatusIcon fallback)
typedef void (*LRLinuxTrayEventCb)(void *ctx, int32_t event_kind); // 0 = ShowWindow, 1 = Quit
typedef struct LRLinuxTrayHandle LRLinuxTrayHandle;
LRLinuxTrayHandle *lr_linux_tray_create(
    const uint8_t *icon_png,
    size_t icon_len,
    const char *tooltip,
    const char *show_label,
    const char *quit_label,
    LRLinuxTrayEventCb cb,
    void *ctx
);
void lr_linux_tray_set_labels(
    LRLinuxTrayHandle *handle,
    const char *tooltip,
    const char *show_label,
    const char *quit_label
);
void lr_linux_tray_destroy(LRLinuxTrayHandle *handle);

#ifdef __cplusplus
}
#endif

#endif // LANREMOTE_LINUX_BRIDGE_H
