#define _GNU_SOURCE
#include "linux_internal.h"

// ============================================================================
// Privacy Blackout (Gentle GNOME Backlight + High-Contrast X11 Curtain)
// Excluded from remote capture via XComposite + XRender per-window compositing.
// Falls back to XRandR CRTC gamma zeroing only if curtain/XComposite unavailable.
// ============================================================================

static pthread_once_t g_priv_libs_once = PTHREAD_ONCE_INIT;
LRX11PrivacyLibs lr_linux_priv_libs;

static void load_priv_libs_once(void) {
    memset(&lr_linux_priv_libs, 0, sizeof(lr_linux_priv_libs));
    void *h_comp = dlopen("libXcomposite.so.1", RTLD_LAZY | RTLD_LOCAL);
    void *h_ren = dlopen("libXrender.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (h_comp && h_ren) {
        lr_linux_priv_libs.XCompositeQueryExtension = dlsym(h_comp, "XCompositeQueryExtension");
        lr_linux_priv_libs.XCompositeRedirectSubwindows = dlsym(h_comp, "XCompositeRedirectSubwindows");
        lr_linux_priv_libs.XCompositeNameWindowPixmap = dlsym(h_comp, "XCompositeNameWindowPixmap");
        lr_linux_priv_libs.XRenderQueryExtension = dlsym(h_ren, "XRenderQueryExtension");
        lr_linux_priv_libs.XRenderFindVisualFormat = dlsym(h_ren, "XRenderFindVisualFormat");
        lr_linux_priv_libs.XRenderFindStandardFormat = dlsym(h_ren, "XRenderFindStandardFormat");
        lr_linux_priv_libs.XRenderCreatePicture = dlsym(h_ren, "XRenderCreatePicture");
        lr_linux_priv_libs.XRenderFreePicture = dlsym(h_ren, "XRenderFreePicture");
        lr_linux_priv_libs.XRenderComposite = dlsym(h_ren, "XRenderComposite");
        lr_linux_priv_libs.XRenderFillRectangle = dlsym(h_ren, "XRenderFillRectangle");
        lr_linux_priv_libs.has_comp_render =
            lr_linux_priv_libs.XCompositeQueryExtension &&
            lr_linux_priv_libs.XCompositeRedirectSubwindows &&
            lr_linux_priv_libs.XCompositeNameWindowPixmap &&
            lr_linux_priv_libs.XRenderQueryExtension &&
            lr_linux_priv_libs.XRenderFindVisualFormat &&
            lr_linux_priv_libs.XRenderCreatePicture &&
            lr_linux_priv_libs.XRenderFreePicture &&
            lr_linux_priv_libs.XRenderComposite &&
            lr_linux_priv_libs.XRenderFillRectangle;
    }

    void *h_cairo = dlopen("libcairo.so.2", RTLD_LAZY | RTLD_LOCAL);
    void *h_pcairo = dlopen("libpangocairo-1.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_pango = dlopen("libpango-1.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_gobj = dlopen("libgobject-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (h_cairo && h_pcairo) {
        if (!h_pango) h_pango = h_pcairo;
        if (!h_gobj) h_gobj = h_pcairo;
        lr_linux_priv_libs.cairo_xlib_surface_create = dlsym(h_cairo, "cairo_xlib_surface_create");
        lr_linux_priv_libs.cairo_create = dlsym(h_cairo, "cairo_create");
        lr_linux_priv_libs.cairo_destroy = dlsym(h_cairo, "cairo_destroy");
        lr_linux_priv_libs.cairo_surface_destroy = dlsym(h_cairo, "cairo_surface_destroy");
        lr_linux_priv_libs.cairo_set_source_rgb = dlsym(h_cairo, "cairo_set_source_rgb");
        lr_linux_priv_libs.cairo_set_source_rgba = dlsym(h_cairo, "cairo_set_source_rgba");
        lr_linux_priv_libs.cairo_rectangle = dlsym(h_cairo, "cairo_rectangle");
        lr_linux_priv_libs.cairo_new_sub_path = dlsym(h_cairo, "cairo_new_sub_path");
        lr_linux_priv_libs.cairo_arc = dlsym(h_cairo, "cairo_arc");
        lr_linux_priv_libs.cairo_close_path = dlsym(h_cairo, "cairo_close_path");
        lr_linux_priv_libs.cairo_fill = dlsym(h_cairo, "cairo_fill");
        lr_linux_priv_libs.cairo_fill_preserve = dlsym(h_cairo, "cairo_fill_preserve");
        lr_linux_priv_libs.cairo_stroke = dlsym(h_cairo, "cairo_stroke");
        lr_linux_priv_libs.cairo_set_line_width = dlsym(h_cairo, "cairo_set_line_width");
        lr_linux_priv_libs.cairo_move_to = dlsym(h_cairo, "cairo_move_to");
        lr_linux_priv_libs.cairo_paint = dlsym(h_cairo, "cairo_paint");
        lr_linux_priv_libs.pango_cairo_create_layout = dlsym(h_pcairo, "pango_cairo_create_layout");
        lr_linux_priv_libs.pango_cairo_show_layout = dlsym(h_pcairo, "pango_cairo_show_layout");
        lr_linux_priv_libs.pango_layout_set_text = dlsym(h_pango, "pango_layout_set_text");
        lr_linux_priv_libs.pango_font_description_from_string = dlsym(h_pango, "pango_font_description_from_string");
        lr_linux_priv_libs.pango_layout_set_font_description = dlsym(h_pango, "pango_layout_set_font_description");
        lr_linux_priv_libs.pango_font_description_free = dlsym(h_pango, "pango_font_description_free");
        lr_linux_priv_libs.pango_layout_get_pixel_size = dlsym(h_pango, "pango_layout_get_pixel_size");
        lr_linux_priv_libs.g_object_unref = dlsym(h_gobj, "g_object_unref");
        lr_linux_priv_libs.has_cairo_pango =
            lr_linux_priv_libs.cairo_xlib_surface_create &&
            lr_linux_priv_libs.cairo_create &&
            lr_linux_priv_libs.cairo_destroy &&
            lr_linux_priv_libs.cairo_surface_destroy &&
            lr_linux_priv_libs.cairo_set_source_rgb &&
            lr_linux_priv_libs.cairo_rectangle &&
            lr_linux_priv_libs.cairo_new_sub_path &&
            lr_linux_priv_libs.cairo_arc &&
            lr_linux_priv_libs.cairo_close_path &&
            lr_linux_priv_libs.cairo_fill &&
            lr_linux_priv_libs.cairo_fill_preserve &&
            lr_linux_priv_libs.cairo_stroke &&
            lr_linux_priv_libs.cairo_set_line_width &&
            lr_linux_priv_libs.cairo_move_to &&
            lr_linux_priv_libs.cairo_paint &&
            lr_linux_priv_libs.pango_cairo_create_layout &&
            lr_linux_priv_libs.pango_cairo_show_layout &&
            lr_linux_priv_libs.pango_layout_set_text &&
            lr_linux_priv_libs.pango_font_description_from_string &&
            lr_linux_priv_libs.pango_layout_set_font_description &&
            lr_linux_priv_libs.pango_font_description_free &&
            lr_linux_priv_libs.pango_layout_get_pixel_size &&
            lr_linux_priv_libs.g_object_unref;
    }

    if (!lr_linux_priv_libs.g_object_unref) {
        void *h_gobj_only = h_gobj ? h_gobj : dlopen("libgobject-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
        if (h_gobj_only) {
            lr_linux_priv_libs.g_object_unref = dlsym(h_gobj_only, "g_object_unref");
        }
    }
    void *h_pixbuf = dlopen("libgdk_pixbuf-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (h_pixbuf && lr_linux_priv_libs.g_object_unref) {
        lr_linux_priv_libs.gdk_pixbuf_new_from_file = dlsym(h_pixbuf, "gdk_pixbuf_new_from_file");
        lr_linux_priv_libs.gdk_pixbuf_get_width = dlsym(h_pixbuf, "gdk_pixbuf_get_width");
        lr_linux_priv_libs.gdk_pixbuf_get_height = dlsym(h_pixbuf, "gdk_pixbuf_get_height");
        lr_linux_priv_libs.gdk_pixbuf_get_rowstride = dlsym(h_pixbuf, "gdk_pixbuf_get_rowstride");
        lr_linux_priv_libs.gdk_pixbuf_get_n_channels = dlsym(h_pixbuf, "gdk_pixbuf_get_n_channels");
        lr_linux_priv_libs.gdk_pixbuf_get_pixels = dlsym(h_pixbuf, "gdk_pixbuf_get_pixels");
        lr_linux_priv_libs.has_gdk_pixbuf =
            lr_linux_priv_libs.gdk_pixbuf_new_from_file &&
            lr_linux_priv_libs.gdk_pixbuf_get_width &&
            lr_linux_priv_libs.gdk_pixbuf_get_height &&
            lr_linux_priv_libs.gdk_pixbuf_get_rowstride &&
            lr_linux_priv_libs.gdk_pixbuf_get_n_channels &&
            lr_linux_priv_libs.gdk_pixbuf_get_pixels;
    }
    lr_linux_priv_libs.loaded = true;
}

void lr_linux_priv_ensure_priv_libs(void) {
    pthread_once(&g_priv_libs_once, load_priv_libs_once);
}

typedef struct {
    uint8_t *pixels;
    int w;
    int h;
} LRChromeStripData;

typedef struct {
    bool valid;
    bool is_bgra;
    int gx, gy, gw, gh;
    int top_h, left_w, right_w, bottom_h;
    LRChromeStripData strips[4]; // 0=top, 1=left, 2=right, 3=bottom
} LRShellChromeSnapshot;

static pthread_mutex_t g_chrome_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRShellChromeSnapshot g_chrome_snap = {0};
static volatile uint64_t g_chrome_snap_gen = 1;
volatile uint64_t lr_linux_priv_privacy_bg_gen = 1;


static void desktop_chrome_cache_destroy(Display *dpy, LRDesktopBgCache *cache) {
    if (!cache) return;
    if (dpy) {
        for (int i = 0; i < 4; i++) {
            if (cache->chrome_pic[i] && lr_linux_priv_libs.XRenderFreePicture) {
                lr_linux_priv_libs.XRenderFreePicture(dpy, cache->chrome_pic[i]);
            }
            if (cache->chrome_pm[i]) {
                XFreePixmap(dpy, cache->chrome_pm[i]);
            }
        }
    }
    memset(cache->chrome_pm, 0, sizeof(cache->chrome_pm));
    memset(cache->chrome_pic, 0, sizeof(cache->chrome_pic));
    cache->chrome_gen = 0;
    cache->chrome_gw = 0;
    cache->chrome_gh = 0;
    cache->chrome_top_h = 0;
    cache->chrome_left_w = 0;
    cache->chrome_right_w = 0;
    cache->chrome_bottom_h = 0;
}

static void free_viewable_win_entries(Display *dpy, LRDesktopBgCache *cache) {
    if (!cache) return;
    if (dpy && cache->win_entries) {
        for (int i = 0; i < cache->win_count; i++) {
            if (cache->win_entries[i].wpic && lr_linux_priv_libs.XRenderFreePicture) {
                lr_linux_priv_libs.XRenderFreePicture(dpy, cache->win_entries[i].wpic);
            }
            if (cache->win_entries[i].wpm) {
                XFreePixmap(dpy, cache->win_entries[i].wpm);
            }
            cache->win_entries[i].wpic = 0;
            cache->win_entries[i].wpm = 0;
        }
    }
    cache->win_count = 0;
    cache->backdrop_valid = false;
}

void lr_linux_priv_desktop_bg_cache_destroy(Display *dpy, LRDesktopBgCache *cache) {
    if (!cache) return;
    desktop_chrome_cache_destroy(dpy, cache);
    free_viewable_win_entries(dpy, cache);
    if (dpy) {
        if (cache->backdrop_pic && lr_linux_priv_libs.XRenderFreePicture) {
            lr_linux_priv_libs.XRenderFreePicture(dpy, cache->backdrop_pic);
        }
        if (cache->backdrop_pm) {
            XFreePixmap(dpy, cache->backdrop_pm);
        }
        if (cache->pic && lr_linux_priv_libs.XRenderFreePicture) {
            lr_linux_priv_libs.XRenderFreePicture(dpy, cache->pic);
        }
        if (cache->pm) {
            XFreePixmap(dpy, cache->pm);
        }
    }
    free(cache->win_entries);
    memset(cache, 0, sizeof(*cache));
}

void lr_linux_priv_clear_shell_chrome_snapshot(void) {
    pthread_mutex_lock(&g_chrome_mutex);
    for (int i = 0; i < 4; i++) {
        free(g_chrome_snap.strips[i].pixels);
        g_chrome_snap.strips[i].pixels = NULL;
        g_chrome_snap.strips[i].w = 0;
        g_chrome_snap.strips[i].h = 0;
    }
    memset(&g_chrome_snap, 0, sizeof(g_chrome_snap));
    pthread_mutex_unlock(&g_chrome_mutex);
    __atomic_add_fetch(&g_chrome_snap_gen, 1, __ATOMIC_SEQ_CST);
}

static int clamp_int(int v, int lo, int hi) {
    if (v < lo) return lo;
    if (v > hi) return hi;
    return v;
}

static bool query_net_workarea_strips(
    Display *dpy,
    Window root,
    int gx, int gy, int gw, int gh,
    int *top_h, int *left_w, int *right_w, int *bottom_h
) {
    *top_h = 0;
    *left_w = 0;
    *right_w = 0;
    *bottom_h = 0;

    Atom cur_desk_atom = XInternAtom(dpy, "_NET_CURRENT_DESKTOP", True);
    Atom wa_atom = XInternAtom(dpy, "_NET_WORKAREA", True);
    if (wa_atom == None) return false;

    unsigned long desk = 0;
    if (cur_desk_atom != None) {
        Atom t = None;
        int f = 0;
        unsigned long n = 0, ba = 0;
        unsigned char *p = NULL;
        lr_linux_priv_x11_last_error = 0;
        if (XGetWindowProperty(dpy, root, cur_desk_atom, 0, 1, False, XA_CARDINAL,
                               &t, &f, &n, &ba, &p) == Success && p) {
            if (t == XA_CARDINAL && f == 32 && n >= 1) {
                desk = *(unsigned long *)p;
            }
            XFree(p);
        }
    }

    Atom actual_type = None;
    int actual_fmt = 0;
    unsigned long nitems = 0, bytes_after = 0;
    unsigned char *prop = NULL;
    lr_linux_priv_x11_last_error = 0;
    if (XGetWindowProperty(dpy, root, wa_atom, 0, 256, False, XA_CARDINAL,
                           &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success || !prop) {
        return false;
    }

    bool ok = false;
    if (actual_type == XA_CARDINAL && actual_fmt == 32 && nitems >= 4) {
        unsigned long base = desk * 4;
        if (base + 3 >= nitems) base = 0;
        const unsigned long *vals = (const unsigned long *)prop;
        int wa_x = (int)vals[base + 0];
        int wa_y = (int)vals[base + 1];
        int wa_w = (int)vals[base + 2];
        int wa_h = (int)vals[base + 3];
        if (wa_w > 0 && wa_h > 0) {
            *top_h = clamp_int(wa_y - gy, 0, gh / 4);
            *left_w = clamp_int(wa_x - gx, 0, gw / 4);
            *right_w = clamp_int((gx + gw) - (wa_x + wa_w), 0, gw / 4);
            *bottom_h = clamp_int((gy + gh) - (wa_y + wa_h), 0, gh / 4);
            ok = (*top_h > 0 || *left_w > 0 || *right_w > 0 || *bottom_h > 0);
        }
    }
    XFree(prop);
    return ok;
}

static bool is_desktop_window_cached(Display *dpy, Window w, Atom type_atom, Atom desk_atom) {
    if (type_atom == None || desk_atom == None) return false;

    Atom actual_type = None;
    int actual_fmt = 0;
    unsigned long nitems = 0, bytes_after = 0;
    unsigned char *prop = NULL;
    lr_linux_priv_x11_last_error = 0;
    if (XGetWindowProperty(dpy, w, type_atom, 0, 16, False, XA_ATOM,
                           &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success || !prop) {
        return false;
    }

    bool is_desk = false;
    if (actual_type == XA_ATOM && actual_fmt == 32) {
        const Atom *atoms = (const Atom *)prop;
        for (unsigned long i = 0; i < nitems; i++) {
            if (atoms[i] == desk_atom) {
                is_desk = true;
                break;
            }
        }
    }
    XFree(prop);
    return is_desk;
}

static bool is_desktop_window(Display *dpy, Window w) {
    Atom type_atom = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE", True);
    Atom desk_atom = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_DESKTOP", True);
    return is_desktop_window_cached(dpy, w, type_atom, desk_atom);
}

static bool window_covers_rect(const XWindowAttributes *attr, int gx, int gy, int gw, int gh) {
    return attr->x <= gx && attr->y <= gy &&
           attr->x + attr->width >= gx + gw &&
           attr->y + attr->height >= gy + gh;
}

static bool has_fullscreen_window_covering(
    Display *dpy,
    Window root,
    int gx, int gy, int gw, int gh,
    Window exclude_win
) {
    Window r_ret = None, p_ret = None;
    Window *children = NULL;
    unsigned int nchildren = 0;
    if (!XQueryTree(dpy, root, &r_ret, &p_ret, &children, &nchildren) || !children) {
        return false;
    }
    bool found = false;
    for (unsigned int i = 0; i < nchildren; i++) {
        Window w = children[i];
        if (w == exclude_win) continue;
        XWindowAttributes attr;
        lr_linux_priv_x11_last_error = 0;
        if (!XGetWindowAttributes(dpy, w, &attr) || lr_linux_priv_x11_last_error != 0) continue;
        if (attr.map_state != IsViewable || attr.class != InputOutput) continue;
        if (window_covers_rect(&attr, gx, gy, gw, gh) && !is_desktop_window(dpy, w)) {
            found = true;
            break;
        }
    }
    XFree(children);
    return found;
}

static bool grab_root_strip(
    Display *dpy,
    Window root,
    int sx, int sy, int sw, int sh,
    bool is_bgra,
    LRChromeStripData *out
) {
    memset(out, 0, sizeof(*out));
    if (sw <= 0 || sh <= 0) return false;

    lr_linux_priv_x11_last_error = 0;
    XImage *img = XGetImage(dpy, root, sx, sy, (unsigned)sw, (unsigned)sh, AllPlanes, ZPixmap);
    XSync(dpy, False);
    if (!img || lr_linux_priv_x11_last_error != 0) {
        if (img) XDestroyImage(img);
        return false;
    }

    uint8_t *buf = (uint8_t *)malloc((size_t)sw * (size_t)sh * 4u);
    if (!buf) {
        XDestroyImage(img);
        return false;
    }

    if (img->bits_per_pixel == 32 && img->bytes_per_line >= sw * 4) {
        for (int y = 0; y < sh; y++) {
            const uint8_t *src_row = (const uint8_t *)img->data + (size_t)y * (size_t)img->bytes_per_line;
            uint8_t *dst_row = buf + (size_t)y * (size_t)sw * 4u;
            memcpy(dst_row, src_row, (size_t)sw * 4u);
            for (int x = 0; x < sw; x++) {
                dst_row[x * 4 + 3] = 0xFF;
            }
        }
    } else {
        for (int y = 0; y < sh; y++) {
            uint8_t *dst_row = buf + (size_t)y * (size_t)sw * 4u;
            for (int x = 0; x < sw; x++) {
                unsigned long px = XGetPixel(img, x, y);
                uint8_t r = (uint8_t)((px >> 16) & 0xFF);
                uint8_t g = (uint8_t)((px >> 8) & 0xFF);
                uint8_t b = (uint8_t)(px & 0xFF);
                dst_row[x * 4 + 0] = is_bgra ? b : r;
                dst_row[x * 4 + 1] = g;
                dst_row[x * 4 + 2] = is_bgra ? r : b;
                dst_row[x * 4 + 3] = 0xFF;
            }
        }
    }
    XDestroyImage(img);

    out->pixels = buf;
    out->w = sw;
    out->h = sh;
    return true;
}

// Capture GNOME Shell's top bar and dock strips from the unobstructed root window
// right before mapping the privacy curtain window.
void lr_linux_priv_capture_shell_chrome_snapshot(
    Display *dpy,
    Window root,
    int gx, int gy, int gw, int gh
) {
    if (!lr_linux_priv_is_gnome_shell_wm(dpy) || gw < 16 || gh < 16) return;

    // Keep an existing snapshot for the same geometry when re-applying Hint mode.
    pthread_mutex_lock(&g_chrome_mutex);
    bool same_valid = g_chrome_snap.valid &&
                      g_chrome_snap.gx == gx && g_chrome_snap.gy == gy &&
                      g_chrome_snap.gw == gw && g_chrome_snap.gh == gh;
    pthread_mutex_unlock(&g_chrome_mutex);
    if (same_valid) return;

    int top_h = 0, left_w = 0, right_w = 0, bottom_h = 0;
    if (!query_net_workarea_strips(dpy, root, gx, gy, gw, gh, &top_h, &left_w, &right_w, &bottom_h)) {
        return;
    }
    if (has_fullscreen_window_covering(dpy, root, gx, gy, gw, gh, None)) {
        return;
    }

    int screen = DefaultScreen(dpy);
    Visual *vis = DefaultVisual(dpy, screen);
    bool is_bgra = (vis->blue_mask < vis->red_mask);
    int mid_h = gh - top_h - bottom_h;

    LRShellChromeSnapshot snap;
    memset(&snap, 0, sizeof(snap));
    snap.is_bgra = is_bgra;
    snap.gx = gx;
    snap.gy = gy;
    snap.gw = gw;
    snap.gh = gh;
    snap.top_h = top_h;
    snap.left_w = left_w;
    snap.right_w = right_w;
    snap.bottom_h = bottom_h;

    bool any = false;
    if (top_h > 0) {
        any |= grab_root_strip(dpy, root, gx, gy, gw, top_h, is_bgra, &snap.strips[0]);
    }
    if (left_w > 0 && mid_h > 0) {
        any |= grab_root_strip(dpy, root, gx, gy + top_h, left_w, mid_h, is_bgra, &snap.strips[1]);
    }
    if (right_w > 0 && mid_h > 0) {
        any |= grab_root_strip(dpy, root, gx + gw - right_w, gy + top_h, right_w, mid_h, is_bgra, &snap.strips[2]);
    }
    if (bottom_h > 0) {
        any |= grab_root_strip(dpy, root, gx, gy + gh - bottom_h, gw, bottom_h, is_bgra, &snap.strips[3]);
    }
    if (!any) return;
    snap.valid = true;

    pthread_mutex_lock(&g_chrome_mutex);
    for (int i = 0; i < 4; i++) {
        free(g_chrome_snap.strips[i].pixels);
    }
    g_chrome_snap = snap;
    pthread_mutex_unlock(&g_chrome_mutex);
    __atomic_add_fetch(&g_chrome_snap_gen, 1, __ATOMIC_SEQ_CST);
}

static bool upload_chrome_strip_pixmap(
    Display *dpy,
    Window root,
    Visual *vis,
    int depth,
    LRXRenderPictFormat *fmt,
    const LRChromeStripData *src,
    bool src_is_bgra,
    int dst_w, int dst_h,
    Pixmap *out_pm,
    LRXRenderID *out_pic
) {
    if (!src || !src->pixels || src->w <= 0 || src->h <= 0 || dst_w <= 0 || dst_h <= 0) {
        return false;
    }
    bool dst_is_bgra = (vis->blue_mask < vis->red_mask);
    uint8_t *pixels = (uint8_t *)malloc((size_t)dst_w * (size_t)dst_h * 4u);
    if (!pixels) return false;

    if (src->w == dst_w && src->h == dst_h && src_is_bgra == dst_is_bgra) {
        memcpy(pixels, src->pixels, (size_t)dst_w * (size_t)dst_h * 4u);
    } else {
        enum AVPixelFormat sfmt = src_is_bgra ? AV_PIX_FMT_BGRA : AV_PIX_FMT_RGBA;
        enum AVPixelFormat dfmt = dst_is_bgra ? AV_PIX_FMT_BGRA : AV_PIX_FMT_RGBA;
        struct SwsContext *sws = sws_getContext(src->w, src->h, sfmt, dst_w, dst_h, dfmt, SWS_BICUBIC, NULL, NULL, NULL);
        if (!sws) {
            free(pixels);
            return false;
        }
        const uint8_t *sp[4] = {src->pixels, NULL, NULL, NULL};
        int sl[4] = {src->w * 4, 0, 0, 0};
        uint8_t *dp[4] = {pixels, NULL, NULL, NULL};
        int dl[4] = {dst_w * 4, 0, 0, 0};
        sws_scale(sws, sp, sl, 0, src->h, dp, dl);
        sws_freeContext(sws);
    }

    lr_linux_priv_x11_last_error = 0;
    Pixmap pm = XCreatePixmap(dpy, root, (unsigned)dst_w, (unsigned)dst_h, (unsigned)depth);
    if (!pm || lr_linux_priv_x11_last_error != 0) {
        free(pixels);
        return false;
    }
    XImage *ximg = XCreateImage(dpy, vis, (unsigned)depth, ZPixmap, 0, (char *)pixels,
                                (unsigned)dst_w, (unsigned)dst_h, 32, dst_w * 4);
    if (!ximg) {
        XFreePixmap(dpy, pm);
        free(pixels);
        return false;
    }
    GC gc = XCreateGC(dpy, pm, 0, NULL);
    XPutImage(dpy, pm, gc, ximg, 0, 0, 0, 0, (unsigned)dst_w, (unsigned)dst_h);
    XFreeGC(dpy, gc);
    // XDestroyImage frees ximg->data (pixels) as well.
    XDestroyImage(ximg);

    lr_linux_priv_x11_last_error = 0;
    LRXRenderID pic = lr_linux_priv_libs.XRenderCreatePicture(dpy, pm, fmt, 0, NULL);
    XSync(dpy, False);
    if (!pic || lr_linux_priv_x11_last_error != 0) {
        XFreePixmap(dpy, pm);
        return false;
    }
    *out_pm = pm;
    *out_pic = pic;
    return true;
}

static bool ensure_desktop_chrome_cache(
    Display *dpy,
    Window root,
    LRDesktopBgCache *cache,
    int gw, int gh
) {
    uint64_t cur_gen = __atomic_load_n(&g_chrome_snap_gen, __ATOMIC_SEQ_CST);
    if (cache->chrome_gen == cur_gen && cache->chrome_gw == gw && cache->chrome_gh == gh) {
        return cache->chrome_pic[0] || cache->chrome_pic[1] ||
               cache->chrome_pic[2] || cache->chrome_pic[3];
    }

    desktop_chrome_cache_destroy(dpy, cache);
    cache->chrome_gen = cur_gen;
    cache->chrome_gw = gw;
    cache->chrome_gh = gh;

    LRShellChromeSnapshot copy;
    memset(&copy, 0, sizeof(copy));
    pthread_mutex_lock(&g_chrome_mutex);
    if (g_chrome_snap.valid && g_chrome_snap.gw > 0 && g_chrome_snap.gh > 0) {
        copy = g_chrome_snap;
        for (int i = 0; i < 4; i++) {
            copy.strips[i].pixels = NULL;
            if (g_chrome_snap.strips[i].pixels && g_chrome_snap.strips[i].w > 0 && g_chrome_snap.strips[i].h > 0) {
                size_t bytes = (size_t)g_chrome_snap.strips[i].w * (size_t)g_chrome_snap.strips[i].h * 4u;
                copy.strips[i].pixels = (uint8_t *)malloc(bytes);
                if (copy.strips[i].pixels) {
                    memcpy(copy.strips[i].pixels, g_chrome_snap.strips[i].pixels, bytes);
                }
            }
        }
    }
    pthread_mutex_unlock(&g_chrome_mutex);
    if (!copy.valid) return false;

    int screen = DefaultScreen(dpy);
    Visual *vis = DefaultVisual(dpy, screen);
    int depth = DefaultDepth(dpy, screen);
    LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, vis);
    bool any = false;
    if (fmt) {
        int top_h = (copy.top_h > 0) ? clamp_int((int)((double)copy.top_h * gh / copy.gh + 0.5), 1, gh / 4) : 0;
        int left_w = (copy.left_w > 0) ? clamp_int((int)((double)copy.left_w * gw / copy.gw + 0.5), 1, gw / 4) : 0;
        int right_w = (copy.right_w > 0) ? clamp_int((int)((double)copy.right_w * gw / copy.gw + 0.5), 1, gw / 4) : 0;
        int bottom_h = (copy.bottom_h > 0) ? clamp_int((int)((double)copy.bottom_h * gh / copy.gh + 0.5), 1, gh / 4) : 0;
        int mid_h = gh - top_h - bottom_h;

        cache->chrome_top_h = top_h;
        cache->chrome_left_w = left_w;
        cache->chrome_right_w = right_w;
        cache->chrome_bottom_h = bottom_h;

        if (top_h > 0) {
            any |= upload_chrome_strip_pixmap(dpy, root, vis, depth, fmt, &copy.strips[0], copy.is_bgra,
                                              gw, top_h, &cache->chrome_pm[0], &cache->chrome_pic[0]);
        }
        if (left_w > 0 && mid_h > 0) {
            any |= upload_chrome_strip_pixmap(dpy, root, vis, depth, fmt, &copy.strips[1], copy.is_bgra,
                                              left_w, mid_h, &cache->chrome_pm[1], &cache->chrome_pic[1]);
        }
        if (right_w > 0 && mid_h > 0) {
            any |= upload_chrome_strip_pixmap(dpy, root, vis, depth, fmt, &copy.strips[2], copy.is_bgra,
                                              right_w, mid_h, &cache->chrome_pm[2], &cache->chrome_pic[2]);
        }
        if (bottom_h > 0) {
            any |= upload_chrome_strip_pixmap(dpy, root, vis, depth, fmt, &copy.strips[3], copy.is_bgra,
                                              gw, bottom_h, &cache->chrome_pm[3], &cache->chrome_pic[3]);
        }
    }
    for (int i = 0; i < 4; i++) {
        free(copy.strips[i].pixels);
    }
    return any;
}

static bool try_composite_root_pixmap(
    Display *dpy,
    Window root,
    LRXRenderID dst_pic,
    int gx, int gy, int gw, int gh,
    LRDesktopBgCache *cache
) {
    uint64_t now_us = lr_linux_priv_monotonic_us();
    if (cache) {
        if (!cache->has_root_pmap && cache->root_pmap_probe_us != 0 &&
            (now_us - cache->root_pmap_probe_us) < 2000000ULL) {
            return false;
        }
        if (cache->atom_xrootpmap == None) {
            cache->atom_xrootpmap = XInternAtom(dpy, "_XROOTPMAP_ID", False);
        }
        if (cache->atom_esetroot == None) {
            cache->atom_esetroot = XInternAtom(dpy, "ESETROOT_PMAP_ID", False);
        }
        cache->root_pmap_probe_us = now_us;
        cache->has_root_pmap = false;
    }

    Atom atoms[2];
    if (cache) {
        atoms[0] = cache->atom_xrootpmap;
        atoms[1] = cache->atom_esetroot;
    } else {
        atoms[0] = XInternAtom(dpy, "_XROOTPMAP_ID", True);
        atoms[1] = XInternAtom(dpy, "ESETROOT_PMAP_ID", True);
    }

    for (int i = 0; i < 2; i++) {
        Atom atom = atoms[i];
        if (atom == None) continue;
        Atom actual_type = None;
        int actual_fmt = 0;
        unsigned long nitems = 0, bytes_after = 0;
        unsigned char *prop = NULL;
        lr_linux_priv_x11_last_error = 0;
        if (XGetWindowProperty(dpy, root, atom, 0, 1, False, XA_PIXMAP,
                               &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success) {
            continue;
        }
        Pixmap rpm = None;
        if (prop && actual_type == XA_PIXMAP && actual_fmt == 32 && nitems >= 1) {
            rpm = *(Pixmap *)prop;
        }
        if (prop) XFree(prop);
        if (rpm == None || lr_linux_priv_x11_last_error != 0) continue;

        Window rret = None;
        int rx = 0, ry = 0;
        unsigned int rw = 0, rh = 0, rbw = 0, rdepth = 0;
        lr_linux_priv_x11_last_error = 0;
        Status ok = XGetGeometry(dpy, rpm, &rret, &rx, &ry, &rw, &rh, &rbw, &rdepth);
        XSync(dpy, False);
        if (!ok || lr_linux_priv_x11_last_error != 0 || rw == 0 || rh == 0) continue;

        int screen = DefaultScreen(dpy);
        LRXRenderPictFormat *fmt = NULL;
        if ((int)rdepth == DefaultDepth(dpy, screen)) {
            fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
        } else if (lr_linux_priv_libs.XRenderFindStandardFormat) {
            if (rdepth == 32) fmt = lr_linux_priv_libs.XRenderFindStandardFormat(dpy, LR_PICT_STD_ARGB32);
            else if (rdepth == 24) fmt = lr_linux_priv_libs.XRenderFindStandardFormat(dpy, LR_PICT_STD_RGB24);
        }
        if (!fmt) continue;

        lr_linux_priv_x11_last_error = 0;
        LRXRenderID rpic = lr_linux_priv_libs.XRenderCreatePicture(dpy, rpm, fmt, 0, NULL);
        if (!rpic || lr_linux_priv_x11_last_error != 0) continue;

        if ((int)rw >= gx + gw && (int)rh >= gy + gh && gx >= 0 && gy >= 0) {
            lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, rpic, 0, dst_pic,
                                         gx, gy, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        } else {
            int pw = (int)rw;
            int ph = (int)rh;
            int ox = ((gx % pw) + pw) % pw;
            int oy = ((gy % ph) + ph) % ph;
            for (int dy = -oy; dy < gh; dy += ph) {
                for (int dx = -ox; dx < gw; dx += pw) {
                    lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, rpic, 0, dst_pic,
                                                 0, 0, 0, 0, dx, dy, (unsigned)pw, (unsigned)ph);
                }
            }
        }
        lr_linux_priv_libs.XRenderFreePicture(dpy, rpic);
        XSync(dpy, False);
        if (lr_linux_priv_x11_last_error == 0) {
            if (cache) cache->has_root_pmap = true;
            return true;
        }
    }
    return false;
}

static int hex_digit_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void trim_and_unquote(char *s) {
    if (!s) return;
    size_t n = strlen(s);
    while (n > 0 && (s[n - 1] == '\n' || s[n - 1] == '\r' || s[n - 1] == ' ' || s[n - 1] == '\t')) {
        s[--n] = '\0';
    }
    char *start = s;
    while (*start == ' ' || *start == '\t') start++;
    if (start != s) memmove(s, start, strlen(start) + 1);
    n = strlen(s);
    if (n >= 2 && ((s[0] == '\'' && s[n - 1] == '\'') || (s[0] == '"' && s[n - 1] == '"'))) {
        s[n - 1] = '\0';
        memmove(s, s + 1, n - 1);
    }
}

static bool parse_hex_color(const char *s, uint32_t *out_rgb) {
    if (!s || s[0] != '#') return false;
    const char *h = s + 1;
    size_t len = strlen(h);
    if (len == 6) {
        int d[6];
        for (int i = 0; i < 6; i++) {
            d[i] = hex_digit_val(h[i]);
            if (d[i] < 0) return false;
        }
        *out_rgb = ((uint32_t)(d[0] * 16 + d[1]) << 16) |
                   ((uint32_t)(d[2] * 16 + d[3]) << 8) |
                   (uint32_t)(d[4] * 16 + d[5]);
        return true;
    }
    if (len == 12) {
        int d[12];
        for (int i = 0; i < 12; i++) {
            d[i] = hex_digit_val(h[i]);
            if (d[i] < 0) return false;
        }
        *out_rgb = ((uint32_t)(d[0] * 16 + d[1]) << 16) |
                   ((uint32_t)(d[4] * 16 + d[5]) << 8) |
                   (uint32_t)(d[8] * 16 + d[9]);
        return true;
    }
    return false;
}

static bool extract_xml_wallpaper_path(const char *xml_path, char *out, size_t out_len) {
    FILE *fp = fopen(xml_path, "r");
    if (!fp) return false;
    char *buf = (char *)malloc(262144);
    if (!buf) {
        fclose(fp);
        return false;
    }
    size_t n = fread(buf, 1, 262143, fp);
    fclose(fp);
    buf[n] = '\0';

    const char *tags[2][2] = {{"<file>", "</file>"}, {"<from>", "</from>"}};
    for (int t = 0; t < 2; t++) {
        const char *open_tag = tags[t][0];
        const char *close_tag = tags[t][1];
        const char *p = buf;
        while ((p = strstr(p, open_tag)) != NULL) {
            p += strlen(open_tag);
            const char *end = strstr(p, close_tag);
            if (!end) break;
            size_t len = (size_t)(end - p);
            if (len > 0 && len < out_len) {
                memcpy(out, p, len);
                out[len] = '\0';
                trim_and_unquote(out);
                if (out[0] == '/' && access(out, R_OK) == 0) {
                    free(buf);
                    return true;
                }
            }
            p = end + strlen(close_tag);
        }
    }
    free(buf);
    out[0] = '\0';
    return false;
}

static bool uri_to_local_path(const char *uri, char *out, size_t out_len) {
    if (!uri || !out || out_len < 2) return false;
    out[0] = '\0';
    char tmp[1024];
    snprintf(tmp, sizeof(tmp), "%s", uri);
    trim_and_unquote(tmp);
    const char *src = tmp;
    if (strncmp(src, "file://localhost/", 17) == 0) {
        src += 16;
    } else if (strncmp(src, "file://", 7) == 0) {
        src += 7;
    } else if (src[0] != '/') {
        return false;
    }

    size_t j = 0;
    for (size_t i = 0; src[i] != '\0' && j + 1 < out_len; i++) {
        if (src[i] == '%' && src[i + 1] != '\0' && src[i + 2] != '\0') {
            int hi = hex_digit_val(src[i + 1]);
            int lo = hex_digit_val(src[i + 2]);
            if (hi >= 0 && lo >= 0) {
                out[j++] = (char)((hi << 4) | lo);
                i += 2;
                continue;
            }
        }
        out[j++] = src[i];
    }
    out[j] = '\0';
    if (j >= 4 && strcasecmp(out + j - 4, ".xml") == 0) {
        char xml_path[1024];
        snprintf(xml_path, sizeof(xml_path), "%s", out);
        return extract_xml_wallpaper_path(xml_path, out, out_len);
    }
    return out[0] == '/' && access(out, R_OK) == 0;
}

static void query_gnome_wallpaper_config(
    char *path_out, size_t path_len,
    char *opts_out, size_t opts_len,
    uint32_t *primary_rgb_out
) {
    path_out[0] = '\0';
    snprintf(opts_out, opts_len, "zoom");
    *primary_rgb_out = LR_DEFAULT_BG_RGB;

    FILE *fp = popen(
        "sh -c '"
        "printf \"CS=%s\\n\" \"$(gsettings get org.gnome.desktop.interface color-scheme 2>/dev/null)\"; "
        "printf \"UL=%s\\n\" \"$(gsettings get org.gnome.desktop.background picture-uri 2>/dev/null)\"; "
        "printf \"UD=%s\\n\" \"$(gsettings get org.gnome.desktop.background picture-uri-dark 2>/dev/null)\"; "
        "printf \"OP=%s\\n\" \"$(gsettings get org.gnome.desktop.background picture-options 2>/dev/null)\"; "
        "printf \"PC=%s\\n\" \"$(gsettings get org.gnome.desktop.background primary-color 2>/dev/null)\""
        "'",
        "r"
    );
    if (!fp) return;

    char scheme[64] = {0};
    char uri_light[1024] = {0};
    char uri_dark[1024] = {0};
    char line[1152];
    while (fgets(line, sizeof(line), fp)) {
        if (strncmp(line, "CS=", 3) == 0) {
            snprintf(scheme, sizeof(scheme), "%s", line + 3);
            trim_and_unquote(scheme);
        } else if (strncmp(line, "UL=", 3) == 0) {
            snprintf(uri_light, sizeof(uri_light), "%s", line + 3);
        } else if (strncmp(line, "UD=", 3) == 0) {
            snprintf(uri_dark, sizeof(uri_dark), "%s", line + 3);
        } else if (strncmp(line, "OP=", 3) == 0) {
            snprintf(opts_out, opts_len, "%s", line + 3);
            trim_and_unquote(opts_out);
            if (!opts_out[0]) snprintf(opts_out, opts_len, "zoom");
        } else if (strncmp(line, "PC=", 3) == 0) {
            char pc[64];
            snprintf(pc, sizeof(pc), "%s", line + 3);
            trim_and_unquote(pc);
            parse_hex_color(pc, primary_rgb_out);
        }
    }
    pclose(fp);

    bool prefer_dark = (strstr(scheme, "prefer-dark") != NULL);
    const char *first = prefer_dark ? uri_dark : uri_light;
    const char *second = prefer_dark ? uri_light : uri_dark;
    if (!uri_to_local_path(first, path_out, path_len)) {
        (void)uri_to_local_path(second, path_out, path_len);
    }
}

typedef struct {
    uint8_t *rgba;
    int width;
    int height;
    int stride;
} LRDecodedImage;

static bool decode_wallpaper_gdk(const char *path, LRDecodedImage *out) {
    if (!lr_linux_priv_libs.has_gdk_pixbuf) return false;
    void *pb = lr_linux_priv_libs.gdk_pixbuf_new_from_file(path, NULL);
    if (!pb) return false;

    int w = lr_linux_priv_libs.gdk_pixbuf_get_width(pb);
    int h = lr_linux_priv_libs.gdk_pixbuf_get_height(pb);
    int src_stride = lr_linux_priv_libs.gdk_pixbuf_get_rowstride(pb);
    int nch = lr_linux_priv_libs.gdk_pixbuf_get_n_channels(pb);
    const uint8_t *src = lr_linux_priv_libs.gdk_pixbuf_get_pixels(pb);
    bool ok = false;
    if (src && w > 0 && h > 0 && w <= 16384 && h <= 16384 && (nch == 3 || nch == 4)) {
        enum AVPixelFormat src_fmt = (nch == 4) ? AV_PIX_FMT_RGBA : AV_PIX_FMT_RGB24;
        uint8_t *dst = (uint8_t *)malloc((size_t)w * (size_t)h * 4u);
        if (dst) {
            struct SwsContext *sws = sws_getContext(w, h, src_fmt, w, h, AV_PIX_FMT_RGBA, SWS_POINT, NULL, NULL, NULL);
            if (sws) {
                const uint8_t *s_planes[4] = {src, NULL, NULL, NULL};
                int s_lines[4] = {src_stride, 0, 0, 0};
                uint8_t *d_planes[4] = {dst, NULL, NULL, NULL};
                int d_lines[4] = {w * 4, 0, 0, 0};
                sws_scale(sws, s_planes, s_lines, 0, h, d_planes, d_lines);
                sws_freeContext(sws);
                out->rgba = dst;
                out->width = w;
                out->height = h;
                out->stride = w * 4;
                ok = true;
            } else {
                free(dst);
            }
        }
    }
    lr_linux_priv_libs.g_object_unref(pb);
    return ok;
}

static enum AVCodecID detect_image_codec_id(const uint8_t *buf, size_t len) {
    if (len >= 8 && memcmp(buf, "\x89PNG\r\n\x1a\n", 8) == 0) return AV_CODEC_ID_PNG;
    if (len >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF) return AV_CODEC_ID_MJPEG;
    if (len >= 12 && memcmp(buf, "RIFF", 4) == 0 && memcmp(buf + 8, "WEBP", 4) == 0) return AV_CODEC_ID_WEBP;
    if (len >= 2 && buf[0] == 'B' && buf[1] == 'M') return AV_CODEC_ID_BMP;
    return AV_CODEC_ID_NONE;
}

static bool decode_wallpaper_avcodec(const char *path, LRDecodedImage *out) {
    struct stat st;
    if (stat(path, &st) != 0 || st.st_size <= 0 || st.st_size > 64L * 1024 * 1024) return false;
    FILE *fp = fopen(path, "rb");
    if (!fp) return false;
    size_t fsize = (size_t)st.st_size;
    uint8_t *data = (uint8_t *)malloc(fsize + AV_INPUT_BUFFER_PADDING_SIZE);
    if (!data) {
        fclose(fp);
        return false;
    }
    size_t nread = fread(data, 1, fsize, fp);
    fclose(fp);
    if (nread != fsize) {
        free(data);
        return false;
    }
    memset(data + fsize, 0, AV_INPUT_BUFFER_PADDING_SIZE);

    enum AVCodecID cid = detect_image_codec_id(data, fsize);
    const AVCodec *codec = (cid != AV_CODEC_ID_NONE) ? avcodec_find_decoder(cid) : NULL;
    if (!codec) {
        free(data);
        return false;
    }
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    AVFrame *frame = av_frame_alloc();
    AVPacket *pkt = av_packet_alloc();
    bool ok = false;
    if (ctx && frame && pkt && avcodec_open2(ctx, codec, NULL) == 0) {
        pkt->data = data;
        pkt->size = (int)fsize;
        if (avcodec_send_packet(ctx, pkt) == 0 && avcodec_receive_frame(ctx, frame) == 0 &&
            frame->width > 0 && frame->height > 0 && frame->width <= 16384 && frame->height <= 16384) {
            uint8_t *dst = (uint8_t *)malloc((size_t)frame->width * (size_t)frame->height * 4u);
            if (dst) {
                struct SwsContext *sws = sws_getContext(
                    frame->width, frame->height, (enum AVPixelFormat)frame->format,
                    frame->width, frame->height, AV_PIX_FMT_RGBA, SWS_POINT, NULL, NULL, NULL
                );
                if (sws) {
                    uint8_t *d_planes[4] = {dst, NULL, NULL, NULL};
                    int d_lines[4] = {frame->width * 4, 0, 0, 0};
                    sws_scale(sws, (const uint8_t *const *)frame->data, frame->linesize,
                              0, frame->height, d_planes, d_lines);
                    sws_freeContext(sws);
                    out->rgba = dst;
                    out->width = frame->width;
                    out->height = frame->height;
                    out->stride = frame->width * 4;
                    ok = true;
                } else {
                    free(dst);
                }
            }
        }
    }
    if (pkt) av_packet_free(&pkt);
    if (frame) av_frame_free(&frame);
    if (ctx) avcodec_free_context(&ctx);
    free(data);
    return ok;
}

static bool decode_wallpaper_file(const char *path, LRDecodedImage *out) {
    memset(out, 0, sizeof(*out));
    if (!path || !path[0]) return false;
    if (decode_wallpaper_gdk(path, out)) return true;
    return decode_wallpaper_avcodec(path, out);
}

static void fill_solid_rgb(uint8_t *dst, int w, int h, uint32_t rgb, bool is_bgra) {
    uint8_t r = (uint8_t)((rgb >> 16) & 0xFF);
    uint8_t g = (uint8_t)((rgb >> 8) & 0xFF);
    uint8_t b = (uint8_t)(rgb & 0xFF);
    uint8_t px[4] = {is_bgra ? b : r, g, is_bgra ? r : b, 0xFF};
    size_t total = (size_t)w * (size_t)h;
    for (size_t i = 0; i < total; i++) {
        memcpy(dst + i * 4, px, 4);
    }
}

static void scale_rgba_region(
    const LRDecodedImage *src,
    int sx, int sy, int sw, int sh,
    uint8_t *dst, int dst_stride, int dx, int dy, int dw, int dh,
    enum AVPixelFormat dst_fmt
) {
    if (sw <= 0 || sh <= 0 || dw <= 0 || dh <= 0) return;
    struct SwsContext *sws = sws_getContext(sw, sh, AV_PIX_FMT_RGBA, dw, dh, dst_fmt, SWS_BICUBIC, NULL, NULL, NULL);
    if (!sws) return;
    const uint8_t *s_ptr = src->rgba + (size_t)sy * (size_t)src->stride + (size_t)sx * 4u;
    const uint8_t *s_planes[4] = {s_ptr, NULL, NULL, NULL};
    int s_lines[4] = {src->stride, 0, 0, 0};
    uint8_t *d_ptr = dst + (size_t)dy * (size_t)dst_stride + (size_t)dx * 4u;
    uint8_t *d_planes[4] = {d_ptr, NULL, NULL, NULL};
    int d_lines[4] = {dst_stride, 0, 0, 0};
    sws_scale(sws, s_planes, s_lines, 0, sh, d_planes, d_lines);
    sws_freeContext(sws);
}

static uint8_t *render_wallpaper_to_bgra(
    const LRDecodedImage *src,
    const char *opts,
    uint32_t primary_rgb,
    int root_w, int root_h,
    int gx, int gy, int gw, int gh,
    bool is_bgra
) {
    size_t bytes = (size_t)gw * (size_t)gh * 4u;
    uint8_t *dst = (uint8_t *)malloc(bytes);
    if (!dst) return NULL;
    fill_solid_rgb(dst, gw, gh, primary_rgb, is_bgra);
    if (!src || !src->rgba || src->width <= 0 || src->height <= 0 || strcmp(opts, "none") == 0) {
        return dst;
    }

    enum AVPixelFormat dst_fmt = is_bgra ? AV_PIX_FMT_BGRA : AV_PIX_FMT_RGBA;
    int dst_stride = gw * 4;
    if (strcmp(opts, "stretched") == 0) {
        scale_rgba_region(src, 0, 0, src->width, src->height, dst, dst_stride, 0, 0, gw, gh, dst_fmt);
    } else if (strcmp(opts, "scaled") == 0) {
        double sx_r = (double)gw / src->width;
        double sy_r = (double)gh / src->height;
        double s = (sx_r < sy_r) ? sx_r : sy_r;
        int dw = (int)(src->width * s + 0.5);
        int dh = (int)(src->height * s + 0.5);
        if (dw > gw) dw = gw;
        if (dh > gh) dh = gh;
        scale_rgba_region(src, 0, 0, src->width, src->height, dst, dst_stride, (gw - dw) / 2, (gh - dh) / 2, dw, dh, dst_fmt);
    } else if (strcmp(opts, "centered") == 0) {
        int cw = src->width < gw ? src->width : gw;
        int ch = src->height < gh ? src->height : gh;
        int sx = (src->width - cw) / 2;
        int sy = (src->height - ch) / 2;
        scale_rgba_region(src, sx, sy, cw, ch, dst, dst_stride, (gw - cw) / 2, (gh - ch) / 2, cw, ch, dst_fmt);
    } else if (strcmp(opts, "wallpaper") == 0) {
        uint8_t *tile = (uint8_t *)malloc((size_t)src->width * (size_t)src->height * 4u);
        if (tile) {
            scale_rgba_region(src, 0, 0, src->width, src->height, tile, src->width * 4, 0, 0, src->width, src->height, dst_fmt);
            int ox = ((gx % src->width) + src->width) % src->width;
            int oy = ((gy % src->height) + src->height) % src->height;
            for (int y = 0; y < gh; y++) {
                int ty = (y + oy) % src->height;
                uint8_t *drow = dst + (size_t)y * (size_t)dst_stride;
                const uint8_t *trow = tile + (size_t)ty * (size_t)src->width * 4u;
                for (int x = 0; x < gw; ) {
                    int tx = (x + ox) % src->width;
                    int chunk = src->width - tx;
                    if (chunk > gw - x) chunk = gw - x;
                    memcpy(drow + (size_t)x * 4u, trow + (size_t)tx * 4u, (size_t)chunk * 4u);
                    x += chunk;
                }
            }
            free(tile);
        }
    } else if (strcmp(opts, "spanned") == 0 && root_w > 0 && root_h > 0) {
        double sx_r = (double)root_w / src->width;
        double sy_r = (double)root_h / src->height;
        double s = (sx_r > sy_r) ? sx_r : sy_r;
        double sw_all = root_w / s;
        double sh_all = root_h / s;
        double sx0 = (src->width - sw_all) * 0.5;
        double sy0 = (src->height - sh_all) * 0.5;
        int sx = (int)(sx0 + (double)gx / s);
        int sy = (int)(sy0 + (double)gy / s);
        int cw = (int)((double)gw / s + 0.9999);
        int ch = (int)((double)gh / s + 0.9999);
        if (sx < 0) sx = 0;
        if (sy < 0) sy = 0;
        if (sx + cw > src->width) cw = src->width - sx;
        if (sy + ch > src->height) ch = src->height - sy;
        scale_rgba_region(src, sx, sy, cw, ch, dst, dst_stride, 0, 0, gw, gh, dst_fmt);
    } else {
        // Default: zoom (aspect-fill + center crop to monitor bounds).
        double sx_r = (double)gw / src->width;
        double sy_r = (double)gh / src->height;
        double s = (sx_r > sy_r) ? sx_r : sy_r;
        int cw = (int)((double)gw / s + 0.5);
        int ch = (int)((double)gh / s + 0.5);
        if (cw > src->width) cw = src->width;
        if (ch > src->height) ch = src->height;
        int sx = (src->width - cw) / 2;
        int sy = (src->height - ch) / 2;
        scale_rgba_region(src, sx, sy, cw, ch, dst, dst_stride, 0, 0, gw, gh, dst_fmt);
    }
    return dst;
}

static bool ensure_desktop_bg_cache(
    Display *dpy,
    Window root,
    LRDesktopBgCache *cache,
    int gx, int gy, int gw, int gh
) {
    uint64_t cur_gen = __atomic_load_n(&lr_linux_priv_privacy_bg_gen, __ATOMIC_SEQ_CST);
    if (cache->attempted && cache->gen == cur_gen &&
        cache->gx == gx && cache->gy == gy && cache->gw == gw && cache->gh == gh) {
        return cache->valid;
    }

    // Only release wallpaper pixmap/picture so active win_entries, backdrop, and chrome caches stay valid.
    if (cache->pic && lr_linux_priv_libs.XRenderFreePicture) {
        lr_linux_priv_libs.XRenderFreePicture(dpy, cache->pic);
        cache->pic = 0;
    }
    if (cache->pm) {
        XFreePixmap(dpy, cache->pm);
        cache->pm = 0;
    }
    cache->valid = false;
    cache->gx = gx;
    cache->gy = gy;
    cache->gw = gw;
    cache->gh = gh;
    cache->gen = cur_gen;
    cache->attempted = true;
    cache->fallback_rgb = LR_DEFAULT_BG_RGB;

    char path[1024] = {0};
    char opts[64] = "zoom";
    uint32_t primary_rgb = LR_DEFAULT_BG_RGB;
    query_gnome_wallpaper_config(path, sizeof(path), opts, sizeof(opts), &primary_rgb);
    cache->fallback_rgb = primary_rgb;

    LRDecodedImage img;
    bool has_img = decode_wallpaper_file(path, &img);
    if (!has_img && primary_rgb == LR_DEFAULT_BG_RGB) {
        return false;
    }

    int screen = DefaultScreen(dpy);
    Visual *vis = DefaultVisual(dpy, screen);
    int depth = DefaultDepth(dpy, screen);
    bool is_bgra = (vis->blue_mask < vis->red_mask);
    int root_w = DisplayWidth(dpy, screen);
    int root_h = DisplayHeight(dpy, screen);

    uint8_t *pixels = render_wallpaper_to_bgra(
        has_img ? &img : NULL, opts, primary_rgb, root_w, root_h, gx, gy, gw, gh, is_bgra
    );
    if (img.rgba) free(img.rgba);
    if (!pixels) return false;

    LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, vis);
    if (!fmt) {
        free(pixels);
        return false;
    }

    lr_linux_priv_x11_last_error = 0;
    Pixmap pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
    if (!pm || lr_linux_priv_x11_last_error != 0) {
        free(pixels);
        return false;
    }
    XImage *ximg = XCreateImage(dpy, vis, (unsigned)depth, ZPixmap, 0, (char *)pixels, (unsigned)gw, (unsigned)gh, 32, gw * 4);
    if (!ximg) {
        XFreePixmap(dpy, pm);
        free(pixels);
        return false;
    }
    GC gc = XCreateGC(dpy, pm, 0, NULL);
    XPutImage(dpy, pm, gc, ximg, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
    XFreeGC(dpy, gc);
    // XDestroyImage frees ximg->data (pixels) as well.
    XDestroyImage(ximg);

    lr_linux_priv_x11_last_error = 0;
    LRXRenderID pic = lr_linux_priv_libs.XRenderCreatePicture(dpy, pm, fmt, 0, NULL);
    XSync(dpy, False);
    if (!pic || lr_linux_priv_x11_last_error != 0) {
        XFreePixmap(dpy, pm);
        return false;
    }

    cache->pm = pm;
    cache->pic = pic;
    cache->valid = true;
    return true;
}

static bool composite_one_window_entry(
    Display *dpy,
    const LRViewableWinEntry *ent,
    LRXRenderID dst_pic,
    int gx, int gy
) {
    if (ent->wpic) {
        lr_linux_priv_libs.XRenderComposite(
            dpy,
            LR_PICT_OP_OVER,
            ent->wpic,
            0,
            dst_pic,
            0, 0, 0, 0,
            ent->x - gx,
            ent->y - gy,
            (unsigned)ent->width,
            (unsigned)ent->height
        );
        return true;
    }
    LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, ent->visual);
    if (!fmt) return false;

    lr_linux_priv_x11_last_error = 0;
    Pixmap wpm = lr_linux_priv_libs.XCompositeNameWindowPixmap(dpy, ent->w);
    if (!wpm || lr_linux_priv_x11_last_error != 0) return false;

    bool ok = false;
    lr_linux_priv_x11_last_error = 0;
    LRXRenderID wpic = lr_linux_priv_libs.XRenderCreatePicture(dpy, wpm, fmt, 0, NULL);
    if (wpic && lr_linux_priv_x11_last_error == 0) {
        lr_linux_priv_libs.XRenderComposite(
            dpy,
            LR_PICT_OP_OVER,
            wpic,
            0,
            dst_pic,
            0, 0, 0, 0,
            ent->x - gx,
            ent->y - gy,
            (unsigned)ent->width,
            (unsigned)ent->height
        );
        lr_linux_priv_libs.XRenderFreePicture(dpy, wpic);
        ok = true;
    }
    XFreePixmap(dpy, wpm);
    return ok;
}

static void draw_shell_chrome_strips(
    Display *dpy,
    Window root,
    LRXRenderID dst_pic,
    int gw, int gh,
    LRDesktopBgCache *bg_cache
) {
    if (!bg_cache || !ensure_desktop_chrome_cache(dpy, root, bg_cache, gw, gh)) return;
    int top_h = bg_cache->chrome_top_h;
    int left_w = bg_cache->chrome_left_w;
    int right_w = bg_cache->chrome_right_w;
    int bottom_h = bg_cache->chrome_bottom_h;
    int mid_h = gh - top_h - bottom_h;
    if (bg_cache->chrome_pic[0] && top_h > 0) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[0], 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)top_h);
    }
    if (bg_cache->chrome_pic[1] && left_w > 0 && mid_h > 0) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[1], 0, dst_pic,
                                     0, 0, 0, 0, 0, top_h, (unsigned)left_w, (unsigned)mid_h);
    }
    if (bg_cache->chrome_pic[2] && right_w > 0 && mid_h > 0) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[2], 0, dst_pic,
                                     0, 0, 0, 0, gw - right_w, top_h, (unsigned)right_w, (unsigned)mid_h);
    }
    if (bg_cache->chrome_pic[3] && bottom_h > 0) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[3], 0, dst_pic,
                                     0, 0, 0, 0, 0, gh - bottom_h, (unsigned)gw, (unsigned)bottom_h);
    }
}

static bool refresh_viewable_window_list(
    Display *dpy,
    Window root,
    LRDesktopBgCache *cache,
    int gx, int gy, int gw, int gh,
    Window exclude_win
) {
    if (!cache->substruct_selected) {
        lr_linux_priv_x11_last_error = 0;
        XSelectInput(dpy, root, SubstructureNotifyMask);
        cache->substruct_selected = true;
    }
    // Non-blocking drain of root SubstructureNotify events to invalidate on map/unmap/move/restack.
    (void)XEventsQueued(dpy, QueuedAfterReading);
    XEvent ev;
    while (XCheckMaskEvent(dpy, SubstructureNotifyMask, &ev)) {
        cache->win_list_valid = false;
    }

    uint64_t now_us = lr_linux_priv_monotonic_us();
    bool geom_same = (cache->win_gx == gx && cache->win_gy == gy &&
                      cache->win_gw == gw && cache->win_gh == gh &&
                      cache->win_exclude == exclude_win);
    if (cache->win_list_valid && geom_same && (now_us - cache->win_scan_us) < 500000ULL) {
        return true;
    }

    if (cache->atom_wm_window_type == None) {
        cache->atom_wm_window_type = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE", False);
    }
    if (cache->atom_wm_type_desktop == None) {
        cache->atom_wm_type_desktop = XInternAtom(dpy, "_NET_WM_WINDOW_TYPE_DESKTOP", False);
    }

    Window r_ret = None, p_ret = None;
    Window *children = NULL;
    unsigned int nchildren = 0;
    if (!XQueryTree(dpy, root, &r_ret, &p_ret, &children, &nchildren)) {
        return false;
    }

    free_viewable_win_entries(dpy, cache);
    if (children && nchildren > 0) {
        for (unsigned int i = 0; i < nchildren; i++) {
            Window w = children[i];
            if (w == exclude_win) continue;

            XWindowAttributes attr;
            lr_linux_priv_x11_last_error = 0;
            if (!XGetWindowAttributes(dpy, w, &attr) || lr_linux_priv_x11_last_error != 0) continue;
            if (attr.map_state != IsViewable || attr.class != InputOutput) continue;
            if (attr.width <= 0 || attr.height <= 0) continue;
            if (attr.x + attr.width <= gx || attr.x >= gx + gw ||
                attr.y + attr.height <= gy || attr.y >= gy + gh) {
                continue;
            }

            if (cache->win_count >= cache->win_cap) {
                int new_cap = (cache->win_cap == 0) ? 16 : cache->win_cap * 2;
                LRViewableWinEntry *grown = (LRViewableWinEntry *)realloc(
                    cache->win_entries, (size_t)new_cap * sizeof(LRViewableWinEntry)
                );
                if (!grown) break;
                cache->win_entries = grown;
                cache->win_cap = new_cap;
            }

            bool is_desk = is_desktop_window_cached(dpy, w, cache->atom_wm_window_type, cache->atom_wm_type_desktop);
            bool is_top = attr.override_redirect ||
                          (window_covers_rect(&attr, gx, gy, gw, gh) && !is_desk);
            LRViewableWinEntry *e = &cache->win_entries[cache->win_count++];
            e->w = w;
            e->x = attr.x;
            e->y = attr.y;
            e->width = attr.width;
            e->height = attr.height;
            e->visual = attr.visual;
            e->is_top = is_top;
            e->is_desktop = is_desk;
            e->wpm = 0;
            e->wpic = 0;
            LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, attr.visual);
            if (fmt) {
                lr_linux_priv_x11_last_error = 0;
                Pixmap wpm = lr_linux_priv_libs.XCompositeNameWindowPixmap(dpy, w);
                XSync(dpy, False);
                if (wpm && lr_linux_priv_x11_last_error == 0) {
                    lr_linux_priv_x11_last_error = 0;
                    LRXRenderID wpic = lr_linux_priv_libs.XRenderCreatePicture(dpy, wpm, fmt, 0, NULL);
                    XSync(dpy, False);
                    if (wpic && lr_linux_priv_x11_last_error == 0) {
                        e->wpm = wpm;
                        e->wpic = wpic;
                    } else {
                        XFreePixmap(dpy, wpm);
                    }
                }
            }
        }
        XFree(children);
    } else if (children) {
        XFree(children);
    }

    cache->win_gx = gx;
    cache->win_gy = gy;
    cache->win_gw = gw;
    cache->win_gh = gh;
    cache->win_exclude = exclude_win;
    cache->win_scan_us = now_us;
    cache->win_list_valid = true;
    return true;
}

static bool ensure_precomposited_backdrop(
    Display *dpy,
    Window root,
    LRDesktopBgCache *cache,
    int gx, int gy, int gw, int gh
) {
    bool has_desktop = false;
    for (int i = 0; i < cache->win_count; i++) {
        if (cache->win_entries[i].is_desktop && cache->win_entries[i].wpic) {
            has_desktop = true;
            break;
        }
    }
    if (!has_desktop) return false;

    uint64_t cur_gen = __atomic_load_n(&lr_linux_priv_privacy_bg_gen, __ATOMIC_SEQ_CST);
    uint64_t now_us = lr_linux_priv_monotonic_us();
    if (cache->backdrop_pm && cache->backdrop_pic && cache->backdrop_valid &&
        cache->backdrop_gw == gw && cache->backdrop_gh == gh &&
        cache->backdrop_gen == cur_gen && (now_us - cache->backdrop_ts_us) < 1000000ULL) {
        return true;
    }

    if (!cache->backdrop_pm || !cache->backdrop_pic ||
        cache->backdrop_gw != gw || cache->backdrop_gh != gh) {
        if (cache->backdrop_pic && lr_linux_priv_libs.XRenderFreePicture) {
            lr_linux_priv_libs.XRenderFreePicture(dpy, cache->backdrop_pic);
            cache->backdrop_pic = 0;
        }
        if (cache->backdrop_pm) {
            XFreePixmap(dpy, cache->backdrop_pm);
            cache->backdrop_pm = 0;
        }
        int screen = DefaultScreen(dpy);
        int depth = DefaultDepth(dpy, screen);
        LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
        lr_linux_priv_x11_last_error = 0;
        cache->backdrop_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
        if (cache->backdrop_pm && fmt && lr_linux_priv_x11_last_error == 0) {
            lr_linux_priv_x11_last_error = 0;
            cache->backdrop_pic = lr_linux_priv_libs.XRenderCreatePicture(dpy, cache->backdrop_pm, fmt, 0, NULL);
        }
        if (!cache->backdrop_pm || !cache->backdrop_pic || lr_linux_priv_x11_last_error != 0) {
            cache->backdrop_valid = false;
            return false;
        }
        cache->backdrop_gw = gw;
        cache->backdrop_gh = gh;
    }

    if (ensure_desktop_bg_cache(dpy, root, cache, gx, gy, gw, gh)) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, cache->pic, 0, cache->backdrop_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
    } else {
        uint32_t rgb = cache->fallback_rgb ? cache->fallback_rgb : LR_DEFAULT_BG_RGB;
        unsigned short r = (unsigned short)(((rgb >> 16) & 0xFF) * 257u);
        unsigned short g = (unsigned short)(((rgb >> 8) & 0xFF) * 257u);
        unsigned short b = (unsigned short)((rgb & 0xFF) * 257u);
        LRXRenderColor bg = {r, g, b, 0xFFFF};
        lr_linux_priv_libs.XRenderFillRectangle(dpy, LR_PICT_OP_SRC, cache->backdrop_pic, &bg, 0, 0, (unsigned)gw, (unsigned)gh);
    }

    for (int i = 0; i < cache->win_count; i++) {
        const LRViewableWinEntry *ent = &cache->win_entries[i];
        if (!ent->is_desktop || !ent->wpic) continue;
        (void)composite_one_window_entry(dpy, ent, cache->backdrop_pic, gx, gy);
    }

    cache->backdrop_gen = cur_gen;
    cache->backdrop_ts_us = now_us;
    cache->backdrop_valid = true;
    return true;
}

bool lr_linux_priv_composite_desktop_excluding_window(
    Display *dpy,
    Window root,
    LRXRenderID dst_pic,
    int gx, int gy, int gw, int gh,
    Window exclude_win,
    LRDesktopBgCache *bg_cache,
    bool sync_after
) {
    lr_linux_priv_ensure_priv_libs();
    if (!lr_linux_priv_libs.has_comp_render || !dst_pic || exclude_win == None) {
        return false;
    }
    if (bg_cache) {
        if (!bg_cache->ext_checked) {
            int ev_base = 0, err_base = 0;
            bg_cache->ext_ok = lr_linux_priv_libs.XCompositeQueryExtension(dpy, &ev_base, &err_base) &&
                               lr_linux_priv_libs.XRenderQueryExtension(dpy, &ev_base, &err_base);
            bg_cache->ext_checked = true;
        }
        if (!bg_cache->ext_ok) return false;
        if (!refresh_viewable_window_list(dpy, root, bg_cache, gx, gy, gw, gh, exclude_win)) {
            return false;
        }
    } else {
        int ev_base = 0, err_base = 0;
        if (!lr_linux_priv_libs.XCompositeQueryExtension(dpy, &ev_base, &err_base) ||
            !lr_linux_priv_libs.XRenderQueryExtension(dpy, &ev_base, &err_base)) {
            return false;
        }
    }

    // Pass 1: Wallpaper / root background (or pre-composited wallpaper + DING desktop layer).
    bool bg_drawn = try_composite_root_pixmap(dpy, root, dst_pic, gx, gy, gw, gh, bg_cache);
    bool skip_desktop = false;
    if (!bg_drawn && bg_cache && ensure_precomposited_backdrop(dpy, root, bg_cache, gx, gy, gw, gh)) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->backdrop_pic, 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        bg_drawn = true;
        skip_desktop = true;
    }
    if (!bg_drawn && bg_cache && ensure_desktop_bg_cache(dpy, root, bg_cache, gx, gy, gw, gh)) {
        lr_linux_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->pic, 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        bg_drawn = true;
    }
    if (!bg_drawn) {
        uint32_t rgb = bg_cache ? bg_cache->fallback_rgb : LR_DEFAULT_BG_RGB;
        unsigned short r = (unsigned short)(((rgb >> 16) & 0xFF) * 257u);
        unsigned short g = (unsigned short)(((rgb >> 8) & 0xFF) * 257u);
        unsigned short b = (unsigned short)((rgb & 0xFF) * 257u);
        LRXRenderColor bg = {r, g, b, 0xFFFF};
        lr_linux_priv_libs.XRenderFillRectangle(dpy, LR_PICT_OP_SRC, dst_pic, &bg, 0, 0, (unsigned)gw, (unsigned)gh);
    }

    if (bg_cache) {
        bool any_failed = false;
        // Pass 2: Normal windows (and desktop icons if not already in pre-composited backdrop).
        for (int i = 0; i < bg_cache->win_count; i++) {
            const LRViewableWinEntry *ent = &bg_cache->win_entries[i];
            if (ent->is_top || (skip_desktop && ent->is_desktop)) continue;
            if (!composite_one_window_entry(dpy, ent, dst_pic, gx, gy)) {
                any_failed = true;
            }
        }
        // Pass 3: GNOME Shell chrome strips (top menu bar and dock).
        draw_shell_chrome_strips(dpy, root, dst_pic, gw, gh, bg_cache);
        // Pass 4: Fullscreen windows and override-redirect popups/menus/tooltips above chrome.
        for (int i = 0; i < bg_cache->win_count; i++) {
            const LRViewableWinEntry *ent = &bg_cache->win_entries[i];
            if (!ent->is_top) continue;
            if (!composite_one_window_entry(dpy, ent, dst_pic, gx, gy)) {
                any_failed = true;
            }
        }
        if (any_failed) {
            bg_cache->win_list_valid = false;
            bg_cache->backdrop_valid = false;
        }
    } else {
        Window r_ret = None, p_ret = None;
        Window *children = NULL;
        unsigned int nchildren = 0;
        if (!XQueryTree(dpy, root, &r_ret, &p_ret, &children, &nchildren)) {
            return false;
        }
        if (children) {
            for (unsigned int i = 0; i < nchildren; i++) {
                Window w = children[i];
                if (w == exclude_win) continue;
                XWindowAttributes attr;
                lr_linux_priv_x11_last_error = 0;
                if (!XGetWindowAttributes(dpy, w, &attr) || lr_linux_priv_x11_last_error != 0) continue;
                if (attr.map_state != IsViewable || attr.class != InputOutput) continue;
                if (attr.width <= 0 || attr.height <= 0) continue;
                if (attr.x + attr.width <= gx || attr.x >= gx + gw ||
                    attr.y + attr.height <= gy || attr.y >= gy + gh) {
                    continue;
                }
                LRViewableWinEntry ent = {w, attr.x, attr.y, attr.width, attr.height, attr.visual, false, false, 0, 0};
                (void)composite_one_window_entry(dpy, &ent, dst_pic, gx, gy);
            }
            XFree(children);
        }
    }

    if (sync_after) {
        XSync(dpy, False);
    }
    return true;
}

