#define _GNU_SOURCE
#include "linux_internal.h"

// ============================================================================
// Input Injection (libXtst.so.6 via dlopen - no XTest.h required)
// ============================================================================

typedef int (*XTestFakeMotionEventFn)(Display *, int, int, int, unsigned long);
typedef int (*XTestFakeRelativeMotionEventFn)(Display *, int, int, unsigned long);
typedef int (*XTestFakeButtonEventFn)(Display *, unsigned int, Bool, unsigned long);
typedef int (*XTestFakeKeyEventFn)(Display *, unsigned int, Bool, unsigned long);

static pthread_mutex_t g_input_mutex = PTHREAD_MUTEX_INITIALIZER;
static Display *g_input_dpy = NULL;
static void *g_xtst_handle = NULL;
static XTestFakeMotionEventFn g_fake_motion = NULL;
static XTestFakeRelativeMotionEventFn g_fake_rel_motion = NULL;
static XTestFakeButtonEventFn g_fake_button = NULL;
static XTestFakeKeyEventFn g_fake_key = NULL;
static float g_rel_rem_x = 0.0f;
static float g_rel_rem_y = 0.0f;

static bool ensure_input_ready(void) {
    if (g_input_dpy && g_fake_motion && g_fake_button && g_fake_key) return true;
    lr_linux_ensure_x11_env();
    if (!g_xtst_handle) {
        g_xtst_handle = dlopen("libXtst.so.6", RTLD_LAZY);
        if (!g_xtst_handle) return false;
        g_fake_motion = (XTestFakeMotionEventFn)dlsym(g_xtst_handle, "XTestFakeMotionEvent");
        g_fake_rel_motion =
            (XTestFakeRelativeMotionEventFn)dlsym(g_xtst_handle, "XTestFakeRelativeMotionEvent");
        g_fake_button = (XTestFakeButtonEventFn)dlsym(g_xtst_handle, "XTestFakeButtonEvent");
        g_fake_key = (XTestFakeKeyEventFn)dlsym(g_xtst_handle, "XTestFakeKeyEvent");
    }
    if (!g_input_dpy) {
        g_input_dpy = XOpenDisplay(NULL);
    }
    return g_input_dpy && g_fake_motion && g_fake_button && g_fake_key;
}

static int g_ptr_gx = 0, g_ptr_gy = 0, g_ptr_gw = 0, g_ptr_gh = 0;
static uint32_t g_ptr_did = 0xFFFFFFFFu;
static uint64_t g_ptr_cache_ts = 0;

void lr_linux_priv_invalidate_pointer_cache(void) {
    pthread_mutex_lock(&g_input_mutex);
    g_ptr_did = 0xFFFFFFFFu;
    g_ptr_cache_ts = 0;
    pthread_mutex_unlock(&g_input_mutex);
}

static bool map_pointer(uint32_t display_id, float norm_x, float norm_y, int *out_x, int *out_y) {
    uint64_t now = lr_linux_priv_monotonic_us();
    if (g_ptr_did != display_id || g_ptr_gw <= 0 || g_ptr_gh <= 0 ||
        (now - g_ptr_cache_ts) >= 15000000ULL) {
        int gx = 0, gy = 0, gw = 0, gh = 0;
        if (!lr_linux_priv_get_output_geometry(g_input_dpy, display_id, &gx, &gy, &gw, &gh, NULL) || gw <= 0 || gh <= 0) {
            int scr = DefaultScreen(g_input_dpy);
            gx = 0;
            gy = 0;
            gw = DisplayWidth(g_input_dpy, scr);
            gh = DisplayHeight(g_input_dpy, scr);
        }
        g_ptr_gx = gx;
        g_ptr_gy = gy;
        g_ptr_gw = gw;
        g_ptr_gh = gh;
        g_ptr_did = display_id;
        g_ptr_cache_ts = now;
    }
    float nx = isfinite(norm_x) ? (norm_x < 0.0f ? 0.0f : (norm_x > 1.0f ? 1.0f : norm_x)) : 0.0f;
    float ny = isfinite(norm_y) ? (norm_y < 0.0f ? 0.0f : (norm_y > 1.0f ? 1.0f : norm_y)) : 0.0f;
    *out_x = g_ptr_gx + (int)(nx * (float)(g_ptr_gw - 1));
    *out_y = g_ptr_gy + (int)(ny * (float)(g_ptr_gh - 1));
    return true;
}

bool lr_linux_input_mouse_move(uint32_t display_id, float norm_x, float norm_y) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    int x = 0, y = 0;
    map_pointer(display_id, norm_x, norm_y, &x, &y);
    g_fake_motion(g_input_dpy, -1, x, y, CurrentTime);
    XFlush(g_input_dpy);
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

bool lr_linux_input_mouse_move_relative(float dx, float dy) {
    if (!isfinite(dx) || !isfinite(dy)) return false;
    if (dx > 32768.0f) dx = 32768.0f;
    if (dx < -32768.0f) dx = -32768.0f;
    if (dy > 32768.0f) dy = 32768.0f;
    if (dy < -32768.0f) dy = -32768.0f;
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready() || !g_fake_rel_motion) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    g_rel_rem_x += dx;
    g_rel_rem_y += dy;
    int ix = (int)g_rel_rem_x;
    int iy = (int)g_rel_rem_y;
    g_rel_rem_x -= (float)ix;
    g_rel_rem_y -= (float)iy;
    if (ix != 0 || iy != 0) {
        g_fake_rel_motion(g_input_dpy, ix, iy, CurrentTime);
        XFlush(g_input_dpy);
    }
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

static bool point_in_curtain_button(int x, int y) {
    int bx = __atomic_load_n(&lr_linux_priv_curtain_btn_gx, __ATOMIC_SEQ_CST);
    int by = __atomic_load_n(&lr_linux_priv_curtain_btn_gy, __ATOMIC_SEQ_CST);
    int bw = __atomic_load_n(&lr_linux_priv_curtain_btn_w, __ATOMIC_SEQ_CST);
    int bh = __atomic_load_n(&lr_linux_priv_curtain_btn_h, __ATOMIC_SEQ_CST);
    return x >= bx && x < bx + bw && y >= by && y < by + bh;
}

static void inject_button_bypassing_curtain(unsigned int xbtn, bool pressed, int x, int y) {
    __atomic_store_n(&lr_linux_priv_last_remote_click_us, lr_linux_priv_monotonic_us(), __ATOMIC_SEQ_CST);
    Window cw = __atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST);
    if (cw != None && point_in_curtain_button(x, y)) {
        XserverRegion empty = XFixesCreateRegion(g_input_dpy, NULL, 0);
        XFixesSetWindowShapeRegion(g_input_dpy, cw, LR_SHAPE_INPUT, 0, 0, empty);
        XFixesDestroyRegion(g_input_dpy, empty);
        XSync(g_input_dpy, False);

        g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
        XSync(g_input_dpy, False);

        XRectangle r;
        r.x = (short)(__atomic_load_n(&lr_linux_priv_curtain_btn_gx, __ATOMIC_SEQ_CST) -
                      __atomic_load_n(&lr_linux_priv_curtain_gx, __ATOMIC_SEQ_CST));
        r.y = (short)(__atomic_load_n(&lr_linux_priv_curtain_btn_gy, __ATOMIC_SEQ_CST) -
                      __atomic_load_n(&lr_linux_priv_curtain_gy, __ATOMIC_SEQ_CST));
        r.width = (unsigned short)__atomic_load_n(&lr_linux_priv_curtain_btn_w, __ATOMIC_SEQ_CST);
        r.height = (unsigned short)__atomic_load_n(&lr_linux_priv_curtain_btn_h, __ATOMIC_SEQ_CST);
        XserverRegion restore = XFixesCreateRegion(g_input_dpy, &r, 1);
        XFixesSetWindowShapeRegion(g_input_dpy, cw, LR_SHAPE_INPUT, 0, 0, restore);
        XFixesDestroyRegion(g_input_dpy, restore);
        XFlush(g_input_dpy);
        return;
    }
    g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
    XFlush(g_input_dpy);
}

bool lr_linux_input_mouse_button_relative(int32_t button, bool pressed) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    unsigned int xbtn = 1;
    switch (button) {
        case 0: xbtn = 1; break;
        case 1: xbtn = 3; break;
        case 2: xbtn = 2; break;
        case 3: xbtn = 8; break;
        case 4: xbtn = 9; break;
        default: xbtn = 1; break;
    }
    if (__atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST) != None) {
        int rx = 0, ry = 0, wx = 0, wy = 0;
        Window rret = None, cret = None;
        unsigned int mask = 0;
        XQueryPointer(g_input_dpy, DefaultRootWindow(g_input_dpy), &rret, &cret, &rx, &ry, &wx, &wy, &mask);
        inject_button_bypassing_curtain(xbtn, pressed, rx, ry);
    } else {
        g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
        XFlush(g_input_dpy);
    }
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

bool lr_linux_input_mouse_button(
    uint32_t display_id,
    float norm_x,
    float norm_y,
    int32_t button,
    bool pressed
) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    int x = 0, y = 0;
    map_pointer(display_id, norm_x, norm_y, &x, &y);
    g_fake_motion(g_input_dpy, -1, x, y, CurrentTime);
    unsigned int xbtn = 1;
    switch (button) {
        case 0: xbtn = 1; break;
        case 1: xbtn = 3; break;
        case 2: xbtn = 2; break;
        case 3: xbtn = 8; break;
        case 4: xbtn = 9; break;
        default: xbtn = 1; break;
    }
    inject_button_bypassing_curtain(xbtn, pressed, x, y);
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

bool lr_linux_input_mouse_wheel(float dx, float dy) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    if (dy > 0.1f) {
        g_fake_button(g_input_dpy, 4, True, CurrentTime);
        g_fake_button(g_input_dpy, 4, False, CurrentTime);
    } else if (dy < -0.1f) {
        g_fake_button(g_input_dpy, 5, True, CurrentTime);
        g_fake_button(g_input_dpy, 5, False, CurrentTime);
    }
    if (dx > 0.1f) {
        g_fake_button(g_input_dpy, 7, True, CurrentTime);
        g_fake_button(g_input_dpy, 7, False, CurrentTime);
    } else if (dx < -0.1f) {
        g_fake_button(g_input_dpy, 6, True, CurrentTime);
        g_fake_button(g_input_dpy, 6, False, CurrentTime);
    }
    XFlush(g_input_dpy);
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

static KeySym logical_key_to_keysym(const char *name) {
    if (!name || !name[0]) return NoSymbol;
    if (strlen(name) == 1 && name[0] >= 'A' && name[0] <= 'Z') {
        return XK_a + (name[0] - 'A');
    }
    if (strncmp(name, "Num", 3) == 0 && name[3] >= '0' && name[3] <= '9' && name[4] == '\0') {
        return XK_0 + (name[3] - '0');
    }
    if (strcmp(name, "Enter") == 0) return XK_Return;
    if (strcmp(name, "Backspace") == 0) return XK_BackSpace;
    if (strcmp(name, "Tab") == 0) return XK_Tab;
    if (strcmp(name, "Space") == 0) return XK_space;
    if (strcmp(name, "Escape") == 0) return XK_Escape;
    if (strcmp(name, "Delete") == 0) return XK_Delete;
    if (strcmp(name, "Insert") == 0) return XK_Insert;
    if (strcmp(name, "Home") == 0) return XK_Home;
    if (strcmp(name, "End") == 0) return XK_End;
    if (strcmp(name, "PageUp") == 0) return XK_Page_Up;
    if (strcmp(name, "PageDown") == 0) return XK_Page_Down;
    if (strcmp(name, "ArrowLeft") == 0) return XK_Left;
    if (strcmp(name, "ArrowRight") == 0) return XK_Right;
    if (strcmp(name, "ArrowUp") == 0) return XK_Up;
    if (strcmp(name, "ArrowDown") == 0) return XK_Down;
    if (strcmp(name, "Minus") == 0) return XK_minus;
    if (strcmp(name, "Equals") == 0) return XK_equal;
    if (strcmp(name, "OpenBracket") == 0) return XK_bracketleft;
    if (strcmp(name, "CloseBracket") == 0) return XK_bracketright;
    if (strcmp(name, "Backslash") == 0) return XK_backslash;
    if (strcmp(name, "Semicolon") == 0) return XK_semicolon;
    if (strcmp(name, "Quote") == 0) return XK_apostrophe;
    if (strcmp(name, "Comma") == 0) return XK_comma;
    if (strcmp(name, "Period") == 0) return XK_period;
    if (strcmp(name, "Slash") == 0) return XK_slash;
    if (strcmp(name, "Backtick") == 0) return XK_grave;
    if (strcmp(name, "Shift") == 0 || strcmp(name, "ShiftLeft") == 0) return XK_Shift_L;
    if (strcmp(name, "ShiftRight") == 0) return XK_Shift_R;
    if (strcmp(name, "Control") == 0 || strcmp(name, "ControlLeft") == 0) return XK_Control_L;
    if (strcmp(name, "ControlRight") == 0) return XK_Control_R;
    if (strcmp(name, "Alt") == 0 || strcmp(name, "AltLeft") == 0) return XK_Alt_L;
    if (strcmp(name, "AltRight") == 0) return XK_Alt_R;
    if (strcmp(name, "Meta") == 0 || strcmp(name, "MetaLeft") == 0) return XK_Super_L;
    if (strcmp(name, "MetaRight") == 0) return XK_Super_R;
    if (strcmp(name, "CapsLock") == 0) return XK_Caps_Lock;
    return XStringToKeysym(name);
}

static bool g_held_kc[256];
static bool g_synth_mod_held[4]; // 0=Shift, 1=Ctrl, 2=Alt, 3=Meta

static int modifier_keysym_index(KeySym ks) {
    if (ks == XK_Shift_L || ks == XK_Shift_R) return 0;
    if (ks == XK_Control_L || ks == XK_Control_R) return 1;
    if (ks == XK_Alt_L || ks == XK_Alt_R) return 2;
    if (ks == XK_Super_L || ks == XK_Super_R) return 3;
    return -1;
}

static bool is_modifier_keysym(KeySym ks) {
    return modifier_keysym_index(ks) >= 0;
}

static void sync_synth_modifier(int idx, KeySym ks, bool want_down) {
    KeyCode mk = XKeysymToKeycode(g_input_dpy, ks);
    if (mk == 0) return;
    if (want_down && !g_held_kc[mk]) {
        g_fake_key(g_input_dpy, mk, True, CurrentTime);
        g_held_kc[mk] = true;
        g_synth_mod_held[idx] = true;
    } else if (!want_down && g_synth_mod_held[idx]) {
        g_fake_key(g_input_dpy, mk, False, CurrentTime);
        g_held_kc[mk] = false;
        g_synth_mod_held[idx] = false;
    }
}

bool lr_linux_input_key(
    const char *logical_key,
    bool pressed,
    bool shift,
    bool ctrl,
    bool alt,
    bool meta
) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    KeySym ks = logical_key_to_keysym(logical_key);
    if (ks == NoSymbol) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }
    KeyCode kc = XKeysymToKeycode(g_input_dpy, ks);
    if (kc == 0) {
        pthread_mutex_unlock(&g_input_mutex);
        return false;
    }

    int mod_idx = modifier_keysym_index(ks);
    if (pressed && mod_idx < 0) {
        sync_synth_modifier(0, XK_Shift_L, shift);
        sync_synth_modifier(1, XK_Control_L, ctrl);
        sync_synth_modifier(2, XK_Alt_L, alt);
        sync_synth_modifier(3, XK_Super_L, meta);
    }

    if (pressed) {
        if (!g_held_kc[kc]) {
            g_fake_key(g_input_dpy, kc, True, CurrentTime);
            g_held_kc[kc] = true;
        }
    } else {
        if (g_held_kc[kc]) {
            g_fake_key(g_input_dpy, kc, False, CurrentTime);
            g_held_kc[kc] = false;
        }
        if (mod_idx >= 0) {
            g_synth_mod_held[mod_idx] = false;
        } else {
            sync_synth_modifier(0, XK_Shift_L, false);
            sync_synth_modifier(1, XK_Control_L, false);
            sync_synth_modifier(2, XK_Alt_L, false);
            sync_synth_modifier(3, XK_Super_L, false);
        }
    }

    XFlush(g_input_dpy);
    pthread_mutex_unlock(&g_input_mutex);
    return true;
}

void lr_linux_input_release_all(void) {
    pthread_mutex_lock(&g_input_mutex);
    if (!ensure_input_ready()) {
        memset(g_held_kc, 0, sizeof(g_held_kc));
        memset(g_synth_mod_held, 0, sizeof(g_synth_mod_held));
        pthread_mutex_unlock(&g_input_mutex);
        return;
    }
    for (int i = 1; i < 256; i++) {
        if (g_held_kc[i]) {
            g_fake_key(g_input_dpy, (KeyCode)i, False, CurrentTime);
            g_held_kc[i] = false;
        }
    }
    memset(g_synth_mod_held, 0, sizeof(g_synth_mod_held));
    XFlush(g_input_dpy);
    pthread_mutex_unlock(&g_input_mutex);
}

// ============================================================================
// Native X11 Clipboard (XFixes change monitor + Selection Owner Thread)
// ============================================================================

static pthread_mutex_t g_clip_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_clip_cond = PTHREAD_COND_INITIALIZER;
static bool g_clip_started = false;
static uint64_t g_clip_change_count = 0;
static int32_t g_own_kind = 0; // 0=none, 1=text, 2=png, 3=uris
static uint8_t *g_own_data = NULL;
static size_t g_own_len = 0;
static uint8_t *g_own_gnome_data = NULL;
static size_t g_own_gnome_len = 0;

// Pending read request fulfilled by clipboard thread
static bool g_read_req = false;
static bool g_read_done = false;
static uint64_t g_read_gen = 0;
static uint64_t g_read_req_gen = 0;
static uint64_t g_read_done_gen = 0;
static int32_t g_read_kind = 0;
static uint8_t *g_read_data = NULL;
static size_t g_read_len = 0;
static bool g_set_owner_req = false;

static int hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static size_t uris_to_paths(const uint8_t *src, size_t len, uint8_t **out) {
    char *dst = (char *)malloc(len + 1);
    if (!dst) return 0;
    size_t di = 0;
    size_t i = 0;
    while (i < len) {
        while (i < len && (src[i] == '\r' || src[i] == '\n' || src[i] == ' ')) i++;
        if (i >= len || src[i] == '#') {
            while (i < len && src[i] != '\n') i++;
            continue;
        }
        if (i + 17 <= len && strncmp((const char *)(src + i), "file://localhost/", 17) == 0) {
            i += 16;
        } else if (i + 7 <= len && strncmp((const char *)(src + i), "file://", 7) == 0) {
            i += 7;
        }
        if (di > 0) dst[di++] = '\n';
        while (i < len && src[i] != '\r' && src[i] != '\n') {
            if (src[i] == '%' && i + 2 < len) {
                int hi = hex_val((char)src[i + 1]);
                int lo = hex_val((char)src[i + 2]);
                if (hi >= 0 && lo >= 0) {
                    dst[di++] = (char)((hi << 4) | lo);
                    i += 3;
                    continue;
                }
            }
            dst[di++] = (char)src[i++];
        }
    }
    if (di == 0) {
        free(dst);
        *out = NULL;
        return 0;
    }
    dst[di] = '\0';
    *out = (uint8_t *)dst;
    return di;
}

static void handle_clip_common_event(
    Display *dpy,
    Window win,
    Atom a_clip,
    Atom a_targets,
    Atom a_utf8,
    Atom a_string,
    Atom a_png,
    Atom a_uri,
    Atom a_gnome,
    int xfixes_ev,
    bool has_xfixes,
    XEvent *ev
) {
    if (has_xfixes && ev->type == xfixes_ev + XFixesSelectionNotify) {
        XFixesSelectionNotifyEvent *sev = (XFixesSelectionNotifyEvent *)ev;
        if (sev->selection == a_clip && sev->owner != win) {
            pthread_mutex_lock(&g_clip_mutex);
            g_clip_change_count++;
            pthread_mutex_unlock(&g_clip_mutex);
        }
    } else if (ev->type == SelectionRequest) {
        XSelectionRequestEvent *req = &ev->xselectionrequest;
        XSelectionEvent resp;
        memset(&resp, 0, sizeof(resp));
        resp.type = SelectionNotify;
        resp.display = req->display;
        resp.requestor = req->requestor;
        resp.selection = req->selection;
        resp.time = req->time;
        resp.target = req->target;
        resp.property = req->property;

        pthread_mutex_lock(&g_clip_mutex);
        if (req->property == None) {
            resp.property = None;
        } else if (req->target == a_targets) {
            Atom supported[6];
            int n = 0;
            supported[n++] = a_targets;
            if (g_own_kind == 1) {
                supported[n++] = a_utf8;
                supported[n++] = a_string;
            } else if (g_own_kind == 2) {
                supported[n++] = a_png;
            } else if (g_own_kind == 3) {
                supported[n++] = a_uri;
                supported[n++] = a_gnome;
            }
            XChangeProperty(dpy, req->requestor, req->property, XA_ATOM, 32,
                            PropModeReplace, (unsigned char *)supported, n);
        } else if (g_own_kind == 1 && (req->target == a_utf8 || req->target == a_string) && g_own_data) {
            XChangeProperty(dpy, req->requestor, req->property, req->target, 8,
                            PropModeReplace, g_own_data, (int)g_own_len);
        } else if (g_own_kind == 2 && req->target == a_png && g_own_data) {
            XChangeProperty(dpy, req->requestor, req->property, a_png, 8,
                            PropModeReplace, g_own_data, (int)g_own_len);
        } else if (g_own_kind == 3 && req->target == a_uri && g_own_data) {
            XChangeProperty(dpy, req->requestor, req->property, a_uri, 8,
                            PropModeReplace, g_own_data, (int)g_own_len);
        } else if (g_own_kind == 3 && req->target == a_gnome && g_own_gnome_data) {
            XChangeProperty(dpy, req->requestor, req->property, a_gnome, 8,
                            PropModeReplace, g_own_gnome_data, (int)g_own_gnome_len);
        } else {
            resp.property = None;
        }
        pthread_mutex_unlock(&g_clip_mutex);

        XSendEvent(dpy, req->requestor, False, 0, (XEvent *)&resp);
        XFlush(dpy);
    }
}

static uint8_t *fetch_selection_sync(
    Display *dpy,
    Window win,
    Atom clip_atom,
    Atom a_targets,
    Atom a_utf8,
    Atom a_string,
    Atom a_png,
    Atom a_uri,
    Atom a_gnome,
    Atom a_incr,
    int xfixes_ev,
    bool has_xfixes,
    Atom target,
    Atom prop,
    size_t *out_len
) {
    *out_len = 0;
    XDeleteProperty(dpy, win, prop);
    XConvertSelection(dpy, clip_atom, target, prop, win, CurrentTime);
    XFlush(dpy);

    uint64_t deadline = lr_linux_priv_monotonic_us() + 250000ULL;
    while (lr_linux_priv_monotonic_us() < deadline) {
        while (XPending(dpy) > 0) {
            XEvent ev;
            XNextEvent(dpy, &ev);
            if (ev.type == SelectionNotify &&
                ev.xselection.selection == clip_atom &&
                ev.xselection.target == target) {
                if (ev.xselection.property == None) return NULL;
                Atom actual_type;
                int actual_format;
                unsigned long nitems, bytes_after;
                unsigned char *prop_data = NULL;
                if (XGetWindowProperty(
                        dpy, win, prop, 0, (12 * 1024 * 1024) / 4, False,
                        AnyPropertyType, &actual_type, &actual_format,
                        &nitems, &bytes_after, &prop_data) == Success && prop_data) {
                    if (actual_type == a_incr) {
                        // Reject incremental transfers cleanly instead of returning a 4-byte size hint.
                        XFree(prop_data);
                        XDeleteProperty(dpy, win, prop);
                        return NULL;
                    }
                    size_t bytes = (size_t)nitems * (size_t)(actual_format / 8);
                    uint8_t *copy = NULL;
                    if (bytes > 0) {
                        copy = (uint8_t *)malloc(bytes);
                        if (copy) memcpy(copy, prop_data, bytes);
                        *out_len = copy ? bytes : 0;
                    }
                    XFree(prop_data);
                    return copy;
                }
                return NULL;
            }
            handle_clip_common_event(
                dpy, win, clip_atom, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome,
                xfixes_ev, has_xfixes, &ev
            );
        }
        usleep(3000);
    }
    return NULL;
}

static void *clipboard_thread_fn(void *arg) {
    (void)arg;
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        pthread_mutex_lock(&g_clip_mutex);
        g_clip_started = false;
        pthread_mutex_unlock(&g_clip_mutex);
        return NULL;
    }

    Window root = DefaultRootWindow(dpy);
    Window win = XCreateSimpleWindow(dpy, root, -10, -10, 1, 1, 0, 0, 0);
    Atom a_clip = XInternAtom(dpy, "CLIPBOARD", False);
    Atom a_targets = XInternAtom(dpy, "TARGETS", False);
    Atom a_utf8 = XInternAtom(dpy, "UTF8_STRING", False);
    Atom a_string = XA_STRING;
    Atom a_png = XInternAtom(dpy, "image/png", False);
    Atom a_uri = XInternAtom(dpy, "text/uri-list", False);
    Atom a_gnome = XInternAtom(dpy, "x-special/gnome-copied-files", False);
    Atom a_incr = XInternAtom(dpy, "INCR", False);
    Atom a_prop = XInternAtom(dpy, "LANREMOTE_CLIP_PROP", False);

    int xfixes_ev = 0, xfixes_err = 0;
    bool has_xfixes = XFixesQueryExtension(dpy, &xfixes_ev, &xfixes_err);
    if (has_xfixes) {
        XFixesSelectSelectionInput(dpy, root, a_clip, XFixesSetSelectionOwnerNotifyMask);
    }

    while (true) {
        while (XPending(dpy) > 0) {
            XEvent ev;
            XNextEvent(dpy, &ev);
            handle_clip_common_event(
                dpy, win, a_clip, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome,
                xfixes_ev, has_xfixes, &ev
            );
        }

        pthread_mutex_lock(&g_clip_mutex);
        bool do_set_owner = g_set_owner_req;
        g_set_owner_req = false;
        bool do_read = g_read_req;
        uint64_t read_gen = g_read_req_gen;
        g_read_req = false;
        pthread_mutex_unlock(&g_clip_mutex);

        if (do_set_owner) {
            XSetSelectionOwner(dpy, a_clip, win, CurrentTime);
            XFlush(dpy);
        }

        if (do_read) {
            int32_t kind = 0;
            uint8_t *out_data = NULL;
            size_t out_len = 0;

            Window owner = XGetSelectionOwner(dpy, a_clip);
            if (owner == win) {
                pthread_mutex_lock(&g_clip_mutex);
                if (g_own_kind == 3 && g_own_data) {
                    kind = 3;
                    out_len = uris_to_paths(g_own_data, g_own_len, &out_data);
                } else if (g_own_kind > 0 && g_own_data) {
                    kind = g_own_kind;
                    out_data = (uint8_t *)malloc(g_own_len);
                    if (out_data) {
                        memcpy(out_data, g_own_data, g_own_len);
                        out_len = g_own_len;
                    }
                }
                pthread_mutex_unlock(&g_clip_mutex);
            } else if (owner != None) {
                // Probe URI list first, then PNG, then UTF8_STRING
                size_t len = 0;
                uint8_t *raw = fetch_selection_sync(
                    dpy, win, a_clip, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome, a_incr,
                    xfixes_ev, has_xfixes, a_uri, a_prop, &len);
                if (raw && len > 0) {
                    kind = 3;
                    out_len = uris_to_paths(raw, len, &out_data);
                    free(raw);
                } else {
                    if (raw) free(raw);
                    raw = fetch_selection_sync(
                        dpy, win, a_clip, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome, a_incr,
                        xfixes_ev, has_xfixes, a_png, a_prop, &len);
                    if (raw && len > 0) {
                        kind = 2;
                        out_data = raw;
                        out_len = len;
                    } else {
                        if (raw) free(raw);
                        raw = fetch_selection_sync(
                            dpy, win, a_clip, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome, a_incr,
                            xfixes_ev, has_xfixes, a_utf8, a_prop, &len);
                        if (!raw || len == 0) {
                            if (raw) free(raw);
                            raw = fetch_selection_sync(
                                dpy, win, a_clip, a_targets, a_utf8, a_string, a_png, a_uri, a_gnome, a_incr,
                                xfixes_ev, has_xfixes, a_string, a_prop, &len);
                        }
                        if (raw && len > 0) {
                            kind = 1;
                            out_data = raw;
                            out_len = len;
                        } else if (raw) {
                            free(raw);
                        }
                    }
                }
            }

            pthread_mutex_lock(&g_clip_mutex);
            if (read_gen == g_read_gen) {
                if (g_read_data) {
                    free(g_read_data);
                }
                g_read_kind = kind;
                g_read_data = out_data;
                g_read_len = out_len;
                g_read_done_gen = read_gen;
                g_read_done = true;
                pthread_cond_signal(&g_clip_cond);
            } else if (out_data) {
                free(out_data);
            }
            pthread_mutex_unlock(&g_clip_mutex);
        }

        usleep(10000);
    }
    return NULL;
}

static pthread_mutex_t g_clip_read_mutex = PTHREAD_MUTEX_INITIALIZER;

static void ensure_clipboard_thread(void) {
    lr_linux_ensure_x11_env();
    pthread_mutex_lock(&g_clip_mutex);
    if (!g_clip_started) {
        g_clip_started = true;
        pthread_t th;
        if (pthread_create(&th, NULL, clipboard_thread_fn, NULL) == 0) {
            pthread_detach(th);
        } else {
            g_clip_started = false;
        }
    }
    pthread_mutex_unlock(&g_clip_mutex);
}

uint64_t lr_linux_clipboard_change_count(void) {
    ensure_clipboard_thread();
    pthread_mutex_lock(&g_clip_mutex);
    uint64_t c = g_clip_change_count;
    pthread_mutex_unlock(&g_clip_mutex);
    return c;
}

int32_t lr_linux_clipboard_read(uint8_t **out_data, size_t *out_len) {
    if (!out_data || !out_len) return 0;
    *out_data = NULL;
    *out_len = 0;
    ensure_clipboard_thread();

    pthread_mutex_lock(&g_clip_read_mutex);
    pthread_mutex_lock(&g_clip_mutex);
    if (g_read_data) {
        free(g_read_data);
        g_read_data = NULL;
        g_read_len = 0;
    }
    g_read_gen++;
    uint64_t my_gen = g_read_gen;
    g_read_req_gen = my_gen;
    g_read_done = false;
    g_read_req = true;

    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 500000000L;
    if (ts.tv_nsec >= 1000000000L) {
        ts.tv_sec += 1;
        ts.tv_nsec -= 1000000000L;
    }
    while (!(g_read_done && g_read_done_gen == my_gen)) {
        if (pthread_cond_timedwait(&g_clip_cond, &g_clip_mutex, &ts) == ETIMEDOUT) {
            g_read_req = false;
            pthread_mutex_unlock(&g_clip_mutex);
            pthread_mutex_unlock(&g_clip_read_mutex);
            return 0;
        }
    }
    int32_t kind = g_read_kind;
    *out_data = g_read_data;
    *out_len = g_read_len;
    g_read_data = NULL;
    g_read_len = 0;
    pthread_mutex_unlock(&g_clip_mutex);
    pthread_mutex_unlock(&g_clip_read_mutex);
    return kind;
}

void lr_linux_clipboard_free_buffer(uint8_t *buf) {
    if (buf) free(buf);
}

bool lr_linux_clipboard_write_text(const char *utf8) {
    if (!utf8) return false;
    ensure_clipboard_thread();
    size_t len = strlen(utf8);
    uint8_t *copy = (uint8_t *)malloc(len + 1);
    if (!copy) return false;
    memcpy(copy, utf8, len + 1);

    pthread_mutex_lock(&g_clip_mutex);
    if (g_own_data) free(g_own_data);
    if (g_own_gnome_data) free(g_own_gnome_data);
    g_own_kind = 1;
    g_own_data = copy;
    g_own_len = len;
    g_own_gnome_data = NULL;
    g_own_gnome_len = 0;
    g_clip_change_count++;
    g_set_owner_req = true;
    pthread_mutex_unlock(&g_clip_mutex);
    return true;
}

bool lr_linux_clipboard_write_png(const uint8_t *png_data, size_t len) {
    if (!png_data || len == 0) return false;
    ensure_clipboard_thread();
    uint8_t *copy = (uint8_t *)malloc(len);
    if (!copy) return false;
    memcpy(copy, png_data, len);

    pthread_mutex_lock(&g_clip_mutex);
    if (g_own_data) free(g_own_data);
    if (g_own_gnome_data) free(g_own_gnome_data);
    g_own_kind = 2;
    g_own_data = copy;
    g_own_len = len;
    g_own_gnome_data = NULL;
    g_own_gnome_len = 0;
    g_clip_change_count++;
    g_set_owner_req = true;
    pthread_mutex_unlock(&g_clip_mutex);
    return true;
}

bool lr_linux_clipboard_write_file_urls(const char *const *paths, int32_t count) {
    if (!paths || count <= 0) return false;
    ensure_clipboard_thread();

    size_t cap = 256;
    for (int32_t i = 0; i < count; i++) {
        if (paths[i]) cap += strlen(paths[i]) * 3 + 16;
    }
    char *uri_buf = (char *)malloc(cap);
    char *gnome_buf = (char *)malloc(cap + 16);
    if (!uri_buf || !gnome_buf) {
        free(uri_buf);
        free(gnome_buf);
        return false;
    }

    size_t ui = 0;
    size_t gi = (size_t)sprintf(gnome_buf, "copy");
    for (int32_t i = 0; i < count; i++) {
        const char *p = paths[i];
        if (!p || !p[0]) continue;
        ui += (size_t)sprintf(uri_buf + ui, "file://");
        gi += (size_t)sprintf(gnome_buf + gi, "\nfile://");
        for (const unsigned char *s = (const unsigned char *)p; *s; s++) {
            unsigned char c = *s;
            if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') ||
                (c >= '0' && c <= '9') || c == '/' || c == '-' || c == '_' || c == '.' || c == '~') {
                uri_buf[ui++] = (char)c;
                gnome_buf[gi++] = (char)c;
            } else {
                ui += (size_t)sprintf(uri_buf + ui, "%%%02X", c);
                gi += (size_t)sprintf(gnome_buf + gi, "%%%02X", c);
            }
        }
        uri_buf[ui++] = '\n';
    }
    uri_buf[ui] = '\0';
    gnome_buf[gi] = '\0';

    pthread_mutex_lock(&g_clip_mutex);
    if (g_own_data) free(g_own_data);
    if (g_own_gnome_data) free(g_own_gnome_data);
    g_own_kind = 3;
    g_own_data = (uint8_t *)uri_buf;
    g_own_len = ui;
    g_own_gnome_data = (uint8_t *)gnome_buf;
    g_own_gnome_len = gi;
    g_clip_change_count++;
    g_set_owner_req = true;
    pthread_mutex_unlock(&g_clip_mutex);
    return true;
}


// ============================================================================
// Gamepad Reader (/dev/input/js*) & Virtual Xbox 360 Controller (/dev/uinput)
// ============================================================================

static pthread_mutex_t g_js_mutex = PTHREAD_MUTEX_INITIALIZER;
static int g_js_fd[4] = {-1, -1, -1, -1};
static LRLinuxGamepadState g_js_state[4];

bool lr_linux_gamepad_poll(int32_t index, LRLinuxGamepadState *out) {
    if (!out || index < 0 || index >= 4) return false;
    pthread_mutex_lock(&g_js_mutex);
    if (g_js_fd[index] < 0) {
        char path[64];
        snprintf(path, sizeof(path), "/dev/input/js%d", index);
        int fd = open(path, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
        if (fd < 0) {
            pthread_mutex_unlock(&g_js_mutex);
            return false;
        }
        g_js_fd[index] = fd;
        memset(&g_js_state[index], 0, sizeof(LRLinuxGamepadState));
        g_js_state[index].index = (uint8_t)index;
    }

    struct js_event ev;
    ssize_t n = 0;
    errno = 0;
    while ((n = read(g_js_fd[index], &ev, sizeof(ev))) == (ssize_t)sizeof(ev)) {
        uint8_t t = ev.type & ~JS_EVENT_INIT;
        if (t == JS_EVENT_BUTTON) {
            uint16_t mask = 0;
            switch (ev.number) {
                case 0: mask = 1u << 0; break;  // A
                case 1: mask = 1u << 1; break;  // B
                case 2: mask = 1u << 2; break;  // X
                case 3: mask = 1u << 3; break;  // Y
                case 4: mask = 1u << 4; break;  // LB
                case 5: mask = 1u << 5; break;  // RB
                case 6: mask = 1u << 6; break;  // Back
                case 7: mask = 1u << 7; break;  // Start
                case 8: mask = 1u << 8; break;  // Guide
                case 9: mask = 1u << 9; break;  // L3
                case 10: mask = 1u << 10; break; // R3
                default: break;
            }
            if (mask) {
                if (ev.value) g_js_state[index].buttons |= mask;
                else g_js_state[index].buttons &= (uint16_t)~mask;
            }
        } else if (t == JS_EVENT_AXIS) {
            switch (ev.number) {
                case 0: g_js_state[index].left_stick_x = ev.value; break;
                case 1: g_js_state[index].left_stick_y = ev.value; break;
                case 2: {
                    int v = (ev.value + 32768) / 257;
                    g_js_state[index].left_trigger = (uint8_t)(v < 0 ? 0 : (v > 255 ? 255 : v));
                    break;
                }
                case 3: g_js_state[index].right_stick_x = ev.value; break;
                case 4: g_js_state[index].right_stick_y = ev.value; break;
                case 5: {
                    int v = (ev.value + 32768) / 257;
                    g_js_state[index].right_trigger = (uint8_t)(v < 0 ? 0 : (v > 255 ? 255 : v));
                    break;
                }
                case 6: // D-pad X
                    g_js_state[index].buttons &= (uint16_t)~((1u << 13) | (1u << 14));
                    if (ev.value < -16000) g_js_state[index].buttons |= (1u << 13);
                    else if (ev.value > 16000) g_js_state[index].buttons |= (1u << 14);
                    break;
                case 7: // D-pad Y
                    g_js_state[index].buttons &= (uint16_t)~((1u << 11) | (1u << 12));
                    if (ev.value < -16000) g_js_state[index].buttons |= (1u << 11);
                    else if (ev.value > 16000) g_js_state[index].buttons |= (1u << 12);
                    break;
                default: break;
            }
        }
        errno = 0;
    }
    if (n == 0 || (n < 0 && errno != EAGAIN && errno != EWOULDBLOCK && errno != EINTR)) {
        close(g_js_fd[index]);
        g_js_fd[index] = -1;
        pthread_mutex_unlock(&g_js_mutex);
        return false;
    }
    *out = g_js_state[index];
    pthread_mutex_unlock(&g_js_mutex);
    return true;
}

static pthread_mutex_t g_uinput_mutex = PTHREAD_MUTEX_INITIALIZER;
static int g_uinput_fd = -1;

bool lr_linux_uinput_check(char *err_buf, int32_t err_buf_len) {
    if (access("/dev/uinput", W_OK) == 0) {
        return true;
    }
    lr_linux_priv_write_err(
        err_buf,
        err_buf_len,
        "无 /dev/uinput 写权限。请执行: echo 'KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\"' | sudo tee /etc/udev/rules.d/99-lanremote-uinput.rules && sudo usermod -aG input $USER && sudo udevadm control --reload-rules && sudo udevadm trigger"
    );
    return false;
}

static bool uinput_emit(int fd, uint16_t type, uint16_t code, int32_t val) {
    struct input_event ie;
    memset(&ie, 0, sizeof(ie));
    ie.type = type;
    ie.code = code;
    ie.value = val;
    ssize_t n = write(fd, &ie, sizeof(ie));
    return n == (ssize_t)sizeof(ie);
}

static bool uinput_ensure_open_locked(void) {
    if (g_uinput_fd >= 0) return true;
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) return false;

    ioctl(fd, UI_SET_EVBIT, EV_KEY);
    static const int keys[] = {
        BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST,
        BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
        BTN_MODE, BTN_THUMBL, BTN_THUMBR,
    };
    for (size_t i = 0; i < sizeof(keys) / sizeof(keys[0]); i++) {
        ioctl(fd, UI_SET_KEYBIT, keys[i]);
    }

    ioctl(fd, UI_SET_EVBIT, EV_ABS);
    struct uinput_abs_setup abs_setup;
    memset(&abs_setup, 0, sizeof(abs_setup));
    const int stick_codes[] = {ABS_X, ABS_Y, ABS_RX, ABS_RY};
    for (size_t i = 0; i < 4; i++) {
        ioctl(fd, UI_SET_ABSBIT, stick_codes[i]);
        abs_setup.code = (uint16_t)stick_codes[i];
        abs_setup.absinfo.minimum = -32768;
        abs_setup.absinfo.maximum = 32767;
        abs_setup.absinfo.fuzz = 16;
        abs_setup.absinfo.flat = 128;
        ioctl(fd, UI_ABS_SETUP, &abs_setup);
    }
    const int trig_codes[] = {ABS_Z, ABS_RZ};
    for (size_t i = 0; i < 2; i++) {
        ioctl(fd, UI_SET_ABSBIT, trig_codes[i]);
        abs_setup.code = (uint16_t)trig_codes[i];
        abs_setup.absinfo.minimum = 0;
        abs_setup.absinfo.maximum = 255;
        abs_setup.absinfo.fuzz = 0;
        abs_setup.absinfo.flat = 0;
        ioctl(fd, UI_ABS_SETUP, &abs_setup);
    }
    const int hat_codes[] = {ABS_HAT0X, ABS_HAT0Y};
    for (size_t i = 0; i < 2; i++) {
        ioctl(fd, UI_SET_ABSBIT, hat_codes[i]);
        abs_setup.code = (uint16_t)hat_codes[i];
        abs_setup.absinfo.minimum = -1;
        abs_setup.absinfo.maximum = 1;
        abs_setup.absinfo.fuzz = 0;
        abs_setup.absinfo.flat = 0;
        ioctl(fd, UI_ABS_SETUP, &abs_setup);
    }

    struct uinput_setup usetup;
    memset(&usetup, 0, sizeof(usetup));
    usetup.id.bustype = BUS_USB;
    usetup.id.vendor = 0x045e;  // Microsoft
    usetup.id.product = 0x028e; // Xbox 360 Controller
    usetup.id.version = 0x0110;
    snprintf(usetup.name, UINPUT_MAX_NAME_SIZE, "LANRemote Virtual Xbox 360 Controller");
    if (ioctl(fd, UI_DEV_SETUP, &usetup) < 0 || ioctl(fd, UI_DEV_CREATE) < 0) {
        close(fd);
        return false;
    }
    g_uinput_fd = fd;
    return true;
}

bool lr_linux_uinput_update(const LRLinuxGamepadState *st) {
    if (!st) return false;
    pthread_mutex_lock(&g_uinput_mutex);
    if (!uinput_ensure_open_locked()) {
        pthread_mutex_unlock(&g_uinput_mutex);
        return false;
    }
    int fd = g_uinput_fd;
    uint16_t b = st->buttons;
    bool ok = true;
    ok &= uinput_emit(fd, EV_KEY, BTN_SOUTH, (b & (1u << 0)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_EAST, (b & (1u << 1)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_WEST, (b & (1u << 2)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_NORTH, (b & (1u << 3)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_TL, (b & (1u << 4)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_TR, (b & (1u << 5)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_SELECT, (b & (1u << 6)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_START, (b & (1u << 7)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_MODE, (b & (1u << 8)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_THUMBL, (b & (1u << 9)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_KEY, BTN_THUMBR, (b & (1u << 10)) ? 1 : 0);

    int hat_x = ((b & (1u << 14)) ? 1 : 0) - ((b & (1u << 13)) ? 1 : 0);
    int hat_y = ((b & (1u << 12)) ? 1 : 0) - ((b & (1u << 11)) ? 1 : 0);
    ok &= uinput_emit(fd, EV_ABS, ABS_HAT0X, hat_x);
    ok &= uinput_emit(fd, EV_ABS, ABS_HAT0Y, hat_y);

    ok &= uinput_emit(fd, EV_ABS, ABS_Z, st->left_trigger);
    ok &= uinput_emit(fd, EV_ABS, ABS_RZ, st->right_trigger);
    ok &= uinput_emit(fd, EV_ABS, ABS_X, st->left_stick_x);
    ok &= uinput_emit(fd, EV_ABS, ABS_Y, st->left_stick_y);
    ok &= uinput_emit(fd, EV_ABS, ABS_RX, st->right_stick_x);
    ok &= uinput_emit(fd, EV_ABS, ABS_RY, st->right_stick_y);
    ok &= uinput_emit(fd, EV_SYN, SYN_REPORT, 0);
    pthread_mutex_unlock(&g_uinput_mutex);
    return ok;
}

void lr_linux_uinput_release_all(void) {
    pthread_mutex_lock(&g_uinput_mutex);
    if (g_uinput_fd >= 0) {
        ioctl(g_uinput_fd, UI_DEV_DESTROY);
        close(g_uinput_fd);
        g_uinput_fd = -1;
    }
    pthread_mutex_unlock(&g_uinput_mutex);
}

// ============================================================================
// Session-wide X11 Global Disconnect Hotkey (XGrabKey + select polling)
// ============================================================================

static pthread_mutex_t g_hotkey_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_t g_hotkey_thread;
static bool g_hotkey_thread_running = false;
static bool g_hotkey_should_stop = false;
static LRLinuxHotkeyCb g_hotkey_cb = NULL;
static void *g_hotkey_ctx = NULL;
static char g_hotkey_key[64] = {0};
static uint32_t g_hotkey_mod_bits = 0;

static void *hotkey_thread_fn(void *arg) {
    (void)arg;
    lr_linux_ensure_x11_env();

    char key_name[64];
    uint32_t mod_bits = 0;
    pthread_mutex_lock(&g_hotkey_mutex);
    snprintf(key_name, sizeof(key_name), "%s", g_hotkey_key);
    mod_bits = g_hotkey_mod_bits;
    pthread_mutex_unlock(&g_hotkey_mutex);

    if (mod_bits == 0 || !key_name[0]) {
        return NULL;
    }

    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        return NULL;
    }

    KeySym ks = logical_key_to_keysym(key_name);
    KeyCode kc = (ks != NoSymbol) ? XKeysymToKeycode(dpy, ks) : 0;
    if (kc == 0) {
        XCloseDisplay(dpy);
        return NULL;
    }

    unsigned int base_mask = 0;
    if (mod_bits & 1u) base_mask |= ControlMask;
    if (mod_bits & 2u) base_mask |= ShiftMask;
    if (mod_bits & 4u) base_mask |= Mod1Mask;
    const unsigned int lock_variants[4] = {0, Mod2Mask, LockMask, Mod2Mask | LockMask};
    const unsigned int mod_filter = ControlMask | ShiftMask | Mod1Mask | Mod4Mask;

    Window root = DefaultRootWindow(dpy);
    lr_linux_priv_x11_last_error = 0;
    for (int i = 0; i < 4; i++) {
        XGrabKey(dpy, (int)kc, base_mask | lock_variants[i], root, False, GrabModeAsync, GrabModeAsync);
    }
    XSync(dpy, False);
    bool grab_failed = (lr_linux_priv_x11_last_error != 0);
    KeyCode kc_ctrl_l = 0, kc_ctrl_r = 0;
    KeyCode kc_shift_l = 0, kc_shift_r = 0;
    KeyCode kc_alt_l = 0, kc_alt_r = 0;
    KeyCode kc_super_l = 0, kc_super_r = 0;
    bool was_down = false;
    if (grab_failed) {
        fprintf(
            stderr,
            "[lanremote] XGrabKey failed for %s (err=%d); falling back to XQueryKeymap polling\n",
            key_name,
            lr_linux_priv_x11_last_error
        );
        for (int i = 0; i < 4; i++) {
            XUngrabKey(dpy, (int)kc, base_mask | lock_variants[i], root);
        }
        XSync(dpy, True);
        kc_ctrl_l = XKeysymToKeycode(dpy, XK_Control_L);
        kc_ctrl_r = XKeysymToKeycode(dpy, XK_Control_R);
        kc_shift_l = XKeysymToKeycode(dpy, XK_Shift_L);
        kc_shift_r = XKeysymToKeycode(dpy, XK_Shift_R);
        kc_alt_l = XKeysymToKeycode(dpy, XK_Alt_L);
        kc_alt_r = XKeysymToKeycode(dpy, XK_Alt_R);
        kc_super_l = XKeysymToKeycode(dpy, XK_Super_L);
        kc_super_r = XKeysymToKeycode(dpy, XK_Super_R);
    }

    int xfd = ConnectionNumber(dpy);
    for (;;) {
        pthread_mutex_lock(&g_hotkey_mutex);
        bool stop = g_hotkey_should_stop;
        pthread_mutex_unlock(&g_hotkey_mutex);
        if (stop) break;

        if (!grab_failed) {
            while (XPending(dpy) > 0) {
                XEvent ev;
                XNextEvent(dpy, &ev);
                if (ev.type == KeyPress &&
                    ev.xkey.keycode == kc &&
                    (ev.xkey.state & mod_filter) == base_mask) {
                    pthread_mutex_lock(&g_hotkey_mutex);
                    LRLinuxHotkeyCb cb = g_hotkey_cb;
                    void *ctx = g_hotkey_ctx;
                    pthread_mutex_unlock(&g_hotkey_mutex);
                    if (cb) {
                        cb(ctx);
                    }
                }
            }
            struct pollfd pfd = { .fd = xfd, .events = POLLIN, .revents = 0 };
            (void)poll(&pfd, 1, 100);
        } else {
            char keys[32] = {0};
            XQueryKeymap(dpy, keys);
            bool key_down = (keys[kc >> 3] & (1 << (kc & 7))) != 0;
            bool ctrl_down = (kc_ctrl_l && (keys[kc_ctrl_l >> 3] & (1 << (kc_ctrl_l & 7)))) ||
                             (kc_ctrl_r && (keys[kc_ctrl_r >> 3] & (1 << (kc_ctrl_r & 7))));
            bool shift_down = (kc_shift_l && (keys[kc_shift_l >> 3] & (1 << (kc_shift_l & 7)))) ||
                              (kc_shift_r && (keys[kc_shift_r >> 3] & (1 << (kc_shift_r & 7))));
            bool alt_down = (kc_alt_l && (keys[kc_alt_l >> 3] & (1 << (kc_alt_l & 7)))) ||
                            (kc_alt_r && (keys[kc_alt_r >> 3] & (1 << (kc_alt_r & 7))));
            bool super_down = (kc_super_l && (keys[kc_super_l >> 3] & (1 << (kc_super_l & 7)))) ||
                              (kc_super_r && (keys[kc_super_r >> 3] & (1 << (kc_super_r & 7))));
            bool need_ctrl = (mod_bits & 1u) != 0;
            bool need_shift = (mod_bits & 2u) != 0;
            bool need_alt = (mod_bits & 4u) != 0;
            bool matched = key_down && !super_down &&
                           ctrl_down == need_ctrl &&
                           shift_down == need_shift &&
                           alt_down == need_alt;
            if (matched && !was_down) {
                pthread_mutex_lock(&g_hotkey_mutex);
                LRLinuxHotkeyCb cb = g_hotkey_cb;
                void *ctx = g_hotkey_ctx;
                pthread_mutex_unlock(&g_hotkey_mutex);
                if (cb) {
                    cb(ctx);
                }
            }
            was_down = matched;
            (void)poll(NULL, 0, 50);
        }
    }

    if (!grab_failed) {
        for (int i = 0; i < 4; i++) {
            XUngrabKey(dpy, (int)kc, base_mask | lock_variants[i], root);
        }
    }
    XSync(dpy, False);
    XCloseDisplay(dpy);
    return NULL;
}

void lr_linux_hotkey_configure(const char *display_label) {
    const char *src = (display_label && display_label[0]) ? display_label : "Ctrl + Shift + Alt + Esc";
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    snprintf(lr_linux_priv_hotkey_label, sizeof(lr_linux_priv_hotkey_label), "%s", src);
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    __atomic_add_fetch(&lr_linux_priv_label_gen, 1, __ATOMIC_SEQ_CST);
}

bool lr_linux_hotkey_start(const char *logical_key, uint32_t mod_bits, LRLinuxHotkeyCb cb, void *ctx) {
    lr_linux_hotkey_stop();
    if (!logical_key || !logical_key[0] || mod_bits == 0 || !cb) {
        return false;
    }
    pthread_mutex_lock(&g_hotkey_mutex);
    snprintf(g_hotkey_key, sizeof(g_hotkey_key), "%s", logical_key);
    g_hotkey_mod_bits = mod_bits;
    g_hotkey_cb = cb;
    g_hotkey_ctx = ctx;
    g_hotkey_should_stop = false;
    g_hotkey_thread_running = true;
    int rc = pthread_create(&g_hotkey_thread, NULL, hotkey_thread_fn, NULL);
    if (rc != 0) {
        g_hotkey_thread_running = false;
        g_hotkey_cb = NULL;
        g_hotkey_ctx = NULL;
        pthread_mutex_unlock(&g_hotkey_mutex);
        return false;
    }
    pthread_mutex_unlock(&g_hotkey_mutex);
    return true;
}

void lr_linux_hotkey_stop(void) {
    bool join_thread = false;
    pthread_t th;

    pthread_mutex_lock(&g_hotkey_mutex);
    g_hotkey_should_stop = true;
    g_hotkey_cb = NULL;
    g_hotkey_ctx = NULL;
    if (g_hotkey_thread_running) {
        g_hotkey_thread_running = false;
        th = g_hotkey_thread;
        join_thread = true;
    }
    pthread_mutex_unlock(&g_hotkey_mutex);

    if (join_thread) {
        pthread_join(th, NULL);
    }
}

// ============================================================================
// System Tray (AppIndicator3 via dlopen, with X11 GtkStatusIcon fallback)
// ============================================================================

typedef struct {
    bool loaded;
    bool has_gtk;
    bool has_appindicator;
    // libgtk-3
    int (*gtk_init_check)(int *argc, char ***argv);
    void (*gtk_main)(void);
    void (*gtk_main_quit)(void);
    void *(*gtk_menu_new)(void);
    void *(*gtk_menu_item_new_with_label)(const char *label);
    void (*gtk_menu_item_set_label)(void *item, const char *label);
    void *(*gtk_separator_menu_item_new)(void);
    void (*gtk_menu_shell_append)(void *menu_shell, void *child);
    void (*gtk_widget_show_all)(void *widget);
    void (*gtk_widget_destroy)(void *widget);
    void (*gtk_menu_popup_at_pointer)(void *menu, const void *trigger_event);
    void (*gtk_menu_popup)(void *menu, void *pshell, void *pitem, void *func, void *data, unsigned int button, unsigned int time);
    void *(*gtk_status_icon_new_from_file)(const char *filename);
    void (*gtk_status_icon_set_tooltip_text)(void *icon, const char *text);
    void (*gtk_status_icon_set_visible)(void *icon, int visible);
    // libglib-2.0
    unsigned int (*g_idle_add)(int (*fn)(void *data), void *data);
    int (*g_source_remove)(unsigned int tag);
    // libgobject-2.0
    unsigned long (*g_signal_connect_data)(void *instance, const char *detailed_signal, void (*c_handler)(void), void *data, void (*destroy_data)(void), int connect_flags);
    void (*g_object_unref)(void *obj);
    // libayatana-appindicator3 / libappindicator3
    void *(*app_indicator_new)(const char *id, const char *icon_name, int category);
    void (*app_indicator_set_status)(void *self, int status);
    void (*app_indicator_set_title)(void *self, const char *title);
    void (*app_indicator_set_icon_theme_path)(void *self, const char *icon_theme_path);
    void (*app_indicator_set_menu)(void *self, void *menu);
} LRLinuxTrayLibs;

static pthread_once_t g_tray_libs_once = PTHREAD_ONCE_INIT;
static LRLinuxTrayLibs g_tray_libs;

static void load_tray_libs_once(void) {
    memset(&g_tray_libs, 0, sizeof(g_tray_libs));
    void *h_gtk = dlopen("libgtk-3.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_glib = dlopen("libglib-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_gobj = dlopen("libgobject-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (!h_gtk || !h_glib || !h_gobj) {
        g_tray_libs.loaded = true;
        return;
    }

    g_tray_libs.gtk_init_check = dlsym(h_gtk, "gtk_init_check");
    g_tray_libs.gtk_main = dlsym(h_gtk, "gtk_main");
    g_tray_libs.gtk_main_quit = dlsym(h_gtk, "gtk_main_quit");
    g_tray_libs.gtk_menu_new = dlsym(h_gtk, "gtk_menu_new");
    g_tray_libs.gtk_menu_item_new_with_label = dlsym(h_gtk, "gtk_menu_item_new_with_label");
    g_tray_libs.gtk_menu_item_set_label = dlsym(h_gtk, "gtk_menu_item_set_label");
    g_tray_libs.gtk_separator_menu_item_new = dlsym(h_gtk, "gtk_separator_menu_item_new");
    g_tray_libs.gtk_menu_shell_append = dlsym(h_gtk, "gtk_menu_shell_append");
    g_tray_libs.gtk_widget_show_all = dlsym(h_gtk, "gtk_widget_show_all");
    g_tray_libs.gtk_widget_destroy = dlsym(h_gtk, "gtk_widget_destroy");
    g_tray_libs.gtk_menu_popup_at_pointer = dlsym(h_gtk, "gtk_menu_popup_at_pointer");
    g_tray_libs.gtk_menu_popup = dlsym(h_gtk, "gtk_menu_popup");
    g_tray_libs.gtk_status_icon_new_from_file = dlsym(h_gtk, "gtk_status_icon_new_from_file");
    g_tray_libs.gtk_status_icon_set_tooltip_text = dlsym(h_gtk, "gtk_status_icon_set_tooltip_text");
    g_tray_libs.gtk_status_icon_set_visible = dlsym(h_gtk, "gtk_status_icon_set_visible");

    g_tray_libs.g_idle_add = dlsym(h_glib, "g_idle_add");
    g_tray_libs.g_source_remove = dlsym(h_glib, "g_source_remove");
    g_tray_libs.g_signal_connect_data = dlsym(h_gobj, "g_signal_connect_data");
    g_tray_libs.g_object_unref = dlsym(h_gobj, "g_object_unref");

    g_tray_libs.has_gtk =
        g_tray_libs.gtk_init_check &&
        g_tray_libs.gtk_main &&
        g_tray_libs.gtk_main_quit &&
        g_tray_libs.gtk_menu_new &&
        g_tray_libs.gtk_menu_item_new_with_label &&
        g_tray_libs.gtk_menu_item_set_label &&
        g_tray_libs.gtk_separator_menu_item_new &&
        g_tray_libs.gtk_menu_shell_append &&
        g_tray_libs.gtk_widget_show_all &&
        g_tray_libs.gtk_widget_destroy &&
        g_tray_libs.g_idle_add &&
        g_tray_libs.g_signal_connect_data &&
        g_tray_libs.g_object_unref;

    void *h_ind = dlopen("libayatana-appindicator3.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (!h_ind) {
        h_ind = dlopen("libappindicator3.so.1", RTLD_LAZY | RTLD_LOCAL);
    }
    if (h_ind) {
        g_tray_libs.app_indicator_new = dlsym(h_ind, "app_indicator_new");
        g_tray_libs.app_indicator_set_status = dlsym(h_ind, "app_indicator_set_status");
        g_tray_libs.app_indicator_set_title = dlsym(h_ind, "app_indicator_set_title");
        g_tray_libs.app_indicator_set_icon_theme_path = dlsym(h_ind, "app_indicator_set_icon_theme_path");
        g_tray_libs.app_indicator_set_menu = dlsym(h_ind, "app_indicator_set_menu");
        g_tray_libs.has_appindicator =
            g_tray_libs.app_indicator_new &&
            g_tray_libs.app_indicator_set_status &&
            g_tray_libs.app_indicator_set_menu;
    }
    g_tray_libs.loaded = true;
}

static bool x11_has_system_tray_owner(void) {
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) return false;
    int screen = DefaultScreen(dpy);
    char atom_name[64];
    snprintf(atom_name, sizeof(atom_name), "_NET_SYSTEM_TRAY_S%d", screen);
    Atom sel = XInternAtom(dpy, atom_name, True);
    bool has_owner = (sel != None && XGetSelectionOwner(dpy, sel) != None);
    XCloseDisplay(dpy);
    return has_owner;
}

static bool write_tray_icon_file(
    const uint8_t *icon_png,
    size_t icon_len,
    char *out_dir,
    size_t out_dir_cap,
    bool *out_owns_dir,
    char *out_path,
    size_t out_cap
) {
    if (!icon_png || icon_len == 0 || !out_dir || out_dir_cap == 0 || !out_path || out_cap == 0) {
        return false;
    }
    if (out_owns_dir) *out_owns_dir = false;
    const char *runtime_dir = getenv("XDG_RUNTIME_DIR");
    if (runtime_dir && runtime_dir[0]) {
        snprintf(out_dir, out_dir_cap, "%s", runtime_dir);
    } else {
        char tmpl[64];
        snprintf(tmpl, sizeof(tmpl), "/tmp/lanremote-tray-XXXXXX");
        char *created = mkdtemp(tmpl);
        if (!created) {
            return false;
        }
        snprintf(out_dir, out_dir_cap, "%s", created);
        if (out_owns_dir) *out_owns_dir = true;
    }
    snprintf(out_path, out_cap, "%s/lanremote-tray-icon.png", out_dir);
    int fd = open(out_path, O_WRONLY | O_CREAT | O_TRUNC | O_NOFOLLOW | O_CLOEXEC, 0600);
    if (fd < 0) {
        if (out_owns_dir && *out_owns_dir) {
            rmdir(out_dir);
            *out_owns_dir = false;
        }
        return false;
    }
    FILE *fp = fdopen(fd, "wb");
    if (!fp) {
        close(fd);
        unlink(out_path);
        if (out_owns_dir && *out_owns_dir) {
            rmdir(out_dir);
            *out_owns_dir = false;
        }
        return false;
    }
    size_t written = fwrite(icon_png, 1, icon_len, fp);
    fclose(fp);
    if (written != icon_len) {
        unlink(out_path);
        if (out_owns_dir && *out_owns_dir) {
            rmdir(out_dir);
            *out_owns_dir = false;
        }
        return false;
    }
    return true;
}

struct LRLinuxTrayHandle {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    pthread_t thread;
    bool ready;
    bool init_ok;
    bool destroyed;
    bool self_destroy;
    bool labels_dirty;
    bool owns_icon_dir;
    unsigned int label_idle_id;
    char icon_dir[512];
    char icon_path[512];
    char tooltip[256];
    char show_label[256];
    char quit_label[256];
    LRLinuxTrayEventCb cb;
    void *ctx;
    void *indicator;
    void *status_icon;
    void *menu;
    void *show_item;
    void *quit_item;
};

static void tray_emit(LRLinuxTrayHandle *h, int32_t event_kind) {
    LRLinuxTrayEventCb cb = NULL;
    void *ctx = NULL;
    pthread_mutex_lock(&h->mu);
    if (!h->destroyed) {
        cb = h->cb;
        ctx = h->ctx;
    }
    pthread_mutex_unlock(&h->mu);
    if (cb) {
        cb(ctx, event_kind);
    }
}

static void on_tray_show_activate(void *menuitem, void *data) {
    (void)menuitem;
    if (data) tray_emit((LRLinuxTrayHandle *)data, 0);
}

static void on_tray_quit_activate(void *menuitem, void *data) {
    (void)menuitem;
    if (data) tray_emit((LRLinuxTrayHandle *)data, 1);
}

static void on_tray_status_popup(void *icon, unsigned int button, unsigned int activate_time, void *data) {
    (void)icon;
    LRLinuxTrayHandle *h = (LRLinuxTrayHandle *)data;
    if (!h || !h->menu) return;
    if (g_tray_libs.gtk_menu_popup_at_pointer) {
        g_tray_libs.gtk_menu_popup_at_pointer(h->menu, NULL);
    } else if (g_tray_libs.gtk_menu_popup) {
        g_tray_libs.gtk_menu_popup(h->menu, NULL, NULL, NULL, NULL, button, activate_time);
    }
}

static int tray_idle_update_labels(void *data) {
    LRLinuxTrayHandle *h = (LRLinuxTrayHandle *)data;
    char tip[256], show[256], quit[256];
    bool do_update = false;
    pthread_mutex_lock(&h->mu);
    h->label_idle_id = 0;
    if (!h->destroyed && h->labels_dirty) {
        snprintf(tip, sizeof(tip), "%s", h->tooltip);
        snprintf(show, sizeof(show), "%s", h->show_label);
        snprintf(quit, sizeof(quit), "%s", h->quit_label);
        h->labels_dirty = false;
        do_update = true;
    }
    pthread_mutex_unlock(&h->mu);

    if (do_update) {
        if (h->show_item) g_tray_libs.gtk_menu_item_set_label(h->show_item, show);
        if (h->quit_item) g_tray_libs.gtk_menu_item_set_label(h->quit_item, quit);
        if (h->indicator && g_tray_libs.app_indicator_set_title) {
            g_tray_libs.app_indicator_set_title(h->indicator, tip);
        }
        if (h->status_icon && g_tray_libs.gtk_status_icon_set_tooltip_text) {
            g_tray_libs.gtk_status_icon_set_tooltip_text(h->status_icon, tip);
        }
    }
    return 0; // G_SOURCE_REMOVE
}

static int tray_idle_destroy(void *data) {
    LRLinuxTrayHandle *h = (LRLinuxTrayHandle *)data;
    unsigned int pending_label_id = 0;
    pthread_mutex_lock(&h->mu);
    pending_label_id = h->label_idle_id;
    h->label_idle_id = 0;
    pthread_mutex_unlock(&h->mu);
    if (pending_label_id != 0 && g_tray_libs.g_source_remove) {
        g_tray_libs.g_source_remove(pending_label_id);
    }
    if (h->indicator) {
        g_tray_libs.app_indicator_set_status(h->indicator, 0); // APP_INDICATOR_STATUS_PASSIVE
        g_tray_libs.g_object_unref(h->indicator);
        h->indicator = NULL;
    }
    if (h->status_icon) {
        if (g_tray_libs.gtk_status_icon_set_visible) {
            g_tray_libs.gtk_status_icon_set_visible(h->status_icon, 0);
        }
        g_tray_libs.g_object_unref(h->status_icon);
        h->status_icon = NULL;
    }
    if (h->menu) {
        g_tray_libs.gtk_widget_destroy(h->menu);
        h->menu = NULL;
        h->show_item = NULL;
        h->quit_item = NULL;
    }
    g_tray_libs.gtk_main_quit();
    return 0; // G_SOURCE_REMOVE
}

static void *linux_tray_thread_fn(void *arg) {
    LRLinuxTrayHandle *h = (LRLinuxTrayHandle *)arg;
    lr_linux_ensure_runtime_env();

    bool ok = false;
    if (g_tray_libs.has_gtk && g_tray_libs.gtk_init_check(NULL, NULL)) {
        void *menu = g_tray_libs.gtk_menu_new();
        void *show_item = g_tray_libs.gtk_menu_item_new_with_label(h->show_label);
        void *sep = g_tray_libs.gtk_separator_menu_item_new();
        void *quit_item = g_tray_libs.gtk_menu_item_new_with_label(h->quit_label);
        g_tray_libs.g_signal_connect_data(show_item, "activate", (void (*)(void))on_tray_show_activate, h, NULL, 0);
        g_tray_libs.g_signal_connect_data(quit_item, "activate", (void (*)(void))on_tray_quit_activate, h, NULL, 0);
        g_tray_libs.gtk_menu_shell_append(menu, show_item);
        g_tray_libs.gtk_menu_shell_append(menu, sep);
        g_tray_libs.gtk_menu_shell_append(menu, quit_item);
        g_tray_libs.gtk_widget_show_all(menu);

        if (g_tray_libs.has_appindicator) {
            bool use_theme_path = g_tray_libs.app_indicator_set_icon_theme_path && h->icon_dir[0];
            const char *icon_name = use_theme_path ? "lanremote-tray-icon" : h->icon_path;
            void *ind = g_tray_libs.app_indicator_new("lanremote", icon_name, 0);
            if (ind) {
                if (use_theme_path) {
                    g_tray_libs.app_indicator_set_icon_theme_path(ind, h->icon_dir);
                }
                if (g_tray_libs.app_indicator_set_title) {
                    g_tray_libs.app_indicator_set_title(ind, h->tooltip);
                }
                g_tray_libs.app_indicator_set_menu(ind, menu);
                g_tray_libs.app_indicator_set_status(ind, 1); // APP_INDICATOR_STATUS_ACTIVE
                h->indicator = ind;
                h->menu = menu;
                h->show_item = show_item;
                h->quit_item = quit_item;
                ok = true;
            }
        }

        // Only use deprecated GtkStatusIcon when an X11 system tray owner exists so GNOME
        // without AppIndicator never hides the window with no visible icon.
        if (!ok && g_tray_libs.gtk_status_icon_new_from_file && x11_has_system_tray_owner()) {
            void *icon = g_tray_libs.gtk_status_icon_new_from_file(h->icon_path);
            if (icon) {
                if (g_tray_libs.gtk_status_icon_set_tooltip_text) {
                    g_tray_libs.gtk_status_icon_set_tooltip_text(icon, h->tooltip);
                }
                g_tray_libs.g_signal_connect_data(icon, "activate", (void (*)(void))on_tray_show_activate, h, NULL, 0);
                g_tray_libs.g_signal_connect_data(icon, "popup-menu", (void (*)(void))on_tray_status_popup, h, NULL, 0);
                if (g_tray_libs.gtk_status_icon_set_visible) {
                    g_tray_libs.gtk_status_icon_set_visible(icon, 1);
                }
                h->status_icon = icon;
                h->menu = menu;
                h->show_item = show_item;
                h->quit_item = quit_item;
                ok = true;
            }
        }

        if (!ok) {
            g_tray_libs.gtk_widget_destroy(menu);
        }
    }

    pthread_mutex_lock(&h->mu);
    h->ready = true;
    h->init_ok = ok;
    pthread_cond_signal(&h->cv);
    pthread_mutex_unlock(&h->mu);

    if (ok) {
        g_tray_libs.gtk_main();
    }
    pthread_mutex_lock(&h->mu);
    bool do_free = h->self_destroy;
    pthread_mutex_unlock(&h->mu);
    if (do_free) {
        if (h->icon_path[0] && h->icon_path[0] == '/') unlink(h->icon_path);
        if (h->owns_icon_dir && h->icon_dir[0]) rmdir(h->icon_dir);
        pthread_cond_destroy(&h->cv);
        pthread_mutex_destroy(&h->mu);
        free(h);
    }
    return NULL;
}

LRLinuxTrayHandle *lr_linux_tray_create(
    const uint8_t *icon_png,
    size_t icon_len,
    const char *tooltip,
    const char *show_label,
    const char *quit_label,
    LRLinuxTrayEventCb cb,
    void *ctx
) {
    pthread_once(&g_tray_libs_once, load_tray_libs_once);
    if (!g_tray_libs.has_gtk) return NULL;
    if (!g_tray_libs.has_appindicator && !x11_has_system_tray_owner()) return NULL;

    LRLinuxTrayHandle *h = (LRLinuxTrayHandle *)calloc(1, sizeof(LRLinuxTrayHandle));
    if (!h) return NULL;
    pthread_mutex_init(&h->mu, NULL);
    pthread_cond_init(&h->cv, NULL);
    h->cb = cb;
    h->ctx = ctx;
    snprintf(h->tooltip, sizeof(h->tooltip), "%s", tooltip ? tooltip : "LANRemote");
    snprintf(h->show_label, sizeof(h->show_label), "%s", show_label ? show_label : "Show Window");
    snprintf(h->quit_label, sizeof(h->quit_label), "%s", quit_label ? quit_label : "Quit");
    if (!write_tray_icon_file(icon_png, icon_len, h->icon_dir, sizeof(h->icon_dir), &h->owns_icon_dir, h->icon_path, sizeof(h->icon_path))) {
        h->icon_dir[0] = '\0';
        h->owns_icon_dir = false;
        snprintf(h->icon_path, sizeof(h->icon_path), "lanremote");
    }

    if (pthread_create(&h->thread, NULL, linux_tray_thread_fn, h) != 0) {
        if (h->icon_path[0] && h->icon_path[0] == '/') unlink(h->icon_path);
        if (h->owns_icon_dir && h->icon_dir[0]) rmdir(h->icon_dir);
        pthread_cond_destroy(&h->cv);
        pthread_mutex_destroy(&h->mu);
        free(h);
        return NULL;
    }

    pthread_mutex_lock(&h->mu);
    while (!h->ready) {
        pthread_cond_wait(&h->cv, &h->mu);
    }
    bool ok = h->init_ok;
    pthread_mutex_unlock(&h->mu);

    if (!ok) {
        pthread_join(h->thread, NULL);
        if (h->icon_path[0] && h->icon_path[0] == '/') unlink(h->icon_path);
        if (h->owns_icon_dir && h->icon_dir[0]) rmdir(h->icon_dir);
        pthread_cond_destroy(&h->cv);
        pthread_mutex_destroy(&h->mu);
        free(h);
        return NULL;
    }
    return h;
}

void lr_linux_tray_set_labels(
    LRLinuxTrayHandle *handle,
    const char *tooltip,
    const char *show_label,
    const char *quit_label
) {
    if (!handle) return;
    pthread_mutex_lock(&handle->mu);
    if (!handle->destroyed) {
        if (tooltip) snprintf(handle->tooltip, sizeof(handle->tooltip), "%s", tooltip);
        if (show_label) snprintf(handle->show_label, sizeof(handle->show_label), "%s", show_label);
        if (quit_label) snprintf(handle->quit_label, sizeof(handle->quit_label), "%s", quit_label);
        handle->labels_dirty = true;
        if (handle->label_idle_id == 0 && g_tray_libs.g_idle_add) {
            handle->label_idle_id = g_tray_libs.g_idle_add(tray_idle_update_labels, handle);
        }
    }
    pthread_mutex_unlock(&handle->mu);
}

void lr_linux_tray_destroy(LRLinuxTrayHandle *handle) {
    if (!handle) return;
    bool is_self = pthread_equal(pthread_self(), handle->thread) != 0;
    pthread_mutex_lock(&handle->mu);
    handle->destroyed = true;
    handle->cb = NULL;
    handle->ctx = NULL;
    if (is_self) {
        handle->self_destroy = true;
    }
    pthread_mutex_unlock(&handle->mu);

    // Pending label idle sources are removed inside tray_idle_destroy on the GTK thread.
    if (g_tray_libs.g_idle_add) {
        g_tray_libs.g_idle_add(tray_idle_destroy, handle);
    }
    if (is_self) {
        pthread_detach(handle->thread);
        return;
    }
    pthread_join(handle->thread, NULL);
    if (handle->icon_path[0] && handle->icon_path[0] == '/') unlink(handle->icon_path);
    if (handle->owns_icon_dir && handle->icon_dir[0]) rmdir(handle->icon_dir);
    pthread_cond_destroy(&handle->cv);
    pthread_mutex_destroy(&handle->mu);
    free(handle);
}

