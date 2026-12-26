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
#import <errno.h>
#import <objc/runtime.h>
#import <pthread.h>
#import <stdatomic.h>
#import <stdlib.h>
#import <string.h>
#import <unistd.h>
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
    @autoreleasepool {
        if (kind != 0) {
            // Trigger TCC registration so the app appears in Accessibility settings.
            NSDictionary *opts = @{ (__bridge id)kAXTrustedCheckOptionPrompt: @YES };
            AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts);
        }
        NSString *urlStr = (kind == 0)
            ? @"x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
            : @"x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
        NSURL *url = [NSURL URLWithString:urlStr];
        if (url) {
            [[NSWorkspace sharedWorkspace] openURL:url];
        }
    }
}

// ============================================================================
// Displays & Mode Management
// ============================================================================

// Runtime-only declarations for Apple's CGVirtualDisplay (instantiated via NSClassFromString).
@interface LRCGVirtualDisplayDescriptor : NSObject
@property (nonatomic) unsigned int vendorID;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic, copy) NSString *name;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) CGPoint redPrimary;
@property (nonatomic) CGPoint greenPrimary;
@property (nonatomic) CGPoint bluePrimary;
@property (nonatomic) CGPoint whitePoint;
@property (nonatomic, retain) dispatch_queue_t queue;
@end

@interface LRCGVirtualDisplayMode : NSObject
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@interface LRCGVirtualDisplaySettings : NSObject
@property (nonatomic) unsigned int hiDPI;
@property (nonatomic, copy) NSArray *modes;
@end

@interface LRCGVirtualDisplay : NSObject
@property (nonatomic, readonly) CGDirectDisplayID displayID;
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
@end

static NSMutableDictionary<NSNumber *, NSValue *> *g_saved_display_modes = nil;
static pthread_mutex_t g_display_op_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_display_mutex = PTHREAD_MUTEX_INITIALIZER;
static id g_vdisp = nil;
static CGDirectDisplayID g_vdisp_orig_did = 0;
static CGDirectDisplayID g_vdisp_id = 0;
static uint32_t g_vdisp_pixel_w = 0;
static uint32_t g_vdisp_pixel_h = 0;
static uint32_t g_vdisp_hz = 60;
static bool g_vdisp_hidpi = false;

static void invalidate_display_bounds_cache(void);

static void ensure_saved_modes_dict(void) {
    if (!g_saved_display_modes) {
        g_saved_display_modes = [NSMutableDictionary dictionary];
    }
}

static CGDirectDisplayID effective_display_id(uint32_t display_id) {
    CGDirectDisplayID resolved = (display_id == 0) ? CGMainDisplayID() : display_id;
    pthread_mutex_lock(&g_display_mutex);
    CGDirectDisplayID vdid = (g_vdisp != nil) ? g_vdisp_id : 0;
    CGDirectDisplayID vorig = g_vdisp_orig_did;
    pthread_mutex_unlock(&g_display_mutex);
    if (vdid != 0 && (resolved == vorig || resolved == vdid)) {
        return vdid;
    }
    return resolved;
}

static bool teardown_virtual_display_for(CGDirectDisplayID orig_did, bool any_display) {
    id old_vdisp = nil;
    CGDirectDisplayID phys_did = 0;
    pthread_mutex_lock(&g_display_mutex);
    if (g_vdisp != nil &&
        (any_display || orig_did == 0 || orig_did == g_vdisp_orig_did || orig_did == g_vdisp_id)) {
        old_vdisp = g_vdisp;
        phys_did = g_vdisp_orig_did;
        g_vdisp = nil;
        g_vdisp_orig_did = 0;
        g_vdisp_id = 0;
        g_vdisp_pixel_w = 0;
        g_vdisp_pixel_h = 0;
        g_vdisp_hz = 60;
        g_vdisp_hidpi = false;
    }
    pthread_mutex_unlock(&g_display_mutex);

    if (!old_vdisp) return false;

    fprintf(stderr, "[lr-mac-disp] teardown CGVirtualDisplay orig=%u\n", phys_did);
    fflush(stderr);
    if (phys_did != 0) {
        CGDisplayConfigRef cfg = NULL;
        if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
            if (CGConfigureDisplayMirrorOfDisplay(cfg, phys_did, kCGNullDirectDisplay) == kCGErrorSuccess) {
                CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
            } else {
                CGCancelDisplayConfiguration(cfg);
            }
        }
    }
    @autoreleasepool {
        old_vdisp = nil;
    }
    usleep(250000);
    invalidate_display_bounds_cache();
    return true;
}

int32_t lr_list_displays(LRDisplayInfo *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    uint32_t count = 0;
    CGDirectDisplayID ids[32];
    // Fall back to online displays when the screen is asleep so unattended hosts stay reachable.
    if (CGGetActiveDisplayList(32, ids, &count) != kCGErrorSuccess || count == 0) {
        count = 0;
        if (CGGetOnlineDisplayList(32, ids, &count) != kCGErrorSuccess) {
            return 0;
        }
    }
    pthread_mutex_lock(&g_display_mutex);
    CGDirectDisplayID vdid = (g_vdisp != nil) ? g_vdisp_id : 0;
    CGDirectDisplayID vorig = g_vdisp_orig_did;
    uint32_t vpw = g_vdisp_pixel_w;
    uint32_t vph = g_vdisp_pixel_h;
    uint32_t vhz = g_vdisp_hz;
    bool vhidpi = g_vdisp_hidpi;
    pthread_mutex_unlock(&g_display_mutex);

    bool has_vdid = false;
    if (vdid != 0) {
        for (uint32_t i = 0; i < count; i++) {
            if (ids[i] == vdid) {
                has_vdid = true;
                break;
            }
        }
    }

    CGDirectDisplayID main_id = CGMainDisplayID();
    int32_t written = 0;
    for (uint32_t i = 0; i < count && written < max_count; i++) {
        CGDirectDisplayID did = ids[i];
        // When CGGetOnlineDisplayList fallback returns both mirror master and slave, avoid duplicate display_id.
        if (has_vdid && did == vorig) {
            continue;
        }
        LRDisplayInfo info;
        memset(&info, 0, sizeof(info));
        if (vdid != 0 && did == vdid) {
            // Keep reporting the original physical display_id so host.rs keeps active_display_id stable.
            info.display_id = vorig;
            info.width = vpw;
            info.height = vph;
            info.scale_percent = vhidpi ? 200 : 100;
            info.refresh_hz = vhz > 0 ? vhz : 60;
            info.is_primary = (did == main_id || vorig == main_id);
            snprintf(
                info.name,
                sizeof(info.name),
                info.is_primary ? "Main Display (%u)" : "Display %u",
                vorig
            );
            out[written++] = info;
            continue;
        }
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode(did);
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
    @autoreleasepool {
        if (display_id == 0) display_id = CGMainDisplayID();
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
}

static id create_virtual_display_mirror(
    CGDirectDisplayID orig_did,
    uint32_t pixel_w,
    uint32_t pixel_h,
    uint32_t logical_w,
    uint32_t logical_h,
    bool use_hidpi,
    uint32_t want_hz,
    CGDirectDisplayID *out_vdid
) {
    @autoreleasepool {
        @try {
            Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
            Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
            Class settCls = NSClassFromString(@"CGVirtualDisplaySettings");
            Class dispCls = NSClassFromString(@"CGVirtualDisplay");
            if (!descCls || !modeCls || !settCls || !dispCls) {
                return nil;
            }

            LRCGVirtualDisplayDescriptor *desc = [[descCls alloc] init];
            desc.vendorID = 0x1E6D;
            desc.productID = 0x5B11;
            desc.serialNum = 0x4C520001;
            desc.name = @"LANRemote Virtual Display";
            desc.maxPixelsWide = pixel_w;
            desc.maxPixelsHigh = pixel_h;
            desc.sizeInMillimeters = CGSizeMake(600.0, 600.0 * (double)pixel_h / (double)pixel_w);
            desc.redPrimary = CGPointMake(0.680, 0.320);
            desc.greenPrimary = CGPointMake(0.265, 0.690);
            desc.bluePrimary = CGPointMake(0.150, 0.060);
            desc.whitePoint = CGPointMake(0.3127, 0.3290);
            desc.queue = dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0);

            LRCGVirtualDisplay *vdisp = [[dispCls alloc] initWithDescriptor:desc];
            if (!vdisp || vdisp.displayID == 0) {
                return nil;
            }
            CGDirectDisplayID vdid = vdisp.displayID;

            LRCGVirtualDisplaySettings *sett = [[settCls alloc] init];
            sett.hiDPI = use_hidpi ? 1 : 0;
            NSMutableArray *vmodes = [NSMutableArray array];
            double primary_hz = (want_hz > 0) ? (double)want_hz : 60.0;
            id primary_mode = [[modeCls alloc] initWithWidth:logical_w height:logical_h refreshRate:primary_hz];
            if (primary_mode) {
                [vmodes addObject:primary_mode];
            }
            if (want_hz > 0 && want_hz != 60) {
                id fallback_mode = [[modeCls alloc] initWithWidth:logical_w height:logical_h refreshRate:60.0];
                if (fallback_mode) {
                    [vmodes addObject:fallback_mode];
                }
            }
            if (vmodes.count == 0) {
                return nil;
            }
            sett.modes = vmodes;
            if (![vdisp applySettings:sett]) {
                return nil;
            }
            usleep(200000);

            CGDisplayConfigRef cfg = NULL;
            CGError err = CGBeginDisplayConfiguration(&cfg);
            if (err == kCGErrorSuccess) {
                err = CGConfigureDisplayMirrorOfDisplay(cfg, orig_did, vdid);
                if (err == kCGErrorSuccess) {
                    err = CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession);
                } else {
                    CGCancelDisplayConfiguration(cfg);
                }
            }
            if (err != kCGErrorSuccess) {
                return nil;
            }
            if (out_vdid) *out_vdid = vdid;
            return vdisp;
        } @catch (NSException *ex) {
            fprintf(
                stderr,
                "[lr-mac-disp] CGVirtualDisplay exception: %s\n",
                ex.reason ? ex.reason.UTF8String : (ex.name ? ex.name.UTF8String : "unknown")
            );
            fflush(stderr);
            return nil;
        }
    }
}

static bool lr_set_display_mode_locked(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz) {
    @autoreleasepool {
        if (width == 0 || height == 0) return false;
        uint32_t safe_w = width & ~1u;
        uint32_t safe_h = height & ~1u;
        if (safe_w < 320) safe_w = 320;
        if (safe_h < 240) safe_h = 240;

        pthread_mutex_lock(&g_display_mutex);
        CGDirectDisplayID cur_vdid = (g_vdisp != nil) ? g_vdisp_id : 0;
        CGDirectDisplayID cur_vorig = g_vdisp_orig_did;
        uint32_t cur_vpw = g_vdisp_pixel_w;
        uint32_t cur_vph = g_vdisp_pixel_h;
        uint32_t cur_vhz = g_vdisp_hz;
        pthread_mutex_unlock(&g_display_mutex);

        CGDirectDisplayID orig_did = (display_id == 0) ? CGMainDisplayID() : display_id;
        if (cur_vdid != 0 && orig_did == cur_vdid) {
            orig_did = cur_vorig;
        }

        bool use_hidpi = (safe_w >= 3000 && safe_h >= 1600);
        uint32_t expected_lw = use_hidpi ? ((safe_w / 2) & ~1u) : safe_w;
        uint32_t expected_lh = use_hidpi ? ((safe_h / 2) & ~1u) : safe_h;
        uint32_t expected_pw = use_hidpi ? (expected_lw * 2) : expected_lw;
        uint32_t expected_ph = use_hidpi ? (expected_lh * 2) : expected_lh;

        // Short-circuit when a matching virtual display is already active for orig_did.
        if (cur_vdid != 0 && orig_did == cur_vorig &&
            cur_vpw == expected_pw && cur_vph == expected_ph &&
            (refresh_hz == 0 || refresh_hz == cur_vhz)) {
            return true;
        }

        double target_aspect = (double)safe_w / (double)safe_h;
        NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES };
        CFArrayRef modes = CGDisplayCopyAllDisplayModes(orig_did, (__bridge CFDictionaryRef)opts);
        if (!modes) return false;

        CGDisplayModeRef best_phys = NULL;
        int64_t best_phys_score = INT64_MAX;
        CGDisplayModeRef best_aspect_phys = NULL;
        int64_t best_aspect_score = INT64_MAX;
        CFIndex total = CFArrayGetCount(modes);
        for (CFIndex i = 0; i < total; i++) {
            CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
            if (!CGDisplayModeIsUsableForDesktopGUI(mode)) continue;
            uint32_t lw = (uint32_t)CGDisplayModeGetWidth(mode);
            uint32_t lh = (uint32_t)CGDisplayModeGetHeight(mode);
            uint32_t pw = (uint32_t)CGDisplayModeGetPixelWidth(mode);
            uint32_t ph = (uint32_t)CGDisplayModeGetPixelHeight(mode);
            if (pw == 0 || ph == 0) continue;
            double hz = CGDisplayModeGetRefreshRate(mode);
            uint32_t r = (hz > 0.0) ? (uint32_t)(hz + 0.5) : 60;

            int64_t l_diff = llabs((int64_t)lw - (int64_t)width) + llabs((int64_t)lh - (int64_t)height);
            int64_t p_diff = llabs((int64_t)pw - (int64_t)width) + llabs((int64_t)ph - (int64_t)height);
            int64_t dim_diff = (l_diff <= p_diff) ? l_diff : p_diff;
            int64_t hz_diff = (refresh_hz > 0) ? llabs((int64_t)r - (int64_t)refresh_hz) : 0;
            int64_t hidpi_penalty = (pw > lw) ? 0 : 1;
            int64_t score = dim_diff * 10000 + hz_diff * 10 + hidpi_penalty;
            if (score < best_phys_score) {
                best_phys_score = score;
                best_phys = mode;
            }

            double cand_aspect = (double)pw / (double)ph;
            double aspect_err = fabs(cand_aspect - target_aspect) / target_aspect;
            if (aspect_err <= 0.05 && score < best_aspect_score) {
                best_aspect_score = score;
                best_aspect_phys = mode;
            }
        }

        // Preserve original physical mode before switching or mirroring.
        CGDisplayModeRef saved_check = NULL;
        pthread_mutex_lock(&g_display_mutex);
        ensure_saved_modes_dict();
        NSNumber *key = @(orig_did);
        bool has_saved = (g_saved_display_modes[key] != nil);
        bool has_vdisp = (g_vdisp != nil && g_vdisp_orig_did == orig_did);
        pthread_mutex_unlock(&g_display_mutex);
        if (!has_saved && !has_vdisp) {
            saved_check = CGDisplayCopyDisplayMode(orig_did);
        }

        uint32_t want_hz = refresh_hz;
        if (want_hz == 0) {
            CGDisplayModeRef ref_mode = saved_check ? saved_check : CGDisplayCopyDisplayMode(orig_did);
            double r = ref_mode ? CGDisplayModeGetRefreshRate(ref_mode) : 60.0;
            want_hz = (r > 0.0) ? (uint32_t)(r + 0.5) : 60;
            if (ref_mode && ref_mode != saved_check) CGDisplayModeRelease(ref_mode);
        }

        if (!best_aspect_phys) {
            // No physical mode matches requested aspect (e.g. 16:9 on MacBook 16:10):
            // mirror onto a CGVirtualDisplay matching the controller's exact aspect/resolution.
            if (saved_check) {
                pthread_mutex_lock(&g_display_mutex);
                ensure_saved_modes_dict();
                if (!g_saved_display_modes[key]) {
                    g_saved_display_modes[key] = [NSValue valueWithPointer:saved_check];
                    saved_check = NULL;
                }
                pthread_mutex_unlock(&g_display_mutex);
            }
            teardown_virtual_display_for(orig_did, true);

            uint32_t logical_w = expected_lw;
            uint32_t logical_h = expected_lh;
            uint32_t pixel_w = expected_pw;
            uint32_t pixel_h = expected_ph;

            CGDirectDisplayID vdid = 0;
            id vdisp = create_virtual_display_mirror(
                orig_did, pixel_w, pixel_h, logical_w, logical_h, use_hidpi, want_hz, &vdid
            );
            if (vdisp && vdid != 0) {
                pthread_mutex_lock(&g_display_mutex);
                g_vdisp = vdisp;
                g_vdisp_orig_did = orig_did;
                g_vdisp_id = vdid;
                g_vdisp_pixel_w = pixel_w;
                g_vdisp_pixel_h = pixel_h;
                g_vdisp_hz = want_hz;
                g_vdisp_hidpi = use_hidpi;
                pthread_mutex_unlock(&g_display_mutex);
                CFRelease(modes);
                if (saved_check) CGDisplayModeRelease(saved_check);
                fprintf(
                    stderr,
                    "[lr-mac-disp] created CGVirtualDisplay mirror orig=%u -> vdid=%u px=%ux%u logical=%ux%u hidpi=%d hz=%u\n",
                    orig_did, vdid, pixel_w, pixel_h, logical_w, logical_h, use_hidpi ? 1 : 0, want_hz
                );
                fflush(stderr);
                usleep(250000);
                invalidate_display_bounds_cache();
                return true;
            }
            fprintf(
                stderr,
                "[lr-mac-disp] CGVirtualDisplay creation failed for orig=%u target=%ux%u, falling back to physical mode\n",
                orig_did, pixel_w, pixel_h
            );
            fflush(stderr);
        }

        CGDisplayModeRef target_mode = best_aspect_phys ? best_aspect_phys : best_phys;
        bool ok = false;
        if (target_mode) {
            teardown_virtual_display_for(orig_did, false);
            CGDisplayConfigRef cfg = NULL;
            if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
                if (CGConfigureDisplayWithDisplayMode(cfg, orig_did, target_mode, NULL) == kCGErrorSuccess) {
                    ok = (CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession) == kCGErrorSuccess);
                } else {
                    CGCancelDisplayConfiguration(cfg);
                }
            }
            fprintf(
                stderr,
                "[lr-mac-disp] physical mode set orig=%u ok=%d aspect_matched=%d logical=%zux%zu px=%zux%zu\n",
                orig_did,
                ok ? 1 : 0,
                best_aspect_phys ? 1 : 0,
                CGDisplayModeGetWidth(target_mode),
                CGDisplayModeGetHeight(target_mode),
                CGDisplayModeGetPixelWidth(target_mode),
                CGDisplayModeGetPixelHeight(target_mode)
            );
            fflush(stderr);
            if (ok && saved_check) {
                pthread_mutex_lock(&g_display_mutex);
                ensure_saved_modes_dict();
                if (!g_saved_display_modes[key]) {
                    g_saved_display_modes[key] = [NSValue valueWithPointer:saved_check];
                    saved_check = NULL;
                }
                pthread_mutex_unlock(&g_display_mutex);
            }
        }
        if (saved_check) {
            CGDisplayModeRelease(saved_check);
        }
        CFRelease(modes);
        if (ok) invalidate_display_bounds_cache();
        return ok;
    }
}

bool lr_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz) {
    pthread_mutex_lock(&g_display_op_mutex);
    bool ok = lr_set_display_mode_locked(display_id, width, height, refresh_hz);
    pthread_mutex_unlock(&g_display_op_mutex);
    return ok;
}

static bool lr_restore_display_mode_locked(uint32_t display_id) {
    @autoreleasepool {
        pthread_mutex_lock(&g_display_mutex);
        CGDirectDisplayID cur_vdid = (g_vdisp != nil) ? g_vdisp_id : 0;
        CGDirectDisplayID cur_vorig = g_vdisp_orig_did;
        pthread_mutex_unlock(&g_display_mutex);

        CGDirectDisplayID orig_did = display_id;
        if (orig_did == 0 || (cur_vdid != 0 && orig_did == cur_vdid)) {
            orig_did = (cur_vorig != 0) ? cur_vorig : CGMainDisplayID();
        }

        bool tore_down_vdisp = teardown_virtual_display_for(orig_did, false);

        CGDisplayModeRef orig = NULL;
        pthread_mutex_lock(&g_display_mutex);
        if (g_saved_display_modes) {
            NSNumber *key = @(orig_did);
            NSValue *val = g_saved_display_modes[key];
            if (val) {
                orig = (CGDisplayModeRef)[val pointerValue];
                [g_saved_display_modes removeObjectForKey:key];
            }
        }
        pthread_mutex_unlock(&g_display_mutex);

        if (!orig) return tore_down_vdisp;
        bool ok = false;
        for (int attempt = 0; attempt < 3 && !ok; attempt++) {
            if (attempt > 0) {
                usleep(100000);
            }
            CGDisplayConfigRef cfg = NULL;
            if (CGBeginDisplayConfiguration(&cfg) == kCGErrorSuccess) {
                if (CGConfigureDisplayWithDisplayMode(cfg, orig_did, orig, NULL) == kCGErrorSuccess) {
                    ok = (CGCompleteDisplayConfiguration(cfg, kCGConfigureForSession) == kCGErrorSuccess);
                } else {
                    CGCancelDisplayConfiguration(cfg);
                }
            }
        }
        if (ok) {
            CGDisplayModeRelease(orig);
            invalidate_display_bounds_cache();
        } else {
            // Retain the original mode so a later restore retry can succeed.
            pthread_mutex_lock(&g_display_mutex);
            ensure_saved_modes_dict();
            NSNumber *key = @(orig_did);
            if (!g_saved_display_modes[key]) {
                g_saved_display_modes[key] = [NSValue valueWithPointer:orig];
            } else {
                CGDisplayModeRelease(orig);
            }
            pthread_mutex_unlock(&g_display_mutex);
        }
        return ok || tore_down_vdisp;
    }
}

bool lr_restore_display_mode(uint32_t display_id) {
    pthread_mutex_lock(&g_display_op_mutex);
    bool ok = lr_restore_display_mode_locked(display_id);
    pthread_mutex_unlock(&g_display_op_mutex);
    return ok;
}

void lr_restore_all_display_modes(void) {
    pthread_mutex_lock(&g_display_op_mutex);
    @autoreleasepool {
        teardown_virtual_display_for(0, true);
        NSArray<NSNumber *> *keys = nil;
        pthread_mutex_lock(&g_display_mutex);
        if (g_saved_display_modes) {
            keys = [g_saved_display_modes allKeys];
        }
        pthread_mutex_unlock(&g_display_mutex);

        for (NSNumber *k in keys) {
            lr_restore_display_mode_locked([k unsignedIntValue]);
        }
    }
    pthread_mutex_unlock(&g_display_op_mutex);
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
static NSMutableArray<NSWindow *> *g_exit_button_windows = nil;
static NSMutableArray<NSNumber *> *g_curtain_window_ids = nil;
static NSView *g_exit_button_view = nil;
static NSTextField *g_exit_shortcut_label = nil;
static CGRect g_exit_button_rect = {0};
static _Atomic bool g_exit_button_visible = false;
static _Atomic bool g_exit_button_hovered = false;
static _Atomic bool g_exit_button_uses_event_tap = false;
static _Atomic int32_t g_privacy_display_mode = 0; // 0 = Hint, 1 = FullBlack
static CFMachPortRef g_event_tap = NULL;

static float desired_privacy_brightness(int32_t mode, float saved) {
    if (mode == 1) {
        return 0.0f;
    }
    return (saved >= 0.0f && saved < 0.40f) ? saved : 0.40f;
}
static CFRunLoopRef g_event_tap_loop = NULL;
static pthread_t g_event_tap_thread;
static bool g_event_tap_thread_running = false;
static bool g_event_tap_should_stop = false;
static pthread_cond_t g_event_tap_ready_cond = PTHREAD_COND_INITIALIZER;
static bool g_event_tap_ready_done = false;
static bool g_event_tap_ready_ok = false;
static LREmergencyExitCb g_emergency_cb = NULL;
static void *g_emergency_ctx = NULL;

// Configurable cross-platform disconnect hotkey (default: Ctrl + Shift + Alt + Esc)
static pthread_mutex_t g_hotkey_mutex = PTHREAD_MUTEX_INITIALIZER;
static uint16_t g_hotkey_keycode = 53;
static uint32_t g_hotkey_mod_bits = 7; // 1=Ctrl, 2=Shift, 4=Alt
static char g_hotkey_label[96] = "Ctrl + Shift + Alt + Esc";
static CFMachPortRef g_hotkey_tap = NULL;
static CFRunLoopRef g_hotkey_loop = NULL;
static pthread_t g_hotkey_thread;
static bool g_hotkey_thread_running = false;
static bool g_hotkey_should_stop = false;
static pthread_cond_t g_hotkey_ready_cond = PTHREAD_COND_INITIALIZER;
static bool g_hotkey_ready_done = false;
static bool g_hotkey_ready_ok = false;
static LREmergencyExitCb g_hotkey_cb = NULL;
static void *g_hotkey_ctx = NULL;

static void stop_retained_runloop(CFRunLoopRef loop) {
    if (!loop) return;
    // Queue the stop onto the run loop itself so it fires even if called before CFRunLoopRun() begins.
    CFRunLoopPerformBlock(loop, kCFRunLoopCommonModes, ^{
        CFRunLoopStop(CFRunLoopGetCurrent());
    });
    CFRunLoopWakeUp(loop);
    CFRelease(loop);
}

static bool event_matches_disconnect_hotkey(CGEventRef event) {
    int64_t keycode = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    CGEventFlags flags = CGEventGetFlags(event);
    pthread_mutex_lock(&g_hotkey_mutex);
    uint16_t target_key = g_hotkey_keycode;
    uint32_t mod_bits = g_hotkey_mod_bits;
    pthread_mutex_unlock(&g_hotkey_mutex);
    if (mod_bits == 0 || keycode != (int64_t)target_key) {
        return false;
    }
    CGEventFlags required = 0;
    if (mod_bits & 1u) required |= kCGEventFlagMaskControl;
    if (mod_bits & 2u) required |= kCGEventFlagMaskShift;
    if (mod_bits & 4u) required |= kCGEventFlagMaskAlternate;
    const CGEventFlags tracked =
        kCGEventFlagMaskControl |
        kCGEventFlagMaskShift |
        kCGEventFlagMaskAlternate |
        kCGEventFlagMaskCommand;
    return (flags & tracked) == required;
}

static void update_shortcut_label_on_main(NSString *text) {
    if (g_exit_shortcut_label) {
        g_exit_shortcut_label.stringValue = text;
    }
}

void lr_hotkey_configure(uint16_t keycode, uint32_t mod_bits, const char *display_label) {
    if (mod_bits == 0) {
        return;
    }
    char copy[96];
    const char *src = (display_label && display_label[0]) ? display_label : "Ctrl + Shift + Alt + Esc";
    snprintf(copy, sizeof(copy), "%s", src);

    pthread_mutex_lock(&g_hotkey_mutex);
    g_hotkey_keycode = keycode;
    g_hotkey_mod_bits = mod_bits;
    snprintf(g_hotkey_label, sizeof(g_hotkey_label), "%s", copy);
    pthread_mutex_unlock(&g_hotkey_mutex);

    if (NSApp) {
        NSString *text = [NSString stringWithFormat:@"快捷键：%s", copy];
        if ([NSThread isMainThread]) {
            update_shortcut_label_on_main(text);
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                update_shortcut_label_on_main(text);
            });
        }
    }
}

static CGEventRef hotkey_event_tap_cb(
    CGEventTapProxy proxy,
    CGEventType type,
    CGEventRef event,
    void *userInfo
) {
    (void)proxy;
    (void)userInfo;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (g_hotkey_tap) {
            CGEventTapEnable(g_hotkey_tap, true);
        }
        return event;
    }
    if (type != kCGEventKeyDown) {
        return event;
    }
    // Ignore remote-injected events so the controller cannot accidentally disconnect itself.
    int64_t tag = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (tag == LR_REMOTE_EVENT_TAG) {
        return event;
    }
    // When privacy input lock is active, privacy_event_tap_cb handles and swallows the hotkey.
    pthread_mutex_lock(&g_privacy_mutex);
    bool input_locked = g_privacy_status.local_input_blocked;
    pthread_mutex_unlock(&g_privacy_mutex);
    if (input_locked) {
        return event;
    }
    if (event_matches_disconnect_hotkey(event)) {
        pthread_mutex_lock(&g_hotkey_mutex);
        LREmergencyExitCb cb = g_hotkey_cb;
        void *ctx = g_hotkey_ctx;
        pthread_mutex_unlock(&g_hotkey_mutex);
        if (cb) {
            dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
                cb(ctx);
            });
        }
    }
    return event;
}

static void *hotkey_event_tap_thread_fn(void *arg) {
    (void)arg;
    @autoreleasepool {
        CGEventMask mask = CGEventMaskBit(kCGEventKeyDown);
        CFMachPortRef tap = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionListenOnly,
            mask,
            hotkey_event_tap_cb,
            NULL
        );
        if (!tap) {
            pthread_mutex_lock(&g_hotkey_mutex);
            g_hotkey_ready_ok = false;
            g_hotkey_ready_done = true;
            pthread_cond_signal(&g_hotkey_ready_cond);
            bool detach = g_hotkey_thread_running;
            if (detach) {
                g_hotkey_thread_running = false;
            }
            pthread_mutex_unlock(&g_hotkey_mutex);
            if (detach) {
                pthread_detach(pthread_self());
            }
            return NULL;
        }
        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
        CFRunLoopRef loop = CFRunLoopGetCurrent();

        pthread_mutex_lock(&g_hotkey_mutex);
        if (g_hotkey_should_stop) {
            g_hotkey_ready_ok = false;
            g_hotkey_ready_done = true;
            pthread_cond_signal(&g_hotkey_ready_cond);
            pthread_mutex_unlock(&g_hotkey_mutex);
            CFRelease(source);
            CFRelease(tap);
            return NULL;
        }
        CFRetain(loop);
        g_hotkey_tap = tap;
        g_hotkey_loop = loop;
        g_hotkey_ready_ok = true;
        g_hotkey_ready_done = true;
        pthread_cond_signal(&g_hotkey_ready_cond);
        pthread_mutex_unlock(&g_hotkey_mutex);

        CFRunLoopAddSource(loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        CFRunLoopRun();

        CFRunLoopRemoveSource(loop, source, kCFRunLoopCommonModes);
        CFRelease(source);
        CFRelease(tap);

        pthread_mutex_lock(&g_hotkey_mutex);
        g_hotkey_tap = NULL;
        if (g_hotkey_loop) {
            CFRelease(g_hotkey_loop);
            g_hotkey_loop = NULL;
        }
        pthread_mutex_unlock(&g_hotkey_mutex);
    }
    return NULL;
}

bool lr_hotkey_start(
    uint16_t keycode,
    uint32_t mod_bits,
    const char *display_label,
    LREmergencyExitCb cb,
    void *ctx
) {
    lr_hotkey_stop();
    lr_hotkey_configure(keycode, mod_bits, display_label);
    if (!cb || mod_bits == 0) {
        return false;
    }
    pthread_mutex_lock(&g_hotkey_mutex);
    g_hotkey_cb = cb;
    g_hotkey_ctx = ctx;
    g_hotkey_should_stop = false;
    g_hotkey_ready_done = false;
    g_hotkey_ready_ok = false;
    g_hotkey_thread_running = true;
    int rc = pthread_create(&g_hotkey_thread, NULL, hotkey_event_tap_thread_fn, NULL);
    if (rc != 0) {
        g_hotkey_thread_running = false;
        g_hotkey_cb = NULL;
        g_hotkey_ctx = NULL;
        pthread_mutex_unlock(&g_hotkey_mutex);
        return false;
    }
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 250000000L;
    if (ts.tv_nsec >= 1000000000L) {
        ts.tv_sec += 1;
        ts.tv_nsec -= 1000000000L;
    }
    while (!g_hotkey_ready_done) {
        if (pthread_cond_timedwait(&g_hotkey_ready_cond, &g_hotkey_mutex, &ts) == ETIMEDOUT) {
            break;
        }
    }
    bool ok = g_hotkey_ready_ok;
    pthread_mutex_unlock(&g_hotkey_mutex);
    if (!ok) {
        lr_hotkey_stop();
    }
    return ok;
}

void lr_hotkey_stop(void) {
    CFRunLoopRef loop = NULL;
    bool join_thread = false;
    pthread_t th;

    pthread_mutex_lock(&g_hotkey_mutex);
    g_hotkey_should_stop = true;
    g_hotkey_cb = NULL;
    g_hotkey_ctx = NULL;
    if (g_hotkey_loop) {
        CFRetain(g_hotkey_loop);
        loop = g_hotkey_loop;
    }
    if (g_hotkey_thread_running) {
        g_hotkey_thread_running = false;
        th = g_hotkey_thread;
        join_thread = true;
    }
    pthread_mutex_unlock(&g_hotkey_mutex);

    stop_retained_runloop(loop);
    if (join_thread) {
        pthread_join(th, NULL);
    }
}

static void trigger_emergency_exit_async(void) {
    LREmergencyExitCb cb = NULL;
    void *ctx = NULL;
    pthread_mutex_lock(&g_privacy_mutex);
    cb = g_emergency_cb;
    ctx = g_emergency_ctx;
    g_emergency_cb = NULL;
    g_emergency_ctx = NULL;
    g_exit_button_visible = false;
    pthread_mutex_unlock(&g_privacy_mutex);

    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
        lr_privacy_disable();
        if (cb) cb(ctx);
    });
}

static void update_exit_button_hover_on_main(bool hovered) {
    if (!g_exit_button_view || !g_exit_button_view.layer) return;
    // Unified cross-platform red pill button (#EF4444 normal / #F87171 hover)
    NSColor *bg = hovered
        ? [NSColor colorWithSRGBRed:0.973 green:0.443 blue:0.443 alpha:1.0]
        : [NSColor colorWithSRGBRed:0.937 green:0.267 blue:0.267 alpha:1.0];
    g_exit_button_view.layer.backgroundColor = bg.CGColor;
}

@interface LRExitButtonTarget : NSObject
- (void)onExitClicked:(id)sender;
@end

@implementation LRExitButtonTarget
- (void)onExitClicked:(id)sender {
    (void)sender;
    NSEvent *ev = [NSApp currentEvent];
    if (ev && ev.CGEvent) {
        int64_t tag = CGEventGetIntegerValueField(ev.CGEvent, kCGEventSourceUserData);
        if (tag == LR_REMOTE_EVENT_TAG) {
            return;
        }
    }
    trigger_emergency_exit_async();
}
@end

static LRExitButtonTarget *g_exit_button_target = nil;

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

    // Configurable disconnect hotkey (default: Ctrl + Shift + Alt + Esc)
    if (type == kCGEventKeyDown && event_matches_disconnect_hotkey(event)) {
        trigger_emergency_exit_async();
        return NULL;
    }

    // Allow local cursor movement so the user can hover and click the exit button.
    if (type == kCGEventMouseMoved) {
        if (g_exit_button_visible) {
            CGPoint pt = CGEventGetLocation(event);
            pthread_mutex_lock(&g_privacy_mutex);
            CGRect rect = g_exit_button_rect;
            pthread_mutex_unlock(&g_privacy_mutex);
            bool hovered = CGRectContainsPoint(rect, pt);
            if (hovered != g_exit_button_hovered) {
                g_exit_button_hovered = hovered;
                dispatch_async(dispatch_get_main_queue(), ^{
                    update_exit_button_hover_on_main(hovered);
                });
            }
        }
        return event;
    }

    // Intercept local left click on the exit button rect without letting remote clicks trigger it.
    if (type == kCGEventLeftMouseDown && g_exit_button_visible) {
        CGPoint pt = CGEventGetLocation(event);
        pthread_mutex_lock(&g_privacy_mutex);
        CGRect rect = g_exit_button_rect;
        pthread_mutex_unlock(&g_privacy_mutex);
        if (CGRectContainsPoint(rect, pt)) {
            trigger_emergency_exit_async();
            return NULL;
        }
    }

    // Suppress local physical input while privacy blackout input lock is active.
    return NULL;
}

static void show_curtain_windows_on_main(CGDirectDisplayID target_display, bool use_event_tap_hit_test);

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
            pthread_mutex_lock(&g_privacy_mutex);
            g_event_tap_ready_ok = false;
            g_event_tap_ready_done = true;
            pthread_cond_signal(&g_event_tap_ready_cond);
            bool detach = g_event_tap_thread_running;
            if (detach) {
                g_event_tap_thread_running = false;
            }
            pthread_mutex_unlock(&g_privacy_mutex);
            if (detach) {
                pthread_detach(pthread_self());
            }
            return NULL;
        }
        CFRunLoopSourceRef source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0);
        CFRunLoopRef loop = CFRunLoopGetCurrent();

        pthread_mutex_lock(&g_privacy_mutex);
        if (g_event_tap_should_stop) {
            g_event_tap_ready_ok = false;
            g_event_tap_ready_done = true;
            pthread_cond_signal(&g_event_tap_ready_cond);
            pthread_mutex_unlock(&g_privacy_mutex);
            CFRelease(source);
            CFRelease(tap);
            return NULL;
        }
        CFRetain(loop);
        g_event_tap = tap;
        g_event_tap_loop = loop;
        g_privacy_status.local_input_blocked = true;
        g_event_tap_ready_ok = true;
        g_event_tap_ready_done = true;
        pthread_cond_signal(&g_event_tap_ready_cond);
        pthread_mutex_unlock(&g_privacy_mutex);

        CFRunLoopAddSource(loop, source, kCFRunLoopCommonModes);
        CGEventTapEnable(tap, true);
        CFRunLoopRun();

        CFRunLoopRemoveSource(loop, source, kCFRunLoopCommonModes);
        CFRelease(source);
        CFRelease(tap);

        pthread_mutex_lock(&g_privacy_mutex);
        g_event_tap = NULL;
        if (g_event_tap_loop) {
            CFRelease(g_event_tap_loop);
            g_event_tap_loop = NULL;
        }
        g_privacy_status.local_input_blocked = false;
        pthread_mutex_unlock(&g_privacy_mutex);
    }
    return NULL;
}

static void attach_curtain_overlay_ui(
    NSWindow *curtain_win,
    NSScreen *screen,
    bool use_event_tap_hit_test
) {
    NSRect sf = screen.frame;
    CGFloat w = sf.size.width;
    CGFloat h = sf.size.height;
    NSView *root = curtain_win.contentView;
    root.wantsLayer = YES;

    int32_t mode = g_privacy_display_mode;
    if (mode == 1) {
        // FullBlack: pure pitch-black screen with no card, text, or button.
        root.layer.backgroundColor = [NSColor blackColor].CGColor;
        g_exit_button_view = nil;
        g_exit_shortcut_label = nil;
        g_exit_button_visible = false;
        g_exit_button_hovered = false;
        return;
    }

    // Unified full-screen opaque backdrop: #0B0E14
    root.layer.backgroundColor = [NSColor colorWithSRGBRed:0.043 green:0.055 blue:0.078 alpha:1.0].CGColor;

    // Unified centered floating card: 460 x 250, radius 18, fill #151A24, 1px border #334155
    CGFloat cardW = 460.0;
    CGFloat cardH = 250.0;
    CGFloat cardX = (w - cardW) / 2.0;
    CGFloat cardY = (h - cardH) / 2.0;

    NSView *card = [[NSView alloc] initWithFrame:NSMakeRect(cardX, cardY, cardW, cardH)];
    card.wantsLayer = YES;
    card.layer.backgroundColor = [NSColor colorWithSRGBRed:0.082 green:0.102 blue:0.141 alpha:1.0].CGColor;
    card.layer.borderColor = [NSColor colorWithSRGBRed:0.200 green:0.255 blue:0.333 alpha:1.0].CGColor;
    card.layer.borderWidth = 1.0;
    card.layer.cornerRadius = 18.0;
    [root addSubview:card];

    // Amber status dot: 10 x 10, #F59E0B
    NSView *dot = [[NSView alloc] initWithFrame:NSMakeRect((cardW - 10.0) / 2.0, cardH - 36.0, 10.0, 10.0)];
    dot.wantsLayer = YES;
    dot.layer.backgroundColor = [NSColor colorWithSRGBRed:0.961 green:0.620 blue:0.043 alpha:1.0].CGColor;
    dot.layer.cornerRadius = 5.0;
    [card addSubview:dot];

    // Title: 24pt Semibold, #F8FAFC
    NSTextField *title = [NSTextField labelWithString:@"正在被远程控制"];
    title.frame = NSMakeRect(20.0, cardH - 80.0, cardW - 40.0, 34.0);
    title.alignment = NSTextAlignmentCenter;
    title.font = [NSFont systemFontOfSize:24.0 weight:NSFontWeightSemibold];
    title.textColor = [NSColor colorWithSRGBRed:0.973 green:0.980 blue:0.988 alpha:1.0];
    [card addSubview:title];

    // Subtitle: 14pt Regular, #CBD5E1
    NSTextField *subtitle = [NSTextField labelWithString:@"隐私黑屏已开启 · 远端无法看到此遮罩"];
    subtitle.frame = NSMakeRect(20.0, cardH - 108.0, cardW - 40.0, 22.0);
    subtitle.alignment = NSTextAlignmentCenter;
    subtitle.font = [NSFont systemFontOfSize:14.0 weight:NSFontWeightRegular];
    subtitle.textColor = [NSColor colorWithSRGBRed:0.796 green:0.835 blue:0.882 alpha:1.0];
    [card addSubview:subtitle];

    // Dynamic shortcut pill: rounded 8, fill #1E293B, border #334155, text 12.5pt Medium #E2E8F0
    char label_buf[96];
    pthread_mutex_lock(&g_hotkey_mutex);
    snprintf(label_buf, sizeof(label_buf), "%s", g_hotkey_label);
    pthread_mutex_unlock(&g_hotkey_mutex);
    CGFloat pillW = 360.0;
    CGFloat pillH = 30.0;
    NSView *pill = [[NSView alloc] initWithFrame:NSMakeRect((cardW - pillW) / 2.0, cardH - 150.0, pillW, pillH)];
    pill.wantsLayer = YES;
    pill.layer.backgroundColor = [NSColor colorWithSRGBRed:0.118 green:0.161 blue:0.231 alpha:1.0].CGColor;
    pill.layer.borderColor = [NSColor colorWithSRGBRed:0.200 green:0.255 blue:0.333 alpha:1.0].CGColor;
    pill.layer.borderWidth = 1.0;
    pill.layer.cornerRadius = 8.0;
    [card addSubview:pill];

    NSTextField *shortcut = [NSTextField labelWithString:[NSString stringWithFormat:@"快捷键：%s", label_buf]];
    shortcut.frame = NSMakeRect(8.0, 5.0, pillW - 16.0, 20.0);
    shortcut.alignment = NSTextAlignmentCenter;
    shortcut.font = [NSFont systemFontOfSize:12.5 weight:NSFontWeightMedium];
    shortcut.textColor = [NSColor colorWithSRGBRed:0.886 green:0.910 blue:0.941 alpha:1.0];
    [pill addSubview:shortcut];
    g_exit_shortcut_label = shortcut;

    // Exit button geometry: 196 x 46, radius 23, #EF4444 normal, #F87171 hover, 1px #FCA5A5 border
    CGFloat btnW = 196.0;
    CGFloat btnH = 46.0;
    CGFloat btnInCardX = (cardW - btnW) / 2.0;
    CGFloat btnInCardY = 26.0;
    NSRect btnInRoot = NSMakeRect(cardX + btnInCardX, cardY + btnInCardY, btnW, btnH);

    NSAttributedString *btnTitle = [[NSAttributedString alloc]
        initWithString:@"退出被控"
        attributes:@{
            NSFontAttributeName: [NSFont systemFontOfSize:15.5 weight:NSFontWeightBold],
            NSForegroundColorAttributeName: [NSColor whiteColor],
        }];

    NSColor *btnBg = [NSColor colorWithSRGBRed:0.937 green:0.267 blue:0.267 alpha:1.0];
    NSColor *btnBorder = [NSColor colorWithSRGBRed:0.988 green:0.647 blue:0.647 alpha:1.0];

    if (use_event_tap_hit_test) {
        NSButton *btn = [[NSButton alloc] initWithFrame:NSMakeRect(btnInCardX, btnInCardY, btnW, btnH)];
        btn.bordered = NO;
        btn.attributedTitle = btnTitle;
        btn.wantsLayer = YES;
        btn.layer.backgroundColor = btnBg.CGColor;
        btn.layer.borderColor = btnBorder.CGColor;
        btn.layer.borderWidth = 1.0;
        btn.layer.cornerRadius = btnH / 2.0;
        [card addSubview:btn];
        g_exit_button_view = btn;

        NSScreen *primary = [NSScreen screens].firstObject;
        CGFloat mainH = primary ? primary.frame.size.height : h;
        CGFloat gx = sf.origin.x + btnInRoot.origin.x;
        CGFloat gy = sf.origin.y + btnInRoot.origin.y;
        pthread_mutex_lock(&g_privacy_mutex);
        g_exit_button_rect = CGRectMake(gx, mainH - (gy + btnH), btnW, btnH);
        pthread_mutex_unlock(&g_privacy_mutex);
        g_exit_button_hovered = false;
        g_exit_button_visible = true;
    } else {
        if (!g_exit_button_target) {
            g_exit_button_target = [[LRExitButtonTarget alloc] init];
        }
        if (!g_exit_button_windows) {
            g_exit_button_windows = [NSMutableArray array];
        }
        NSRect globalBtnFrame = NSMakeRect(
            sf.origin.x + btnInRoot.origin.x,
            sf.origin.y + btnInRoot.origin.y,
            btnW,
            btnH
        );
        NSWindow *btnWin = [[NSWindow alloc]
            initWithContentRect:globalBtnFrame
            styleMask:NSWindowStyleMaskBorderless
            backing:NSBackingStoreBuffered
            defer:NO];
        [btnWin setReleasedWhenClosed:NO];
        [btnWin setSharingType:NSWindowSharingNone];
        [btnWin setOpaque:NO];
        [btnWin setBackgroundColor:[NSColor clearColor]];
        [btnWin setHasShadow:NO];
        [btnWin setLevel:NSScreenSaverWindowLevel + 1];
        [btnWin setIgnoresMouseEvents:NO];
        [btnWin setCollectionBehavior:
            NSWindowCollectionBehaviorCanJoinAllSpaces |
            NSWindowCollectionBehaviorFullScreenAuxiliary |
            NSWindowCollectionBehaviorStationary];

        NSButton *btn = [[NSButton alloc] initWithFrame:NSMakeRect(0, 0, btnW, btnH)];
        btn.bordered = NO;
        btn.attributedTitle = btnTitle;
        btn.wantsLayer = YES;
        btn.layer.backgroundColor = btnBg.CGColor;
        btn.layer.borderColor = btnBorder.CGColor;
        btn.layer.borderWidth = 1.0;
        btn.layer.cornerRadius = btnH / 2.0;
        btn.target = g_exit_button_target;
        btn.action = @selector(onExitClicked:);
        [btnWin.contentView addSubview:btn];
        [btnWin orderFrontRegardless];
        [btnWin displayIfNeeded];

        [g_exit_button_windows addObject:btnWin];
        g_exit_button_view = btn;
        uint32_t bwid = (uint32_t)[btnWin windowNumber];
        pthread_mutex_lock(&g_privacy_mutex);
        [g_curtain_window_ids addObject:@(bwid)];
        pthread_mutex_unlock(&g_privacy_mutex);
        g_exit_button_visible = false;
    }
}

static void show_curtain_windows_on_main(CGDirectDisplayID target_display, bool use_event_tap_hit_test) {
    if (!NSApp) return;
    pthread_mutex_lock(&g_privacy_mutex);
    bool still_active = g_privacy_status.active;
    if (!g_curtain_window_ids) {
        g_curtain_window_ids = [NSMutableArray array];
    }
    pthread_mutex_unlock(&g_privacy_mutex);
    if (!still_active) return;

    if (!g_curtain_windows) {
        g_curtain_windows = [NSMutableArray array];
    }
    if (g_exit_button_windows) {
        for (NSWindow *old in g_exit_button_windows) {
            [old setReleasedWhenClosed:NO];
            [old orderOut:nil];
            [old close];
        }
        [g_exit_button_windows removeAllObjects];
    }
    g_exit_button_view = nil;
    g_exit_shortcut_label = nil;
    g_exit_button_visible = false;
    g_exit_button_hovered = false;
    for (NSWindow *old in g_curtain_windows) {
        [old setReleasedWhenClosed:NO];
        [old orderOut:nil];
        [old close];
    }
    [g_curtain_windows removeAllObjects];
    pthread_mutex_lock(&g_privacy_mutex);
    [g_curtain_window_ids removeAllObjects];
    g_privacy_status.curtain_active = false;
    pthread_mutex_unlock(&g_privacy_mutex);

    bool attached_ui = false;
    CGDirectDisplayID eff_target = (target_display != 0) ? effective_display_id(target_display) : 0;
    for (NSScreen *screen in [NSScreen screens]) {
        NSNumber *num = screen.deviceDescription[@"NSScreenNumber"];
        CGDirectDisplayID sid = num ? [num unsignedIntValue] : 0;
        if (eff_target != 0 && sid != eff_target) continue;

        NSWindow *win = [[NSWindow alloc]
            initWithContentRect:screen.frame
            styleMask:NSWindowStyleMaskBorderless
            backing:NSBackingStoreBuffered
            defer:NO];
        // Prevent AppKit from over-releasing ARC-managed curtain windows on [win close].
        [win setReleasedWhenClosed:NO];
        [win setSharingType:NSWindowSharingNone];
        NSColor *winBg = (g_privacy_display_mode == 1)
            ? [NSColor blackColor]
            : [NSColor colorWithSRGBRed:0.043 green:0.055 blue:0.078 alpha:1.0];
        [win setBackgroundColor:winBg];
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
        [win displayIfNeeded];

        [g_curtain_windows addObject:win];
        uint32_t wid = (uint32_t)[win windowNumber];
        pthread_mutex_lock(&g_privacy_mutex);
        [g_curtain_window_ids addObject:@(wid)];
        g_privacy_status.curtain_active = true;
        pthread_mutex_unlock(&g_privacy_mutex);

        if (!attached_ui) {
            attach_curtain_overlay_ui(win, screen, use_event_tap_hit_test);
            attached_ui = true;
        }
    }
}

static void hide_curtain_windows_on_main(void) {
    pthread_mutex_lock(&g_privacy_mutex);
    bool still_active = g_privacy_status.active;
    pthread_mutex_unlock(&g_privacy_mutex);
    if (still_active) {
        return;
    }
    g_exit_button_visible = false;
    g_exit_button_hovered = false;
    g_exit_button_view = nil;
    g_exit_shortcut_label = nil;
    if (g_exit_button_windows) {
        for (NSWindow *win in g_exit_button_windows) {
            [win setReleasedWhenClosed:NO];
            [win orderOut:nil];
            [win close];
        }
        [g_exit_button_windows removeAllObjects];
    }
    if (g_curtain_windows) {
        for (NSWindow *win in g_curtain_windows) {
            [win setReleasedWhenClosed:NO];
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

static void refresh_curtain_mode_on_main(void) {
    if (!NSApp || !g_curtain_windows || g_curtain_windows.count == 0) return;
    int32_t mode = g_privacy_display_mode;
    g_exit_button_visible = false;
    g_exit_button_hovered = false;
    g_exit_button_view = nil;
    g_exit_shortcut_label = nil;

    if (g_exit_button_windows) {
        for (NSWindow *old in g_exit_button_windows) {
            uint32_t oldId = (uint32_t)[old windowNumber];
            pthread_mutex_lock(&g_privacy_mutex);
            [g_curtain_window_ids removeObject:@(oldId)];
            pthread_mutex_unlock(&g_privacy_mutex);
            [old setReleasedWhenClosed:NO];
            [old orderOut:nil];
            [old close];
        }
        [g_exit_button_windows removeAllObjects];
    }

    NSColor *winBg = (mode == 1)
        ? [NSColor blackColor]
        : [NSColor colorWithSRGBRed:0.043 green:0.055 blue:0.078 alpha:1.0];
    bool attached_ui = false;
    for (NSWindow *win in g_curtain_windows) {
        [win setBackgroundColor:winBg];
        if (win.contentView.layer) {
            win.contentView.layer.backgroundColor = winBg.CGColor;
        }
        NSArray<NSView *> *subs = [win.contentView.subviews copy];
        for (NSView *sub in subs) {
            [sub removeFromSuperview];
        }
        if (!attached_ui && win.screen) {
            attach_curtain_overlay_ui(win, win.screen, atomic_load(&g_exit_button_uses_event_tap));
            attached_ui = true;
        }
        [win displayIfNeeded];
    }
}

void lr_privacy_set_mode(int32_t mode) {
    int32_t normalized = (mode == 1) ? 1 : 0;
    int32_t prev = atomic_exchange(&g_privacy_display_mode, normalized);
    if (prev == normalized) return;

    pthread_mutex_lock(&g_privacy_mutex);
    bool active = g_privacy_status.active;
    CGDirectDisplayID target = g_privacy_display_id;
    float saved_b = g_saved_brightness;
    pthread_mutex_unlock(&g_privacy_mutex);

    if (!active) return;
    float target_b = desired_privacy_brightness(normalized, saved_b);
    bool dimmed = set_display_brightness(target == 0 ? CGMainDisplayID() : target, target_b);
    pthread_mutex_lock(&g_privacy_mutex);
    g_privacy_status.brightness_dimmed = dimmed;
    pthread_mutex_unlock(&g_privacy_mutex);

    if (NSApp) {
        if ([NSThread isMainThread]) {
            refresh_curtain_mode_on_main();
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                refresh_curtain_mode_on_main();
            });
        }
    }
}

LRPrivacyStatus lr_privacy_enable(
    uint32_t display_id,
    bool block_local_input,
    LREmergencyExitCb emergency_cb,
    void *ctx
) {
    @autoreleasepool {
        CGDirectDisplayID target = (display_id == 0) ? CGMainDisplayID() : display_id;
        // Map an active virtual display back to its physical display for brightness control.
        pthread_mutex_lock(&g_display_mutex);
        if (g_vdisp != nil && target == g_vdisp_id && g_vdisp_orig_did != 0) {
            target = g_vdisp_orig_did;
        }
        pthread_mutex_unlock(&g_display_mutex);

        // If re-enabling on a different display or turning off local input blocking, restore prior state first.
        CGDirectDisplayID prev_did = 0;
        float prev_brightness = -1.0f;
        CFRunLoopRef old_tap_loop = NULL;
        pthread_t old_tap_th;
        bool join_old_tap = false;
        pthread_mutex_lock(&g_privacy_mutex);
        if (g_privacy_display_id != 0 && g_privacy_display_id != target && g_saved_brightness >= 0.0f) {
            prev_did = g_privacy_display_id;
            prev_brightness = g_saved_brightness;
            g_saved_brightness = -1.0f;
        }
        if (!block_local_input && g_event_tap_thread_running) {
            g_event_tap_should_stop = true;
            if (g_event_tap_loop) {
                CFRetain(g_event_tap_loop);
                old_tap_loop = g_event_tap_loop;
            }
            g_event_tap_thread_running = false;
            old_tap_th = g_event_tap_thread;
            join_old_tap = true;
        }
        g_emergency_cb = emergency_cb;
        g_emergency_ctx = ctx;
        g_privacy_display_id = target;
        g_privacy_status.active = true;
        pthread_mutex_unlock(&g_privacy_mutex);

        if (prev_brightness >= 0.0f) {
            set_display_brightness(prev_did, prev_brightness);
        }
        stop_retained_runloop(old_tap_loop);
        if (join_old_tap) {
            pthread_join(old_tap_th, NULL);
        }

        pthread_mutex_lock(&g_privacy_mutex);
        if (g_saved_brightness < 0.0f) {
            float b = 0.0f;
            bool used_ds = false;
            if (get_display_brightness(target, &b, &used_ds)) {
                g_saved_brightness = b;
                g_used_display_services = used_ds;
            }
        }
        float target_b = desired_privacy_brightness(g_privacy_display_mode, g_saved_brightness);
        pthread_mutex_unlock(&g_privacy_mutex);

        bool dimmed = set_display_brightness(target, target_b);
        pthread_mutex_lock(&g_privacy_mutex);
        g_privacy_status.brightness_dimmed = dimmed;
        pthread_mutex_unlock(&g_privacy_mutex);

        // Start event tap first and wait briefly so use_event_tap_hit_test is known
        // before creating curtain windows (no async window recreation with new IDs).
        bool tap_ok = false;
        if (block_local_input) {
            bool timed_out = false;
            bool join_failed_thread = false;
            pthread_t failed_th;
            CFRunLoopRef failed_loop = NULL;
            pthread_mutex_lock(&g_privacy_mutex);
            g_event_tap_should_stop = false;
            if (!g_event_tap_thread_running) {
                g_event_tap_ready_done = false;
                g_event_tap_ready_ok = false;
                g_event_tap_thread_running = true;
                if (pthread_create(&g_event_tap_thread, NULL, event_tap_thread_fn, NULL) == 0) {
                    struct timespec ts;
                    clock_gettime(CLOCK_REALTIME, &ts);
                    ts.tv_nsec += 200000000L; // 200ms
                    if (ts.tv_nsec >= 1000000000L) {
                        ts.tv_sec += 1;
                        ts.tv_nsec -= 1000000000L;
                    }
                    while (!g_event_tap_ready_done) {
                        if (pthread_cond_timedwait(&g_event_tap_ready_cond, &g_privacy_mutex, &ts) == ETIMEDOUT) {
                            // Abort delayed tap creation so local input is never locked without hit-test UI.
                            g_event_tap_should_stop = true;
                            timed_out = true;
                            break;
                        }
                    }
                    tap_ok = !timed_out && g_event_tap_ready_ok;
                    if (!tap_ok) {
                        // Clean up the failed or timed-out event tap thread immediately.
                        g_event_tap_should_stop = true;
                        if (g_event_tap_loop) {
                            CFRetain(g_event_tap_loop);
                            failed_loop = g_event_tap_loop;
                        }
                        if (g_event_tap_thread_running) {
                            failed_th = g_event_tap_thread;
                            g_event_tap_thread_running = false;
                            join_failed_thread = true;
                        }
                    }
                } else {
                    g_event_tap_thread_running = false;
                }
            } else {
                tap_ok = g_privacy_status.local_input_blocked;
            }
            pthread_mutex_unlock(&g_privacy_mutex);
            if (failed_loop) {
                stop_retained_runloop(failed_loop);
            }
            if (join_failed_thread) {
                pthread_join(failed_th, NULL);
            }
        }

        bool use_event_tap_hit_test = block_local_input && tap_ok;
        atomic_store(&g_exit_button_uses_event_tap, use_event_tap_hit_test);

        // Create curtain windows synchronously so excluded_window_ids() is immediately populated
        // before host calls capture.reconfigure().
        if (NSApp) {
            if ([NSThread isMainThread]) {
                show_curtain_windows_on_main(target, use_event_tap_hit_test);
            } else if ([NSApp isRunning]) {
                dispatch_sync(dispatch_get_main_queue(), ^{
                    show_curtain_windows_on_main(target, use_event_tap_hit_test);
                });
            }
        }

        return lr_privacy_status();
    }
}

LRPrivacyStatus lr_privacy_disable(void) {
    @autoreleasepool {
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
        if (g_event_tap_loop) {
            CFRetain(g_event_tap_loop);
            tap_loop = g_event_tap_loop;
        }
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

        stop_retained_runloop(tap_loop);
        if (join_thread) {
            pthread_join(th, NULL);
        }

        pthread_mutex_lock(&g_privacy_mutex);
        g_emergency_cb = NULL;
        g_emergency_ctx = NULL;
        // Clear excluded window IDs synchronously so immediate queries never see stale IDs.
        g_privacy_status.curtain_active = false;
        [g_curtain_window_ids removeAllObjects];
        pthread_mutex_unlock(&g_privacy_mutex);

        if (NSApp) {
            if ([NSThread isMainThread]) {
                hide_curtain_windows_on_main();
            } else {
                dispatch_async(dispatch_get_main_queue(), ^{
                    hide_curtain_windows_on_main();
                });
            }
        }

        return lr_privacy_status();
    }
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
    uint64_t seen_preset_gen;
    uint8_t *annexb_buf;
    size_t annexb_cap;
};

static volatile int32_t g_macos_enc_preset = 0; // 0=ULL, 1=Performance, 2=Balanced, 3=Quality
static volatile uint64_t g_macos_enc_cfg_gen = 0;

void lr_macos_encoder_set_preset(int32_t preset) {
    int32_t norm = (preset < 0 || preset > 3) ? 0 : preset;
    int32_t prev = __atomic_exchange_n(&g_macos_enc_preset, norm, __ATOMIC_SEQ_CST);
    if (prev != norm) {
        __atomic_fetch_add(&g_macos_enc_cfg_gen, 1, __ATOMIC_SEQ_CST);
    }
}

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

static bool lr_buf_append(uint8_t **buf, size_t *cap, size_t *len, const void *src, size_t n) {
    if (n == 0) return true;
    if (*len + n > *cap) {
        size_t new_cap = *cap ? *cap : 65536;
        while (new_cap < *len + n) {
            new_cap *= 2;
        }
        uint8_t *nb = (uint8_t *)realloc(*buf, new_cap);
        if (!nb) return false;
        *buf = nb;
        *cap = new_cap;
    }
    memcpy(*buf + *len, src, n);
    *len += n;
    return true;
}

static bool lr_buf_append_sc(uint8_t **buf, size_t *cap, size_t *len) {
    static const uint8_t sc[4] = {0x00, 0x00, 0x00, 0x01};
    return lr_buf_append(buf, cap, len, sc, 4);
}

static inline uint64_t cmtime_to_pts_us(CMTime pts) {
    if (!CMTIME_IS_NUMERIC(pts)) {
        return 0;
    }
    CMTime scaled = CMTimeConvertScale(pts, 1000000, kCMTimeRoundingMethod_Default);
    return (scaled.value > 0) ? (uint64_t)scaled.value : 0;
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

    @autoreleasepool {
        // Per CoreMedia docs, absent attachments or absent NotSync key indicates a sync (key) frame.
        bool is_keyframe = true;
        CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, false);
        if (attachments && CFArrayGetCount(attachments) > 0) {
            CFDictionaryRef dict = (CFDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
            CFBooleanRef not_sync = NULL;
            if (CFDictionaryGetValueIfPresent(dict, kCMSampleAttachmentKey_NotSync, (const void **)&not_sync)
                && not_sync && CFBooleanGetValue(not_sync)) {
                is_keyframe = false;
            }
        }

        // Derive emitted resolution and codec from the sample buffer's format description
        // so flushed frames during resize/codec switch never carry stale metadata.
        CMFormatDescriptionRef fmt = CMSampleBufferGetFormatDescription(sampleBuffer);
        bool sample_is_hevc = enc->is_hevc;
        uint32_t sample_w = enc->width;
        uint32_t sample_h = enc->height;
        if (fmt) {
            sample_is_hevc = (CMFormatDescriptionGetMediaSubType(fmt) == kCMVideoCodecType_HEVC);
            CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(fmt);
            if (dims.width > 0 && dims.height > 0) {
                sample_w = (uint32_t)dims.width;
                sample_h = (uint32_t)dims.height;
            }
        }

        size_t annexb_len = 0;

        if (is_keyframe && fmt) {
            if (sample_is_hevc) {
                for (size_t idx = 0; idx < 3; idx++) {
                    size_t ps_size = 0, ps_count = 0;
                    const uint8_t *ps_ptr = NULL;
                    if (CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                            fmt, idx, &ps_ptr, &ps_size, &ps_count, NULL) == noErr && ps_ptr) {
                        if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                            !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, ps_ptr, ps_size)) {
                            return;
                        }
                    }
                }
            } else {
                size_t sps_size = 0, sps_count = 0;
                const uint8_t *sps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 0, &sps_ptr, &sps_size, &sps_count, NULL) == noErr && sps_ptr) {
                    if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                        !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, sps_ptr, sps_size)) {
                        return;
                    }
                }
                size_t pps_size = 0, pps_count = 0;
                const uint8_t *pps_ptr = NULL;
                if (CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt, 1, &pps_ptr, &pps_size, &pps_count, NULL) == noErr && pps_ptr) {
                    if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                        !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, pps_ptr, pps_size)) {
                        return;
                    }
                }
            }
        }

        CMBlockBufferRef block = CMSampleBufferGetDataBuffer(sampleBuffer);
        if (!block) return;

        size_t len_at_offset = 0;
        size_t total_len = 0;
        char *data_ptr = NULL;
        if (CMBlockBufferGetDataPointer(block, 0, &len_at_offset, &total_len, &data_ptr) != kCMBlockBufferNoErr
            || total_len == 0) {
            return;
        }
        uint8_t *contig_buf = NULL;
        const uint8_t *src_bytes = (const uint8_t *)data_ptr;
        if (len_at_offset < total_len) {
            contig_buf = (uint8_t *)malloc(total_len);
            if (!contig_buf) return;
            if (CMBlockBufferCopyDataBytes(block, 0, total_len, contig_buf) != kCMBlockBufferNoErr) {
                free(contig_buf);
                return;
            }
            src_bytes = contig_buf;
        }

        size_t offset = 0;
        while (offset + 4 <= total_len) {
            uint32_t nalu_len_be = 0;
            memcpy(&nalu_len_be, src_bytes + offset, 4);
            uint32_t nalu_len = CFSwapInt32BigToHost(nalu_len_be);
            offset += 4;
            if (nalu_len > total_len - offset) break;
            if (!lr_buf_append_sc(&enc->annexb_buf, &enc->annexb_cap, &annexb_len) ||
                !lr_buf_append(&enc->annexb_buf, &enc->annexb_cap, &annexb_len, src_bytes + offset, nalu_len)) {
                if (contig_buf) free(contig_buf);
                return;
            }
            offset += nalu_len;
        }
        if (contig_buf) free(contig_buf);

        CMTime pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer);
        uint64_t pts_us = cmtime_to_pts_us(pts);

        enc->cb(
            enc->ctx,
            enc->annexb_buf,
            annexb_len,
            sample_w,
            sample_h,
            pts_us,
            is_keyframe,
            sample_is_hevc
        );
    }
}

static void apply_vt_bitrate_limits(VTCompressionSessionRef session, uint32_t bitrate_kbps, int32_t preset) {
    if (!session || bitrate_kbps == 0) return;
    @autoreleasepool {
        int64_t bitrate_bps = (int64_t)bitrate_kbps * 1000LL;
        if (bitrate_bps > 200000000LL) bitrate_bps = 200000000LL;
        CFNumberRef br_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt64Type, &bitrate_bps);
        VTSessionSetProperty(session, kVTCompressionPropertyKey_AverageBitRate, br_num);
        CFRelease(br_num);

        // Scale 0.5s peak headroom by preset: 1.25x / 1.50x / 1.75x / 2.00x average.
        int64_t peak_num = 5LL;
        switch (preset) {
            case 1: peak_num = 6LL; break;
            case 2: peak_num = 7LL; break;
            case 3: peak_num = 8LL; break;
            default: peak_num = 5LL; break;
        }
        int64_t peak_bytes_half_sec = (bitrate_bps / 8LL) * peak_num / 8LL;
        if (peak_bytes_half_sec < 65536LL) peak_bytes_half_sec = 65536LL;
        NSArray *limits = @[@(peak_bytes_half_sec), @(0.5)];
        VTSessionSetProperty(
            session,
            kVTCompressionPropertyKey_DataRateLimits,
            (__bridge CFArrayRef)limits
        );
    }
}

static void apply_vt_preset_props(VTCompressionSessionRef session, uint32_t bitrate_kbps, int32_t preset) {
    if (!session) return;
    @autoreleasepool {
        if (@available(macOS 11.0, *)) {
            CFBooleanRef prioritize_speed = (preset <= 1) ? kCFBooleanTrue : kCFBooleanFalse;
            VTSessionSetProperty(
                session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                prioritize_speed
            );
        }
        if (preset == 2 || preset == 3) {
            float q = (preset == 3) ? 0.88f : 0.72f;
            CFNumberRef q_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberFloatType, &q);
            VTSessionSetProperty(session, kVTCompressionPropertyKey_Quality, q_num);
            CFRelease(q_num);
        }
        apply_vt_bitrate_limits(session, bitrate_kbps, preset);
    }
}

static bool configure_vt_session(LRH264Encoder *enc) {
    @autoreleasepool {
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
        int32_t zero_delay = 0;
        CFNumberRef zero_delay_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &zero_delay);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxFrameDelayCount, zero_delay_num);
        CFRelease(zero_delay_num);
        if (@available(macOS 11.0, *)) {
            VTSessionSetProperty(
                enc->session,
                kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality,
                kCFBooleanTrue
            );
        }
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_ProfileLevel,
            enc->is_hevc ? kVTProfileLevel_HEVC_Main_AutoLevel : kVTProfileLevel_H264_High_AutoLevel
        );
        if (!enc->is_hevc) {
            VTSessionSetProperty(
                enc->session,
                kVTCompressionPropertyKey_H264EntropyMode,
                kVTH264EntropyMode_CABAC
            );
        }
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_ColorPrimaries,
            kCVImageBufferColorPrimaries_ITU_R_709_2
        );
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_TransferFunction,
            kCVImageBufferTransferFunction_ITU_R_709_2
        );
        VTSessionSetProperty(
            enc->session,
            kVTCompressionPropertyKey_YCbCrMatrix,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2
        );
        int32_t max_gop = (int32_t)(enc->fps * 5);
        CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
        CFRelease(gop_num);
        double max_gop_dur = 5.0;
        CFNumberRef gop_dur_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &max_gop_dur);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, gop_dur_num);
        CFRelease(gop_dur_num);

        int32_t preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
        enc->seen_preset_gen = __atomic_load_n(&g_macos_enc_cfg_gen, __ATOMIC_SEQ_CST);
        apply_vt_preset_props(enc->session, enc->bitrate_kbps, preset);

        int32_t fps_val = (int32_t)enc->fps;
        CFNumberRef fps_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &fps_val);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_ExpectedFrameRate, fps_num);
        CFRelease(fps_num);

        VTCompressionSessionPrepareToEncodeFrames(enc->session);
        enc->force_next_keyframe = true;
        return true;
    }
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
    @autoreleasepool {
        pthread_mutex_lock(&enc->lock);
        uint32_t pw = (uint32_t)CVPixelBufferGetWidth(pb) & ~1u;
        uint32_t ph = (uint32_t)CVPixelBufferGetHeight(pb) & ~1u;
        if (pw != enc->width || ph != enc->height || !enc->session) {
            if (enc->session) {
                // Flush & tear down the old session before updating dimensions.
                VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
                VTCompressionSessionInvalidate(enc->session);
                CFRelease(enc->session);
                enc->session = NULL;
            }
            enc->width = pw;
            enc->height = ph;
            if (!configure_vt_session(enc)) {
                pthread_mutex_unlock(&enc->lock);
                return false;
            }
        }

        uint64_t cur_preset_gen = __atomic_load_n(&g_macos_enc_cfg_gen, __ATOMIC_SEQ_CST);
        if (cur_preset_gen != enc->seen_preset_gen) {
            enc->seen_preset_gen = cur_preset_gen;
            int32_t cur_preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
            apply_vt_preset_props(enc->session, enc->bitrate_kbps, cur_preset);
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
    size_t copy_bytes = (size_t)width * 4;
    if ((size_t)stride < copy_bytes) return false;
    @autoreleasepool {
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

        if (CVPixelBufferLockBaseAddress(pb, 0) != kCVReturnSuccess) {
            CVPixelBufferRelease(pb);
            return false;
        }
        uint8_t *dst = (uint8_t *)CVPixelBufferGetBaseAddress(pb);
        size_t dst_stride = CVPixelBufferGetBytesPerRow(pb);
        if (!dst || dst_stride < copy_bytes) {
            CVPixelBufferUnlockBaseAddress(pb, 0);
            CVPixelBufferRelease(pb);
            return false;
        }
        for (uint32_t y = 0; y < height; y++) {
            memcpy(dst + (size_t)y * dst_stride, bgra + (size_t)y * stride, copy_bytes);
        }
        CVPixelBufferUnlockBaseAddress(pb, 0);

        bool ok = encode_pixel_buffer(enc, pb, pts_us, force_keyframe);
        CVPixelBufferRelease(pb);
        return ok;
    }
}

void lr_h264_encoder_set_bitrate(LRH264Encoder *enc, uint32_t bitrate_kbps) {
    if (!enc || bitrate_kbps == 0) return;
    pthread_mutex_lock(&enc->lock);
    enc->bitrate_kbps = bitrate_kbps;
    if (enc->session) {
        int32_t preset = __atomic_load_n(&g_macos_enc_preset, __ATOMIC_SEQ_CST);
        apply_vt_bitrate_limits(enc->session, bitrate_kbps, preset);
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
        int32_t max_gop = (int32_t)(fps * 5);
        CFNumberRef gop_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberSInt32Type, &max_gop);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameInterval, gop_num);
        CFRelease(gop_num);
        double max_gop_dur = 5.0;
        CFNumberRef gop_dur_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberDoubleType, &max_gop_dur);
        VTSessionSetProperty(enc->session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, gop_dur_num);
        CFRelease(gop_dur_num);
    }
    pthread_mutex_unlock(&enc->lock);
}

void lr_h264_encoder_request_keyframe(LRH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    enc->force_next_keyframe = true;
    pthread_mutex_unlock(&enc->lock);
}

static bool lr_h264_encoder_has_pending_keyframe(LRH264Encoder *enc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    bool pending = enc->force_next_keyframe;
    pthread_mutex_unlock(&enc->lock);
    return pending;
}

bool lr_h264_encoder_set_codec(LRH264Encoder *enc, bool is_hevc) {
    if (!enc) return false;
    pthread_mutex_lock(&enc->lock);
    if (enc->is_hevc == is_hevc && enc->session != NULL) {
        pthread_mutex_unlock(&enc->lock);
        return true;
    }
    if (enc->session) {
        // Drain and invalidate the previous session before changing codec metadata.
        VTCompressionSessionCompleteFrames(enc->session, kCMTimeInvalid);
        VTCompressionSessionInvalidate(enc->session);
        CFRelease(enc->session);
        enc->session = NULL;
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
    free(enc->annexb_buf);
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
    NSData *pending_vps;
    NSData *pending_sps;
    NSData *pending_pps;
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
            uint64_t pts_us = cmtime_to_pts_us(presentationTimeStamp);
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
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;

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
    dec->last_vps = nil;
    dec->last_sps = nil;
    dec->last_pps = nil;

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
    if (w == 0 || h == 0 || CVPixelBufferGetPlaneCount(pb) < 2) return false;
    size_t row_bytes = (size_t)w * 4;
    if (h > SIZE_MAX / row_bytes || out_len < (size_t)h * row_bytes) return false;

    if (CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != kCVReturnSuccess) {
        return false;
    }
    const uint8_t *y_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 0);
    const uint8_t *uv_plane = (const uint8_t *)CVPixelBufferGetBaseAddressOfPlane(pb, 1);
    size_t y_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 0);
    size_t uv_stride = CVPixelBufferGetBytesPerRowOfPlane(pb, 1);
    size_t y_h = CVPixelBufferGetHeightOfPlane(pb, 0);
    size_t uv_h = CVPixelBufferGetHeightOfPlane(pb, 1);
    size_t need_uv_row = ((size_t)(w + 1) / 2) * 2;
    size_t need_uv_h = (size_t)(h + 1) / 2;
    bool ok = (y_plane != NULL && uv_plane != NULL
        && y_h >= h && uv_h >= need_uv_h
        && y_stride >= w && uv_stride >= need_uv_row);
    if (ok) {
        // BT.709 video-range YCbCr -> RGBA (fixed-point integer math)
        for (uint32_t y = 0; y < h; y++) {
            const uint8_t *yr = y_plane + y * y_stride;
            const uint8_t *uvr = uv_plane + (y / 2) * uv_stride;
            uint8_t *dst = out_rgba + (size_t)y * row_bytes;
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

    @autoreleasepool {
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
    @autoreleasepool {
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
                        dec->pending_vps = new_vps;
                    } else if (nalu_type == 33) {
                        new_sps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_sps = new_sps;
                    } else if (nalu_type == 34) {
                        new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_pps = new_pps;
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
                        dec->pending_sps = new_sps;
                    } else if (nalu_type == 8) {
                        new_pps = [NSData dataWithBytes:(data + nalu_start) length:nalu_len];
                        dec->pending_pps = new_pps;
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
            NSData *vps = dec->pending_vps;
            NSData *sps = dec->pending_sps;
            NSData *pps = dec->pending_pps;
            if ((new_vps || new_sps || new_pps) && vps && sps && pps) {
                bool changed = !dec->session || !dec->fmt
                    || !dec->last_vps || !dec->last_sps || !dec->last_pps
                    || ![dec->last_vps isEqualToData:vps]
                    || ![dec->last_sps isEqualToData:sps]
                    || ![dec->last_pps isEqualToData:pps];
                if (changed) {
                    if (!rebuild_hevc_decoder_session(dec, vps, sps, pps)) {
                        pthread_mutex_unlock(&dec->lock);
                        return false;
                    }
                }
            }
        } else {
            NSData *sps = dec->pending_sps;
            NSData *pps = dec->pending_pps;
            if ((new_sps || new_pps) && sps && pps) {
                bool changed = !dec->session || !dec->fmt
                    || !dec->last_sps || !dec->last_pps
                    || ![dec->last_sps isEqualToData:sps]
                    || ![dec->last_pps isEqualToData:pps];
                if (changed) {
                    if (!rebuild_decoder_session(dec, sps, pps)) {
                        pthread_mutex_unlock(&dec->lock);
                        return false;
                    }
                }
            }
        }

        if (!dec->session || !dec->fmt || avcc_len == 0) {
            pthread_mutex_unlock(&dec->lock);
            return (new_vps != nil || new_sps != nil || new_pps != nil);
        }

        // Zero-copy wrap: VTDecompressionSessionDecodeFrame runs synchronously (flags=0) under dec->lock.
        CMBlockBufferRef block = NULL;
        OSStatus st = CMBlockBufferCreateWithMemoryBlock(
            kCFAllocatorDefault,
            dec->avcc_buf,
            avcc_len,
            kCFAllocatorNull,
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
    dec->pending_vps = nil;
    dec->pending_sps = nil;
    dec->pending_pps = nil;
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
@property (atomic, assign) BOOL stopped;
@property (nonatomic, assign) CVPixelBufferRef lastPb;
@property (nonatomic, assign) uint64_t lastFrameNs;
- (void)clearLastPixelBuffer;
@end

@implementation LRCaptureDelegate
- (void)clearLastPixelBuffer {
    if (_lastPb) {
        CVPixelBufferRelease(_lastPb);
        _lastPb = NULL;
    }
    _lastFrameNs = 0;
}

- (void)dealloc {
    if (_lastPb) {
        CVPixelBufferRelease(_lastPb);
        _lastPb = NULL;
    }
}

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
    if (_lastPb != pb) {
        CVPixelBufferRef retained = CVPixelBufferRetain(pb);
        if (_lastPb) CVPixelBufferRelease(_lastPb);
        _lastPb = retained;
    }
    _lastFrameNs = now_ns;
    encode_pixel_buffer(self.encoder, pb, pts_us, false);
}

- (void)stream:(SCStream *)stream didStopWithError:(NSError *)error {
    (void)stream;
    self.stopped = YES;
    fprintf(
        stderr,
        "[lr-mac-cap] SCStream didStopWithError: %s\n",
        error ? error.localizedDescription.UTF8String : "none"
    );
    fflush(stderr);
}
@end

struct LRCaptureSession {
    SCStream *stream;
    LRCaptureDelegate *delegate;
    LRH264Encoder *encoder;
    dispatch_queue_t sample_queue;
    dispatch_source_t idle_timer;
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t *excluded_window_ids;
    int32_t excluded_count;
    bool show_cursor;
    bool is_hevc;
};

static bool excluded_ids_equal(
    const uint32_t *a,
    int32_t a_count,
    const uint32_t *b,
    int32_t b_count
) {
    int32_t na = (a && a_count > 0) ? a_count : 0;
    int32_t nb = (b && b_count > 0) ? b_count : 0;
    if (na != nb) return false;
    if (na == 0) return true;
    return memcmp(a, b, (size_t)na * sizeof(uint32_t)) == 0;
}

static void save_excluded_ids(LRCaptureSession *sess, const uint32_t *ids, int32_t count) {
    free(sess->excluded_window_ids);
    sess->excluded_window_ids = NULL;
    sess->excluded_count = 0;
    if (ids && count > 0) {
        size_t bytes = (size_t)count * sizeof(uint32_t);
        uint32_t *copy = (uint32_t *)malloc(bytes);
        if (copy) {
            memcpy(copy, ids, bytes);
            sess->excluded_window_ids = copy;
            sess->excluded_count = count;
        }
    }
}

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

// WindowServer can lag slightly behind orderFrontRegardless before exposing new window IDs
// in SCShareableContent; retry briefly until every requested excluded window is present.
static SCShareableContent *fetch_shareable_content_with_excluded(
    const uint32_t *excluded_ids,
    int32_t excluded_count,
    NSError **out_err
) {
    SCShareableContent *content = fetch_shareable_content_sync(out_err);
    if (!content || !excluded_ids || excluded_count <= 0) {
        return content;
    }
    for (int attempt = 0; attempt < 8; attempt++) {
        int32_t matched = 0;
        for (int32_t i = 0; i < excluded_count; i++) {
            for (SCWindow *w in content.windows) {
                if (w.windowID == excluded_ids[i]) {
                    matched++;
                    break;
                }
            }
        }
        if (matched >= excluded_count) {
            break;
        }
        usleep(25000);
        NSError *retry_err = nil;
        SCShareableContent *next = fetch_shareable_content_sync(&retry_err);
        if (next) {
            content = next;
        } else if (out_err && !*out_err) {
            *out_err = retry_err;
        }
    }
    return content;
}

static SCContentFilter *build_filter(
    SCShareableContent *content,
    uint32_t display_id,
    const uint32_t *excluded_ids,
    int32_t excluded_count,
    CGDirectDisplayID *out_selected_did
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
    if (out_selected_did) {
        *out_selected_did = target.displayID;
    }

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
    cfg.colorMatrix = kCGDisplayStreamYCbCrMatrix_ITU_R_709_2;
    cfg.colorSpaceName = kCGColorSpaceSRGB;
    cfg.minimumFrameInterval = CMTimeMake(1, (int32_t)(fps > 0 ? fps : 60));
    cfg.queueDepth = 5;
    cfg.scalesToFit = YES;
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
        @autoreleasepool {
            NSError *sc_err = nil;
            SCShareableContent *content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
            if (!content) {
                write_err(err_buf, err_buf_len, sc_err ? sc_err.localizedDescription.UTF8String : "no shareable content");
                return NULL;
            }
            uint32_t eff_did = effective_display_id(display_id);
            CGDirectDisplayID selected_did = 0;
            SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, &selected_did);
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
            dispatch_queue_attr_t q_attr = dispatch_queue_attr_make_with_qos_class(
                DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0
            );
            dispatch_queue_t q = dispatch_queue_create("com.lanremote.capture", q_attr);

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
            long wait_res = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
            if (wait_res != 0) {
                write_err(err_buf, err_buf_len, "SCStream startCapture timed out");
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                lr_h264_encoder_destroy(enc);
                return NULL;
            }
            if (start_err) {
                write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                lr_h264_encoder_destroy(enc);
                return NULL;
            }

            LRCaptureSession *sess = (LRCaptureSession *)calloc(1, sizeof(LRCaptureSession));
            if (!sess) {
                dispatch_sync(q, ^{
                    delegate.encoder = NULL;
                });
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                lr_h264_encoder_destroy(enc);
                write_err(err_buf, err_buf_len, "Out of memory");
                return NULL;
            }
            sess->stream = stream;
            sess->delegate = delegate;
            sess->encoder = enc;
            sess->sample_queue = q;
            sess->display_id = selected_did ? selected_did : eff_did;
            sess->width = safe_w;
            sess->height = safe_h;
            sess->fps = fps;
            save_excluded_ids(sess, excluded_window_ids, excluded_count);
            sess->is_hevc = lr_capture_is_hevc(sess);

            // ScreenCaptureKit suppresses callbacks on static desktops; re-encode the retained frame
            // to fulfill keyframe requests promptly and keep the decoder warm (~4 Hz idle heartbeat).
            dispatch_source_t idle_timer = dispatch_source_create(DISPATCH_SOURCE_TYPE_TIMER, 0, 0, q);
            if (idle_timer) {
                LRCaptureDelegate *weak_del = delegate;
                dispatch_source_set_timer(
                    idle_timer,
                    dispatch_time(DISPATCH_TIME_NOW, (int64_t)(150 * NSEC_PER_MSEC)),
                    (uint64_t)(150 * NSEC_PER_MSEC),
                    (uint64_t)(20 * NSEC_PER_MSEC)
                );
                dispatch_source_set_event_handler(idle_timer, ^{
                    LRH264Encoder *t_enc = weak_del.encoder;
                    CVPixelBufferRef t_pb = weak_del.lastPb;
                    if (!t_enc || !t_pb || weak_del.stopped) return;
                    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
                    uint64_t last_ns = weak_del.lastFrameNs;
                    if (last_ns == 0 || now_ns < last_ns) return;
                    uint64_t idle_ns = now_ns - last_ns;
                    bool kf_due = lr_h264_encoder_has_pending_keyframe(t_enc) && idle_ns >= 50000000ULL;
                    bool heartbeat_due = idle_ns >= 250000000ULL;
                    if (kf_due || heartbeat_due) {
                        uint64_t pts_us = (now_ns >= weak_del.startUptimeNs)
                            ? (now_ns - weak_del.startUptimeNs) / 1000
                            : 0;
                        weak_del.lastFrameNs = now_ns;
                        encode_pixel_buffer(t_enc, t_pb, pts_us, kf_due);
                    }
                });
                dispatch_resume(idle_timer);
                sess->idle_timer = idle_timer;
            }
            return sess;
        }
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
    if (!sess || !sess->delegate || !sess->encoder) return false;
    @autoreleasepool {
        uint32_t safe_w = width & ~1u;
        uint32_t safe_h = height & ~1u;
        if (safe_w < 320) safe_w = 320;
        if (safe_h < 240) safe_h = 240;

        uint32_t eff_did = effective_display_id(display_id);
        uint32_t next_fps = (fps > 0) ? fps : sess->fps;
        bool fps_changed = (next_fps != sess->fps);
        bool size_changed = (safe_w != sess->width || safe_h != sess->height);
        bool display_changed = (eff_did != sess->display_id);
        bool stream_stopped = sess->delegate.stopped || !sess->stream;
        bool excluded_changed = !excluded_ids_equal(
            sess->excluded_window_ids,
            sess->excluded_count,
            excluded_window_ids,
            excluded_count
        );

        if (fps_changed) {
            lr_h264_encoder_set_fps(sess->encoder, next_fps);
        }
        if (bitrate_kbps > 0) {
            lr_h264_encoder_set_bitrate(sess->encoder, bitrate_kbps);
        }

        __block bool ok = true;
        bool filter_updated = false;
        bool need_restart = display_changed || stream_stopped;

        if (need_restart) {
            NSError *sc_err = nil;
            SCShareableContent *content = nil;
            bool found_disp = false;
            for (int attempt = 0; attempt < 15; attempt++) {
                content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
                if (content) {
                    for (SCDisplay *d in content.displays) {
                        if (d.displayID == eff_did) {
                            found_disp = true;
                            fprintf(
                                stderr,
                                "[lr-mac-cap] found SCDisplay id=%u size=%ldx%ld (attempt=%d)\n",
                                d.displayID, (long)d.width, (long)d.height, attempt
                            );
                            fflush(stderr);
                            break;
                        }
                    }
                    if (found_disp) break;
                }
                usleep(80000);
            }
            if (!content) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart failed: no shareable content err=%s\n",
                    sc_err ? sc_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                return false;
            }
            if (!found_disp) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] WARNING: eff_did=%u not in SCShareableContent (count=%lu):\n",
                    eff_did, (unsigned long)content.displays.count
                );
                for (SCDisplay *d in content.displays) {
                    fprintf(stderr, "  SCDisplay id=%u size=%ldx%ld\n", d.displayID, (long)d.width, (long)d.height);
                }
                fflush(stderr);
            }

            CGDirectDisplayID selected_did = 0;
            SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, &selected_did);
            if (!filter) {
                fprintf(stderr, "[lr-mac-cap] restart failed: build_filter returned nil for did=%u\n", eff_did);
                fflush(stderr);
                return false;
            }
            SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, next_fps, sess->show_cursor);

            // Stop and remove output on the old stream BEFORE draining sample_queue so no
            // late callback from old_stream can race on encoder or poison the new delegate.
            SCStream *old_stream = sess->stream;
            LRCaptureDelegate *old_delegate = sess->delegate;
            uint64_t start_uptime_ns = old_delegate.startUptimeNs;
            sess->stream = nil;
            if (old_stream) {
                dispatch_semaphore_t stop_sem = dispatch_semaphore_create(0);
                [old_stream stopCaptureWithCompletionHandler:^(NSError *stop_err) {
                    (void)stop_err;
                    dispatch_semaphore_signal(stop_sem);
                }];
                dispatch_semaphore_wait(stop_sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(2 * NSEC_PER_SEC)));
                [old_stream removeStreamOutput:old_delegate type:SCStreamOutputTypeScreen error:nil];
            }
            dispatch_sync(sess->sample_queue, ^{
                old_delegate.encoder = NULL;
            });

            LRCaptureDelegate *new_delegate = [[LRCaptureDelegate alloc] init];
            new_delegate.startUptimeNs = start_uptime_ns;
            new_delegate.encoder = sess->encoder;

            SCStream *new_stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:new_delegate];
            NSError *add_err = nil;
            if (![new_stream addStreamOutput:new_delegate type:SCStreamOutputTypeScreen sampleHandlerQueue:sess->sample_queue error:&add_err]) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart addStreamOutput failed: %s\n",
                    add_err ? add_err.localizedDescription.UTF8String : "unknown"
                );
                fflush(stderr);
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }
            dispatch_semaphore_t start_sem = dispatch_semaphore_create(0);
            __block NSError *start_err = nil;
            [new_stream startCaptureWithCompletionHandler:^(NSError *error) {
                start_err = error;
                dispatch_semaphore_signal(start_sem);
            }];
            long start_wait = dispatch_semaphore_wait(start_sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
            if (start_wait != 0) {
                // Never read __block NSError * after timeout; completion handler may still write it.
                fprintf(stderr, "[lr-mac-cap] restart startCapture failed: timeout\n");
                fflush(stderr);
                [new_stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [new_stream removeStreamOutput:new_delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }
            if (start_err) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] restart startCapture failed: %s\n",
                    start_err.localizedDescription.UTF8String
                );
                fflush(stderr);
                [new_stream removeStreamOutput:new_delegate type:SCStreamOutputTypeScreen error:nil];
                dispatch_sync(sess->sample_queue, ^{
                    new_delegate.encoder = NULL;
                });
                return false;
            }

            uint32_t actual_did = selected_did ? selected_did : eff_did;
            sess->stream = new_stream;
            sess->delegate = new_delegate;
            sess->display_id = actual_did;
            sess->width = safe_w;
            sess->height = safe_h;
            sess->fps = next_fps;
            save_excluded_ids(sess, excluded_window_ids, excluded_count);
            lr_h264_encoder_request_keyframe(sess->encoder);
            fprintf(
                stderr,
                "[lr-mac-cap] restarted SCStream ok did=%u target=%ux%u\n",
                actual_did, safe_w, safe_h
            );
            fflush(stderr);
            return true;
        }

        if (excluded_changed) {
            NSError *sc_err = nil;
            SCShareableContent *content = fetch_shareable_content_with_excluded(excluded_window_ids, excluded_count, &sc_err);
            if (!content) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] updateContentFilter fetch failed: %s\n",
                    sc_err ? sc_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                ok = false;
            } else {
                SCContentFilter *filter = build_filter(content, eff_did, excluded_window_ids, excluded_count, NULL);
                if (!filter) {
                    ok = false;
                } else {
                    dispatch_semaphore_t fsem = dispatch_semaphore_create(0);
                    __block bool filter_ok = true;
                    __block NSError *flt_err = nil;
                    [sess->stream updateContentFilter:filter completionHandler:^(NSError *error) {
                        if (error) {
                            filter_ok = false;
                            flt_err = error;
                        }
                        dispatch_semaphore_signal(fsem);
                    }];
                    long flt_wait = dispatch_semaphore_wait(fsem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
                    if (flt_wait != 0) {
                        fprintf(stderr, "[lr-mac-cap] updateContentFilter failed: timeout\n");
                        fflush(stderr);
                        ok = false;
                    } else if (!filter_ok) {
                        fprintf(
                            stderr,
                            "[lr-mac-cap] updateContentFilter failed: %s\n",
                            flt_err ? flt_err.localizedDescription.UTF8String : "none"
                        );
                        fflush(stderr);
                        ok = false;
                    } else {
                        save_excluded_ids(sess, excluded_window_ids, excluded_count);
                        filter_updated = true;
                    }
                }
            }
        }

        if (size_changed || fps_changed) {
            SCStreamConfiguration *cfg = build_stream_config(safe_w, safe_h, next_fps, sess->show_cursor);
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            __block bool cfg_ok = true;
            __block NSError *cfg_err = nil;
            [sess->stream updateConfiguration:cfg completionHandler:^(NSError *error) {
                if (error) {
                    cfg_ok = false;
                    cfg_err = error;
                }
                dispatch_semaphore_signal(sem);
            }];
            long cfg_wait = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            if (cfg_wait != 0) {
                fprintf(stderr, "[lr-mac-cap] updateConfiguration failed: timeout\n");
                fflush(stderr);
                ok = false;
            } else if (!cfg_ok) {
                fprintf(
                    stderr,
                    "[lr-mac-cap] updateConfiguration failed: %s\n",
                    cfg_err ? cfg_err.localizedDescription.UTF8String : "none"
                );
                fflush(stderr);
                ok = false;
            } else {
                sess->width = safe_w;
                sess->height = safe_h;
                sess->fps = next_fps;
            }
        }

        if ((need_restart || size_changed) && sess->sample_queue) {
            LRCaptureDelegate *del = sess->delegate;
            dispatch_sync(sess->sample_queue, ^{
                [del clearLastPixelBuffer];
            });
        }
        if (size_changed || filter_updated) {
            lr_h264_encoder_request_keyframe(sess->encoder);
        }
        return ok;
    }
}

void lr_capture_request_keyframe(LRCaptureSession *sess) {
    if (!sess || !sess->encoder) return;
    lr_h264_encoder_request_keyframe(sess->encoder);
}

bool lr_capture_set_show_cursor(LRCaptureSession *sess, bool show) {
    if (!sess) return false;
    sess->show_cursor = show;
    if (!sess->stream) return false;
    @autoreleasepool {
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
}

bool lr_capture_set_codec(LRCaptureSession *sess, bool is_hevc) {
    if (!sess || !sess->encoder) return false;
    bool ok = lr_h264_encoder_set_codec(sess->encoder, is_hevc);
    if (ok) {
        sess->is_hevc = lr_capture_is_hevc(sess);
    }
    return ok;
}

bool lr_capture_is_hevc(LRCaptureSession *sess) {
    if (!sess || !sess->encoder) return false;
    pthread_mutex_lock(&sess->encoder->lock);
    bool hevc = sess->encoder->is_hevc;
    pthread_mutex_unlock(&sess->encoder->lock);
    return hevc;
}

void lr_capture_stop(LRCaptureSession *sess) {
    if (!sess) return;
    @autoreleasepool {
        if (sess->idle_timer) {
            dispatch_source_cancel(sess->idle_timer);
            sess->idle_timer = nil;
        }
        if (sess->stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            sess->stream = nil;
        }
        // Clear encoder pointer and retained CVPixelBuffer on the serial sample queue and drain any in-flight callback.
        if (sess->sample_queue) {
            dispatch_sync(sess->sample_queue, ^{
                if (sess->delegate) {
                    sess->delegate.encoder = NULL;
                    [sess->delegate clearLastPixelBuffer];
                }
            });
        } else if (sess->delegate) {
            sess->delegate.encoder = NULL;
            [sess->delegate clearLastPixelBuffer];
        }
        sess->delegate = nil;
        if (sess->encoder) {
            lr_h264_encoder_destroy(sess->encoder);
            sess->encoder = NULL;
        }
        sess->sample_queue = nil;
        free(sess->excluded_window_ids);
        sess->excluded_window_ids = NULL;
        sess->excluded_count = 0;
        free(sess);
    }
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
    uint32_t eff_did = effective_display_id(display_id);
    uint64_t now = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_lock(&g_bounds_mutex);
    if (g_cached_bounds_did != eff_did || (now - g_cached_bounds_ns) >= 5000000000ULL) {
        g_cached_bounds = CGDisplayBounds((CGDirectDisplayID)eff_did);
        g_cached_bounds_did = eff_did;
        g_cached_bounds_ns = now;
    }
    CGRect bounds = g_cached_bounds;
    pthread_mutex_unlock(&g_bounds_mutex);
    return bounds;
}

static CGPoint norm_to_display_point(uint32_t display_id, float norm_x, float norm_y) {
    CGRect bounds = cached_display_bounds(display_id);
    double nx = isfinite(norm_x) ? (norm_x < 0.0f ? 0.0 : (norm_x > 1.0f ? 1.0 : norm_x)) : 0.0;
    double ny = isfinite(norm_y) ? (norm_y < 0.0f ? 0.0 : (norm_y > 1.0f ? 1.0 : norm_y)) : 0.0;
    double max_x = bounds.size.width > 1.0 ? bounds.size.width - 1.0 : 0.0;
    double max_y = bounds.size.height > 1.0 ? bounds.size.height - 1.0 : 0.0;
    return CGPointMake(bounds.origin.x + nx * max_x,
                       bounds.origin.y + ny * max_y);
}

static void post_tagged_event(CGEventRef ev) {
    if (!ev) return;
    CGEventSetIntegerValueField(ev, kCGEventSourceUserData, LR_REMOTE_EVENT_TAG);
    CGEventPost(kCGHIDEventTap, ev);
    CFRelease(ev);
}

static _Atomic bool g_left_btn_down = false;
static _Atomic bool g_right_btn_down = false;
static _Atomic bool g_other_btn_down = false;
static pthread_mutex_t g_abs_pt_mutex = PTHREAD_MUTEX_INITIALIZER;
static CGPoint g_last_abs_pt = {0};
static bool g_has_last_abs_pt = false;
static uint64_t g_last_pt_ns = 0;
static pthread_mutex_t g_click_mutex = PTHREAD_MUTEX_INITIALIZER;
static uint64_t g_last_click_ns = 0;
static CGPoint g_last_click_pt = {0};
static int32_t g_last_click_btn = -1;
static int64_t g_click_count = 1;

static int64_t next_mouse_click_state(int32_t button, CGPoint pt, bool pressed) {
    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_lock(&g_click_mutex);
    if (pressed) {
        double dist = hypot(pt.x - g_last_click_pt.x, pt.y - g_last_click_pt.y);
        if (g_last_click_btn == button && (now_ns - g_last_click_ns) <= 500000000ULL && dist <= 6.0) {
            g_click_count = (g_click_count < 3) ? (g_click_count + 1) : 3;
        } else {
            g_click_count = 1;
        }
        g_last_click_ns = now_ns;
        g_last_click_pt = pt;
        g_last_click_btn = button;
    }
    int64_t state = (g_click_count >= 1) ? g_click_count : 1;
    pthread_mutex_unlock(&g_click_mutex);
    return state;
}

bool lr_input_mouse_move(uint32_t display_id, float norm_x, float norm_y) {
    CGEventSourceRef src = shared_input_event_source();
    CGPoint pt = norm_to_display_point(display_id, norm_x, norm_y);
    int64_t dx = 0;
    int64_t dy = 0;
    pthread_mutex_lock(&g_abs_pt_mutex);
    if (g_has_last_abs_pt) {
        dx = (int64_t)llround(pt.x - g_last_abs_pt.x);
        dy = (int64_t)llround(pt.y - g_last_abs_pt.y);
    }
    g_last_abs_pt = pt;
    g_has_last_abs_pt = true;
    g_last_pt_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_unlock(&g_abs_pt_mutex);

    CGEventType type = kCGEventMouseMoved;
    CGMouseButton btn = kCGMouseButtonLeft;
    if (g_left_btn_down) {
        type = kCGEventLeftMouseDragged;
        btn = kCGMouseButtonLeft;
    } else if (g_right_btn_down) {
        type = kCGEventRightMouseDragged;
        btn = kCGMouseButtonRight;
    } else if (g_other_btn_down) {
        type = kCGEventOtherMouseDragged;
        btn = kCGMouseButtonCenter;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaX, dx);
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaY, dy);
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_move_relative(uint32_t display_id, float dx, float dy) {
    if (!isfinite(dx) || !isfinite(dy)) return false;
    double cdx = (double)dx;
    double cdy = (double)dy;
    if (cdx > 32768.0) cdx = 32768.0;
    if (cdx < -32768.0) cdx = -32768.0;
    if (cdy > 32768.0) cdy = 32768.0;
    if (cdy < -32768.0) cdy = -32768.0;

    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    CGPoint pt = CGPointZero;
    bool need_query = true;
    pthread_mutex_lock(&g_abs_pt_mutex);
    if (g_has_last_abs_pt && (now_ns - g_last_pt_ns) <= 250000000ULL) {
        pt = g_last_abs_pt;
        need_query = false;
    }
    pthread_mutex_unlock(&g_abs_pt_mutex);
    if (need_query) {
        CGEventRef cur_ev = CGEventCreate(NULL);
        pt = cur_ev ? CGEventGetLocation(cur_ev) : CGPointZero;
        if (cur_ev) CFRelease(cur_ev);
    }

    CGRect bounds = cached_display_bounds(display_id);
    pt.x += cdx;
    pt.y += cdy;
    if (pt.x < bounds.origin.x) pt.x = bounds.origin.x;
    if (pt.x > bounds.origin.x + bounds.size.width - 1.0) pt.x = bounds.origin.x + bounds.size.width - 1.0;
    if (pt.y < bounds.origin.y) pt.y = bounds.origin.y;
    if (pt.y > bounds.origin.y + bounds.size.height - 1.0) pt.y = bounds.origin.y + bounds.size.height - 1.0;
    pthread_mutex_lock(&g_abs_pt_mutex);
    g_last_abs_pt = pt;
    g_has_last_abs_pt = true;
    g_last_pt_ns = now_ns;
    pthread_mutex_unlock(&g_abs_pt_mutex);

    CGEventSourceRef src = shared_input_event_source();
    CGEventType type = kCGEventMouseMoved;
    CGMouseButton btn = kCGMouseButtonLeft;
    if (g_left_btn_down) {
        type = kCGEventLeftMouseDragged;
        btn = kCGMouseButtonLeft;
    } else if (g_right_btn_down) {
        type = kCGEventRightMouseDragged;
        btn = kCGMouseButtonRight;
    } else if (g_other_btn_down) {
        type = kCGEventOtherMouseDragged;
        btn = kCGMouseButtonCenter;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaX, (int64_t)llround(cdx));
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaY, (int64_t)llround(cdy));
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_button_relative(int32_t button, bool pressed) {
    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    CGPoint pt = CGPointZero;
    bool need_query = true;
    pthread_mutex_lock(&g_abs_pt_mutex);
    if (g_has_last_abs_pt && (now_ns - g_last_pt_ns) <= 250000000ULL) {
        pt = g_last_abs_pt;
        need_query = false;
    }
    pthread_mutex_unlock(&g_abs_pt_mutex);
    if (need_query) {
        CGEventRef cur_ev = CGEventCreate(NULL);
        pt = cur_ev ? CGEventGetLocation(cur_ev) : CGPointZero;
        if (cur_ev) CFRelease(cur_ev);
        pthread_mutex_lock(&g_abs_pt_mutex);
        g_last_abs_pt = pt;
        g_has_last_abs_pt = true;
        g_last_pt_ns = now_ns;
        pthread_mutex_unlock(&g_abs_pt_mutex);
    }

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
        g_other_btn_down = pressed;
        type = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
        btn = (CGMouseButton)button;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    CGEventSetIntegerValueField(ev, kCGMouseEventClickState, next_mouse_click_state(button, pt, pressed));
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
    bool need_pre_move = true;
    pthread_mutex_lock(&g_abs_pt_mutex);
    if (g_has_last_abs_pt && fabs(pt.x - g_last_abs_pt.x) < 1.0 && fabs(pt.y - g_last_abs_pt.y) < 1.0) {
        need_pre_move = false;
    }
    g_last_abs_pt = pt;
    g_has_last_abs_pt = true;
    g_last_pt_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_unlock(&g_abs_pt_mutex);
    if (pressed && need_pre_move) {
        CGEventRef move_ev = CGEventCreateMouseEvent(src, kCGEventMouseMoved, pt, kCGMouseButtonLeft);
        if (move_ev) {
            post_tagged_event(move_ev);
        }
    }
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
        g_other_btn_down = pressed;
        type = pressed ? kCGEventOtherMouseDown : kCGEventOtherMouseUp;
        btn = (CGMouseButton)button;
    }
    CGEventRef ev = CGEventCreateMouseEvent(src, type, pt, btn);
    if (!ev) return false;
    CGEventSetIntegerValueField(ev, kCGMouseEventClickState, next_mouse_click_state(button, pt, pressed));
    post_tagged_event(ev);
    return true;
}

bool lr_input_mouse_wheel(float dx, float dy) {
    if (!isfinite(dx) || !isfinite(dy)) return false;
    double cdx = (double)dx;
    double cdy = (double)dy;
    if (cdx > 10000.0) cdx = 10000.0;
    if (cdx < -10000.0) cdx = -10000.0;
    if (cdy > 10000.0) cdy = 10000.0;
    if (cdy < -10000.0) cdy = -10000.0;
    CGEventSourceRef src = shared_input_event_source();
    CGEventRef ev = CGEventCreateScrollWheelEvent(
        src,
        kCGScrollEventUnitPixel,
        2,
        (int32_t)cdy,
        (int32_t)cdx
    );
    if (!ev) return false;
    post_tagged_event(ev);
    return true;
}

void lr_input_release_all(void) {
    CGEventSourceRef src = shared_input_event_source();
    CGPoint pt = CGPointZero;
    pthread_mutex_lock(&g_abs_pt_mutex);
    if (g_has_last_abs_pt) {
        pt = g_last_abs_pt;
    }
    pthread_mutex_unlock(&g_abs_pt_mutex);

    if (atomic_exchange(&g_left_btn_down, false)) {
        CGEventRef ev = CGEventCreateMouseEvent(src, kCGEventLeftMouseUp, pt, kCGMouseButtonLeft);
        post_tagged_event(ev);
    }
    if (atomic_exchange(&g_right_btn_down, false)) {
        CGEventRef ev = CGEventCreateMouseEvent(src, kCGEventRightMouseUp, pt, kCGMouseButtonRight);
        post_tagged_event(ev);
    }
    if (atomic_exchange(&g_other_btn_down, false)) {
        CGEventRef ev = CGEventCreateMouseEvent(src, kCGEventOtherMouseUp, pt, kCGMouseButtonCenter);
        post_tagged_event(ev);
    }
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
    if (!isfinite(x)) return 0;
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
    // Pass NULL for blockBufferOut during the size query to avoid leaking a retained CMBlockBufferRef.
    OSStatus st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sampleBuffer,
        &abl_size,
        NULL,
        0,
        NULL,
        NULL,
        0,
        NULL
    );
    if (st != noErr || abl_size == 0) {
        return;
    }
    uint8_t stack_abl[256];
    bool abl_on_heap = (abl_size > sizeof(stack_abl));
    AudioBufferList *abl = abl_on_heap
        ? (AudioBufferList *)malloc(abl_size)
        : (AudioBufferList *)stack_abl;
    if (!abl) {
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
        if (is_float && asbd->mBitsPerChannel == 32 && frames > 0) {
            if (abl->mNumberBuffers >= 2 && abl->mBuffers[0].mData && abl->mBuffers[1].mData) {
                size_t avail_l = abl->mBuffers[0].mDataByteSize / sizeof(float);
                size_t avail_r = abl->mBuffers[1].mDataByteSize / sizeof(float);
                size_t safe_frames = (size_t)frames;
                if (safe_frames > avail_l) safe_frames = avail_l;
                if (safe_frames > avail_r) safe_frames = avail_r;
                const float *src_l = (const float *)abl->mBuffers[0].mData;
                const float *src_r = (const float *)abl->mBuffers[1].mData;
                for (size_t i = 0; i < safe_frames; i++) {
                    [self pushStereoFrameL:float_to_s16(src_l[i]) R:float_to_s16(src_r[i])];
                }
            } else if (abl->mNumberBuffers == 1 && abl->mBuffers[0].mData) {
                const float *src = (const float *)abl->mBuffers[0].mData;
                UInt32 ch = abl->mBuffers[0].mNumberChannels;
                if (ch >= 2) {
                    size_t avail = abl->mBuffers[0].mDataByteSize / ((size_t)ch * sizeof(float));
                    size_t safe_frames = (size_t)frames < avail ? (size_t)frames : avail;
                    for (size_t i = 0; i < safe_frames; i++) {
                        [self pushStereoFrameL:float_to_s16(src[i * ch]) R:float_to_s16(src[i * ch + 1])];
                    }
                } else if (ch == 1) {
                    size_t avail = abl->mBuffers[0].mDataByteSize / sizeof(float);
                    size_t safe_frames = (size_t)frames < avail ? (size_t)frames : avail;
                    for (size_t i = 0; i < safe_frames; i++) {
                        int16_t s = float_to_s16(src[i]);
                        [self pushStereoFrameL:s R:s];
                    }
                }
            }
        }
    }
    if (abl_on_heap) free(abl);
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
        @autoreleasepool {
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
            long wait_res = dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(5 * NSEC_PER_SEC)));
            if (wait_res != 0) {
                write_err(err_buf, err_buf_len, "SCStream audio startCapture timed out");
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeAudio error:nil];
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                return NULL;
            }
            if (start_err) {
                write_err(err_buf, err_buf_len, start_err.localizedDescription.UTF8String);
                [stream removeStreamOutput:delegate type:SCStreamOutputTypeAudio error:nil];
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                return NULL;
            }

            LRAudioCaptureSession *sess = (LRAudioCaptureSession *)calloc(1, sizeof(LRAudioCaptureSession));
            if (!sess) {
                dispatch_sync(q, ^{
                    delegate.cb = NULL;
                });
                [stream stopCaptureWithCompletionHandler:^(NSError *e) { (void)e; }];
                write_err(err_buf, err_buf_len, "Out of memory");
                return NULL;
            }
            sess->stream = stream;
            sess->delegate = delegate;
            sess->queue = q;
            return sess;
        }
    }
    write_err(err_buf, err_buf_len, "ScreenCaptureKit audio capture requires macOS 13.0+");
    return NULL;
}

void lr_audio_capture_stop(LRAudioCaptureSession *sess) {
    if (!sess) return;
    @autoreleasepool {
        if (sess->stream) {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            [sess->stream stopCaptureWithCompletionHandler:^(NSError *error) {
                (void)error;
                dispatch_semaphore_signal(sem);
            }];
            dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, (int64_t)(3 * NSEC_PER_SEC)));
            sess->stream = nil;
        }
        // Clear callback pointer on the serial queue and drain any in-flight sample.
        if (sess->queue) {
            dispatch_sync(sess->queue, ^{
                if (sess->delegate) {
                    sess->delegate.cb = NULL;
                }
            });
        } else if (sess->delegate) {
            sess->delegate.cb = NULL;
        }
        sess->delegate = nil;
        sess->queue = nil;
        free(sess);
    }
}

// ============================================================================
// Low-Latency Audio Playback (AudioToolbox AudioQueueNewOutput)
// ============================================================================

#define LR_AQ_BUFFERS 3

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
    const size_t max_latency_frames = 960; // 20 ms cap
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
    if (!player || !isfinite(volume)) return;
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
    if (!isfinite(v)) return 0;
    if (v > 1.0f) v = 1.0f;
    if (v < -1.0f) v = -1.0f;
    return (int16_t)(v * 32767.0f);
}

static inline uint8_t trig_to_u8(float v) {
    if (!isfinite(v)) return 0;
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

// ============================================================================
// System Tray / Menu Bar Status Item & Dock Reopen
// ============================================================================

@interface LRTrayTarget : NSObject
@property (nonatomic, assign) LRTrayEventCb cb;
@property (nonatomic, assign) void *ctx;
@property (nonatomic, assign) BOOL alive;
- (void)onShowWindow:(id)sender;
- (void)onQuit:(id)sender;
@end

static LRTrayTarget *g_reopen_target = nil;
static pthread_mutex_t g_tray_mutex = PTHREAD_MUTEX_INITIALIZER;
static BOOL g_reopen_hook_installed = NO;

static bool lr_run_on_main_sync(dispatch_block_t block) {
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

static void lr_activate_main_window_on_main(void) {
    [NSApp activateIgnoringOtherApps:YES];
    Class statusBarWinCls = NSClassFromString(@"NSStatusBarWindow");
    for (NSWindow *win in [NSApp windows]) {
        if (statusBarWinCls && [win isKindOfClass:statusBarWinCls]) {
            continue;
        }
        // Skip borderless overlay windows (privacy curtain / exit button).
        if ([win styleMask] == NSWindowStyleMaskBorderless) {
            continue;
        }
        if ([win isMiniaturized]) {
            [win deminiaturize:nil];
        }
        [win makeKeyAndOrderFront:nil];
    }
}

void lr_tray_activate_main_window(void) {
    @autoreleasepool {
        if ([NSThread isMainThread]) {
            lr_activate_main_window_on_main();
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                @autoreleasepool {
                    lr_activate_main_window_on_main();
                }
            });
        }
    }
}

@implementation LRTrayTarget

- (void)onShowWindow:(id)sender {
    (void)sender;
    LRTrayEventCb cb = NULL;
    void *ctx = NULL;
    pthread_mutex_lock(&g_tray_mutex);
    if (self.alive && self.cb) {
        cb = self.cb;
        ctx = self.ctx;
    }
    pthread_mutex_unlock(&g_tray_mutex);
    if (!cb) return;
    lr_activate_main_window_on_main();
    cb(ctx, 0);
}

- (void)onQuit:(id)sender {
    (void)sender;
    LRTrayEventCb cb = NULL;
    void *ctx = NULL;
    pthread_mutex_lock(&g_tray_mutex);
    if (self.alive && self.cb) {
        cb = self.cb;
        ctx = self.ctx;
    }
    pthread_mutex_unlock(&g_tray_mutex);
    if (!cb) return;
    cb(ctx, 1);
    // Use -[NSApplication terminate:] so quitting works cleanly even when the main window is hidden.
    dispatch_async(dispatch_get_main_queue(), ^{
        [NSApp terminate:nil];
    });
}

@end

static BOOL (*g_orig_reopen_imp)(id, SEL, NSApplication *, BOOL) = NULL;

static BOOL lr_app_should_handle_reopen(id self, SEL _cmd, NSApplication *sender, BOOL flag) {
    if (!flag) {
        LRTrayEventCb cb = NULL;
        void *ctx = NULL;
        pthread_mutex_lock(&g_tray_mutex);
        LRTrayTarget *target = g_reopen_target;
        if (target && target.alive && target.cb) {
            cb = target.cb;
            ctx = target.ctx;
        }
        pthread_mutex_unlock(&g_tray_mutex);
        if (cb) {
            lr_activate_main_window_on_main();
            cb(ctx, 0);
        }
    }
    if (g_orig_reopen_imp) {
        return g_orig_reopen_imp(self, _cmd, sender, flag);
    }
    return YES;
}

static void lr_install_reopen_handler_on_main(void) {
    if (g_reopen_hook_installed) return;
    id delegate = [NSApp delegate];
    if (!delegate) return;
    Class cls = [delegate class];
    SEL sel = @selector(applicationShouldHandleReopen:hasVisibleWindows:);
    char types[16];
    snprintf(types, sizeof(types), "%s@:@%s", @encode(BOOL), @encode(BOOL));
    // Add the reopen selector directly on winit's delegate class instead of replacing the delegate.
    if (!class_addMethod(cls, sel, (IMP)lr_app_should_handle_reopen, types)) {
        Method existing = class_getInstanceMethod(cls, sel);
        if (existing) {
            g_orig_reopen_imp = (BOOL (*)(id, SEL, NSApplication *, BOOL))
                method_setImplementation(existing, (IMP)lr_app_should_handle_reopen);
        }
    }
    g_reopen_hook_installed = YES;
}

struct LRTrayHandle {
    void *status_item; // retained NSStatusItem
    void *show_item;   // retained NSMenuItem
    void *quit_item;   // retained NSMenuItem
    void *target;      // retained LRTrayTarget
};

LRTrayHandle *lr_tray_create(
    const uint8_t *icon_png,
    size_t icon_len,
    const char *tooltip,
    const char *show_label,
    const char *quit_label,
    LRTrayEventCb cb,
    void *ctx
) {
    @autoreleasepool {
        NSData *iconData = (icon_png && icon_len > 0)
            ? [NSData dataWithBytes:icon_png length:icon_len]
            : nil;
        NSString *tipStr = tooltip ? [NSString stringWithUTF8String:tooltip] : @"LANRemote";
        NSString *showStr = show_label ? [NSString stringWithUTF8String:show_label] : @"Show Window";
        NSString *quitStr = quit_label ? [NSString stringWithUTF8String:quit_label] : @"Quit";
        if (!tipStr) tipStr = @"LANRemote";
        if (!showStr) showStr = @"Show Window";
        if (!quitStr) quitStr = @"Quit";

        __block LRTrayHandle *handle = NULL;
        lr_run_on_main_sync(^{
            @autoreleasepool {
                NSStatusBar *bar = [NSStatusBar systemStatusBar];
                NSStatusItem *item = [bar statusItemWithLength:NSVariableStatusItemLength];
                if (!item) return;

                if (iconData && item.button) {
                    NSImage *srcImg = [[NSImage alloc] initWithData:iconData];
                    if (srcImg) {
                        NSImage *sized = [NSImage imageWithSize:NSMakeSize(18.0, 18.0)
                                                        flipped:NO
                                                 drawingHandler:^BOOL(NSRect dstRect) {
                            [[NSGraphicsContext currentContext] setImageInterpolation:NSImageInterpolationHigh];
                            [srcImg drawInRect:dstRect
                                      fromRect:NSZeroRect
                                     operation:NSCompositingOperationSourceOver
                                      fraction:1.0];
                            return YES;
                        }];
                        [sized setTemplate:NO];
                        item.button.image = sized;
                    }
                }
                if (item.button) {
                    item.button.toolTip = tipStr;
                }

                LRTrayTarget *target = [[LRTrayTarget alloc] init];
                target.cb = cb;
                target.ctx = ctx;
                target.alive = YES;

                NSMenu *menu = [[NSMenu alloc] initWithTitle:@""];
                NSMenuItem *showItem = [[NSMenuItem alloc] initWithTitle:showStr
                                                                  action:@selector(onShowWindow:)
                                                           keyEquivalent:@""];
                showItem.target = target;
                NSMenuItem *quitItem = [[NSMenuItem alloc] initWithTitle:quitStr
                                                                  action:@selector(onQuit:)
                                                           keyEquivalent:@""];
                quitItem.target = target;
                [menu addItem:showItem];
                [menu addItem:[NSMenuItem separatorItem]];
                [menu addItem:quitItem];
                item.menu = menu;

                pthread_mutex_lock(&g_tray_mutex);
                g_reopen_target = target;
                pthread_mutex_unlock(&g_tray_mutex);
                lr_install_reopen_handler_on_main();

                handle = (LRTrayHandle *)calloc(1, sizeof(LRTrayHandle));
                handle->status_item = (void *)CFBridgingRetain(item);
                handle->show_item = (void *)CFBridgingRetain(showItem);
                handle->quit_item = (void *)CFBridgingRetain(quitItem);
                handle->target = (void *)CFBridgingRetain(target);
            }
        });
        return handle;
    }
}

void lr_tray_set_labels(
    LRTrayHandle *handle,
    const char *tooltip,
    const char *show_label,
    const char *quit_label
) {
    if (!handle) return;
    @autoreleasepool {
        NSString *tipStr = tooltip ? [NSString stringWithUTF8String:tooltip] : nil;
        NSString *showStr = show_label ? [NSString stringWithUTF8String:show_label] : nil;
        NSString *quitStr = quit_label ? [NSString stringWithUTF8String:quit_label] : nil;
        lr_run_on_main_sync(^{
            @autoreleasepool {
                LRTrayTarget *target = (__bridge LRTrayTarget *)handle->target;
                if (!target || !target.alive) return;
                NSStatusItem *item = (__bridge NSStatusItem *)handle->status_item;
                NSMenuItem *showItem = (__bridge NSMenuItem *)handle->show_item;
                NSMenuItem *quitItem = (__bridge NSMenuItem *)handle->quit_item;
                if (tipStr && item.button) item.button.toolTip = tipStr;
                if (showStr && showItem) showItem.title = showStr;
                if (quitStr && quitItem) quitItem.title = quitStr;
            }
        });
    }
}

void lr_tray_destroy(LRTrayHandle *handle) {
    if (!handle) return;
    @autoreleasepool {
        bool ran_on_main = lr_run_on_main_sync(^{
            @autoreleasepool {
                LRTrayTarget *target = (LRTrayTarget *)CFBridgingRelease(handle->target);
                handle->target = NULL;
                if (target) {
                    pthread_mutex_lock(&g_tray_mutex);
                    target.alive = NO;
                    target.cb = NULL;
                    target.ctx = NULL;
                    if (g_reopen_target == target) {
                        g_reopen_target = nil;
                    }
                    pthread_mutex_unlock(&g_tray_mutex);
                }

                NSStatusItem *item = (NSStatusItem *)CFBridgingRelease(handle->status_item);
                handle->status_item = NULL;
                if (item) {
                    item.menu = nil;
                    [[NSStatusBar systemStatusBar] removeStatusItem:item];
                }
                if (handle->show_item) {
                    (void)CFBridgingRelease(handle->show_item);
                    handle->show_item = NULL;
                }
                if (handle->quit_item) {
                    (void)CFBridgingRelease(handle->quit_item);
                    handle->quit_item = NULL;
                }
                free(handle);
            }
        });
        if (!ran_on_main) {
            // App loop already stopped; invalidate synchronously so the caller can safely free ctx.
            LRTrayTarget *target = handle->target ? (LRTrayTarget *)CFBridgingRelease(handle->target) : nil;
            handle->target = NULL;
            if (target) {
                pthread_mutex_lock(&g_tray_mutex);
                target.alive = NO;
                target.cb = NULL;
                target.ctx = NULL;
                if (g_reopen_target == target) {
                    g_reopen_target = nil;
                }
                pthread_mutex_unlock(&g_tray_mutex);
            }
            NSStatusItem *item = handle->status_item ? (NSStatusItem *)CFBridgingRelease(handle->status_item) : nil;
            handle->status_item = NULL;
            if (handle->show_item) {
                (void)CFBridgingRelease(handle->show_item);
                handle->show_item = NULL;
            }
            if (handle->quit_item) {
                (void)CFBridgingRelease(handle->quit_item);
                handle->quit_item = NULL;
            }
            free(handle);
            if (item) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    @autoreleasepool {
                        item.menu = nil;
                        [[NSStatusBar systemStatusBar] removeStatusItem:item];
                    }
                });
            }
        }
    }
}
