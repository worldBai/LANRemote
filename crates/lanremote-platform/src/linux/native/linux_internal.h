#ifndef LANREMOTE_LINUX_INTERNAL_H
#define LANREMOTE_LINUX_INTERNAL_H

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include "linux_bridge.h"

#include <X11/Xatom.h>
#include <X11/Xlib.h>
#include <X11/Xutil.h>
#include <X11/extensions/XShm.h>
#include <X11/extensions/Xfixes.h>
#include <X11/extensions/Xrandr.h>
#include <X11/keysym.h>

#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libswscale/swscale.h>

#include <ctype.h>
#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/joystick.h>
#include <linux/uinput.h>
#include <math.h>
#include <poll.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <sys/ioctl.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

// Shared XShape / XRender / XComposite constants
#define LR_SHAPE_INPUT 2
#define LR_PICT_OP_OVER 3
#define LR_COMPOSITE_REDIRECT_AUTOMATIC 0
#define LR_PICT_OP_SRC 1
#define LR_PICT_STD_ARGB32 0
#define LR_PICT_STD_RGB24 1
#define LR_DEFAULT_BG_RGB 0x181B22u

// Shared XRender & dlopen library table types
typedef unsigned long LRXRenderID;
typedef struct {
    short red, redMask;
    short green, greenMask;
    short blue, blueMask;
    short alpha, alphaMask;
} LRXRenderDirectFormat;
typedef struct {
    LRXRenderID id;
    int type;
    int depth;
    LRXRenderDirectFormat direct;
    Colormap colormap;
} LRXRenderPictFormat;
typedef struct {
    unsigned short red, green, blue, alpha;
} LRXRenderColor;

typedef struct {
    bool loaded;
    bool has_comp_render;
    bool has_cairo_pango;
    bool has_gdk_pixbuf;
    // libXcomposite
    Bool (*XCompositeQueryExtension)(Display *, int *, int *);
    void (*XCompositeRedirectSubwindows)(Display *, Window, int);
    Pixmap (*XCompositeNameWindowPixmap)(Display *, Window);
    // libXrender
    Bool (*XRenderQueryExtension)(Display *, int *, int *);
    LRXRenderPictFormat *(*XRenderFindVisualFormat)(Display *, const Visual *);
    LRXRenderPictFormat *(*XRenderFindStandardFormat)(Display *, int);
    LRXRenderID (*XRenderCreatePicture)(Display *, Drawable, const LRXRenderPictFormat *, unsigned long, const void *);
    void (*XRenderFreePicture)(Display *, LRXRenderID);
    void (*XRenderComposite)(Display *, int, LRXRenderID, LRXRenderID, LRXRenderID, int, int, int, int, int, int, unsigned int, unsigned int);
    void (*XRenderFillRectangle)(Display *, int, LRXRenderID, const LRXRenderColor *, int, int, unsigned int, unsigned int);
    // libgdk_pixbuf (optional, preferred wallpaper decoder)
    void *(*gdk_pixbuf_new_from_file)(const char *, void **);
    int (*gdk_pixbuf_get_width)(const void *);
    int (*gdk_pixbuf_get_height)(const void *);
    int (*gdk_pixbuf_get_rowstride)(const void *);
    int (*gdk_pixbuf_get_n_channels)(const void *);
    const uint8_t *(*gdk_pixbuf_get_pixels)(const void *);
    // libcairo
    void *(*cairo_xlib_surface_create)(Display *, Drawable, Visual *, int, int);
    void *(*cairo_create)(void *);
    void (*cairo_destroy)(void *);
    void (*cairo_surface_destroy)(void *);
    void (*cairo_set_source_rgb)(void *, double, double, double);
    void (*cairo_set_source_rgba)(void *, double, double, double, double);
    void (*cairo_rectangle)(void *, double, double, double, double);
    void (*cairo_new_sub_path)(void *);
    void (*cairo_arc)(void *, double, double, double, double, double);
    void (*cairo_close_path)(void *);
    void (*cairo_fill)(void *);
    void (*cairo_fill_preserve)(void *);
    void (*cairo_stroke)(void *);
    void (*cairo_set_line_width)(void *, double);
    void (*cairo_move_to)(void *, double, double);
    void (*cairo_paint)(void *);
    // libpangocairo / libpango / libgobject
    void *(*pango_cairo_create_layout)(void *);
    void (*pango_layout_set_text)(void *, const char *, int);
    void *(*pango_font_description_from_string)(const char *);
    void (*pango_layout_set_font_description)(void *, const void *);
    void (*pango_font_description_free)(void *);
    void (*pango_layout_get_pixel_size)(void *, int *, int *);
    void (*pango_cairo_show_layout)(void *, void *);
    void (*g_object_unref)(void *);
} LRX11PrivacyLibs;

// Shared offscreen desktop compositor cache types
typedef struct {
    Window w;
    int x, y, width, height;
    Visual *visual;
    bool is_top;
    bool is_desktop;
    Pixmap wpm;
    LRXRenderID wpic;
} LRViewableWinEntry;

typedef struct {
    Pixmap pm;
    LRXRenderID pic;
    int gx, gy, gw, gh;
    uint64_t gen;
    bool valid;
    bool attempted;
    uint32_t fallback_rgb;
    // Pre-composited wallpaper + _NET_WM_WINDOW_TYPE_DESKTOP layer (saves 99MB/frame @ 4K)
    Pixmap backdrop_pm;
    LRXRenderID backdrop_pic;
    int backdrop_gw, backdrop_gh;
    uint64_t backdrop_gen;
    uint64_t backdrop_ts_us;
    bool backdrop_valid;
    // Cached GNOME Shell chrome strips (top menu bar / dock)
    uint64_t chrome_gen;
    int chrome_gw, chrome_gh;
    int chrome_top_h, chrome_left_w, chrome_right_w, chrome_bottom_h;
    Pixmap chrome_pm[4];      // 0=top, 1=left, 2=right, 3=bottom
    LRXRenderID chrome_pic[4];
    // Cached X11 extensions, atoms, and root-pixmap probe throttle
    bool ext_checked;
    bool ext_ok;
    Atom atom_xrootpmap;
    Atom atom_esetroot;
    Atom atom_wm_window_type;
    Atom atom_wm_type_desktop;
    uint64_t root_pmap_probe_us;
    bool has_root_pmap;
    // Event-driven viewable window list cache (avoids 38+ XGetWindowAttributes round-trips/frame)
    bool substruct_selected;
    bool win_list_valid;
    int win_gx, win_gy, win_gw, win_gh;
    Window win_exclude;
    uint64_t win_scan_us;
    LRViewableWinEntry *win_entries;
    int win_count;
    int win_cap;
} LRDesktopBgCache;

// Shared H.264/H.265 encoder instance layout (accessed by capture async encode handoff)
struct LRLinuxH264Encoder {
    AVCodecContext *avctx;
    AVBufferRef *hw_device_ctx;
    AVFrame *frame;
    AVFrame *wrap_frame;
    AVFrame *hw_frame;
    AVPacket *pkt;
    struct SwsContext *sws;
    enum AVPixelFormat sw_pix_fmt;
    bool use_hw_transfer;
    bool is_hevc;
    uint32_t width;
    uint32_t height;
    uint32_t src_w;
    uint32_t src_h;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int32_t gpu_pref;
    char name[48];
    LRLinuxEncodedPacketCb cb;
    void *ctx;
    int64_t frame_idx;
    pthread_mutex_t lock;
};

// Shared CUDA driver API dynamic loader types (used by NVDEC readback & GLX->CUDA zero-copy)
typedef int LRCUresult;
typedef void *LRCUcontext;
typedef void *LRCUgraphicsResource;
typedef void *LRCUarray;
typedef uint64_t LRCUdeviceptr;

typedef struct {
    size_t srcXInBytes, srcY;
    int srcMemoryType;
    const void *srcHost;
    LRCUdeviceptr srcDevice;
    LRCUarray srcArray;
    size_t srcPitch;
    size_t dstXInBytes, dstY;
    int dstMemoryType;
    void *dstHost;
    LRCUdeviceptr dstDevice;
    LRCUarray dstArray;
    size_t dstPitch;
    size_t WidthInBytes;
    size_t Height;
} LRCUDA_MEMCPY2D_v2;

typedef struct {
    LRCUcontext cuda_ctx;
    void *internal;
    void *stream;
} LRAVCUDADeviceContext;

// Cross-file internal globals
extern _Thread_local int lr_linux_priv_x11_last_error;
extern volatile uint64_t lr_linux_priv_display_geom_gen;
extern volatile int32_t lr_linux_priv_nvenc_preset;
extern volatile uint64_t lr_linux_priv_nvenc_cfg_gen;

extern LRX11PrivacyLibs lr_linux_priv_libs;
extern volatile uint64_t lr_linux_priv_privacy_bg_gen;

extern pthread_mutex_t lr_linux_priv_privacy_mutex;
extern volatile Window lr_linux_priv_curtain_win;
extern volatile uint64_t lr_linux_priv_last_remote_click_us;
extern volatile uint64_t lr_linux_priv_label_gen;
extern char lr_linux_priv_hotkey_label[96];
extern volatile int lr_linux_priv_curtain_gx;
extern volatile int lr_linux_priv_curtain_gy;
extern volatile int lr_linux_priv_curtain_btn_gx;
extern volatile int lr_linux_priv_curtain_btn_gy;
extern volatile int lr_linux_priv_curtain_btn_w;
extern volatile int lr_linux_priv_curtain_btn_h;

// Common & dynamic loading helpers (linux_common_gpu.c)
void lr_linux_priv_write_err(char *buf, int32_t len, const char *msg);
uint64_t lr_linux_priv_monotonic_us(void);
void *lr_linux_priv_dl_sym_either(void *h, const char *a, const char *b);

// XRandR geometry lookup (linux_display.c)
bool lr_linux_priv_get_output_geometry(
    Display *dpy,
    uint32_t display_id,
    int *out_x,
    int *out_y,
    int *out_w,
    int *out_h,
    RRCrtc *out_crtc
);

// Input pointer mapping cache invalidation (linux_input_shell.c)
void lr_linux_priv_invalidate_pointer_cache(void);

// XComposite / XRender 4-pass window-excluding compositor (linux_compositor.c)
void lr_linux_priv_ensure_priv_libs(void);
void lr_linux_priv_desktop_bg_cache_destroy(Display *dpy, LRDesktopBgCache *cache);
void lr_linux_priv_clear_shell_chrome_snapshot(void);
void lr_linux_priv_capture_shell_chrome_snapshot(
    Display *dpy,
    Window root,
    int gx,
    int gy,
    int gw,
    int gh
);
bool lr_linux_priv_composite_desktop_excluding_window(
    Display *dpy,
    Window root,
    LRXRenderID dst_pic,
    int gx,
    int gy,
    int gw,
    int gh,
    Window exclude_win,
    LRDesktopBgCache *bg_cache,
    bool sync_after
);

// Window manager inspection (linux_privacy.c)
bool lr_linux_priv_is_gnome_shell_wm(Display *dpy);

// Codec helpers shared with capture / zero-copy NVENC pipeline (linux_codec.c)
bool lr_linux_priv_packet_has_sps(const uint8_t *data, size_t len, bool is_hevc);
void lr_linux_priv_apply_nvenc_preset_opts(
    AVDictionary **opts,
    bool is_hevc_enc,
    int32_t preset_tier
);
LRLinuxH264Encoder *lr_linux_priv_h264_encoder_create_ex(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool prefer_bgr0,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx
);

#endif // LANREMOTE_LINUX_INTERNAL_H
