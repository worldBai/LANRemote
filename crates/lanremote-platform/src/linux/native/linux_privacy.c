#define _GNU_SOURCE
#include "linux_internal.h"

static pthread_mutex_t g_privacy_op_mutex = PTHREAD_MUTEX_INITIALIZER;
pthread_mutex_t lr_linux_priv_privacy_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t g_curtain_ready_cond = PTHREAD_COND_INITIALIZER;
static bool g_curtain_ready = false;
static bool g_curtain_init_ok = false;
static bool g_curtain_thread_running = false;
static bool g_curtain_should_stop = false;
static pthread_t g_curtain_thread;
static LRLinuxPrivacyStatus g_privacy_status = {false, false, false, false};
static volatile int32_t g_privacy_display_mode = 0; // 0 = Hint, 1 = FullBlack
static uint32_t g_privacy_last_display_id = 0;
static bool g_privacy_last_block_local = false;
static int g_saved_gnome_brightness = -1;
static RRCrtc g_privacy_crtc = None;
static XRRCrtcGamma *g_saved_gamma = NULL;
static bool g_gamma_watchdog_running = false;
static bool g_gamma_watchdog_should_stop = false;
static pthread_t g_gamma_watchdog_thread;

volatile Window lr_linux_priv_curtain_win = None;
volatile uint64_t lr_linux_priv_last_remote_click_us = 0;
volatile uint64_t lr_linux_priv_label_gen = 0;
char lr_linux_priv_hotkey_label[96] = "Ctrl + Shift + Alt + Esc";
volatile int lr_linux_priv_curtain_gx = 0, lr_linux_priv_curtain_gy = 0;
static int g_curtain_gw = 0, g_curtain_gh = 0;
volatile int lr_linux_priv_curtain_btn_gx = 0, lr_linux_priv_curtain_btn_gy = 0;
volatile int lr_linux_priv_curtain_btn_w = 196, lr_linux_priv_curtain_btn_h = 46;
static LRLinuxHotkeyCb g_privacy_emergency_cb = NULL;
static void *g_privacy_emergency_ctx = NULL;

typedef struct {
    LRLinuxHotkeyCb cb;
    void *ctx;
} LREmergencyExitArgs;

static void *emergency_exit_worker_fn(void *arg) {
    LREmergencyExitArgs *ea = (LREmergencyExitArgs *)arg;
    LRLinuxHotkeyCb cb = ea ? ea->cb : NULL;
    void *ctx = ea ? ea->ctx : NULL;
    free(ea);
    lr_linux_privacy_disable();
    if (cb) {
        cb(ctx);
    }
    return NULL;
}

static void trigger_linux_emergency_exit_async(void) {
    LRLinuxHotkeyCb cb = NULL;
    void *ctx = NULL;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    cb = g_privacy_emergency_cb;
    ctx = g_privacy_emergency_ctx;
    g_privacy_emergency_cb = NULL;
    g_privacy_emergency_ctx = NULL;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    LREmergencyExitArgs *ea = (LREmergencyExitArgs *)calloc(1, sizeof(LREmergencyExitArgs));
    if (!ea) return;
    ea->cb = cb;
    ea->ctx = ctx;

    pthread_attr_t attr;
    pthread_attr_init(&attr);
    pthread_attr_setdetachstate(&attr, PTHREAD_CREATE_DETACHED);
    pthread_t th;
    if (pthread_create(&th, &attr, emergency_exit_worker_fn, ea) != 0) {
        free(ea);
    }
    pthread_attr_destroy(&attr);
}

static void cairo_rounded_rect(void *cr, double x, double y, double w, double h, double r) {
    const double pi = 3.14159265358979323846;
    if (r > w / 2.0) r = w / 2.0;
    if (r > h / 2.0) r = h / 2.0;
    lr_linux_priv_libs.cairo_new_sub_path(cr);
    lr_linux_priv_libs.cairo_arc(cr, x + w - r, y + r, r, -pi / 2.0, 0.0);
    lr_linux_priv_libs.cairo_arc(cr, x + w - r, y + h - r, r, 0.0, pi / 2.0);
    lr_linux_priv_libs.cairo_arc(cr, x + r, y + h - r, r, pi / 2.0, pi);
    lr_linux_priv_libs.cairo_arc(cr, x + r, y + r, r, pi, 3.0 * pi / 2.0);
    lr_linux_priv_libs.cairo_close_path(cr);
}

static void draw_centered_pango(
    void *cr,
    const char *text,
    const char *font_desc_str,
    double center_x,
    double top_y,
    double box_h,
    double r, double g, double b
) {
    void *layout = lr_linux_priv_libs.pango_cairo_create_layout(cr);
    if (!layout) return;
    void *desc = lr_linux_priv_libs.pango_font_description_from_string(font_desc_str);
    if (desc) {
        lr_linux_priv_libs.pango_layout_set_font_description(layout, desc);
    }
    lr_linux_priv_libs.pango_layout_set_text(layout, text, -1);
    int tw = 0, th = 0;
    lr_linux_priv_libs.pango_layout_get_pixel_size(layout, &tw, &th);
    double x = center_x - (double)tw / 2.0;
    double y = (box_h > 0.0) ? (top_y + (box_h - (double)th) / 2.0) : top_y;
    lr_linux_priv_libs.cairo_set_source_rgb(cr, r, g, b);
    lr_linux_priv_libs.cairo_move_to(cr, x, y);
    lr_linux_priv_libs.pango_cairo_show_layout(cr, layout);
    if (desc) {
        lr_linux_priv_libs.pango_font_description_free(desc);
    }
    lr_linux_priv_libs.g_object_unref(layout);
}

static bool is_compositor_active(Display *dpy) {
    char cm_name[32];
    snprintf(cm_name, sizeof(cm_name), "_NET_WM_CM_S%d", DefaultScreen(dpy));
    Atom cm_atom = XInternAtom(dpy, cm_name, True);
    if (cm_atom == None) return false;
    return XGetSelectionOwner(dpy, cm_atom) != None;
}

static bool is_window_topmost(Display *dpy, Window root, Window win) {
    Window r_ret = None, p_ret = None;
    Window *children = NULL;
    unsigned int nchildren = 0;
    if (!XQueryTree(dpy, root, &r_ret, &p_ret, &children, &nchildren)) {
        return false;
    }
    bool top = (nchildren > 0 && children && children[nchildren - 1] == win);
    if (children) XFree(children);
    return top;
}

static void draw_linux_curtain(Display *dpy, Window win, int w, int h, bool hovered, const char *hotkey_label) {
    int32_t mode = __atomic_load_n(&g_privacy_display_mode, __ATOMIC_SEQ_CST);
    int screen = DefaultScreen(dpy);
    int depth = DefaultDepth(dpy, screen);

    // Double-buffer into an offscreen Pixmap so Xorg never flashes a blank frame during redraws.
    lr_linux_priv_x11_last_error = 0;
    Pixmap buf_pm = XCreatePixmap(dpy, win, (unsigned)w, (unsigned)h, (unsigned)depth);
    if (!buf_pm || lr_linux_priv_x11_last_error != 0) buf_pm = 0;
    Drawable target = buf_pm ? (Drawable)buf_pm : (Drawable)win;

    if (mode == 1) {
        // FullBlack fallback curtain: pure black, no card/text/button.
        GC gc = XCreateGC(dpy, target, 0, NULL);
        XSetForeground(dpy, gc, 0x000000);
        XFillRectangle(dpy, target, gc, 0, 0, (unsigned)w, (unsigned)h);
        if (buf_pm) {
            XCopyArea(dpy, buf_pm, win, gc, 0, 0, (unsigned)w, (unsigned)h, 0, 0);
            XFreePixmap(dpy, buf_pm);
        }
        XFreeGC(dpy, gc);
        XFlush(dpy);
        return;
    }
    lr_linux_priv_ensure_priv_libs();
    const double card_w = 460.0;
    const double card_h = 250.0;
    const double card_x = ((double)w - card_w) / 2.0;
    const double card_y = ((double)h - card_h) / 2.0;
    const double cx = (double)w / 2.0;
    const double btn_w = 196.0;
    const double btn_h = 46.0;
    const double btn_x = cx - btn_w / 2.0;
    const double btn_y = card_y + card_h - 26.0 - btn_h;

    if (!lr_linux_priv_libs.has_cairo_pango) {
        GC gc = XCreateGC(dpy, target, 0, NULL);
        XSetForeground(dpy, gc, 0x0B0E14);
        XFillRectangle(dpy, target, gc, 0, 0, (unsigned)w, (unsigned)h);
        XSetForeground(dpy, gc, 0x151A24);
        XFillRectangle(dpy, target, gc, (int)card_x, (int)card_y, (unsigned)card_w, (unsigned)card_h);
        XSetForeground(dpy, gc, 0x334155);
        XDrawRectangle(dpy, target, gc, (int)card_x, (int)card_y, (unsigned)card_w, (unsigned)card_h);
        XSetForeground(dpy, gc, hovered ? 0xF87171 : 0xEF4444);
        XFillRectangle(dpy, target, gc, (int)btn_x, (int)btn_y, (unsigned)btn_w, (unsigned)btn_h);
        XSetForeground(dpy, gc, 0xFFFFFF);
        const char *msg = "Remote Control Active - Privacy Blackout";
        const char *btn_msg = "Exit Control";
        XDrawString(dpy, target, gc, (int)(cx - 120), (int)(card_y + 72), msg, (int)strlen(msg));
        XDrawString(dpy, target, gc, (int)(cx - 36), (int)(btn_y + 28), btn_msg, (int)strlen(btn_msg));
        if (buf_pm) {
            XCopyArea(dpy, buf_pm, win, gc, 0, 0, (unsigned)w, (unsigned)h, 0, 0);
            XFreePixmap(dpy, buf_pm);
        }
        XFreeGC(dpy, gc);
        XFlush(dpy);
        return;
    }

    Visual *vis = DefaultVisual(dpy, screen);
    void *surface = lr_linux_priv_libs.cairo_xlib_surface_create(dpy, target, vis, w, h);
    void *cr = surface ? lr_linux_priv_libs.cairo_create(surface) : NULL;
    if (!cr) {
        if (surface) lr_linux_priv_libs.cairo_surface_destroy(surface);
        if (buf_pm) XFreePixmap(dpy, buf_pm);
        return;
    }

    // Full-screen opaque backdrop: #0B0E14
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.043, 0.055, 0.078);
    lr_linux_priv_libs.cairo_paint(cr);

    // Centered floating card: 460 x 250, radius 18, fill #151A24, 1px border #334155
    cairo_rounded_rect(cr, card_x, card_y, card_w, card_h, 18.0);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.082, 0.102, 0.141);
    lr_linux_priv_libs.cairo_fill_preserve(cr);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.200, 0.255, 0.333);
    lr_linux_priv_libs.cairo_set_line_width(cr, 1.0);
    lr_linux_priv_libs.cairo_stroke(cr);

    // Amber status dot: 10 x 10, #F59E0B
    const double pi = 3.14159265358979323846;
    lr_linux_priv_libs.cairo_new_sub_path(cr);
    lr_linux_priv_libs.cairo_arc(cr, cx, card_y + 31.0, 5.0, 0.0, 2.0 * pi);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.961, 0.620, 0.043);
    lr_linux_priv_libs.cairo_fill(cr);

    // Title & subtitle
    draw_centered_pango(cr, "正在被远程控制", "Noto Sans CJK SC, Sans Bold 18", cx, card_y + 46.0, 34.0, 0.973, 0.980, 0.988);
    draw_centered_pango(cr, "隐私黑屏已开启 · 远端无法看到此遮罩", "Noto Sans CJK SC, Sans 10.5", cx, card_y + 86.0, 22.0, 0.796, 0.835, 0.882);

    // Dynamic shortcut pill: #1E293B, border #334155, text #E2E8F0
    char pill_text[160];
    snprintf(pill_text, sizeof(pill_text), "快捷键：%s", (hotkey_label && hotkey_label[0]) ? hotkey_label : "Ctrl + Shift + Alt + Esc");
    double pill_w = 360.0;
    double pill_h = 30.0;
    double pill_x = cx - pill_w / 2.0;
    double pill_y = card_y + 120.0;
    cairo_rounded_rect(cr, pill_x, pill_y, pill_w, pill_h, 8.0);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.118, 0.161, 0.231);
    lr_linux_priv_libs.cairo_fill_preserve(cr);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.200, 0.255, 0.333);
    lr_linux_priv_libs.cairo_set_line_width(cr, 1.0);
    lr_linux_priv_libs.cairo_stroke(cr);
    draw_centered_pango(cr, pill_text, "Noto Sans CJK SC, Sans Medium 9.5", cx, pill_y, pill_h, 0.886, 0.910, 0.941);

    // High-contrast red pill button: 196 x 46, radius 23, #EF4444 / hover #F87171, 1px #FCA5A5 border
    cairo_rounded_rect(cr, btn_x, btn_y, btn_w, btn_h, btn_h / 2.0);
    if (hovered) {
        lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.973, 0.443, 0.443);
    } else {
        lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.937, 0.267, 0.267);
    }
    lr_linux_priv_libs.cairo_fill_preserve(cr);
    lr_linux_priv_libs.cairo_set_source_rgb(cr, 0.988, 0.647, 0.647);
    lr_linux_priv_libs.cairo_set_line_width(cr, 1.0);
    lr_linux_priv_libs.cairo_stroke(cr);
    draw_centered_pango(cr, "退出被控", "Noto Sans CJK SC, Sans Bold 11.5", cx, btn_y, btn_h, 1.0, 1.0, 1.0);

    // Destroy Cairo context and surface first so all drawing flushes into buf_pm before blitting.
    lr_linux_priv_libs.cairo_destroy(cr);
    lr_linux_priv_libs.cairo_surface_destroy(surface);

    if (buf_pm) {
        GC gc = XCreateGC(dpy, win, 0, NULL);
        XCopyArea(dpy, buf_pm, win, gc, 0, 0, (unsigned)w, (unsigned)h, 0, 0);
        XFreeGC(dpy, gc);
        XFreePixmap(dpy, buf_pm);
    }
    XFlush(dpy);
}

static void *privacy_curtain_thread_fn(void *arg) {
    (void)arg;
    lr_linux_ensure_x11_env();
    lr_linux_priv_ensure_priv_libs();

    int gx = 0, gy = 0, gw = 0, gh = 0;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    gx = __atomic_load_n(&lr_linux_priv_curtain_gx, __ATOMIC_RELAXED);
    gy = __atomic_load_n(&lr_linux_priv_curtain_gy, __ATOMIC_RELAXED);
    gw = g_curtain_gw;
    gh = g_curtain_gh;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    Display *dpy = XOpenDisplay(NULL);
    if (!dpy || gw < 2 || gh < 2) {
        if (dpy) XCloseDisplay(dpy);
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        g_curtain_init_ok = false;
        g_curtain_ready = true;
        g_curtain_thread_running = false;
        pthread_cond_signal(&g_curtain_ready_cond);
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        return NULL;
    }

    Window root = DefaultRootWindow(dpy);
    // Only redirect subwindows when no compositing manager owns _NET_WM_CM_S<n>;
    // adding Automatic redirection alongside Mutter/Compiz/KWin causes flicker.
    if (lr_linux_priv_libs.has_comp_render && !is_compositor_active(dpy)) {
        lr_linux_priv_x11_last_error = 0;
        lr_linux_priv_libs.XCompositeRedirectSubwindows(dpy, root, LR_COMPOSITE_REDIRECT_AUTOMATIC);
        XSync(dpy, False);
    }

    int32_t curtain_mode = __atomic_load_n(&g_privacy_display_mode, __ATOMIC_SEQ_CST);
    XSetWindowAttributes swa;
    memset(&swa, 0, sizeof(swa));
    swa.override_redirect = True;
    swa.background_pixel = (curtain_mode == 1) ? 0x000000 : 0x0B0E14;
    swa.event_mask =
        ExposureMask |
        ButtonPressMask |
        ButtonReleaseMask |
        EnterWindowMask |
        LeaveWindowMask |
        PointerMotionMask |
        VisibilityChangeMask;

    Window win = XCreateWindow(
        dpy,
        root,
        gx, gy,
        (unsigned)gw, (unsigned)gh,
        0,
        CopyFromParent,
        InputOutput,
        CopyFromParent,
        CWOverrideRedirect | CWBackPixel | CWEventMask,
        &swa
    );
    if (!win) {
        XCloseDisplay(dpy);
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        g_curtain_init_ok = false;
        g_curtain_ready = true;
        pthread_cond_signal(&g_curtain_ready_cond);
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        return NULL;
    }

    int btn_w = 196;
    int btn_h = 46;
    int btn_local_x = (gw - btn_w) / 2;
    int btn_local_y = (gh - 250) / 2 + 250 - 26 - btn_h;
    __atomic_store_n(&lr_linux_priv_curtain_btn_gx, gx + btn_local_x, __ATOMIC_SEQ_CST);
    __atomic_store_n(&lr_linux_priv_curtain_btn_gy, gy + btn_local_y, __ATOMIC_SEQ_CST);
    __atomic_store_n(&lr_linux_priv_curtain_btn_w, btn_w, __ATOMIC_SEQ_CST);
    __atomic_store_n(&lr_linux_priv_curtain_btn_h, btn_h, __ATOMIC_SEQ_CST);

    // Only the "退出被控" button accepts input in Hint mode; FullBlack passes all events through.
    if (curtain_mode == 1) {
        __atomic_store_n(&lr_linux_priv_curtain_btn_w, 0, __ATOMIC_SEQ_CST);
        __atomic_store_n(&lr_linux_priv_curtain_btn_h, 0, __ATOMIC_SEQ_CST);
        XserverRegion empty = XFixesCreateRegion(dpy, NULL, 0);
        XFixesSetWindowShapeRegion(dpy, win, LR_SHAPE_INPUT, 0, 0, empty);
        XFixesDestroyRegion(dpy, empty);
    } else {
        XRectangle btn_rect;
        btn_rect.x = (short)btn_local_x;
        btn_rect.y = (short)btn_local_y;
        btn_rect.width = (unsigned short)btn_w;
        btn_rect.height = (unsigned short)btn_h;
        XserverRegion rgn = XFixesCreateRegion(dpy, &btn_rect, 1);
        XFixesSetWindowShapeRegion(dpy, win, LR_SHAPE_INPUT, 0, 0, rgn);
        XFixesDestroyRegion(dpy, rgn);
    }

    // Snapshot GNOME Shell chrome strips (top bar / dock) before mapping the curtain.
    if (curtain_mode == 0) {
        lr_linux_priv_capture_shell_chrome_snapshot(dpy, root, gx, gy, gw, gh);
    }

    // Forbid compositor bypass / fullscreen unredirection (prevents NVIDIA+Mutter flapping flicker).
    Atom bypass_atom = XInternAtom(dpy, "_NET_WM_BYPASS_COMPOSITOR", False);
    if (bypass_atom != None) {
        unsigned long bypass_val = 2;
        XChangeProperty(dpy, win, bypass_atom, XA_CARDINAL, 32, PropModeReplace,
                        (unsigned char *)&bypass_val, 1);
    }

    XStoreName(dpy, win, "LANRemote Privacy Curtain");
    XMapRaised(dpy, win);

    char label_buf[96];
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    snprintf(label_buf, sizeof(label_buf), "%s", lr_linux_priv_hotkey_label);
    uint64_t seen_label_gen = __atomic_load_n(&lr_linux_priv_label_gen, __ATOMIC_SEQ_CST);
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    draw_linux_curtain(dpy, win, gw, gh, false, label_buf);
    // Prevent Xorg from auto-clearing the window to CWBackPixel before future Expose redraws.
    XSetWindowBackgroundPixmap(dpy, win, None);
    XSync(dpy, False);

    __atomic_store_n(&lr_linux_priv_curtain_win, win, __ATOMIC_SEQ_CST);
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_curtain_init_ok = true;
    g_curtain_ready = true;
    pthread_cond_signal(&g_curtain_ready_cond);
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    int xfd = ConnectionNumber(dpy);
    bool hovered = false;
    uint64_t last_raise_us = lr_linux_priv_monotonic_us();
    uint64_t last_geom_check_us = last_raise_us;
    uint64_t seen_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);

    for (;;) {
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        bool stop = g_curtain_should_stop;
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        if (stop) break;

        uint64_t cur_gen = __atomic_load_n(&lr_linux_priv_label_gen, __ATOMIC_SEQ_CST);
        if (cur_gen != seen_label_gen) {
            seen_label_gen = cur_gen;
            pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
            snprintf(label_buf, sizeof(label_buf), "%s", lr_linux_priv_hotkey_label);
            pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
            draw_linux_curtain(dpy, win, gw, gh, hovered, label_buf);
        }

        bool need_redraw = false;
        while (XPending(dpy) > 0) {
            XEvent ev;
            XNextEvent(dpy, &ev);
            switch (ev.type) {
                case Expose:
                    if (ev.xexpose.count == 0) need_redraw = true;
                    break;
                case EnterNotify:
                case MotionNotify:
                    if (!hovered) {
                        hovered = true;
                        need_redraw = true;
                    }
                    break;
                case LeaveNotify:
                    if (hovered) {
                        hovered = false;
                        need_redraw = true;
                    }
                    break;
                case ButtonPress:
                    if (ev.xbutton.button == Button1) {
                        uint64_t now = lr_linux_priv_monotonic_us();
                        uint64_t last_remote = __atomic_load_n(&lr_linux_priv_last_remote_click_us, __ATOMIC_SEQ_CST);
                        if (now - last_remote > 50000ULL) {
                            trigger_linux_emergency_exit_async();
                        }
                    }
                    break;
                case VisibilityNotify:
                    if (ev.xvisibility.state != VisibilityUnobscured && !is_window_topmost(dpy, root, win)) {
                        XRaiseWindow(dpy, win);
                        XFlush(dpy);
                    }
                    break;
                default:
                    break;
            }
        }
        if (need_redraw) {
            draw_linux_curtain(dpy, win, gw, gh, hovered, label_buf);
        }

        uint64_t now_us = lr_linux_priv_monotonic_us();
        uint64_t cur_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);
        if (cur_geom_gen != seen_geom_gen || now_us - last_geom_check_us >= 500000ULL) {
            seen_geom_gen = cur_geom_gen;
            last_geom_check_us = now_us;
            uint32_t did = 0;
            pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
            did = g_privacy_last_display_id;
            pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
            int nx = 0, ny = 0, nw = 0, nh = 0;
            if (!lr_linux_priv_get_output_geometry(dpy, did, &nx, &ny, &nw, &nh, NULL) || nw < 2 || nh < 2) {
                int scr = DefaultScreen(dpy);
                nx = 0;
                ny = 0;
                nw = DisplayWidth(dpy, scr);
                nh = DisplayHeight(dpy, scr);
            }
            if (nw >= 2 && nh >= 2 && (nx != gx || ny != gy || nw != gw || nh != gh)) {
                gx = nx;
                gy = ny;
                gw = nw;
                gh = nh;
                __atomic_store_n(&lr_linux_priv_curtain_gx, gx, __ATOMIC_SEQ_CST);
                __atomic_store_n(&lr_linux_priv_curtain_gy, gy, __ATOMIC_SEQ_CST);
                XMoveResizeWindow(dpy, win, gx, gy, (unsigned)gw, (unsigned)gh);
                if (curtain_mode == 0) {
                    int nbtn_x = (gw - btn_w) / 2;
                    int nbtn_y = (gh - 250) / 2 + 250 - 26 - btn_h;
                    __atomic_store_n(&lr_linux_priv_curtain_btn_gx, gx + nbtn_x, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&lr_linux_priv_curtain_btn_gy, gy + nbtn_y, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&lr_linux_priv_curtain_btn_w, btn_w, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&lr_linux_priv_curtain_btn_h, btn_h, __ATOMIC_SEQ_CST);
                    XRectangle nbtn_rect;
                    nbtn_rect.x = (short)nbtn_x;
                    nbtn_rect.y = (short)nbtn_y;
                    nbtn_rect.width = (unsigned short)btn_w;
                    nbtn_rect.height = (unsigned short)btn_h;
                    XserverRegion nrgn = XFixesCreateRegion(dpy, &nbtn_rect, 1);
                    XFixesSetWindowShapeRegion(dpy, win, LR_SHAPE_INPUT, 0, 0, nrgn);
                    XFixesDestroyRegion(dpy, nrgn);
                }
                draw_linux_curtain(dpy, win, gw, gh, hovered, label_buf);
                XSync(dpy, False);
            }
        }
        if (now_us - last_raise_us >= 500000ULL) {
            last_raise_us = now_us;
            if (!is_window_topmost(dpy, root, win)) {
                XRaiseWindow(dpy, win);
                XFlush(dpy);
            }
        }

        struct pollfd pfd = { .fd = xfd, .events = POLLIN, .revents = 0 };
        (void)poll(&pfd, 1, 100);
    }

    __atomic_store_n(&lr_linux_priv_curtain_win, None, __ATOMIC_SEQ_CST);
    XDestroyWindow(dpy, win);
    XSync(dpy, False);
    XCloseDisplay(dpy);
    return NULL;
}

static int gnome_get_brightness(void) {
    FILE *fp = popen(
        "gdbus call --session "
        "--dest org.gnome.SettingsDaemon.Power "
        "--object-path /org/gnome/SettingsDaemon/Power "
        "--method org.freedesktop.DBus.Properties.Get "
        "org.gnome.SettingsDaemon.Power.Screen Brightness 2>/dev/null",
        "r"
    );
    if (!fp) return -1;
    char buf[128] = {0};
    int val = -1;
    if (fgets(buf, sizeof(buf), fp)) {
        const char *p = strchr(buf, '<');
        if (p) {
            val = atoi(p + 1);
        }
    }
    pclose(fp);
    return (val >= 0 && val <= 100) ? val : -1;
}

static bool gnome_set_brightness(int val) {
    if (val < 0) val = 0;
    if (val > 100) val = 100;
    char cmd[320];
    snprintf(
        cmd, sizeof(cmd),
        "gdbus call --session "
        "--dest org.gnome.SettingsDaemon.Power "
        "--object-path /org/gnome/SettingsDaemon/Power "
        "--method org.freedesktop.DBus.Properties.Set "
        "org.gnome.SettingsDaemon.Power.Screen Brightness '<int32 %d>' >/dev/null 2>&1",
        val
    );
    return system(cmd) == 0;
}

static bool is_gamma_all_zero(const XRRCrtcGamma *g) {
    if (!g || g->size <= 0) return false;
    for (int i = 0; i < g->size; i++) {
        if (g->red[i] != 0 || g->green[i] != 0 || g->blue[i] != 0) {
            return false;
        }
    }
    return true;
}

static void fill_linear_gamma(XRRCrtcGamma *g) {
    if (!g || g->size <= 0) return;
    for (int i = 0; i < g->size; i++) {
        unsigned short v = (g->size > 1)
            ? (unsigned short)((uint32_t)i * 65535u / (uint32_t)(g->size - 1))
            : 65535u;
        g->red[i] = v;
        g->green[i] = v;
        g->blue[i] = v;
    }
}

static void stop_gamma_watchdog(void) {
    bool join_wd = false;
    pthread_t th;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_gamma_watchdog_should_stop = true;
    if (g_gamma_watchdog_running) {
        g_gamma_watchdog_running = false;
        th = g_gamma_watchdog_thread;
        join_wd = true;
    }
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    if (join_wd) {
        pthread_join(th, NULL);
    }
}

static void *gamma_watchdog_thread_fn(void *arg) {
    (void)arg;
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        return NULL;
    }

    for (;;) {
        bool stop = false;
        for (int s = 0; s < 5; s++) {
            pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
            stop = g_gamma_watchdog_should_stop;
            pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
            if (stop) break;
            struct timespec ts = {0, 50000000L}; // 50ms slices for fast shutdown
            nanosleep(&ts, NULL);
        }
        if (stop) break;

        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        RRCrtc crtc = g_privacy_crtc;
        stop = g_gamma_watchdog_should_stop;
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        if (stop) break;
        if (crtc == None) continue;

        lr_linux_priv_x11_last_error = 0;
        XRRCrtcGamma *cur = XRRGetCrtcGamma(dpy, crtc);
        if (cur && lr_linux_priv_x11_last_error == 0) {
            if (!is_gamma_all_zero(cur)) {
                XRRCrtcGamma *zero = XRRAllocGamma(cur->size);
                if (zero) {
                    memset(zero->red, 0, (size_t)cur->size * sizeof(unsigned short));
                    memset(zero->green, 0, (size_t)cur->size * sizeof(unsigned short));
                    memset(zero->blue, 0, (size_t)cur->size * sizeof(unsigned short));
                    lr_linux_priv_x11_last_error = 0;
                    XRRSetCrtcGamma(dpy, crtc, zero);
                    XSync(dpy, False);
                    XRRFreeGamma(zero);
                }
            }
            XRRFreeGamma(cur);
        } else if (cur) {
            XRRFreeGamma(cur);
        }
    }

    XCloseDisplay(dpy);
    return NULL;
}

static bool privacy_apply_zero_gamma(RRCrtc crtc) {
    if (crtc == None) return false;
    Display *gdpy = XOpenDisplay(NULL);
    if (!gdpy) return false;

    bool gamma_ok = false;
    lr_linux_priv_x11_last_error = 0;
    int gsize = XRRGetCrtcGammaSize(gdpy, crtc);
    if (gsize > 0 && lr_linux_priv_x11_last_error == 0) {
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        if (!g_saved_gamma) {
            lr_linux_priv_x11_last_error = 0;
            XRRCrtcGamma *orig = XRRGetCrtcGamma(gdpy, crtc);
            if (orig && lr_linux_priv_x11_last_error == 0) {
                if (is_gamma_all_zero(orig)) {
                    fill_linear_gamma(orig);
                }
                g_saved_gamma = orig;
                g_privacy_crtc = crtc;
            } else if (orig) {
                XRRFreeGamma(orig);
            }
        }
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

        XRRCrtcGamma *zero = XRRAllocGamma(gsize);
        if (zero) {
            memset(zero->red, 0, (size_t)gsize * sizeof(unsigned short));
            memset(zero->green, 0, (size_t)gsize * sizeof(unsigned short));
            memset(zero->blue, 0, (size_t)gsize * sizeof(unsigned short));
            lr_linux_priv_x11_last_error = 0;
            XRRSetCrtcGamma(gdpy, crtc, zero);
            XSync(gdpy, False);
            XRRFreeGamma(zero);
            if (lr_linux_priv_x11_last_error == 0) {
                gamma_ok = true;
            }
        }
    }
    XCloseDisplay(gdpy);

    if (gamma_ok) {
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        if (!g_gamma_watchdog_running) {
            g_gamma_watchdog_should_stop = false;
            g_gamma_watchdog_running = true;
            if (pthread_create(&g_gamma_watchdog_thread, NULL, gamma_watchdog_thread_fn, NULL) != 0) {
                g_gamma_watchdog_running = false;
            }
        }
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    }
    return gamma_ok;
}

// On GNOME Shell / Mutter X11, the top bar, dock, and shell menus are drawn on the
// Composite Overlay Window rather than separate X11 child windows, so per-window
// XComposite exclusion hides them. CRTC hardware gamma zeroing keeps the monitor
// pitch black while preserving the full desktop for remote capture.
bool lr_linux_priv_is_gnome_shell_wm(Display *dpy) {
    if (!dpy) return false;
    Window root = DefaultRootWindow(dpy);
    Atom check_atom = XInternAtom(dpy, "_NET_SUPPORTING_WM_CHECK", True);
    if (check_atom == None) return false;

    Atom actual_type = None;
    int actual_fmt = 0;
    unsigned long nitems = 0, bytes_after = 0;
    unsigned char *prop = NULL;
    lr_linux_priv_x11_last_error = 0;
    if (XGetWindowProperty(dpy, root, check_atom, 0, 1, False, XA_WINDOW,
                           &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success) {
        return false;
    }
    Window wm_win = None;
    if (prop && actual_type == XA_WINDOW && actual_fmt == 32 && nitems >= 1) {
        wm_win = *(Window *)prop;
    }
    if (prop) XFree(prop);
    if (wm_win == None || lr_linux_priv_x11_last_error != 0) return false;

    Atom utf8_atom = XInternAtom(dpy, "UTF8_STRING", False);
    Atom name_atom = XInternAtom(dpy, "_NET_WM_NAME", True);
    if (name_atom == None) return false;

    bool is_gnome = false;
    Atom try_types[2] = {utf8_atom, XA_STRING};
    for (int i = 0; i < 2; i++) {
        prop = NULL;
        actual_type = None;
        actual_fmt = 0;
        nitems = 0;
        bytes_after = 0;
        lr_linux_priv_x11_last_error = 0;
        if (XGetWindowProperty(dpy, wm_win, name_atom, 0, 64, False, try_types[i],
                               &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) == Success &&
            prop && actual_fmt == 8 && nitems > 0 && lr_linux_priv_x11_last_error == 0) {
            char name[256];
            size_t len = (nitems < sizeof(name) - 1) ? nitems : sizeof(name) - 1;
            memcpy(name, prop, len);
            name[len] = '\0';
            if (strstr(name, "GNOME Shell") != NULL || strstr(name, "Mutter") != NULL) {
                is_gnome = true;
            }
            XFree(prop);
            break;
        }
        if (prop) XFree(prop);
    }
    return is_gnome;
}

static LRLinuxPrivacyStatus apply_linux_privacy(
    uint32_t display_id,
    bool block_local_input,
    LRLinuxHotkeyCb emergency_cb,
    void *ctx,
    bool preserve_brightness
) {
    (void)block_local_input;
    lr_linux_ensure_x11_env();
    lr_linux_priv_ensure_priv_libs();
    pthread_mutex_lock(&g_privacy_op_mutex);
    if (preserve_brightness) {
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        bool still_active = g_privacy_status.active;
        LRLinuxPrivacyStatus cur_st = g_privacy_status;
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        if (!still_active) {
            pthread_mutex_unlock(&g_privacy_op_mutex);
            return cur_st;
        }
    }
    __atomic_add_fetch(&lr_linux_priv_privacy_bg_gen, 1, __ATOMIC_SEQ_CST);

    int32_t mode = __atomic_load_n(&g_privacy_display_mode, __ATOMIC_SEQ_CST);

    // Stop any active curtain and gamma watchdog threads before re-applying.
    stop_gamma_watchdog();
    bool join_curtain = false;
    pthread_t th;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_curtain_should_stop = true;
    if (g_curtain_thread_running) {
        g_curtain_thread_running = false;
        th = g_curtain_thread;
        join_curtain = true;
    }
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    __atomic_store_n(&lr_linux_priv_curtain_win, None, __ATOMIC_SEQ_CST);
    if (join_curtain) {
        pthread_join(th, NULL);
    }

    int gx = 0, gy = 0, gw = 0, gh = 0;
    RRCrtc crtc = None;
    Display *dpy = XOpenDisplay(NULL);
    if (dpy) {
        if (!lr_linux_priv_get_output_geometry(dpy, display_id, &gx, &gy, &gw, &gh, &crtc) || gw < 2 || gh < 2) {
            int scr = DefaultScreen(dpy);
            gx = 0;
            gy = 0;
            gw = DisplayWidth(dpy, scr);
            gh = DisplayHeight(dpy, scr);
        }
        XCloseDisplay(dpy);
    }

    // Strict split: only FullBlack (mode == 1) zeroes hardware CRTC gamma;
    // Hint mode (mode == 0) always keeps gamma normal and shows the Hint card curtain.
    bool prefer_gamma = (mode == 1);

    int prev_saved_b = -1;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_privacy_last_display_id = display_id;
    g_privacy_last_block_local = block_local_input;
    g_privacy_emergency_cb = emergency_cb;
    g_privacy_emergency_ctx = ctx;
    prev_saved_b = g_saved_gnome_brightness;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    if (!preserve_brightness && prev_saved_b < 0) {
        int cur_b = gnome_get_brightness();
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        if (g_saved_gnome_brightness < 0) {
            g_saved_gnome_brightness = cur_b;
        }
        prev_saved_b = g_saved_gnome_brightness;
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    }
    int target_b = prefer_gamma
        ? 0
        : ((prev_saved_b >= 0 && prev_saved_b < 40) ? prev_saved_b : 40);

    bool dimmed = gnome_set_brightness(target_b);

    bool curtain_ok = false;
    bool gamma_ok = false;

    if (prefer_gamma) {
        // FullBlack: zero CRTC gamma for true pitch-black monitors (zero glow, full capture speed).
        if (crtc != None) {
            gamma_ok = privacy_apply_zero_gamma(crtc);
        }
        // Fallback only if CRTC gamma failed: map X11 curtain.
        if (!gamma_ok && lr_linux_priv_libs.has_comp_render && gw >= 2 && gh >= 2) {
            bool need_join_fail = false;
            pthread_t fail_th;
            pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
            __atomic_store_n(&lr_linux_priv_curtain_gx, gx, __ATOMIC_SEQ_CST);
            __atomic_store_n(&lr_linux_priv_curtain_gy, gy, __ATOMIC_SEQ_CST);
            g_curtain_gw = gw;
            g_curtain_gh = gh;
            g_curtain_ready = false;
            g_curtain_init_ok = false;
            g_curtain_should_stop = false;
            g_curtain_thread_running = true;
            if (pthread_create(&g_curtain_thread, NULL, privacy_curtain_thread_fn, NULL) == 0) {
                struct timespec ts;
                clock_gettime(CLOCK_REALTIME, &ts);
                ts.tv_sec += 2;
                while (!g_curtain_ready) {
                    if (pthread_cond_timedwait(&g_curtain_ready_cond, &lr_linux_priv_privacy_mutex, &ts) == ETIMEDOUT) {
                        g_curtain_should_stop = true;
                        break;
                    }
                }
                curtain_ok = g_curtain_init_ok;
                if (!curtain_ok && g_curtain_thread_running) {
                    g_curtain_thread_running = false;
                    fail_th = g_curtain_thread;
                    need_join_fail = true;
                }
            } else {
                g_curtain_thread_running = false;
            }
            pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
            if (need_join_fail) {
                pthread_join(fail_th, NULL);
            }
        }
    } else {
        // Hint mode: restore CRTC gamma if previously zeroed so the card and button are visible.
        pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
        XRRCrtcGamma *saved_g = g_saved_gamma;
        RRCrtc saved_crtc = g_privacy_crtc;
        g_saved_gamma = NULL;
        g_privacy_crtc = None;
        pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
        if (saved_g && saved_crtc != None) {
            Display *rdpy = XOpenDisplay(NULL);
            if (rdpy) {
                XRRSetCrtcGamma(rdpy, saved_crtc, saved_g);
                XSync(rdpy, False);
                XCloseDisplay(rdpy);
            }
            XRRFreeGamma(saved_g);
        }

        if (lr_linux_priv_libs.has_comp_render && gw >= 2 && gh >= 2) {
            bool need_join_fail = false;
            pthread_t fail_th;
            pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
            __atomic_store_n(&lr_linux_priv_curtain_gx, gx, __ATOMIC_SEQ_CST);
            __atomic_store_n(&lr_linux_priv_curtain_gy, gy, __ATOMIC_SEQ_CST);
            g_curtain_gw = gw;
            g_curtain_gh = gh;
            g_curtain_ready = false;
            g_curtain_init_ok = false;
            g_curtain_should_stop = false;
            g_curtain_thread_running = true;
            if (pthread_create(&g_curtain_thread, NULL, privacy_curtain_thread_fn, NULL) == 0) {
                struct timespec ts;
                clock_gettime(CLOCK_REALTIME, &ts);
                ts.tv_sec += 2;
                while (!g_curtain_ready) {
                    if (pthread_cond_timedwait(&g_curtain_ready_cond, &lr_linux_priv_privacy_mutex, &ts) == ETIMEDOUT) {
                        g_curtain_should_stop = true;
                        break;
                    }
                }
                curtain_ok = g_curtain_init_ok;
                if (!curtain_ok && g_curtain_thread_running) {
                    g_curtain_thread_running = false;
                    fail_th = g_curtain_thread;
                    need_join_fail = true;
                }
            } else {
                g_curtain_thread_running = false;
            }
            pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
            if (need_join_fail) {
                pthread_join(fail_th, NULL);
            }
        }

        // Fall back to CRTC gamma zeroing only if curtain/XComposite is unavailable.
        if (!curtain_ok && crtc != None) {
            gamma_ok = privacy_apply_zero_gamma(crtc);
        }
    }

    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_privacy_status.active = true;
    g_privacy_status.brightness_dimmed = dimmed;
    g_privacy_status.curtain_active = curtain_ok || gamma_ok;
    g_privacy_status.local_input_blocked = false;
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    pthread_mutex_unlock(&g_privacy_op_mutex);
    return st;
}

void lr_linux_privacy_set_mode(int32_t mode) {
    int32_t normalized = (mode == 1) ? 1 : 0;
    int32_t prev = __atomic_exchange_n(&g_privacy_display_mode, normalized, __ATOMIC_SEQ_CST);
    if (prev == normalized) return;

    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    bool active = g_privacy_status.active;
    uint32_t did = g_privacy_last_display_id;
    bool block = g_privacy_last_block_local;
    LRLinuxHotkeyCb cb = g_privacy_emergency_cb;
    void *ctx = g_privacy_emergency_ctx;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    if (!active) return;
    (void)apply_linux_privacy(did, block, cb, ctx, true);
}

LRLinuxPrivacyStatus lr_linux_privacy_enable(
    uint32_t display_id,
    bool block_local_input,
    LRLinuxHotkeyCb emergency_cb,
    void *ctx
) {
    return apply_linux_privacy(display_id, block_local_input, emergency_cb, ctx, false);
}

LRLinuxPrivacyStatus lr_linux_privacy_disable(void) {
    lr_linux_ensure_x11_env();
    pthread_mutex_lock(&g_privacy_op_mutex);

    stop_gamma_watchdog();
    lr_linux_priv_clear_shell_chrome_snapshot();

    bool join_curtain = false;
    pthread_t th;
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_curtain_should_stop = true;
    g_privacy_emergency_cb = NULL;
    g_privacy_emergency_ctx = NULL;
    if (g_curtain_thread_running) {
        g_curtain_thread_running = false;
        th = g_curtain_thread;
        join_curtain = true;
    }
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    __atomic_store_n(&lr_linux_priv_curtain_win, None, __ATOMIC_SEQ_CST);
    if (join_curtain) {
        pthread_join(th, NULL);
    }

    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    XRRCrtcGamma *saved_g = g_saved_gamma;
    RRCrtc saved_crtc = g_privacy_crtc;
    g_saved_gamma = NULL;
    g_privacy_crtc = None;
    int saved_b = g_saved_gnome_brightness;
    g_saved_gnome_brightness = -1;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);

    if (saved_g && saved_crtc != None) {
        Display *dpy = XOpenDisplay(NULL);
        if (dpy) {
            XRRSetCrtcGamma(dpy, saved_crtc, saved_g);
            XSync(dpy, False);
            XCloseDisplay(dpy);
        }
        XRRFreeGamma(saved_g);
    }
    if (saved_b >= 0) {
        gnome_set_brightness(saved_b);
    }

    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    g_privacy_status.active = false;
    g_privacy_status.brightness_dimmed = false;
    g_privacy_status.curtain_active = false;
    g_privacy_status.local_input_blocked = false;
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    pthread_mutex_unlock(&g_privacy_op_mutex);
    return st;
}

LRLinuxPrivacyStatus lr_linux_privacy_status(void) {
    pthread_mutex_lock(&lr_linux_priv_privacy_mutex);
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&lr_linux_priv_privacy_mutex);
    return st;
}

int32_t lr_linux_privacy_get_excluded_window_ids(uint32_t *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    Window cw = __atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST);
    if (cw == None) return 0;
    out[0] = (uint32_t)cw;
    return 1;
}

