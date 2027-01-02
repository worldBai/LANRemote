#import "macos_internal.h"

#import <GameController/GameController.h>
#import <objc/runtime.h>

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

void lr_macos_priv_invalidate_display_bounds_cache(void) {
    pthread_mutex_lock(&g_bounds_mutex);
    g_cached_bounds_did = 0xFFFFFFFFu;
    g_cached_bounds_ns = 0;
    pthread_mutex_unlock(&g_bounds_mutex);
}

CGRect lr_macos_priv_cached_display_bounds(uint32_t display_id) {
    uint32_t eff_did = lr_macos_priv_effective_display_id(display_id);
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
    CGRect bounds = lr_macos_priv_cached_display_bounds(display_id);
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
static double g_rel_rem_x = 0.0;
static double g_rel_rem_y = 0.0;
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
    g_rel_rem_x = 0.0;
    g_rel_rem_y = 0.0;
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
    int64_t idx = 0;
    int64_t idy = 0;
    pthread_mutex_lock(&g_abs_pt_mutex);
    g_rel_rem_x += cdx;
    g_rel_rem_y += cdy;
    if (!isfinite(g_rel_rem_x)) g_rel_rem_x = 0.0;
    if (!isfinite(g_rel_rem_y)) g_rel_rem_y = 0.0;
    if (g_rel_rem_x > 32768.0) g_rel_rem_x = 32768.0;
    if (g_rel_rem_x < -32768.0) g_rel_rem_x = -32768.0;
    if (g_rel_rem_y > 32768.0) g_rel_rem_y = 32768.0;
    if (g_rel_rem_y < -32768.0) g_rel_rem_y = -32768.0;
    idx = (int64_t)llround(g_rel_rem_x);
    idy = (int64_t)llround(g_rel_rem_y);
    g_rel_rem_x -= (double)idx;
    g_rel_rem_y -= (double)idy;
    if (idx == 0 && idy == 0) {
        pthread_mutex_unlock(&g_abs_pt_mutex);
        return true;
    }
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

    CGRect bounds = lr_macos_priv_cached_display_bounds(display_id);
    pt.x += (double)idx;
    pt.y += (double)idy;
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
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaX, idx);
    CGEventSetIntegerValueField(ev, kCGMouseEventDeltaY, idy);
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
    g_rel_rem_x = 0.0;
    g_rel_rem_y = 0.0;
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
    g_rel_rem_x = 0.0;
    g_rel_rem_y = 0.0;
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
        lr_macos_priv_run_on_main_sync(^{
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
        lr_macos_priv_run_on_main_sync(^{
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
        bool ran_on_main = lr_macos_priv_run_on_main_sync(^{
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
