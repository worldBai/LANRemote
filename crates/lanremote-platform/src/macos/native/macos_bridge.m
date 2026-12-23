#import "macos_bridge.h"

#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <AudioToolbox/AudioToolbox.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <GameController/GameController.h>
#import <IOKit/graphics/IOGraphicsLib.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <VideoToolbox/VideoToolbox.h>
#import <dlfcn.h>
#import <pthread.h>
#import <stdlib.h>
#import <string.h>
#if defined(__aarch64__)
#import <arm_neon.h>
#endif

static void write_err(char *buf, int32_t len, const char *msg) {
    if (!buf || len <= 0) return;
    snprintf(buf, (size_t)len, "%s", msg ? msg : "unknown error");
}

// ============================================================================
// Permissions
// ============================================================================

bool lr_check_screen_recording_permission(void) {
    if (@available(macOS 10.15, *)) {
        return CGPreflightScreenCaptureAccess();
    }
    return true;
}

bool lr_request_screen_recording_permission(void) {
    if (@available(macOS 10.15, *)) {
        return CGRequestScreenCaptureAccess();
    }
    return true;
}

bool lr_check_accessibility_permission(void) {
    return AXIsProcessTrusted();
}

void lr_open_privacy_settings(int32_t kind) {
    NSString *urlStr = (kind == 0)
        ? @"x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
        : @"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
    NSURL *url = [NSURL URLWithString:urlStr];
    if (url) {
        [[NSWorkspace sharedWorkspace] openURL:url];
    }
}

// ============================================================================
// Displays & Mode Management
// ============================================================================

static NSMutableDictionary<NSNumber *, NSValue *> *g_saved_display_modes = nil;
static pthread_mutex_t g_display_mutex = PTHREAD_MUTEX_INITIALIZER;

static void ensure_saved_modes_dict(void) {
    if (!g_saved_display_modes) {
        g_saved_display_modes = [NSMutableDictionary dictionary];
    }
}

int32_t lr_list_displays(LRDisplayInfo *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    uint32_t count = 0;
    CGDirectDisplayID ids[32];
    if (CGGetActiveDisplayList(32, ids, &count) != kCGErrorSuccess) {
        return 0;
    }
    CGDirectDisplayID main_id = CGMainDisplayID();
    int32_t written = 0;
    for (uint32_t i = 0; i < count && written < max_count; i++) {
        CGDirectDisplayID did = ids[i];
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(did);
        LRDisplayInfo info;
        memset(&info, 0, sizeof(info));
        info.display_id = did;
        info.is_primary = (did == main_id);
        if (mode) {
            size_t pw = CGDisplayModeGetPixelWidth(mode);
            size_t ph = CGDisplayModeGetPixelHeight(mode);
            size_t lw = CGDisplayModeGetWidth(mode);
            double hz = CGDisplayModeGetRefreshRate(mode);
            info.width = (uint32_t)pw;
            info.height = (uint32_t)ph;
            info.scale_percent = (lw > 0) ? (uint32_t)((pw * 100) / lw) : 100;
            info.refresh_hz = (hz > 0.0) ? (uint32_t)(hz + 0.5) : 60;
            CGDisplayModeRelease(mode);
        } else {
            info.width = (uint32_t)CGDisplayPixelsWide(did);
            info.height = (uint32_t)CGDisplayPixelsHigh(did);
            info.scale_percent = 100;
            info.refresh_hz = 60;
        }
        snprintf(
            info.name,
            sizeof(info.name),
            info.is_primary ? "Main Display (%u)" : "Display %u",
            did
        );
        out[written++] = info;
    }
    return written;
}

int32_t lr_list_display_modes(uint32_t display_id, LRDisplayMode *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(display_id, (__bridge CFDictionaryRef)opts);
    if (!modes) return 0;
    CFIndex total = CFArrayGetCount(modes);
    int32_t written = 0;
    for (CFIndex i = 0; i < total && written < max_count; i++) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        if (!CGDisplayModeIsUsableForDesktopGUI(mode)) continue;
        uint32_t w = (uint32_t)CGDisplayModeGetWidth(mode);
        uint32_t h = (uint32_t)CGDisplayModeGetHeight(mode);
        double hz = CGDisplayModeGetRefreshRate(mode);
        uint32_t r = (hz > 0.0) ? (uint32_t)(hz + 0.5) : 60;

        // Deduplicate by (w, h, r)
        bool dup = false;
        for (int32_t j = 0; j < written; j++) {
            if (out[j].width == w && out[j].height == h && out[j].refresh_hz == r) {
                dup = true;
                break;
            }
        }
        if (dup) continue;
        out[written].width = w;
        out[written].height = h;
        out[written].refresh_hz = r;
        written++;
    }
    CFRelease(modes);
    return written;
}

static void invalidate_display_bounds_cache(void);

bool lr_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz) {
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(display_id, (__bridge CFDictionaryRef)opts);
    if (!modes) return false;

    CGDisplayModeRef best = NULL;
    int64_t best_score = INT64_MAX;
    CFIndex total = CFArrayGetCount(modes);
    for (CFIndex i = 0; i < total; i++) {
        CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        if (!CGDisplayModeIsUsableForDesktopGUI(mode)) continue;
        uint32_t lw = (uint32_t)CGDisplayModeGetWidth(mode);
        uint32_t lh = (uint32_t)CGDisplayModeGetHeight(mode);
        uint32_t pw = (uint32_t)CGDisplayModeGetPixelWidth(mode);
        uint32_t ph = (uint32_t)CGDisplayModeGetPixelHeight(mode);
        double hz = CGDisplayModeGetRefreshRate(mode);
        uint32_t r = (hz > 0.0) ? (uint32_t)(hz + 0.5) : 60;

        // Prefer matching logical or pixel resolution, with HiDPI tie-breaker and closest refresh.
        int64_t l_diff = llabs((int64_t)lw - (int64_t)width) + llabs((int64_t)lh - (int64_t)height);
        int64_t p_diff = llabs((int64_t)pw - (int64_t)width) + llabs((int64_t)ph - (int64_t)height);
        int64_t dim_diff = (l_diff <= p_diff) ? l_diff : p_diff;
        int64_t hz_diff = (refresh_hz > 0) ? llabs((int64_t)r - (int64_t)refresh_hz) : 0;
        int64_t hidpi_penalty = (pw > lw) ? 0 : 1;
        int64_t score = dim_diff * 10000 + hz_diff * 10 + hidpi_penalty;
        if (score < best_score) {
            best_score = score;
            best = mode;
        }
    }

    bool ok = false;
    if (best) {
        pthread_mutex_lock(&g_display_mutex);
        ensure_saved_modes_dict();
        NSNumber *key = @(display_id);
        if (!g_saved_display_modes[key]) {
            CGDisplayModeRef orig = CGDisplayCopyDisplayMode(display_id);
            if (orig) {
                g_saved_display_modes[key] = [NSValue valueWithPointer:orig];
            }
        }
        pthread_mutex_unlock(&g_display_mutex);

        CGDisplayConfigRef cfg = NULL;
        if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
            CGConfigureDisplayWithDisplayMode(cfg, display_id, best, NULL);
            ok = (CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession) == kCGErrorSuccess);
        }
    }
    CFRelease(modes);
    if (ok) invalidate_display_bounds_cache();
    return ok;
}

bool lr_restore_display_mode(uint32_t display_id) {
    CGDisplayModeRef orig = NULL;
    pthread_mutex_lock(&g_display_mutex);
    if (g_saved_display_modes) {
        NSNumber *key = @(display_id);
        NSValue *val = g_saved_display_modes[key];
        if (val) {
            orig = (CGDisplayModeRef)[val pointerValue];
            [g_saved_display_modes removeObjectForKey:key];
        }
    }
    pthread_mutex_unlock(&g_display_mutex);

    if (!orig) return false;
    bool ok = false;
    for (int attempt = 0; attempt < 3 && !ok; attempt++) {
        if (attempt > 0) {
            usleep(100000);
        }
        CGDisplayConfigRef cfg = NULL;
        if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
            CGConfigureDisplayWithDisplayMode(cfg, display_id, orig, NULL);
            ok = (CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession) == kCGErrorSuccess);
        }
    }
    CGDisplayModeRelease(orig);
    if (ok) invalidate_display_bounds_cache();
    return ok;
}

void lr_restore_all_display_modes(void) {
    NSArray<NSNumber *> *keys = nil;
    pthread_mutex_lock(&g_display_mutex);
    if (g_saved_display_modes) {
        keys = [g_saved_display_modes allKeys];
    }
    pthread_mutex_unlock(&g_display_mutex);

    for (NSNumber *k in keys) {
        lr_restore_display_mode([k unsignedIntValue]);
    }
}

// ============================================================================
// Privacy Blackout (Brightness Dim + Curtain NSWindow + Optional CGEventTap)
// ============================================================================

typedef int (*DisplayServicesGetBrightnessFn)(CGDirectDisplayID, float *);
typedef int (*DisplayServicesSetBrightnessFn)(CGDirectDisplayID, float);

static pthread_mutex_t g_privacy_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRPrivacyStatus g_privacy_status = {false, false, false, false};
static CGDirectDisplayID g_privacy_display_id = 0;
static float g_saved_brightness = -1.0f;
static bool g_used_display_services = false;
static NSMutableArray<NSWindow *> *g_curtain_windows = nil;
static NSMutableArray<NSNumber *> *g_curtain_window_ids = nil;
static CFMachPortRef g_event_tap = NULL;
static CFRunLoopRef g_event_tap_loop = NULL;
static pthread_t g_event_tap_thread;
static bool g_event_tap_thread_running = false;
static bool g_event_tap_should_stop = false;
static LREmergencyExitCb g_emergency_cb = NULL;
static void *g_emergency_ctx = NULL;

static void *load_display_services(void) {
    static void *handle = NULL;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        handle = dlopen(
            "/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices",
            RTLD_LAZY
        );
    });
    return handle;
}

static bool get_display_brightness(CGDirectDisplayID did, float *out_val, bool *used_ds) {
    void *ds = load_display_services();
    if (ds) {
        DisplayServicesGetBrightnessFn fn =
            (DisplayServicesGetBrightnessFn)dlsym(ds, "DisplayServicesGetBrightness");
        if (fn && fn(did, out_val) == 0) {
            if (used_ds) *used_ds = true;
            return true;
        }
    }
    io_iterator_t iter;
    if (IOServiceGetMatchingServices(
            kIOMainPortDefault,
            IOServiceMatching("IODisplayConnect"),
            &iter) == kIOReturnSuccess) {
        io_service_t service;
        while ((service = IOIteratorNext(iter))) {
            float b = 0.0f;
            if (IODisplayGetFloatParameter(service, kNilOptions, CFSTR(kIODisplayBrightnessKey), &b)
                == kIOReturnSuccess) {
                *out_val = b;
                if (used_ds) *used_ds = false;
                IOObjectRelease(service);
                IOObjectRelease(iter);
                return true;
            }
            IOObjectRelease(service);
        }
        IOObjectRelease(iter);
    }
    return false;
}

static bool set_display_brightness(CGDirectDisplayID did, float val) {
    void *ds = load_display_services();
    if (ds) {
        DisplayServicesSetBrightnessFn fn =
            (DisplayServicesSetBrightnessFn)dlsym(ds, "DisplayServicesSetBrightness");
        if (fn && fn(did, val) == 0) {
            return true;
        }
    }
    io_iterator_t iter;
    bool ok = false;
    if (IOServiceGetMatchingServices(
            kIOMainPortDefault,
            IOServiceMatching("IODisplayConnect"),
            &iter) == kIOReturnSuccess) {
        io_service_t service;
        while ((service = IOIteratorNext(iter))) {
            if (IODisplaySetFloatParameter(
                    service,
                    kNilOptions,
                    CFSTR(kIODisplayBrightnessKey),
                    val) == kIOReturnSuccess) {
                ok = true;
            }
            IOObjectRelease(service);
        }
        IOObjectRelease(iter);
    }
    return ok;
}

static CGEventRef privacy_event_tap_cb(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *userInfo
) {
    (void)proxy;
    (void)userInfo;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (g_event_tap) {
            CGEventTapEnable(g_event_tap, true);
        }
        return event;
    }

    // Allow remote injected events tagged with our magic user data.
    int64_t tag = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (tag == LR_REMOTE_EVENT_TAG) {
        return event;
    }

    // Emergency escape hotkey: Ctrl + Option + Command + Esc (keyCode 53)
    if (type == kCGEventKeyDown) {
        int64_t keycode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
        CGEventFlags flags = CGEventGetFlags(event);
        const CGEventFlags needed =
            kCGEventFlagMaskControl | kCGEventFlagMaskAlternate | kCGEventFlagMaskCommand;
        if (keycode == 53 && (flags & needed) == needed) {
            LREmergencyExitCb cb = g_emergency_cb;
            void *ctx = g_emergency_ctx;
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
                lr_privacy_disable();
                if (cb) cb(ctx);
            });
            return NULL;
        }
    }

    // Suppress local physical input while privacy blackout input lock is active.
    return NULL;
}

static void *event_tap_thread_fn(void *arg) {
    (void)arg;
    @autoreleasepool {
        CGEventMask mask =
            CGEventMaskBit(kCGEventKeyDown) |
            CGEventMaskBit(kCGEventKeyUp) |
            CGEventMaskBit(kCGEventFlagsChanged) |
            CGEventMaskBit(kCGEventMouseMoved) |
            CGEventMaskBit(kCGEventLeftMouseDown) |
            CGEventMaskBit(kCGEventLeftMouseUp) |
            CGEventMaskBit(kCGEventRightMouseDown) |
            CGEventMaskBit(kCGEventRightMouseUp) |
            CGEventMaskBit(kCGEventOtherMouseDown) |
            CGEventMaskBit(kCGEventOtherMouseUp) |
            CGEventMaskBit(kCGEventLeftMouseDragged) |
            CGEventMaskBit(kCGEventRightMouseDragged) |
            CGEventMaskBit(kCGEventOtherMouseDragged) |
            CGEventMaskBit(kCGEventScrollWheel);

        CFMachPortRef tap = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionDefault,
            mask,
            privacy_event_tap_cb,
            NULL
        );
        if (!tap) {
            return NULL;
        }
        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
        CFRunLoopRef loop = CFRunLoopGetCurrent();

        pthread_mutex_lock(&g_privacy_mutex);
        if (g_event_tap_should_stop) {
            pthread_mutex_unlock(&g_privacy_mutex);
            CFRelease(source);
            CFRelease(tap);
            return NULL;
        }
        g_event_tap = tap;
        g_event_tap_loop = loop;
        g_privacy_status.local_input_blocked = true;
        pthread_mutex_unlock(&g_privacy_mutex);

        CFRunLoopAddSource(loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        CFRunLoopRun();

        CFRunLoopRemoveSource(loop, source, kCFRunLoopCommonModes);
        CFRelease(source);
        CFRelease(tap);

        pthread_mutex_lock(&g_privacy_mutex);
        g_event_tap = NULL;
        g_event_tap_loop = NULL;
        g_privacy_status.local_input_blocked = false;
        pthread_mutex_unlock(&g_privacy_mutex);
    }
    return NULL;
}

static void show_curtain_windows_on_main(CGDirectDisplayID target_display) {
    if (!NSApp) return;
    pthread_mutex_lock(&g_privacy_mutex);
    bool still_active = g_privacy_status.active;
    pthread_mutex_unlock(&g_privacy_mutex);
    if (!still_active) return;

    if (!g_curtain_windows) {
        g_curtain_windows = [NSMutableArray array];
    }
    if (!g_curtain_window_ids) {
        g_curtain_window_ids = [NSMutableArray array];
    }
    for (NSWindow *old in g_curtain_windows) {
        [old orderOut:nil];
        [old close];
    }
    [g_curtain_windows removeAllObjects];
    [g_curtain_window_ids removeAllObjects];

    for (NSScreen *screen in [NSScreen screens]) {
        NSNumber *num = screen.deviceDescription[@"NSScreenNumber"];
        CGDirectDisplayID sid = num ? [num unsignedIntValue] : 0;
        if (target_display != 0 && sid != target_display) continue;

        NSWindow *win = [[NSWindow alloc]
            initWithContentRect:screen.frame
            styleMask:NSWindowStyleMaskBorderless
            backing:NSBackingStoreBuffered
            defer:NO];
        [win setBackgroundColor:[NSColor blackColor]];
        [win setOpaque:YES];
        [win setHasShadow:NO];
        [win setLevel:NSScreenSaverWindowLevel];
        // Critical: allow remote CGEventPost mouse events to pass through to underlying apps.
        [win setIgnoresMouseEvents:YES];
        [win setCollectionBehavior:
            NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorFullScreenAuxiliary |
            NSWindowCollectionBehaviorStationary];
        [win orderFrontRegardless];

        [g_curtain_windows addObject:win];
        uint32_t wid = (uint32_t)[win windowNumber];
        pthread_mutex_lock(&g_privacy_mutex);
        [g_curtain_window_ids addObject:@(wid)];
        g_privacy_status.curtain_active = true;
        pthread_mutex_unlock(&g_privacy_mutex);
    }
}

static void hide_curtain_windows_on_main(void) {
    if (g_curtain_windows) {
        for (NSWindow *win in g_curtain_windows) {
            [win orderOut:nil];
            [win close];
        }
        [g_curtain_windows removeAllObjects];
    }
    pthread_mutex_lock(&g_privacy_mutex);
    [g_curtain_window_ids removeAllObjects];
    g_privacy_status.curtain_active = false;
    pthread_mutex_unlock(&g_privacy_mutex);
}

LRPrivacyStatus lr_privacy_enable(
    uint32_t display_id,
    bool block_local_input,
    LREmergencyExitCb emergency_cb,
    void *ctx
) {
    CGDirectDisplayID target = (display_id == 0) ? CGMainDisplayID() : display_id;

    pthread_mutex_lock(&g_privacy_mutex);
    g_emergency_cb = emergency_cb;
    g_emergency_ctx = ctx;
    g_privacy_display_id = target;
    g_privacy_status.active = true;

    if (g_saved_brightness < 0.0f) {
        float b = 0.0f;
        bool used_ds = false;
        if (get_display_brightness(target, &b, &used_ds)) {
            g_saved_brightness = b;
            g_used_display_services = used_ds;
        }
    }
    pthread_mutex_unlock(&g_privacy_mutex);

    bool dimmed = set_display_brightness(target, 0.0f);
    pthread_mutex_lock(&g_privacy_mutex);
    g_privacy_status.brightness_dimmed = dimmed;
    pthread_mutex_unlock(&g_privacy_mutex);

    if (NSApp) {
        if ([NSThread isMainThread]) {
            show_curtain_windows_on_main(target);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                show_curtain_windows_on_main(target);
            });
        }
    }

    if (block_local_input) {
        pthread_mutex_lock(&g_privacy_mutex);
        g_event_tap_should_stop = false;
        bool already = g_event_tap_thread_running;
        if (!already) {
            g_event_tap_thread_running = true;
            pthread_create(&g_event_tap_thread, NULL, event_tap_thread_fn, NULL);
        }
        pthread_mutex_unlock(&g_privacy_mutex);
    }

    return lr_privacy_status();
}

LRPrivacyStatus lr_privacy_disable(void) {
    float restore_b = -1.0f;
    CGDirectDisplayID did = 0;
    CFRunLoopRef tap_loop = NULL;
    bool join_thread = false;
    pthread_t th;

    pthread_mutex_lock(&g_privacy_mutex);
    g_event_tap_should_stop = true;
    restore_b = g_saved_brightness;
    g_saved_brightness = -1.0f;
    did = g_privacy_display_id;
    tap_loop = g_event_tap_loop;
    if (g_event_tap_thread_running) {
        g_event_tap_thread_running = false;
        th = g_event_tap_thread;
        join_thread = true;
    }
    g_privacy_status.active = false;
    g_privacy_status.brightness_dimmed = false;
    g_privacy_status.local_input_blocked = false;
    pthread_mutex_unlock(&g_privacy_mutex);

    if (restore_b >= 0.0f) {
        set_display_brightness(did == 0 ? CGMainDisplayID() : did, restore_b);
    }

    if (tap_loop) {
        CFRunLoopStop(tap_loop);
    }
    if (join_thread) {
        pthread_join(th, NULL);
    }

    if (NSApp) {
        if ([NSThread isMainThread]) {
            hide_curtain_windows_on_main();
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                hide_curtain_windows_on_main();
            });
        }
    } else {
        pthread_mutex_lock(&g_privacy_mutex);
        g_privacy_status.curtain_active = false;
        [g_curtain_window_ids removeAllObjects];
        pthread_mutex_unlock(&g_privacy_mutex);
    }

    return lr_privacy_status();
}

LRPrivacyStatus lr_privacy_status(void) {
    pthread_mutex_lock(&g_privacy_mutex);
    LRPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    return st;
}

int32_t lr_privacy_get_excluded_window_ids(uint32_t *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    pthread_mutex_lock(&g_privacy_mutex);
    int32_t written = 0;
    if (g_curtain_window_ids) {
        for (NSNumber *n in g_curtain_window_ids) {
            if (written >= max_count) break;
            out[written++] = [n unsignedIntValue];
        }
    }
    pthread_mutex_unlock(&g_privacy_mutex);
    return written;
}

// ============================================================================
// VideoToolbox Hardware H.264 Encoder (Annex-B output)
// ============================================================================

struct LRH264Encoder {
    VTCompressionSessionRef session;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int32_t gpu_pref;
    bool is_hevc;
    LREncodedPacketCb cb;
    void *ctx;
    pthread_mutex_t lock;
    bool force_next_keyframe;
};

static uint64_t select_metal_gpu_registry_id(int32_t gpu_pref, bool *out_found) {
    if (out_found) *out_found = false;
    if (gpu_pref == 3) return 0;
    @autoreleasepool {
        NSArray<id<MTLDevice>> *devs = MTLCopyAllDevices();
        if (devs.count <= 1) return 0; // Single GPU / Apple Silicon Media Engine
        id<MTLDevice> chosen = nil;
        if (gpu_pref == 0 || gpu_pref == 2) {
            for (id<MTLDevice> d in devs) {
                if (d.isLowPower) {
                    chosen = d;
                    break;
                }
            }
        } else if (gpu_pref == 1) {
            for (id<MTLDevice> d in devs) {
                if (!d.isLowPower) {
                    chosen = d;
                    break;
                }
            }
        }
        if (chosen) {
            if (out_found) *out_found = true;
            return chosen.registryID;
        }
    }
    return 0;
}

int32_t lr_macos_list_gpus(LRGpuInfo *out, int32_t max_count, int32_t gpu_pref) {
    if (!out || max_count <= 0) return 0;
    @autoreleasepool {
        NSArray<id<MTLDevice>> *devs = MTLCopyAllDevices();
        int32_t count = (int32_t)devs.count;
        if (count > max_count) count = max_count;
        int32_t selected_idx = -1;

        for (int32_t i = 0; i < count; i++) {
            id<MTLDevice> d = devs[(NSUInteger)i];
            memset(&out[i], 0, sizeof(out[i]));
            BOOL unified = [d hasUnifiedMemory];
            BOOL is_igpu = unified || d.isLowPower;
            NSString *raw_name = d.name ?: @"Metal GPU";
            NSString *disp_name = unified
                ? [NSString stringWithFormat:@"%@ (Media Engine)", raw_name]
                : raw_name;
            snprintf(out[i].name, sizeof(out[i].name), "%s", disp_name.UTF8String);
            const char *vendor = "Apple";
            if ([raw_name localizedCaseInsensitiveContainsString:@"Intel"]) vendor = "Intel";
            else if ([raw_name localizedCaseInsensitiveContainsString:@"AMD"] ||
                     [raw_name localizedCaseInsensitiveContainsString:@"Radeon"]) vendor = "AMD";
            else if ([raw_name localizedCaseInsensitiveContainsString:@"NVIDIA"]) vendor = "NVIDIA";
            snprintf(out[i].vendor, sizeof(out[i].vendor), "%s", vendor);
            snprintf(out[i].render_node, sizeof(out[i].render_node), "metal://%llu", (unsigned long long)d.registryID);
            out[i].is_integrated = is_igpu;
            out[i].selected_for_codec = false;
        }

        if (gpu_pref == 0 || gpu_pref == 2) {
            for (int32_t i = 0; i < count; i++) {
                if (out[i].is_integrated) {
                    selected_idx = i;
                    break;
                }
            }
            if (selected_idx < 0 && count > 0) selected_idx = 0;
        } else if (gpu_pref == 1) {
            for (int32_t i = 0; i < count; i++) {
                if (!out[i].is_integrated) {
                    selected_idx = i;
                    break;
                }
            }
            if (selected_idx < 0 && count > 0) selected_idx = 0;
        }
        if (selected_idx >= 0) {
            out[selected_idx].selected_for_codec = true;
        }
        return count;
    }
}

static void append_start_code(NSMutableData *dst) {
    static const uint8_t sc[4] = {0x00, 0x00, 0x00, 0x01};
    [dst appendBytes:sc length:4];
}

static void vt_encode_output_cb(
    void *outputCallbackRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTEncodeInfoFlags infoFlags,
    CMSampleBufferRef sampleBuffer
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    if (status != noErr || !sampleBuffer || !CMSampleBufferDataIsReady(sampleBuffer)) {
        return;
    }
    LRH264Encoder *enc = (LRH264Encoder *)outputCallbackRefCon;
    if (!enc || !enc->cb) return;

    bool is_keyframe = false;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFBooleanRef not_sync = NULL;
        if (!CFDictionaryGetValueIfPresent(dict, kCMSampleAttachmentKey_NotSync, (const void **)&not_sync)
            || !CFBooleanGetValue(not_sync)) {
            is_keyframe = true;
        }
    }

    NSMutableData *annexb = [NSMutableData dataWithCapacity:65536];

    if (is_keyframe) {
        CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
        if (fmt) {
            if (enc->is_hevc) {
                for (size_t idx = 0; idx < 3; idx++) {
                    size_t ps_size = 0, ps_count = 0;
                    const uint8_t *ps_ptr = NULL;
                    if (CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt, idx, &ps_ptr, &ps_size, &ps_count, NULL) == noErr && ps_ptr) {
                        append_start_code(annexb);
                        [annexb appendBytes:ps_ptr length:ps_size];
                    }
                }
            } else {
                size_t sps_size = 0, sps_count = 0;
                const uint8_t *sps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 0, &sps_ptr, &sps_size, &sps_count, NULL) == noErr && sps_ptr) {
                    append_start_code(annexb);
                    [annexb appendBytes:sps_ptr length:sps_size];
                }
                size_t pps_size = 0, pps_count = 0;
                const uint8_t *pps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 1, &pps_ptr, &pps_size, &pps_count, NULL) == noErr && pps_ptr) {
                    append_start_code(annexb);
                    [annexb appendBytes:pps_ptr length:pps_size];
                }
            }
        }
    }

    CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
    if (!block) return;

    size_t total_len = 0;
    char *data_ptr = NULL;
    if (CMBlockBufferGetDataPointer(block, 0, NULL, &total_len, &data_ptr) != kCMBlockBufferNoErr) {
        return;
    }

    size_t offset = 0;
    while (offset + 4 <= total_len) {
        uint32_t nalu_len_be = 0;
        memcpy(&nalu_len_be, data_ptr + offset, 4);
        uint32_t nalu_len = CFSwapInt32BigToHost(nalu_len_be);
        offset += 4;
        if (offset + nalu_len > total_len) break;
        append_start_code(annexb);
        [annexb appendBytes:(data_ptr + offset) length:nalu_len];
        offset += nalu_len;
    }

    CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
    uint64_t pts_us = (uint64_t)(CMTimeGetSeconds(pts) * 1000000.0);

    enc->cb(
        enc->ctx,
        (const uint8_t *)annexb.bytes,
        annexb.length,
        enc->width,
        enc->height,
        pts_us,
        is_keyframe,
        enc->is_hevc
    );
}

static bool configure_vt_session(LRH264Encoder *enc) {
    if (enc->session) {
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
    }

    NSMutableDictionary *spec = [NSMutableDictionary dictionary];
    if (enc->gpu_pref == 3) {
        spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder] = @NO;
    } else {
        spec[(__bridge NSString *)kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder] = @YES;
        bool has_gpu = false;
        uint64_t reg_id = select_metal_gpu_registry_id(enc->gpu_pref, &has_gpu);
        if (has_gpu) {
            if (@available(macOS 10.14, *)) {
                spec[(__bridge NSString *)kVTVideoEncoderSpecification_RequiredEncoderGPURegistryID] = @(reg_id);
            }
        }
    }
    CMVideoCodecType vt_codec = enc->is_hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264;
    OSStatus status = VTCompressionSessionCreate(
        kCFAllocatorDefault,
        (int32_t)enc->width,
        (int32_t)enc->height,
        vt_codec,
        (__bridge CFDictionaryRef)spec,
        NULL,
        NULL,
        vt_encode_output_cb,
        enc,
        &enc->session
    );
    if (status != noErr || !enc->session) {
        // Fallback without strict hardware spec dictionary
        status = VTCompressionSessionCreate(
            kCFAllocatorDefault,
            (int32_t)enc->width,
            (int32_t)enc->height,
            vt_codec,
            NULL,
            NULL,
            NULL,
            vt_encode_output_cb,
            enc,
            &enc->session
        );
    }
    if ((status != noErr || !enc->session) && enc->is_hevc) {
        // Final fallback to H.264 if HEVC is unavailable on this hardware.
        enc->is_hevc = false;
        vt_codec = kCMVideoCodecType_H264;
        status = VTCompressionSessionCreate(
            kCFAllocatorDefault,
            (int32_t)enc->width,
            (int32_t)enc->height,
            vt_codec,
            NULL,
            NULL,
            NULL,
            vt_encode_output_cb,
            enc,
            &enc->session
        );
    }
    if (status != noErr || !enc->session) {
        return false;
    }

    VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_RealTime, kCFBooleanTrue);
    VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse);
    VTSessionSetProperty(
        enc->session,
        kVTCompressionPropertyKey_ProfileLevel,
        enc->is_hevc ? kVTProfileLevel_HEVC_Main_AutoLevel : kVTProfileLevel_H264_High_AutoLevel
    );
    int32_t max_gop = (int32_t)(enc->fps * 2);
    CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
    VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
    CFRelease(gop_num);

    int32_t bitrate_bps = (int32_t)(enc->bitrate_kbps * 1000);
    CFNumberRef br_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &bitrate_bps);
    VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_AverageBitRate, br_num);
    CFRelease(br_num);

    int32_t fps_val = (int32_t)enc->fps;
    CFNumberRef fps_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps_val);
    VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_ExpectedFrameRate, fps_num);
    CFRelease(fps_num);

    VTCompressionSessionPrepareToEncodeFrames(enc->session);
    enc->force_next_keyframe = true;
    return true;
}

LRH264Encoder *lr_h264_encoder_create(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LREncodedPacketCb cb,
    void *ctx
) {
    LRH264Encoder *enc = (LRH264Encoder *)calloc(1, sizeof(LRH264Encoder));
    if (!enc) return NULL;
    enc->width = width & ~1u;
    enc->height = height & ~1u;
    enc->fps = fps > 0 ? fps : 60;
    enc->bitrate_kbps = bitrate_kbps > 0 ? bitrate_kbps : 12000;
    enc->gpu_pref = gpu_pref;
    enc->is_hevc = is_hevc;
    enc->cb = cb;
    enc->ctx = ctx;
    pthread_mutex_init(&enc->lock, NULL);

    if (!configure_vt_session(enc)) {
        pthread_mutex_destroy(&enc->lock);
        free(enc);
        return NULL;
    }
    return enc;
}

static bool encode_pixel_buffer(
    LRH264Encoder *enc,
    CVPixelBufferRef pb,
    uint64_t pts_us,
    bool force_keyframe
) {
    if (!enc || !pb) return false;
    pthread_mutex_lock(&enc->lock);
    uint32_t pw = (uint32_t)CVPixelBufferGetWidth(pb) & ~1u;
    uint32_t ph = (uint32_t)CVPixelBufferGetHeight(pb) & ~1u;
    if (pw != enc->width || ph != enc->height || !enc->session) {
        enc->width = pw;
        enc->height = ph;
        if (!configure_vt_session(enc)) {
            pthread_mutex_unlock(&enc->lock);
            return false;
        }
    }

    NSDictionary *frame_props = nil;
    if (force_keyframe || enc->force_next_keyframe) {
        frame_props = @{
            (__bridge NSString *)kVTEncodeFrameOptionKey_ForceKeyFrame: @YES
        };
        enc->force_next_keyframe = false;
    }

    CMTime pts = CMTimeMake((int64_t)pts_us, 1000000);
    CMTime dur = CMTimeMake(1, (int32_t)enc->fps);
    VTEncodeInfoFlags flags = 0;
    OSStatus st = VTCompressionSessionEncodeFrame(
        enc->session,
        pb,
        pts,
        dur,
        (__bridge CFDictionaryRef)frame_props,
        NULL,
        &flags
    );
    pthread_mutex_unlock(&enc->lock);
    return (st == noErr);
}

bool lr_h264_encoder_encode_bgra(
    LRH264Encoder *enc,
    const uint8_t *bgra,
    uint32_t width,
    uint32_t height,
    uint32_t stride,
    uint64_t pts_us,
    bool force_keyframe
) {
    if (!enc || !bgra || width < 2 || height < 2) return false;
    CVPixelBufferRef pb = NULL;
    NSDictionary *attrs = @{
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}
    };
    CVReturn cr = CVPixelBufferCreate(
        kCFAllocatorDefault,
        width,
        height,
        kCVPixelFormatType_32BGRA,
        (__bridge CFDictionaryRef)attrs,
        &pb
    );
    if (cr != kCVReturnSuccess || !pb) return false;

    CVPixelBufferLockBaseAddress(pb, 0);
    uint8_t *dst = (uint8_t *)CVPixelBufferGetBaseAddress(pb);
    size_t dst_stride = CVPixelBufferGetBytesPerRow(pb);
    size_t copy_bytes = (size_t)width * 4;
    for (uint32_t y = 0; y < height; y++) {
        memcpy(dst + y * dst_stride, bgra + (size_t)y * stride, copy_bytes);
    }
    CVPixelBufferUnlockBaseAddress(pb, 0);

    bool ok = encode_pixel_buffer(enc, pb, pts_us, force_keyframe);
    CVPixelBufferRelease(pb);
    return ok;
}

void lr_h264_encoder_set_bitrate(LRH264Encoder *enc, uint32_t bitrate_kbps) {
    if (!enc || bitrate_kbps == 0) return;
    pthread_mutex_lock(&enc->lock);
    enc->bitrate_kbps = bitrate_kbps;
    if (enc->session) {
        int32_t bitrate_bps = (int32_t)(bitrate_kbps * 1000);
        CFNumberRef br = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &bitrate_bps);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_AverageBitRate, br);
        CFRelease(br);
    }
    pthread_mutex_unlock(&enc->lock);
}

void lr_h264_encoder_set_fps(LRH264Encoder *enc, uint32_t fps) {
    if (!enc || fps == 0) return;
    pthread_mutex_lock(&enc->lock);
    enc->fps = fps;
    if (enc->session) {
        int32_t fps_val = (int32_t)fps;
        CFNumberRef fps_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps_val);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_ExpectedFrameRate, fps_num);
        CFRelease(fps_num);
        int32_t max_gop = (int32_t)(fps * 2);
        CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
        CFRelease(gop_num);
    }
    pthread_mutex_unlock(&enc->lock);
}

void lr_h264_encoder_request_keyframe(LRH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    enc->force_next_keyframe = true;
    pthread_mutex_unlock(&enc->lock);
}

bool lr_h264_encoder_set_codec(LRH264Encoder *enc, bool is_hevc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    if (enc->is_hevc == is_hevc && enc->session != NULL) {
        pthread_mutex_unlock(&enc->lock);
        return true;
    }
    enc->is_hevc = is_hevc;
    bool ok = configure_vt_session(enc);
    pthread_mutex_unlock(&enc->lock);
    return ok;
}

void lr_h264_encoder_destroy(LRH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    if (enc->session) {
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
    }
    pthread_mutex_unlock(&enc->lock);
    pthread_mutex_destroy(&enc->lock);
    free(enc);
}

// ============================================================================
// VideoToolbox Hardware H.264 Decoder (Annex-B -> tight RGBA)
// ============================================================================

struct LRH264Decoder {
    VTDecompressionSessionRef session;
    CMVideoFormatDescriptionRef fmt;
    bool is_hevc;
    NSData *last_vps;
    NSData *last_sps;
    NSData *last_pps;
    uint8_t *rgba_buf;
    size_t rgba_cap;
    uint8_t *avcc_buf;
    size_t avcc_cap;
    LRDecodedFrameCb cb;
    LRDecodedSurfaceCb surface_cb;
    int32_t gpu_pref;
    void *ctx;
    pthread_mutex_t lock;
};

static inline void bgra_to_rgba_row(const uint8_t *src, uint8_t *dst, uint32_t width) {
    uint32_t x = 0;
#if defined(__aarch64__)
    static const uint8_t kShuffle[16] = {
        2, 1, 0, 3,
        6, 5, 4, 7,
        10, 9, 8, 11,
        14, 13, 12, 15,
    };
    static const uint8_t kAlpha[16] = {
        0, 0, 0, 255,
        0, 0, 0, 255,
        0, 0, 0, 255,
        0, 0, 0, 255,
    };
    const uint8x16_t tbl = vld1q_u8(kShuffle);
    const uint8x16_t alpha_mask = vld1q_u8(kAlpha);
    for (; x + 4 <= width; x += 4) {
        uint8x16_t px = vld1q_u8(src + (size_t)x * 4);
        uint8x16_t swz = vqtbl1q_u8(px, tbl);
        swz = vorrq_u8(swz, alpha_mask);
        vst1q_u8(dst + (size_t)x * 4, swz);
    }
#endif
    for (; x < width; x++) {
        dst[x * 4 + 0] = src[x * 4 + 2];
        dst[x * 4 + 1] = src[x * 4 + 1];
        dst[x * 4 + 2] = src[x * 4 + 0];
        dst[x * 4 + 3] = 255;
    }
}

static void vt_decode_output_cb(
    void *decompressionOutputRefCon,
    void *sourceFrameRefCon,
    OSStatus status,
    VTDecodeInfoFlags infoFlags,
    CVImageBufferRef imageBuffer,
    CMTime presentationTimeStamp,
    CMTime presentationDuration
) {
    (void)sourceFrameRefCon;
    (void)infoFlags;
    (void)presentationDuration;
    if (status != noErr || !imageBuffer) return;

    LRH264Decoder *dec = (LRH264Decoder *)decompressionOutputRefCon;
    if (!dec) return;

    // Zero-copy GPU path: retain the IOSurface-backed NV12 CVPixelBuffer and hand it straight up.
    if (dec->surface_cb) {
        uint32_t w = (uint32_t)CVPixelBufferGetWidth(imageBuffer);
        uint32_t h = (uint32_t)CVPixelBufferGetHeight(imageBuffer);
        if (w > 0 && h > 0) {
            uint64_t pts_us = (uint64_t)(CMTimeGetSeconds(presentationTimeStamp) * 1000000.0);
            CFRetain(imageBuffer);
            dec->surface_cb(dec->ctx, (void *)imageBuffer, w, h, pts_us);
        }
        return;
    }

    if (!dec->cb) return;

    CVPixelBufferLockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly);
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(imageBuffer);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(imageBuffer);
    size_t bpr = CVPixelBufferGetBytesPerRow(imageBuffer);
    const uint8_t *src = (const uint8_t *)CVPixelBufferGetBaseAddress(imageBuffer);

    if (src && w > 0 && h > 0) {
        size_t out_len = (size_t)w * (size_t)h * 4;
        if (out_len > dec->rgba_cap) {
            uint8_t *nb = (uint8_t *)realloc(dec->rgba_buf, out_len);
            if (nb) {
                dec->rgba_buf = nb;
                dec->rgba_cap = out_len;
            }
        }
        if (dec->rgba_buf && dec->rgba_cap >= out_len) {
            for (uint32_t y = 0; y < h; y++) {
                const uint8_t *srow = src + y * bpr;
                uint8_t *drow = dec->rgba_buf + (size_t)y * w * 4;
                bgra_to_rgba_row(srow, drow, w);
            }
            uint64_t pts_us = (uint64_t)(CMTimeGetSeconds(presentationTimeStamp) * 1000000.0);
            dec->cb(dec->ctx, dec->rgba_buf, w, h, pts_us);
        }
    }
    CVPixelBufferUnlockBaseAddress(imageBuffer, kCVPixelBufferLock_ReadOnly);
}

static size_t find_start_code(const uint8_t *data, size_t len, size_t from, size_t *sc_len) {
    for (size_t i = from; i + 3 <= len; i++) {
        if (data[i] == 0 && data[i + 1] == 0) {
            if (data[i + 2] == 1) {
                if (sc_len) *sc_len = 3;
                return i;
            }
            if (i + 4 <= len && data[i + 2] == 0 && data[i + 3] == 1) {
                if (sc_len) *sc_len = 4;
                return i;
            }
        }
    }
    return len;
}

static bool create_vt_decompression_session(LRH264Decoder *dec) {
    NSDictionary *dest_attrs = dec->surface_cb
        ? @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey:
                @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
            (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{},
            (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
        }
        : @{
            (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_32BGRA),
        };
    NSMutableDictionary *spec = [NSMutableDictionary dictionary];
    if (dec->gpu_pref == 3) {
        spec[(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder] = @NO;
    } else {
        spec[(__bridge NSString *)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder] = @YES;
        bool has_gpu = false;
        uint64_t reg_id = select_metal_gpu_registry_id(dec->gpu_pref, &has_gpu);
        if (has_gpu) {
            if (@available(macOS 10.14, *)) {
                spec[(__bridge NSString *)kVTVideoDecoderSpecification_RequiredDecoderGPURegistryID] = @(reg_id);
            }
        }
    }
    VTDecompressionOutputCallbackRecord cb_rec = {
        .decompressionOutputCallback = vt_decode_output_cb,
        .decompressionOutputRefCon = dec,
    };
    OSStatus st = VTDecompressionSessionCreate(
        kCFAllocatorDefault,
        dec->fmt,
        (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)dest_attrs,
        &cb_rec,
        &dec->session
    );
    if (st != noErr || !dec->session) {
        st = VTDecompressionSessionCreate(
            kCFAllocatorDefault,
            dec->fmt,
            NULL,
            (__bridge CFDictionaryRef)dest_attrs,
            &cb_rec,
            &dec->session
        );
        if (st != noErr || !dec->session) {
            return false;
        }
    }
    VTSessionSetProperty(dec->session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    return true;
}

static bool rebuild_decoder_session(LRH264Decoder *dec, NSData *sps, NSData *pps) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }

    const uint8_t *param_ptrs[2] = {(const uint8_t *)sps.bytes, (const uint8_t *)pps.bytes};
    size_t param_sizes[2] = {sps.length, pps.length};
    OSStatus st = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault,
        2,
        param_ptrs,
        param_sizes,
        4,
        &dec->fmt
    );
    if (st != noErr || !dec->fmt) return false;
    if (!create_vt_decompression_session(dec)) return false;
    dec->last_vps = nil;
    dec->last_sps = [sps copy];
    dec->last_pps = [pps copy];
    return true;
}

static bool rebuild_hevc_decoder_session(LRH264Decoder *dec, NSData *vps, NSData *sps, NSData *pps) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }

    const uint8_t *param_ptrs[3] = {
        (const uint8_t *)vps.bytes,
        (const uint8_t *)sps.bytes,
        (const uint8_t *)pps.bytes,
    };
    size_t param_sizes[3] = {vps.length, sps.length, pps.length};
    OSStatus st = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        kCFAllocatorDefault,
        3,
        param_ptrs,
        param_sizes,
        4,
        NULL,
        &dec->fmt
    );
    if (st != noErr || !dec->fmt) return false;
    if (!create_vt_decompression_session(dec)) return false;
    dec->last_vps = [vps copy];
    dec->last_sps = [sps copy];
    dec->last_pps = [pps copy];
    return true;
}

LRH264Decoder *lr_h264_decoder_create(bool is_hevc, LRDecodedFrameCb cb, void *ctx) {
    LRH264Decoder *dec = (LRH264Decoder *)calloc(1, sizeof(LRH264Decoder));
    if (!dec) return NULL;
    dec->is_hevc = is_hevc;
    dec->cb = cb;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);
    return dec;
}

LRH264Decoder *lr_h264_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRDecodedSurfaceCb cb,
    void *ctx
) {
    LRH264Decoder *dec = (LRH264Decoder *)calloc(1, sizeof(LRH264Decoder));
    if (!dec) return NULL;
    dec->is_hevc = is_hevc;
    dec->surface_cb = cb;
    dec->gpu_pref = gpu_pref;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);
    return dec;
}

void *lr_cvpixelbuffer_retain(void *pb) {
    if (!pb) return NULL;
    return (void *)CFRetain((CFTypeRef)pb);
}

void lr_cvpixelbuffer_release(void *pb) {
    if (!pb) return;
    CFRelease((CFTypeRef)pb);
}

static inline uint8_t clamp_u8_int(int v) {
    return v < 0 ? 0 : (v > 255 ? 255 : (uint8_t)v);
}

bool lr_cvpixelbuffer_nv12_to_rgba(void *pb_ptr, uint8_t *out_rgba, size_t out_len) {
    if (!pb_ptr || !out_rgba) return false;
    CVPixelBufferRef pb = (CVPixelBufferRef)pb_ptr;
    uint32_t w = (uint32_t)CVPixelBufferGetWidth(pb);
    uint32_t h = (uint32_t)CVPixelBufferGetHeight(pb);
    if (w == 0 || h == 0 || out_len < (size_t)w * (size_t)h * 4) return false;

    CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    const uint8_t *y_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    const uint8_t *uv_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
    bool ok = (y_plane != NULL && uv_plane != NULL);
    if (ok) {
        // BT.709 video-range YCbCr -> RGBA (fixed-point integer math)
        for (uint32_t y = 0; y < h; y++) {
            const uint8_t *yr = y_plane + y * y_stride;
            const uint8_t *uvr = uv_plane + (y / 2) * uv_stride;
            uint8_t *dst = out_rgba + (size_t)y * w * 4;
            for (uint32_t x = 0; x < w; x++) {
                int c = (int)yr[x] - 16;
                int d = (int)uvr[(x & ~1u)] - 128;
                int e = (int)uvr[(x & ~1u) + 1] - 128;
                int r = (298 * c + 459 * e + 128) >> 8;
                int g = (298 * c - 55 * d - 136 * e + 128) >> 8;
                int b = (298 * c + 541 * d + 128) >> 8;
                dst[x * 4 + 0] = clamp_u8_int(r);
                dst[x * 4 + 1] = clamp_u8_int(g);
                dst[x * 4 + 2] = clamp_u8_int(b);
                dst[x * 4 + 3] = 255;
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    return ok;
}

bool lr_metal_create_nv12_textures(
    void *mtl_device_ptr,
    void *cv_pixel_buffer_ptr,
    void **out_y_tex,
    void **out_uv_tex
) {
    if (!mtl_device_ptr || !cv_pixel_buffer_ptr || !out_y_tex || !out_uv_tex) return false;
    *out_y_tex = NULL;
    *out_uv_tex = NULL;

    id<MTLDevice> dev = (__bridge id<MTLDevice>)mtl_device_ptr;
    CVPixelBufferRef pb = (CVPixelBufferRef)cv_pixel_buffer_ptr;
    IOSurfaceRef surface = CVPixelBufferGetIOSurface(pb);
    if (!surface) return false;

    size_t y_w = CVPixelBufferGetWidthOfPlane(pb, 0);
    size_t y_h = CVPixelBufferGetHeightOfPlane(pb, 0);
    size_t uv_w = CVPixelBufferGetWidthOfPlane(pb, 1);
    size_t uv_h = CVPixelBufferGetHeightOfPlane(pb, 1);
    if (y_w == 0 || y_h == 0 || uv_w == 0 || uv_h == 0) return false;

    MTLStorageMode mode = [dev hasUnifiedMemory] ? MTLStorageModeShared : MTLStorageModeManaged;

    MTLTextureDescriptor *y_desc = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatR8Unorm
                                     width:y_w
                                    height:y_h
                                 mipmapped:NO];
    y_desc.usage = MTLTextureUsageShaderRead;
    y_desc.storageMode = mode;

    MTLTextureDescriptor *uv_desc = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRG8Unorm
                                     width:uv_w
                                    height:uv_h
                                 mipmapped:NO];
    uv_desc.usage = MTLTextureUsageShaderRead;
    uv_desc.storageMode = mode;

    id<MTLTexture> y_tex = [dev newTextureWithDescriptor:y_desc iosurface:surface plane:0];
    id<MTLTexture> uv_tex = [dev newTextureWithDescriptor:uv_desc iosurface:surface plane:1];
    if (!y_tex || !uv_tex) {
        return false;
    }

    *out_y_tex = (__bridge_retained void *)y_tex;
    *out_uv_tex = (__bridge_retained void *)uv_tex;
    return true;
}

void *lr_metal_default_device(void) {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    return dev ? (__bridge_retained void *)dev : NULL;
}

void lr_metal_release_obj(void *obj) {
    if (!obj) return;
    id o = (__bridge_transfer id)obj;
    (void)o;
}

bool lr_h264_decoder_decode_annexb(
    LRH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
) {
    if (!dec || !data || len < 4) return false;
    pthread_mutex_lock(&dec->lock);

    NSData *new_vps = nil;
    NSData *new_sps = nil;
    NSData *new_pps = nil;

    // Reuse AVCC scratch buffer to avoid per-frame ObjC NSMutableData allocations.
    size_t need_cap = len + 64;
    if (need_cap > dec->avcc_cap) {
        uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, need_cap);
        if (!nb) {
            pthread_mutex_unlock(&dec->lock);
            return false;
        }
        dec->avcc_buf = nb;
        dec->avcc_cap = need_cap;
    }
    size_t avcc_len = 0;

    size_t sc_len = 0;
    size_t pos = find_start_code(data, len, 0, &sc_len);
    while (pos < len) {
        size_t nalu_start = pos + sc_len;
        size_t next_sc_len = 0;
        size_t next_pos = find_start_code(data, len, nalu_start, &next_sc_len);
        size_t nalu_len = next_pos - nalu_start;

        if (nalu_len > 0) {
            if (dec->is_hevc) {
                uint8_t nalu_type = (data[nalu_start] >> 1) & 0x3F;
                if (nalu_type == 32) {
                    new_vps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                } else if (nalu_type == 33) {
                    new_sps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                } else if (nalu_type == 34) {
                    new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                } else if (nalu_type != 35 && nalu_type != 39 && nalu_type != 40) {
                    size_t grow_need = avcc_len + 4 + nalu_len;
                    if (grow_need > dec->avcc_cap) {
                        size_t ncap = grow_need + 4096;
                        uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, ncap);
                        if (!nb) {
                            pthread_mutex_unlock(&dec->lock);
                            return false;
                        }
                        dec->avcc_buf = nb;
                        dec->avcc_cap = ncap;
                    }
                    uint32_t be_len = CFSwapInt32HostToBig((uint32_t)nalu_len);
                    memcpy(dec->avcc_buf + avcc_len, &be_len, 4);
                    memcpy(dec->avcc_buf + avcc_len + 4, data + nalu_start, nalu_len);
                    avcc_len += 4 + nalu_len;
                }
            } else {
                uint8_t nalu_type = data[nalu_start] & 0x1F;
                if (nalu_type == 7) {
                    new_sps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                } else if (nalu_type == 8) {
                    new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                } else if (nalu_type != 9 && nalu_type != 6) {
                    size_t grow_need = avcc_len + 4 + nalu_len;
                    if (grow_need > dec->avcc_cap) {
                        size_t ncap = grow_need + 4096;
                        uint8_t *nb = (uint8_t *)realloc(dec->avcc_buf, ncap);
                        if (!nb) {
                            pthread_mutex_unlock(&dec->lock);
                            return false;
                        }
                        dec->avcc_buf = nb;
                        dec->avcc_cap = ncap;
                    }
                    uint32_t be_len = CFSwapInt32HostToBig((uint32_t)nalu_len);
                    memcpy(dec->avcc_buf + avcc_len, &be_len, 4);
                    memcpy(dec->avcc_buf + avcc_len + 4, data + nalu_start, nalu_len);
                    avcc_len += 4 + nalu_len;
                }
            }
        }
        pos = next_pos;
        sc_len = next_sc_len;
    }

    if (dec->is_hevc) {
        if (new_vps && new_sps && new_pps) {
            bool changed = !dec->last_vps || !dec->last_sps || !dec->last_pps
                || ![dec->last_vps isEqualToData:new_vps]
                || ![dec->last_sps isEqualToData:new_sps]
                || ![dec->last_pps isEqualToData:new_pps];
            if (changed) {
                if (!rebuild_hevc_decoder_session(dec, new_vps, new_sps, new_pps)) {
                    pthread_mutex_unlock(&dec->lock);
                    return false;
                }
            }
        }
    } else if (new_sps && new_pps) {
        bool changed = !dec->last_sps || !dec->last_pps
            || ![dec->last_sps isEqualToData:new_sps]
            || ![dec->last_pps isEqualToData:new_pps];
        if (changed) {
            if (!rebuild_decoder_session(dec, new_sps, new_pps)) {
                pthread_mutex_unlock(&dec->lock);
                return false;
            }
        }
    }

    if (!dec->session || !dec->fmt || avcc_len == 0) {
        pthread_mutex_unlock(&dec->lock);
        return (new_vps != nil || new_sps != nil || new_pps != nil);
    }

    CMBlockBufferRef block = NULL;
    OSStatus st = CMBlockBufferCreateWithMemoryBlock(
        kCFAllocatorDefault,
        NULL,
        avcc_len,
        kCFAllocatorDefault,
        NULL,
        0,
        avcc_len,
        0,
        &block
    );
    if (st != noErr || !block) {
        pthread_mutex_unlock(&dec->lock);
        return false;
    }
    CMBlockBufferReplaceDataBytes(dec->avcc_buf, block, 0, avcc_len);

    CMSampleBufferRef sample = NULL;
    const size_t sample_size = avcc_len;
    CMSampleTimingInfo timing = {
        .duration = kCMTimeInvalid,
        .presentationTimeStamp = CMTimeMake((int64_t)pts_us, 1000000),
        .decodeTimeStamp = kCMTimeInvalid,
    };
    st = CMSampleBufferCreateReady(
        kCFAllocatorDefault,
        block,
        dec->fmt,
        1,
        1,
        &timing,
        1,
        &sample_size,
        &sample
    );
    CFRelease(block);
    if (st != noErr || !sample) {
        pthread_mutex_unlock(&dec->lock);
        return false;
    }

    VTDecodeInfoFlags out_flags = 0;
    st = VTDecompressionSessionDecodeFrame(
        dec->session,
        sample,
        0, // synchronous low-latency decode (callback runs inline before return)
        NULL,
        &out_flags
    );
    CFRelease(sample);
    pthread_mutex_unlock(&dec->lock);
    return (st == noErr);
}

void lr_h264_decoder_destroy(LRH264Decoder *dec) {
    if (!dec) return;
    pthread_mutex_lock(&dec->lock);
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
    if (dec->fmt) {
        CFRelease(dec->fmt);
        dec->fmt = NULL;
    }
    if (dec->rgba_buf) {
        free(dec->rgba_buf);
        dec->rgba_buf = NULL;
        dec->rgba_cap = 0;
    }
    if (dec->avcc_buf) {
        free(dec->avcc_buf);
        dec->avcc_buf = NULL;
        dec->avcc_cap = 0;
    }
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;
    pthread_mutex_unlock(&dec->lock);
    pthread_mutex_destroy(&dec->lock);
    free(dec);
}

// ============================================================================
// ScreenCaptureKit + VideoToolbox Zero-Copy Capture Pipeline
// ============================================================================

@interface LRCaptureDelegate : NSObject <SCStreamOutput, SCStreamDelegate>
@property (nonatomic, assign) LRH264Encoder *encoder;
@property (nonatomic, assign) uint64_t startUptimeNs;
@end

@implementation LRCaptureDelegate
- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (type != SCStreamOutputTypeScreen || !self.encoder) return;
    if (!CMSampleBufferDataIsReady(sampleBuffer)) return;

    CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) return;

    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    uint64_t pts_us = (now_ns >= self.startUptimeNs) ? (now_ns - self.startUptimeNs) / 1000 : 0;
    encode_pixel_buffer(self.encoder, pb, pts_us, false);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
}
@end

struct LRCaptureSession {
    SCStream *stream;
    LRCaptureDelegate *delegate;
    LRH264Encoder *encoder;
    dispatch_queue_t sample_queue;
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    bool show_cursor;
    bool is_hevc;
};

static SCShareableContent *fetch_shareable_content_sync(NSError **out_err) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block SCShareableContent *result = nil;
    __block NSError *err = nil;
    [SCShareableContent getShareableContentWithCompletionHandler:^(SCShareableContent *content, NSError *error) {
        result = content;
        err = error;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_time_t timeout = dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC));
    if (dispatch_semaphore_wait(sem, timeout) != 0) {
        if (out_err) {
            *out_err = [NSError errorWithDomain:@"LANRemote" code:-1 userInfo:@{
                NSLocalizedDescriptionKey: @"Timed out waiting for SCShareableContent"
            }];
        }
        return nil;
    }
    if (out_err) *out_err = err;
    return result;
}

static SCContentFilter *build_filter(
    SCShareableContent *content,
    uint32_t display_id,
    const uint32_t *excluded_ids,
    int32_t excluded_count
) {
    SCDisplay *target = nil;
    for (SCDisplay *d in content.displays) {
        if (d.displayID == display_id) {
            target = d;
            break;
        }
    }
    if (!target) target = content.displays.firstObject;
    if (!target) return nil;

    NSMutableArray<SCWindow *> *excluded = [NSMutableArray array];
    if (excluded_ids && excluded_count > 0) {
        for (SCWindow *w in content.windows) {
            for (int32_t i = 0; i < excluded_count; i++) {
                if (w.windowID == excluded_ids[i]) {
                    [excluded addObject:w];
                    break;
                }
            }
        }
    }
    return [[SCContentFilter alloc] initWithDisplay:target excludingWindows:excluded];
}

static SCStreamConfiguration *build_stream_config(uint32_t width, uint32_t height, uint32_t fps, bool show_cursor) {
    SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
    cfg.width = (size_t)(width & ~1u);
    cfg.height = (size_t)(height & ~1u);
    cfg.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
    cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)(fps > 0 ? fps : 60));
    cfg.queueDepth = 3;
    cfg.showsCursor = show_cursor ? YES : NO;
    return cfg;
}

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
) {
    if (@available(macOS 12.3, *)) {
        NSError *sc_err = nil;
        SCShareableContent *content = fetch_shareable_content_sync(&sc_err);
        if (!content) {
            write_err(err_buf, err_buf_len, sc_err ? sc_err.localizedDescription.UTF8String : "no shareable content");
            return NULL;
        }
        SCContentFilter *filter = build_filter(content, display_id, excluded_window_ids, excluded_count);
        if (!filter) {
            write_err(err_buf, err_buf_len, "no display found for capture");
            return NULL;
        }

        uint32_t safe_w = width & ~1u;
        uint32_t safe_h = height & ~1u;
        if (safe_w < 320) safe_w = 320;
        if (safe_h < 240) safe_h = 240;

        LRH264Encoder *enc = lr_h264_encoder_create(safe_w, safe_h, fps, bitrate_kbps, gpu_pref, is_hevc, cb, ctx);
        if (!enc) {
            write_err(err_buf, err_buf_len, "failed to create VideoToolbox encoder");
            return NULL;
        }

        LRCaptureDelegate *delegate = [[LRCaptureDelegate alloc] init];
        delegate.encoder = enc;
        delegate.startUptimeNs = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);

        SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, fps, false);
        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
        dispatch_queue_t q = dispatch_queue_create("com.lanremote.capture", DISPATCH_QUEUE_SERIAL);

        NSError *add_err = nil;
        if (![stream addStreamOutput:delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:q error:&add_err]) {
            write_err(err_buf, err_buf_len, add_err ? add_err.localizedDescription.UTF8String : "addStreamOutput failed");
            lr_h264_encoder_destroy(enc);
            return NULL;
        }

        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block NSError *start_err = nil;
        [stream startCaptureWithCompletionHandler:^(NSError *error) {
            start_err = error;
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
        if (start_err) {
            write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
            lr_h264_encoder_destroy(enc);
            return NULL;
        }

        LRCaptureSession *sess = (LRCaptureSession *)calloc(1, sizeof(LRCaptureSession));
        sess->stream = stream;
        sess->delegate = delegate;
        sess->encoder = enc;
        sess->sample_queue = q;
        sess->display_id = display_id;
        sess->width = safe_w;
        sess->height = safe_h;
        sess->fps = fps;
        sess->is_hevc = enc->is_hevc;
        return sess;
    }
    write_err(err_buf, err_buf_len, "ScreenCaptureKit requires macOS 12.3+");
    return NULL;
}

bool lr_capture_reconfigure(
    LRCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    const uint32_t *excluded_window_ids,
    int32_t excluded_count
) {
    if (!sess || !sess->stream) return false;
    uint32_t safe_w = width & ~1u;
    uint32_t safe_h = height & ~1u;
    if (safe_w < 320) safe_w = 320;
    if (safe_h < 240) safe_h = 240;

    if (fps > 0 && fps != sess->fps) {
        sess->fps = fps;
        lr_h264_encoder_set_fps(sess->encoder, fps);
    }
    if (bitrate_kbps > 0) {
        lr_h264_encoder_set_bitrate(sess->encoder, bitrate_kbps);
    }

    SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, sess->fps, sess->show_cursor);
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block bool ok = true;
    [sess->stream updateConfiguration:cfg completionHandler:^(NSError *error) {
        if (error) ok = false;
        dispatch_semaphore_signal(sem);
    }];
    dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));

    NSError *sc_err = nil;
    SCShareableContent *content = fetch_shareable_content_sync(&sc_err);
    if (content) {
        SCContentFilter *filter = build_filter(content, display_id, excluded_window_ids, excluded_count);
        if (filter) {
            dispatch_semaphore_t fsem = dispatch_semaphore_create(0);
            [sess->stream updateContentFilter:filter completionHandler:^(NSError *error) {
                if (error) ok = false;
                dispatch_semaphore_signal(fsem);
            }];
            dispatch_semaphore_wait(fsem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
        }
    }

    sess->display_id = display_id;
    sess->width = safe_w;
    sess->height = safe_h;
    lr_h264_encoder_request_keyframe(sess->encoder);
    return ok;
}

void lr_capture_request_keyframe(LRCaptureSession *sess) {
    if (!sess || !sess->encoder) return;
    lr_h264_encoder_request_keyframe(sess->encoder);
}

bool lr_capture_set_show_cursor(LRCaptureSession *sess, bool show) {
    if (!sess || !sess->stream) return false;
    sess->show_cursor = show;
    SCStreamConfiguration *cfg = build_stream_config(sess->width, sess->height, sess->fps, show);
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block bool ok = true;
    [sess->stream updateConfiguration:cfg completionHandler:^(NSError *error) {
        if (error) ok = false;
        dispatch_semaphore_signal(sem);
    }];
    long wait_res = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
    return (wait_res == 0) && ok;
}

bool lr_capture_set_codec(LRCaptureSession *sess, bool is_hevc) {
    if (!sess || !sess->encoder) return false;
    bool ok = lr_h264_encoder_set_codec(sess->encoder, is_hevc);
    if (ok) {
        sess->is_hevc = sess->encoder->is_hevc;
    }
    return ok;
}

void lr_capture_stop(LRCaptureSession *sess) {
    if (!sess) return;
    if (sess->stream) {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
            (void)error;
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
        sess->stream = nil;
    }
    if (sess->delegate) {
        sess->delegate.encoder = NULL;
        sess->delegate = nil;
    }
    if (sess->encoder) {
        lr_h264_encoder_destroy(sess->encoder);
        sess->encoder = NULL;
    }
    sess->sample_queue = nil;
    free(sess);
}

// ============================================================================
// Input Injection (Tagged with LR_REMOTE_EVENT_TAG)
// ============================================================================

static pthread_once_t g_input_src_once = PTHREAD_ONCE_INIT;
static CGEventSourceRef g_input_event_source = NULL;
static pthread_mutex_t g_bounds_mutex = PTHREAD_MUTEX_INITIALIZER;
static uint32_t g_cached_bounds_did = 0xFFFFFFFFu;
static CGRect g_cached_bounds = {0};
static uint64_t g_cached_bounds_ns = 0;

static void init_input_event_source(void) {
    g_input_event_source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    if (g_input_event_source) {
        CGEventSourceSetLocalEventsSuppressionInterval(g_input_event_source, 0.0);
    }
}

static CGEventSourceRef shared_input_event_source(void) {
    pthread_once(&g_input_src_once, init_input_event_source);
    return g_input_event_source;
}

static void invalidate_display_bounds_cache(void) {
    pthread_mutex_lock(&g_bounds_mutex);
    g_cached_bounds_did = 0xFFFFFFFFu;
    g_cached_bounds_ns = 0;
    pthread_mutex_unlock(&g_bounds_mutex);
}

static CGRect cached_display_bounds(uint32_t display_id) {
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_lock(&g_bounds_mutex);
    if (g_cached_bounds_did != display_id || (now - g_cached_bounds_ns) >= 5000000000ULL) {
        CGDirectDisplayID did = (display_id == 0) ? CGMainDisplayID() : display_id;
        g_cached_bounds = CGDisplayBounds(did);
        g_cached_bounds_did = display_id;
        g_cached_bounds_ns = now;
    }
    CGRect bounds = g_cached_bounds;
    pthread_mutex_unlock(&g_bounds_mutex);
    return bounds;
}

static CGPoint norm_to_display_point(uint32_t display_id, float norm_x, float norm_y) {
    CGRect bounds = cached_display_bounds(display_id);
    double nx = norm_x < 0.0f ? 0.0 : (norm_x > 1.0f ? 1.0 : norm_x);
    double ny = norm_y < 0.0f ? 0.0 : (norm_y > 1.0f ? 1.0 : norm_y);
    return CGPointMake(bounds.origin.x + nx * bounds.size.width,
                       bounds.origin.y + ny * bounds.size.height);
}

static void post_tagged_event(CGEventRef ev) {
    if (!ev) return;
    CGEventSetIntegerValueField(ev, kCGEventSourceUserData, LR_REMOTE_EVENT_TAG);
    CGEventPost(kCGHIDEventTap, ev);
    CFRelease(ev);
}

static _Atomic bool g_left_btn_down = false;
static _Atomic bool g_right_btn_down = false;

bool lr_input_mouse_move(uint32_t display_id, float norm_x, float norm_y) {
    CGEventSourceRef src = shared_input_event_source();
    CGPoint pt = norm_to_display_point(display_id, norm_x, norm_y);
    CGEventType type = kCGEventMouseMoved;
    CGMouseButton btn = kCGMouseButtonLeft;
    if (g_left_btn_down) {
        type = kCGEventLeftMouseDragged;
        btn = kCGMouseButtonLeft;
    } else if (g_right_btn_down) {
        type = kCGEventRightMouseDragged;
        btn = kCGMouseButtonRight;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_move_relative(uint32_t display_id, float dx, float dy) {
    CGEventRef cur_ev = CGEventCreate(NULL);
    CGPoint pt = cur_ev ? CGEventGetLocation(cur_ev) : CGPointZero;
    if (cur_ev) CFRelease(cur_ev);

    CGRect bounds = cached_display_bounds(display_id);
    pt.x += (double)dx;
    pt.y += (double)dy;
    if (pt.x < bounds.origin.x) pt.x = bounds.origin.x;
    if (pt.x > bounds.origin.x + bounds.size.width - 1.0) pt.x = bounds.origin.x + bounds.size.width - 1.0;
    if (pt.y < bounds.origin.y) pt.y = bounds.origin.y;
    if (pt.y > bounds.origin.y + bounds.size.height - 1.0) pt.y = bounds.origin.y + bounds.size.height - 1.0;

    CGEventSourceRef src = shared_input_event_source();
    CGEventType type = kCGEventMouseMoved;
    CGMouseButton btn = kCGMouseButtonLeft;
    if (g_left_btn_down) {
        type = kCGEventLeftMouseDragged;
        btn = kCGMouseButtonLeft;
    } else if (g_right_btn_down) {
        type = kCGEventRightMouseDragged;
        btn = kCGMouseButtonRight;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaX, (int64_t)llround((double)dx));
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaY, (int64_t)llround((double)dy));
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_button_relative(int32_t button, bool pressed) {
    CGEventRef cur_ev = CGEventCreate(NULL);
    CGPoint pt = cur_ev ? CGEventGetLocation(cur_ev) : CGPointZero;
    if (cur_ev) CFRelease(cur_ev);

    CGEventSourceRef src = shared_input_event_source();
    CGEventType type;
    CGMouseButton btn;
    if (button == 0) {
        g_left_btn_down = pressed;
        type = pressed ? kCGEventLeftMouseDown : kCGEventLeftMouseUp;
        btn = kCGMouseButtonLeft;
    } else if (button == 1) {
        g_right_btn_down = pressed;
        type = pressed ? kCGEventRightMouseDown : kCGEventRightMouseUp;
        btn = kCGMouseButtonRight;
    } else {
        type = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
        btn = (CGMouseButton)button;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_button(
    uint32_t display_id,
    float norm_x,
    float norm_y,
    int32_t button,
    bool pressed
) {
    CGEventSourceRef src = shared_input_event_source();
    CGPoint pt = norm_to_display_point(display_id, norm_x, norm_y);
    CGEventType type;
    CGMouseButton btn;
    if (button == 0) {
        g_left_btn_down = pressed;
        type = pressed ? kCGEventLeftMouseDown : kCGEventLeftMouseUp;
        btn = kCGMouseButtonLeft;
    } else if (button == 1) {
        g_right_btn_down = pressed;
        type = pressed ? kCGEventRightMouseDown : kCGEventRightMouseUp;
        btn = kCGMouseButtonRight;
    } else {
        type = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
        btn = (CGMouseButton)button;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_wheel(float dx, float dy) {
    CGEventSourceRef src = shared_input_event_source();
    CGEventRef ev = CGEventCreateScrollWheelEvent(
        src,
        kCGScrollEventUnitPixel,
        2,
        (int32_t)dy,
        (int32_t)dx
    );
    if (!ev) return false;
    post_tagged_event(ev);
    return true;
}

bool lr_input_key(uint16_t vk_code, bool pressed, bool shift, bool ctrl, bool alt, bool meta) {
    CGEventSourceRef src = shared_input_event_source();
    CGEventRef ev = CGEventCreateKeyboardEvent(src, (CGKeyCode)vk_code, pressed);
    if (!ev) return false;
    CGEventFlags flags = 0;
    if (shift) flags |= kCGEventFlagMaskShift;
    if (ctrl) flags |= kCGEventFlagMaskControl;
    if (alt) flags |= kCGEventFlagMaskAlternate;
    if (meta) flags |= kCGEventFlagMaskCommand;
    CGEventSetFlags(ev, flags);
    post_tagged_event(ev);
    return true;
}

// ============================================================================
// Clipboard (NSPasteboard: File URLs, PNG Image, UTF-8 Text)
// ============================================================================

uint64_t lr_clipboard_change_count(void) {
    @autoreleasepool {
        NSInteger c = [[NSPasteboard generalPasteboard] changeCount];
        return c >= 0 ? (uint64_t)c : 0;
    }
}

int32_t lr_clipboard_read(uint8_t **out_data, size_t *out_len) {
    if (!out_data || !out_len) return 0;
    *out_data = NULL;
    *out_len = 0;
    @autoreleasepool {
        NSPasteboard *pb = [NSPasteboard generalPasteboard];

        // 1. Check file URLs first
        NSDictionary *opts = @{NSPasteboardURLReadingFileURLsOnlyKey: @YES};
        NSArray<NSURL *> *urls = [pb readObjectsForClasses:@[[NSURL class]] options:opts];
        if (urls && urls.count > 0) {
            NSMutableArray<NSString *> *paths = [NSMutableArray arrayWithCapacity:urls.count];
            for (NSURL *u in urls) {
                if (u.isFileURL && u.path) {
                    [paths addObject:u.path];
                }
            }
            if (paths.count > 0) {
                NSString *joined = [paths componentsJoinedByString:@"\n"];
                NSData *utf8 = [joined dataUsingEncoding:NSUTF8StringEncoding];
                if (utf8.length > 0) {
                    uint8_t *buf = (uint8_t *)malloc(utf8.length);
                    if (!buf) return 0;
                    memcpy(buf, utf8.bytes, utf8.length);
                    *out_data = buf;
                    *out_len = utf8.length;
                    return 3;
                }
            }
        }

        // 2. Check PNG image (or TIFF converted to PNG)
        NSData *png = [pb dataForType:NSPasteboardTypePNG];
        if (!png) {
            NSData *tiff = [pb dataForType:NSPasteboardTypeTIFF];
            if (tiff) {
                NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:tiff];
                if (rep) {
                    png = [rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
                }
            }
        }
        if (png && png.length > 0 && png.length <= 12 * 1024 * 1024) {
            uint8_t *buf = (uint8_t *)malloc(png.length);
            if (!buf) return 0;
            memcpy(buf, png.bytes, png.length);
            *out_data = buf;
            *out_len = png.length;
            return 2;
        }

        // 3. Plain UTF-8 text
        NSString *text = [pb stringForType:NSPasteboardTypeString];
        if (text && text.length > 0) {
            NSData *utf8 = [text dataUsingEncoding:NSUTF8StringEncoding];
            if (utf8.length > 0 && utf8.length <= 8 * 1024 * 1024) {
                uint8_t *buf = (uint8_t *)malloc(utf8.length);
                if (!buf) return 0;
                memcpy(buf, utf8.bytes, utf8.length);
                *out_data = buf;
                *out_len = utf8.length;
                return 1;
            }
        }
        return 0;
    }
}

void lr_clipboard_free_buffer(uint8_t *buf) {
    if (buf) free(buf);
}

bool lr_clipboard_write_text(const char *utf8) {
    if (!utf8) return false;
    @autoreleasepool {
        NSString *s = [NSString stringWithUTF8String:utf8];
        if (!s) return false;
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        return [pb setString:s forType:NSPasteboardTypeString];
    }
}

bool lr_clipboard_write_png(const uint8_t *png_data, size_t len) {
    if (!png_data || len == 0) return false;
    @autoreleasepool {
        NSData *d = [NSData dataWithBytes:png_data length:len];
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        return [pb setData:d forType:NSPasteboardTypePNG];
    }
}

bool lr_clipboard_write_file_urls(const char *const *paths, int32_t count) {
    if (!paths || count <= 0) return false;
    @autoreleasepool {
        NSMutableArray<NSURL *> *urls = [NSMutableArray arrayWithCapacity:(NSUInteger)count];
        for (int32_t i = 0; i < count; i++) {
            if (!paths[i]) continue;
            NSString *p = [NSString stringWithUTF8String:paths[i]];
            if (p) {
                [urls addObject:[NSURL fileURLWithPath:p]];
            }
        }
        if (urls.count == 0) return false;
        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];
        return [pb writeObjects:urls];
    }
}


// ============================================================================
// System Audio Capture (ScreenCaptureKit SCStreamOutputTypeAudio, macOS 13+)
// ============================================================================

#define LR_MAC_AUDIO_RATE 48000
#define LR_MAC_AUDIO_CHANNELS 2
#define LR_MAC_AUDIO_CHUNK_FRAMES 240
#define LR_MAC_AUDIO_RING_FRAMES 2048

static inline int16_t float_to_s16(float x) {
    if (x > 1.0f) x = 1.0f;
    if (x < -1.0f) x = -1.0f;
    return (int16_t)(x * 32767.0f);
}

@interface LRAudioCaptureDelegate : NSObject <SCStreamOutput, SCStreamDelegate> {
    int16_t _stage[LR_MAC_AUDIO_CHUNK_FRAMES * LR_MAC_AUDIO_CHANNELS];
    size_t _stage_frames;
}
@property (nonatomic, assign) LRAudioPacketCb cb;
@property (nonatomic, assign) void *ctx;
@end

@implementation LRAudioCaptureDelegate
- (void)pushStereoFrameL:(int16_t)l R:(int16_t)r {
    _stage[_stage_frames * 2] = l;
    _stage[_stage_frames * 2 + 1] = r;
    _stage_frames++;
    if (_stage_frames >= LR_MAC_AUDIO_CHUNK_FRAMES) {
        if (self.cb) {
            self.cb(self.ctx, _stage, LR_MAC_AUDIO_CHUNK_FRAMES);
        }
        _stage_frames = 0;
    }
}

- (void)stream:(SCStream *)stream
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
        ofType:(SCStreamOutputType)type {
    (void)stream;
    if (@available(macOS 13.0, *)) {
        if (type != SCStreamOutputTypeAudio || !self.cb) return;
    } else {
        return;
    }
    if (!CMSampleBufferDataIsReady(sampleBuffer)) return;

    CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
    if (!fmt) return;
    const AudioStreamBasicDescription *asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fmt);
    if (!asbd || asbd->mFormatID != kAudioFormatLinearPCM) return;

    size_t abl_size = 0;
    CMBlockBufferRef block_buf = NULL;
    OSStatus st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer,
        &abl_size,
        NULL,
        0,
        NULL,
        NULL,
        0,
        &block_buf
    );
    if (st != noErr || abl_size == 0) {
        if (block_buf) CFRelease(block_buf);
        return;
    }
    AudioBufferList *abl = (AudioBufferList *)malloc(abl_size);
    if (!abl) {
        if (block_buf) CFRelease(block_buf);
        return;
    }
    st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer,
        NULL,
        abl,
        abl_size,
        NULL,
        NULL,
        kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
        &block_buf
    );
    if (st == noErr) {
        CMItemCount frames = CMSampleBufferGetNumSamples(sampleBuffer);
        BOOL is_float = (asbd->mFormatFlags & kAudioFormatFlagIsFloat) != 0;
        if (is_float && asbd->mBitsPerChannel == 32) {
            if (abl->mNumberBuffers >= 2 && abl->mBuffers[0].mData && abl->mBuffers[1].mData) {
                const float *src_l = (const float *)abl->mBuffers[0].mData;
                const float *src_r = (const float *)abl->mBuffers[1].mData;
                for (CMItemCount i = 0; i < frames; i++) {
                    [self pushStereoFrameL:float_to_s16(src_l[i]) R:float_to_s16(src_r[i])];
                }
            } else if (abl->mNumberBuffers == 1 && abl->mBuffers[0].mData) {
                const float *src = (const float *)abl->mBuffers[0].mData;
                UInt32 ch = abl->mBuffers[0].mNumberChannels;
                if (ch >= 2) {
                    for (CMItemCount i = 0; i < frames; i++) {
                        [self pushStereoFrameL:float_to_s16(src[i * ch]) R:float_to_s16(src[i * ch + 1])];
                    }
                } else if (ch == 1) {
                    for (CMItemCount i = 0; i < frames; i++) {
                        int16_t s = float_to_s16(src[i]);
                        [self pushStereoFrameL:s R:s];
                    }
                }
            }
        }
    }
    free(abl);
    if (block_buf) CFRelease(block_buf);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    (void)error;
}
@end

struct LRAudioCaptureSession {
    SCStream *stream;
    LRAudioCaptureDelegate *delegate;
    dispatch_queue_t queue;
};

LRAudioCaptureSession *lr_audio_capture_start(
    LRAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (@available(macOS 13.0, *)) {
        NSError *sc_err = nil;
        SCShareableContent *content = fetch_shareable_content_sync(&sc_err);
        if (!content || !content.displays.firstObject) {
            write_err(err_buf, err_buf_len, sc_err ? sc_err.localizedDescription.UTF8String : "no display for audio capture");
            return NULL;
        }
        SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:content.displays.firstObject excludingWindows:@[]];
        SCStreamConfiguration *cfg = [[SCStreamConfiguration alloc] init];
        cfg.width = 2;
        cfg.height = 2;
        cfg.minimumFrameInterval = CMTimeMake(1, 1);
        cfg.queueDepth = 2;
        cfg.capturesAudio = YES;
        cfg.excludesCurrentProcessAudio = YES;
        cfg.sampleRate = LR_MAC_AUDIO_RATE;
        cfg.channelCount = LR_MAC_AUDIO_CHANNELS;

        LRAudioCaptureDelegate *delegate = [[LRAudioCaptureDelegate alloc] init];
        delegate.cb = cb;
        delegate.ctx = ctx;

        SCStream *stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:delegate];
        dispatch_queue_t q = dispatch_queue_create("com.lanremote.audio_capture", DISPATCH_QUEUE_SERIAL);
        NSError *add_err = nil;
        if (![stream addStreamOutput:delegate type:SCStreamOutputTypeAudio sampleHandlerQueue:q error:&add_err]) {
            write_err(err_buf, err_buf_len, add_err ? add_err.localizedDescription.UTF8String : "addStreamOutput(Audio) failed");
            return NULL;
        }

        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        __block NSError *start_err = nil;
        [stream startCaptureWithCompletionHandler:^(NSError *error) {
            start_err = error;
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
        if (start_err) {
            write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
            return NULL;
        }

        LRAudioCaptureSession *sess = (LRAudioCaptureSession *)calloc(1, sizeof(LRAudioCaptureSession));
        sess->stream = stream;
        sess->delegate = delegate;
        sess->queue = q;
        return sess;
    }
    write_err(err_buf, err_buf_len, "ScreenCaptureKit audio capture requires macOS 13.0+");
    return NULL;
}

void lr_audio_capture_stop(LRAudioCaptureSession *sess) {
    if (!sess) return;
    if (sess->stream) {
        dispatch_semaphore_t sem = dispatch_semaphore_create(0);
        [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
            (void)error;
            dispatch_semaphore_signal(sem);
        }];
        dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
        sess->stream = nil;
    }
    if (sess->delegate) {
        sess->delegate.cb = NULL;
        sess->delegate = nil;
    }
    sess->queue = nil;
    free(sess);
}

// ============================================================================
// Low-Latency Audio Playback (AudioToolbox AudioQueueNewOutput)
// ============================================================================

#define LR_AQ_BUFFERS 4

struct LRAudioPlayer {
    AudioQueueRef queue;
    AudioQueueBufferRef buffers[LR_AQ_BUFFERS];
    pthread_mutex_t lock;
    float volume;
    bool muted;
    int16_t ring[LR_MAC_AUDIO_RING_FRAMES * LR_MAC_AUDIO_CHANNELS];
    size_t read_pos;
    size_t write_pos;
    size_t avail;
};

static void aq_output_cb(void *inUserData, AudioQueueRef inAQ, AudioQueueBufferRef inBuffer) {
    LRAudioPlayer *p = (LRAudioPlayer *)inUserData;
    int16_t *dst = (int16_t *)inBuffer->mAudioData;
    const size_t need = LR_MAC_AUDIO_CHUNK_FRAMES;
    pthread_mutex_lock(&p->lock);
    float vol = p->muted ? 0.0f : p->volume;
    size_t take = p->avail < need ? p->avail : need;
    for (size_t i = 0; i < take; i++) {
        size_t idx = (p->read_pos + i) % LR_MAC_AUDIO_RING_FRAMES;
        float l = (float)p->ring[idx * 2] * vol;
        float r = (float)p->ring[idx * 2 + 1] * vol;
        if (l > 32767.0f) l = 32767.0f;
        if (l < -32768.0f) l = -32768.0f;
        if (r > 32767.0f) r = 32767.0f;
        if (r < -32768.0f) r = -32768.0f;
        dst[i * 2] = (int16_t)l;
        dst[i * 2 + 1] = (int16_t)r;
    }
    p->read_pos = (p->read_pos + take) % LR_MAC_AUDIO_RING_FRAMES;
    p->avail -= take;
    pthread_mutex_unlock(&p->lock);

    if (take < need) {
        memset(dst + take * 2, 0, (need - take) * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t));
    }
    inBuffer->mAudioDataByteSize = (UInt32)(need * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t));
    AudioQueueEnqueueBuffer(inAQ, inBuffer, 0, NULL);
}

LRAudioPlayer *lr_audio_player_create(char *err_buf, int32_t err_buf_len) {
    LRAudioPlayer *p = (LRAudioPlayer *)calloc(1, sizeof(LRAudioPlayer));
    if (!p) {
        write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    pthread_mutex_init(&p->lock, NULL);
    p->volume = 1.0f;
    p->muted = false;

    AudioStreamBasicDescription asbd;
    memset(&asbd, 0, sizeof(asbd));
    asbd.mSampleRate = LR_MAC_AUDIO_RATE;
    asbd.mFormatID = kAudioFormatLinearPCM;
    asbd.mFormatFlags = kLinearPCMFormatFlagIsSignedInteger | kLinearPCMFormatFlagIsPacked;
    asbd.mChannelsPerFrame = LR_MAC_AUDIO_CHANNELS;
    asbd.mBitsPerChannel = 16;
    asbd.mFramesPerPacket = 1;
    asbd.mBytesPerFrame = LR_MAC_AUDIO_CHANNELS * 2;
    asbd.mBytesPerPacket = asbd.mBytesPerFrame;

    OSStatus st = AudioQueueNewOutput(&asbd, aq_output_cb, p, NULL, NULL, 0, &p->queue);
    if (st != noErr || !p->queue) {
        pthread_mutex_destroy(&p->lock);
        free(p);
        write_err(err_buf, err_buf_len, "AudioQueueNewOutput failed");
        return NULL;
    }

    const UInt32 buf_bytes = LR_MAC_AUDIO_CHUNK_FRAMES * LR_MAC_AUDIO_CHANNELS * sizeof(int16_t);
    for (int i = 0; i < LR_AQ_BUFFERS; i++) {
        st = AudioQueueAllocateBuffer(p->queue, buf_bytes, &p->buffers[i]);
        if (st != noErr || !p->buffers[i]) {
            AudioQueueDispose(p->queue, true);
            pthread_mutex_destroy(&p->lock);
            free(p);
            write_err(err_buf, err_buf_len, "AudioQueueAllocateBuffer failed");
            return NULL;
        }
        memset(p->buffers[i]->mAudioData, 0, buf_bytes);
        p->buffers[i]->mAudioDataByteSize = buf_bytes;
        AudioQueueEnqueueBuffer(p->queue, p->buffers[i], 0, NULL);
    }
    st = AudioQueueStart(p->queue, NULL);
    if (st != noErr) {
        AudioQueueDispose(p->queue, true);
        pthread_mutex_destroy(&p->lock);
        free(p);
        write_err(err_buf, err_buf_len, "AudioQueueStart failed");
        return NULL;
    }
    return p;
}

void lr_audio_player_push(LRAudioPlayer *player, const int16_t *pcm, size_t frames) {
    if (!player || !pcm || frames == 0) return;
    pthread_mutex_lock(&player->lock);
    const size_t max_latency_frames = 1440; // 30 ms cap
    if (player->avail + frames > max_latency_frames) {
        size_t drop = (player->avail + frames) - max_latency_frames;
        if (drop > player->avail) drop = player->avail;
        player->read_pos = (player->read_pos + drop) % LR_MAC_AUDIO_RING_FRAMES;
        player->avail -= drop;
    }
    for (size_t i = 0; i < frames; i++) {
        size_t idx = (player->write_pos + i) % LR_MAC_AUDIO_RING_FRAMES;
        player->ring[idx * 2] = pcm[i * 2];
        player->ring[idx * 2 + 1] = pcm[i * 2 + 1];
    }
    player->write_pos = (player->write_pos + frames) % LR_MAC_AUDIO_RING_FRAMES;
    player->avail += frames;
    if (player->avail > LR_MAC_AUDIO_RING_FRAMES) {
        size_t over = player->avail - LR_MAC_AUDIO_RING_FRAMES;
        player->read_pos = (player->read_pos + over) % LR_MAC_AUDIO_RING_FRAMES;
        player->avail = LR_MAC_AUDIO_RING_FRAMES;
    }
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_set_volume(LRAudioPlayer *player, float volume) {
    if (!player) return;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.5f) volume = 1.5f;
    pthread_mutex_lock(&player->lock);
    player->volume = volume;
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_set_muted(LRAudioPlayer *player, bool muted) {
    if (!player) return;
    pthread_mutex_lock(&player->lock);
    player->muted = muted;
    pthread_mutex_unlock(&player->lock);
}

void lr_audio_player_destroy(LRAudioPlayer *player) {
    if (!player) return;
    if (player->queue) {
        AudioQueueStop(player->queue, true);
        AudioQueueDispose(player->queue, true);
        player->queue = NULL;
    }
    pthread_mutex_destroy(&player->lock);
    free(player);
}

// ============================================================================
// Physical Gamepad Reader (GameController.framework)
// ============================================================================

static inline int16_t axis_to_i16(float v) {
    if (v > 1.0f) v = 1.0f;
    if (v < -1.0f) v = -1.0f;
    return (int16_t)(v * 32767.0f);
}

static inline uint8_t trig_to_u8(float v) {
    if (v < 0.0f) v = 0.0f;
    if (v > 1.0f) v = 1.0f;
    return (uint8_t)(v * 255.0f);
}

bool lr_macos_poll_gamepad(int32_t index, LRGamepadState *out) {
    if (!out || index < 0) return false;
    @autoreleasepool {
        NSArray<GCController *> *list = [GCController controllers];
        if ((NSUInteger)index >= list.count) return false;
        GCController *ctrl = list[(NSUInteger)index];
        GCExtendedGamepad *gp = ctrl.extendedGamepad;
        if (!gp) return false;

        memset(out, 0, sizeof(*out));
        out->index = (uint8_t)index;
        uint16_t b = 0;
        if (gp.buttonA.pressed) b |= 1u << 0;
        if (gp.buttonB.pressed) b |= 1u << 1;
        if (gp.buttonX.pressed) b |= 1u << 2;
        if (gp.buttonY.pressed) b |= 1u << 3;
        if (gp.leftShoulder.pressed) b |= 1u << 4;
        if (gp.rightShoulder.pressed) b |= 1u << 5;
        if (@available(macOS 10.15, *)) {
            if (gp.buttonOptions && gp.buttonOptions.pressed) b |= 1u << 6;
            if (gp.buttonMenu.pressed) b |= 1u << 7;
        }
        if (@available(macOS 11.0, *)) {
            if (gp.buttonHome && gp.buttonHome.pressed) b |= 1u << 8;
        }
        if (@available(macOS 10.14.1, *)) {
            if (gp.leftThumbstickButton && gp.leftThumbstickButton.pressed) b |= 1u << 9;
            if (gp.rightThumbstickButton && gp.rightThumbstickButton.pressed) b |= 1u << 10;
        }
        if (gp.dpad.up.pressed) b |= 1u << 11;
        if (gp.dpad.down.pressed) b |= 1u << 12;
        if (gp.dpad.left.pressed) b |= 1u << 13;
        if (gp.dpad.right.pressed) b |= 1u << 14;
        out->buttons = b;
        out->left_trigger = trig_to_u8(gp.leftTrigger.value);
        out->right_trigger = trig_to_u8(gp.rightTrigger.value);
        // Invert Y axis to match Linux/evdev Xbox 360 convention (negative = up).
        out->left_stick_x = axis_to_i16(gp.leftThumbstick.xAxis.value);
        out->left_stick_y = axis_to_i16(-gp.leftThumbstick.yAxis.value);
        out->right_stick_x = axis_to_i16(gp.rightThumbstick.xAxis.value);
        out->right_stick_y = axis_to_i16(-gp.rightThumbstick.yAxis.value);
        return true;
    }
}
