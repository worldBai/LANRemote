#ifndef LANREMOTE_MACOS_INTERNAL_H
#define LANREMOTE_MACOS_INTERNAL_H

#import "macos_bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <errno.h>
#import <math.h>
#import <pthread.h>
#import <stdatomic.h>
#import <stdio.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>

static inline void lr_macos_priv_write_err(char *buf, int32_t len, const char *msg) {
    if (!buf || len <= 0) return;
    snprintf(buf, (size_t)len, "%s", msg ? msg : "unknown error");
}

static inline bool lr_macos_priv_run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
        return true;
    }
    if (!NSApp || ![NSApp isRunning]) {
        return false;
    }
    dispatch_sync(dispatch_get_main_queue(), block);
    return true;
}

// Display & bounds helpers (macos_display_perm.m / macos_input_shell.m)
CGDirectDisplayID lr_macos_priv_effective_display_id(uint32_t display_id);
CGDirectDisplayID lr_macos_priv_physical_display_id(uint32_t display_id);
void lr_macos_priv_invalidate_display_bounds_cache(void);
CGRect lr_macos_priv_cached_display_bounds(uint32_t display_id);

// VideoToolbox encoder internal hooks used by capture pipeline (macos_codec.m)
bool lr_macos_priv_encode_pixel_buffer(
    LRH264Encoder *enc,
    CVPixelBufferRef pb,
    uint64_t pts_us,
    bool force_keyframe
);
bool lr_macos_priv_encoder_has_pending_keyframe(LRH264Encoder *enc);
bool lr_macos_priv_encoder_is_hevc(LRH264Encoder *enc);
void lr_h264_encoder_set_fps(LRH264Encoder *enc, uint32_t fps);

// ScreenCaptureKit shareable content helper (macos_capture.m)
API_AVAILABLE(macos(12.3))
SCShareableContent *lr_macos_priv_fetch_shareable_content_sync(NSError **out_err);

#endif // LANREMOTE_MACOS_INTERNAL_H
