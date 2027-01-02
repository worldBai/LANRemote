#import "macos_internal.h"

#import <Carbon/Carbon.h>
#import <IOKit/graphics/IOGraphicsLib.h>
#import <dlfcn.h>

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
static _Atomic uint64_t g_privacy_phys_mods = 0;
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
static uint64_t g_last_hotkey_fire_ns = 0;
static EventHandlerRef g_carbon_hotkey_handler = NULL;
static EventHotKeyRef g_carbon_hotkey_ref = NULL;
static _Atomic uint64_t g_carbon_hotkey_gen = 0;
static const OSType LR_CARBON_HOTKEY_SIG = 0x4C52484Bu; // 'LRHK'
static const UInt32 LR_CARBON_HOTKEY_ID = 1u;

static void stop_retained_runloop(CFRunLoopRef loop) {
    if (!loop) return;
    // Queue the stop onto the run loop itself so it fires even if called before CFRunLoopRun() begins.
    CFRunLoopPerformBlock(loop, kCFRunLoopCommonModes, ^{
        CFRunLoopStop(CFRunLoopGetCurrent());
    });
    CFRunLoopWakeUp(loop);
    CFRelease(loop);
}

static void fire_disconnect_hotkey_async(void) {
    uint64_t now_ns = clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    pthread_mutex_lock(&g_hotkey_mutex);
    if (g_last_hotkey_fire_ns != 0 && (now_ns - g_last_hotkey_fire_ns) < 250000000ULL) {
        pthread_mutex_unlock(&g_hotkey_mutex);
        return;
    }
    g_last_hotkey_fire_ns = now_ns;
    LREmergencyExitCb cb = g_hotkey_cb;
    void *ctx = g_hotkey_ctx;
    pthread_mutex_unlock(&g_hotkey_mutex);
    if (cb) {
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
            cb(ctx);
        });
    }
}

static OSStatus carbon_hotkey_handler(
    EventHandlerCallRef nextHandler,
    EventRef theEvent,
    void *userData
) {
    (void)nextHandler;
    (void)userData;
    EventHotKeyID hk_id = {0, 0};
    OSStatus st = GetEventParameter(
        theEvent,
        kEventParamDirectObject,
        typeEventHotKeyID,
        NULL,
        sizeof(hk_id),
        NULL,
        &hk_id
    );
    if (st == noErr && hk_id.signature == LR_CARBON_HOTKEY_SIG && hk_id.id == LR_CARBON_HOTKEY_ID) {
        fire_disconnect_hotkey_async();
        return noErr;
    }
    return eventNotHandledErr;
}

static bool register_carbon_hotkey_on_main(uint16_t keycode, uint32_t mod_bits) {
    if (g_carbon_hotkey_ref != NULL) {
        UnregisterEventHotKey(g_carbon_hotkey_ref);
        g_carbon_hotkey_ref = NULL;
    }
    if (g_carbon_hotkey_handler == NULL) {
        EventTypeSpec ev_type = { kEventClassKeyboard, kEventHotKeyPressed };
        OSStatus hst = InstallEventHandler(
            GetApplicationEventTarget(),
            NewEventHandlerUPP(carbon_hotkey_handler),
            1,
            &ev_type,
            NULL,
            &g_carbon_hotkey_handler
        );
        if (hst != noErr) {
            g_carbon_hotkey_handler = NULL;
            return false;
        }
    }
    UInt32 carbon_mods = 0;
    if (mod_bits & 1u) carbon_mods |= controlKey;
    if (mod_bits & 2u) carbon_mods |= shiftKey;
    if (mod_bits & 4u) carbon_mods |= optionKey;
    EventHotKeyID hk_id = { LR_CARBON_HOTKEY_SIG, LR_CARBON_HOTKEY_ID };
    OSStatus st = RegisterEventHotKey(
        (UInt32)keycode,
        carbon_mods,
        hk_id,
        GetApplicationEventTarget(),
        0,
        &g_carbon_hotkey_ref
    );
    if (st != noErr || g_carbon_hotkey_ref == NULL) {
        g_carbon_hotkey_ref = NULL;
        return false;
    }
    return true;
}

static void unregister_carbon_hotkey_on_main(void) {
    if (g_carbon_hotkey_ref != NULL) {
        UnregisterEventHotKey(g_carbon_hotkey_ref);
        g_carbon_hotkey_ref = NULL;
    }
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
    CGEventFlags cur_flags = flags & tracked;
    if (cur_flags == required) {
        return true;
    }
    // Fallback when privacy input lock is active and WindowServer cleared event flags.
    pthread_mutex_lock(&g_privacy_mutex);
    bool input_locked = g_privacy_status.local_input_blocked;
    pthread_mutex_unlock(&g_privacy_mutex);
    if (input_locked && cur_flags == 0) {
        return ((CGEventFlags)atomic_load(&g_privacy_phys_mods) & tracked) == required;
    }
    return false;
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
        fire_disconnect_hotkey_async();
        // Swallows the hotkey when running as an active tap; ignored in ListenOnly mode.
        return NULL;
    }
    return event;
}

static void *hotkey_event_tap_thread_fn(void *arg) {
    (void)arg;
    @autoreleasepool {
        CGEventMask mask = CGEventMaskBit(kCGEventKeyDown);
        // Prefer an active tap (covered by Accessibility permission and swallows hotkey);
        // fall back to ListenOnly when only Input Monitoring permission is granted.
        CFMachPortRef tap = CGEventTapCreate(
            kCGSessionEventTap,
            kCGHeadInsertEventTap,
            kCGEventTapOptionDefault,
            mask,
            hotkey_event_tap_cb,
            NULL
        );
        if (!tap) {
            tap = CGEventTapCreate(
                kCGSessionEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionListenOnly,
                mask,
                hotkey_event_tap_cb,
                NULL
            );
        }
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
    g_last_hotkey_fire_ns = 0;
    pthread_mutex_unlock(&g_hotkey_mutex);

    // Register Carbon global hotkey (requires zero TCC permissions and survives Secure Input).
    // Only dispatch onto main when NSApp is actively running so --host-only CLI never blocks,
    // and use a bounded semaphore wait so background callers cannot ABBA-deadlock with main.
    uint64_t start_gen = atomic_fetch_add(&g_carbon_hotkey_gen, 1) + 1;
    __block bool carbon_ok = false;
    if (NSApp && [NSApp isRunning]) {
        if ([NSThread isMainThread]) {
            carbon_ok = register_carbon_hotkey_on_main(keycode, mod_bits);
        } else {
            dispatch_semaphore_t sem = dispatch_semaphore_create(0);
            dispatch_async(dispatch_get_main_queue(), ^{
                if (atomic_load(&g_carbon_hotkey_gen) == start_gen) {
                    carbon_ok = register_carbon_hotkey_on_main(keycode, mod_bits);
                }
                dispatch_semaphore_signal(sem);
            });
            if (dispatch_semaphore_wait(sem, dispatch_time(DISPATCH_TIME_NOW, 150 * NSEC_PER_MSEC)) != 0) {
                // Main thread is currently busy; registration stays queued for start_gen.
                carbon_ok = true;
            }
        }
    }

    bool tap_ok = false;
    pthread_mutex_lock(&g_hotkey_mutex);
    g_hotkey_should_stop = false;
    g_hotkey_ready_done = false;
    g_hotkey_ready_ok = false;
    g_hotkey_thread_running = true;
    int rc = pthread_create(&g_hotkey_thread, NULL, hotkey_event_tap_thread_fn, NULL);
    if (rc != 0) {
        g_hotkey_thread_running = false;
        pthread_mutex_unlock(&g_hotkey_mutex);
    } else {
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
        tap_ok = g_hotkey_ready_ok;
        CFRunLoopRef failed_loop = NULL;
        pthread_t failed_th;
        bool join_failed = false;
        if (!tap_ok) {
            g_hotkey_should_stop = true;
            if (g_hotkey_loop) {
                CFRetain(g_hotkey_loop);
                failed_loop = g_hotkey_loop;
            }
            if (g_hotkey_thread_running) {
                g_hotkey_thread_running = false;
                failed_th = g_hotkey_thread;
                join_failed = true;
            }
        }
        pthread_mutex_unlock(&g_hotkey_mutex);
        if (!tap_ok) {
            stop_retained_runloop(failed_loop);
            if (join_failed) {
                pthread_join(failed_th, NULL);
            }
        }
    }

    if (!carbon_ok && !tap_ok) {
        lr_hotkey_stop();
        return false;
    }
    return true;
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

    uint64_t stop_gen = atomic_fetch_add(&g_carbon_hotkey_gen, 1) + 1;
    if (NSApp && [NSApp isRunning]) {
        if ([NSThread isMainThread]) {
            if (atomic_load(&g_carbon_hotkey_gen) == stop_gen) {
                unregister_carbon_hotkey_on_main();
            }
        } else {
            dispatch_async(dispatch_get_main_queue(), ^{
                if (atomic_load(&g_carbon_hotkey_gen) == stop_gen) {
                    unregister_carbon_hotkey_on_main();
                }
            });
        }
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
    // Use MACH_PORT_NULL (0) instead of kIOMainPortDefault (macOS 12+ weak symbol)
    // to avoid NULL GOT dereference on macOS 11 deployment targets.
    if (IOServiceGetMatchingServices(
            MACH_PORT_NULL,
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
            MACH_PORT_NULL,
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

    // Allow modifier state changes through and track physical flags so macOS WindowServer
    // and event_matches_disconnect_hotkey always see accurate Ctrl/Shift/Option state.
    if (type == kCGEventFlagsChanged) {
        const CGEventFlags tracked =
            kCGEventFlagMaskControl |
            kCGEventFlagMaskShift |
            kCGEventFlagMaskAlternate |
            kCGEventFlagMaskCommand;
        atomic_store(&g_privacy_phys_mods, (uint64_t)(CGEventGetFlags(event) & tracked));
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
    CGDirectDisplayID eff_target = (target_display != 0) ? lr_macos_priv_effective_display_id(target_display) : 0;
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
        // Map an active virtual display back to its physical display for brightness control.
        CGDirectDisplayID target = lr_macos_priv_physical_display_id(display_id);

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
            atomic_store(&g_privacy_phys_mods, 0);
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
        atomic_store(&g_privacy_phys_mods, 0);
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
