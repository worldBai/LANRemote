#ifndef LANREMOTE_WINDOWS_BRIDGE_H
#define LANREMOTE_WINDOWS_BRIDGE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Magic 32-bit dwExtraInfo tag embedded in synthetic SendInput events so the privacy
// low-level input hooks can distinguish remote control input from local input.
// Must fit in 32 bits because Windows kernel MOUSE_INPUT_DATA / KEYBOARD_INPUT_DATA
// stores ExtraInformation as a 32-bit ULONG and truncates upper bits on 64-bit Windows.
#define LR_WIN_INPUT_EXTRA_MAGIC 0x4C52494EUL

typedef struct {
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t scale_percent;
    uint32_t refresh_hz;
    bool is_primary;
    char name[128];
} LRWinDisplayInfo;

typedef struct {
    uint32_t width;
    uint32_t height;
    uint32_t refresh_hz;
} LRWinDisplayMode;

typedef struct {
    char name[128];
    char vendor[32];
    char render_node[64];
    bool is_integrated;
    bool selected_for_codec;
} LRWinGpuInfo;

typedef struct {
    uint8_t index;
    uint16_t buttons;
    uint8_t left_trigger;
    uint8_t right_trigger;
    int16_t left_stick_x;
    int16_t left_stick_y;
    int16_t right_stick_x;
    int16_t right_stick_y;
} LRWinGamepadState;

// Encoded packet codec identifiers passed to LRWinEncodedPacketCb.
#define LR_WIN_CODEC_H264     1
#define LR_WIN_CODEC_RAW_BGRA 2
#define LR_WIN_CODEC_H265     3

typedef void (*LRWinEncodedPacketCb)(
    void *ctx,
    const uint8_t *data,
    size_t len,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us,
    bool is_keyframe,
    uint8_t codec_id
);

typedef void (*LRWinDecodedNv12Cb)(
    void *ctx,
    const uint8_t *y_plane,
    uint32_t y_stride,
    const uint8_t *uv_plane,
    uint32_t uv_stride,
    uint32_t width,
    uint32_t height,
    uint64_t pts_us
);

typedef void (*LRWinAudioPacketCb)(
    void *ctx,
    const int16_t *pcm_interleaved,
    size_t frames
);

// Init / GPU / NVENC
void lr_win_init_dpi_awareness(void);
int32_t lr_win_list_gpus(LRWinGpuInfo *out, int32_t max_count, int32_t gpu_pref);
void lr_win_nvenc_set_preset(int32_t preset);

// Display management
int32_t lr_win_list_displays(LRWinDisplayInfo *out, int32_t max_count);
int32_t lr_win_list_display_modes(uint32_t display_id, LRWinDisplayMode *out, int32_t max_count);
bool lr_win_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz);
bool lr_win_restore_display_mode(uint32_t display_id);
void lr_win_restore_all_display_modes(void);
bool lr_win_get_display_rect(uint32_t display_id, int32_t *left, int32_t *top, int32_t *right, int32_t *bottom);

// Privacy backlight dimming (DDC/CI + laptop WMI)
bool lr_win_privacy_dim_brightness(uint32_t display_id, bool full_black);
bool lr_win_privacy_update_brightness(bool full_black);
void lr_win_privacy_restore_brightness(void);

// Input injection (button: 0=Left, 1=Right, 2=Middle, 3=Back, 4=Forward)
bool lr_win_input_mouse_move(uint32_t display_id, float norm_x, float norm_y);
bool lr_win_input_mouse_button(uint32_t display_id, float norm_x, float norm_y, int32_t button, bool pressed);
bool lr_win_input_mouse_move_relative(float dx, float dy);
bool lr_win_input_mouse_button_relative(int32_t button, bool pressed);
bool lr_win_input_mouse_wheel(float dx, float dy);
bool lr_win_input_key(
    const char *logical_key,
    uint16_t vk_hint,
    bool pressed,
    bool shift,
    bool ctrl,
    bool alt,
    bool meta
);
void lr_win_input_release_all(void);

// Video capture & hardware encode
typedef struct LRWinCaptureSession LRWinCaptureSession;
LRWinCaptureSession *lr_win_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRWinEncodedPacketCb cb,
    void *ctx
);
const char *lr_win_capture_encoder_name(const LRWinCaptureSession *sess);
bool lr_win_capture_is_hevc(const LRWinCaptureSession *sess);
uint8_t lr_win_capture_active_codec(const LRWinCaptureSession *sess);
bool lr_win_capture_reconfigure(
    LRWinCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps
);
void lr_win_capture_request_keyframe(LRWinCaptureSession *sess);
void lr_win_capture_set_show_cursor(LRWinCaptureSession *sess, bool show);
bool lr_win_capture_set_codec(LRWinCaptureSession *sess, bool is_hevc);
bool lr_win_capture_stop(LRWinCaptureSession *sess);

// Video hardware/software decode
typedef struct LRWinVideoDecoder LRWinVideoDecoder;
LRWinVideoDecoder *lr_win_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRWinDecodedNv12Cb cb,
    void *ctx
);
const char *lr_win_decoder_name(const LRWinVideoDecoder *dec);
const char *lr_win_decoder_debug_info(const LRWinVideoDecoder *dec);
uint32_t lr_win_decoder_last_emit_path(const LRWinVideoDecoder *dec);
uint64_t lr_win_decoder_last_copy_us(const LRWinVideoDecoder *dec);
bool lr_win_decoder_decode_annexb(
    LRWinVideoDecoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
);
void lr_win_decoder_destroy(LRWinVideoDecoder *dec);

// WASAPI audio capture & playback (48kHz stereo i16 PCM)
typedef struct LRWinAudioCapture LRWinAudioCapture;
LRWinAudioCapture *lr_win_audio_capture_start(LRWinAudioPacketCb cb, void *ctx);
bool lr_win_audio_capture_stop(LRWinAudioCapture *cap);

typedef struct LRWinAudioPlayer LRWinAudioPlayer;
LRWinAudioPlayer *lr_win_audio_player_create(void);
void lr_win_audio_player_push(LRWinAudioPlayer *player, const int16_t *pcm, size_t sample_count);
void lr_win_audio_player_set_volume(LRWinAudioPlayer *player, float volume);
void lr_win_audio_player_set_muted(LRWinAudioPlayer *player, bool muted);
void lr_win_audio_player_destroy(LRWinAudioPlayer *player);

// Gamepad (XInput read & ViGEmBus virtual Xbox 360 output)
bool lr_win_gamepad_poll(int32_t index, LRWinGamepadState *out);
bool lr_win_vgamepad_check(char *err_buf, int32_t err_buf_len);
bool lr_win_vgamepad_update(const LRWinGamepadState *state);
void lr_win_vgamepad_release_all(void);

#ifdef __cplusplus
}
#endif

#endif // LANREMOTE_WINDOWS_BRIDGE_H
