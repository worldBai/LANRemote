#import "macos_internal.h"

#import <Metal/Metal.h>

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
// GPU Enumeration
// ============================================================================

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

static void ensure_saved_modes_dict(void) {
    if (!g_saved_display_modes) {
        g_saved_display_modes = [NSMutableDictionary dictionary];
    }
}

CGDirectDisplayID lr_macos_priv_effective_display_id(uint32_t display_id) {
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

CGDirectDisplayID lr_macos_priv_physical_display_id(uint32_t display_id) {
    CGDirectDisplayID target = (display_id == 0) ? CGMainDisplayID() : display_id;
    pthread_mutex_lock(&g_display_mutex);
    if (g_vdisp != nil && target == g_vdisp_id && g_vdisp_orig_did != 0) {
        target = g_vdisp_orig_did;
    }
    pthread_mutex_unlock(&g_display_mutex);
    return target;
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
    lr_macos_priv_invalidate_display_bounds_cache();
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
                lr_macos_priv_invalidate_display_bounds_cache();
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
        if (ok) lr_macos_priv_invalidate_display_bounds_cache();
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
            lr_macos_priv_invalidate_display_bounds_cache();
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
