#define _GNU_SOURCE
#include "linux_internal.h"

// ============================================================================
// X11 MIT-SHM Screen Capture Pipeline
// ============================================================================

struct LRLinuxCaptureSession {
    pthread_t thread;
    pthread_mutex_t lock;
    pthread_cond_t init_cond;
    bool init_done;
    bool init_ok;
    bool running;
    bool dirty_cfg;
    bool force_keyframe;
    bool show_cursor;
    bool is_hevc;
    uint32_t display_id;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    uint32_t bitrate_kbps;
    int32_t gpu_pref;
    char encoder_name[48];
    LRLinuxEncodedPacketCb cb;
    void *ctx;
};

static void composite_cursor(Display *dpy, uint8_t *bgra, int gx, int gy, int gw, int gh, int stride) {
    if (!bgra || gw <= 0 || gh <= 0 || stride < gw * 4) return;
    XFixesCursorImage *cur = XFixesGetCursorImage(dpy);
    if (!cur || !cur->pixels) {
        if (cur) XFree(cur);
        return;
    }
    int cx = cur->x - (int)cur->xhot - gx;
    int cy = cur->y - (int)cur->yhot - gy;

    for (int y = 0; y < cur->height; y++) {
        int dy = cy + y;
        if (dy < 0 || dy >= gh) continue;
        uint8_t *drow = bgra + (size_t)dy * (size_t)stride;
        for (int x = 0; x < cur->width; x++) {
            int dx = cx + x;
            if (dx < 0 || dx >= gw) continue;
            unsigned long p = cur->pixels[y * cur->width + x];
            uint32_t a = (uint32_t)((p >> 24) & 0xFF);
            if (a == 0) continue;
            uint32_t r = (uint32_t)((p >> 16) & 0xFF);
            uint32_t g = (uint32_t)((p >> 8) & 0xFF);
            uint32_t b = (uint32_t)(p & 0xFF);
            uint8_t *px = drow + (size_t)dx * 4;
            if (a == 255) {
                px[0] = (uint8_t)b;
                px[1] = (uint8_t)g;
                px[2] = (uint8_t)r;
                px[3] = 255;
            } else {
                // XFixesCursorImage pixels are premultiplied ARGB (source-over).
                uint32_t inv = 255 - a;
                uint32_t nb = b + (px[0] * inv + 127) / 255;
                uint32_t ng = g + (px[1] * inv + 127) / 255;
                uint32_t nr = r + (px[2] * inv + 127) / 255;
                px[0] = (uint8_t)(nb > 255 ? 255 : nb);
                px[1] = (uint8_t)(ng > 255 ? 255 : ng);
                px[2] = (uint8_t)(nr > 255 ? 255 : nr);
                px[3] = 255;
            }
        }
    }
    XFree(cur);
}

typedef struct LREncodeHandoff {
    pthread_mutex_t lock;
    pthread_cond_t cond;
    LRLinuxCaptureSession *sess;
    LRLinuxH264Encoder *enc;
    const uint8_t *slot_ptrs[2];
    uint32_t slot_w[2];
    uint32_t slot_h[2];
    uint32_t slot_stride[2];
    uint64_t slot_pts[2];
    bool slot_force_kf[2];
    int pending_idx;
    int encoding_idx;
    bool dirty_cfg;
    bool stop;
    uint32_t cfg_w;
    uint32_t cfg_h;
    uint32_t cfg_fps;
    uint32_t cfg_br;
    int32_t cfg_gpu_pref;
    bool cfg_is_hevc;
    bool enc_is_native;
    bool enc_is_hevc;
} LREncodeHandoff;

static void *encode_thread_fn(void *arg) {
    LREncodeHandoff *ho = (LREncodeHandoff *)arg;
    while (true) {
        pthread_mutex_lock(&ho->lock);
        while (!ho->stop && ho->pending_idx < 0) {
            pthread_cond_wait(&ho->cond, &ho->lock);
        }
        if (ho->stop) {
            pthread_mutex_unlock(&ho->lock);
            break;
        }
        int idx = ho->pending_idx;
        ho->pending_idx = -1;
        ho->encoding_idx = idx;

        const uint8_t *ptr = ho->slot_ptrs[idx];
        uint32_t sw = ho->slot_w[idx];
        uint32_t sh = ho->slot_h[idx];
        uint32_t stride = ho->slot_stride[idx];
        uint64_t pts = ho->slot_pts[idx];
        bool force_kf = ho->slot_force_kf[idx];
        bool is_native = (ho->cfg_w == sw && ho->cfg_h == sh);
        bool cfg_hevc = ho->cfg_is_hevc;
        uint32_t cw = ho->cfg_w;
        uint32_t ch = ho->cfg_h;
        uint32_t cfps = ho->cfg_fps;
        uint32_t cbr = ho->cfg_br;
        int32_t cgpu = ho->cfg_gpu_pref;
        bool bitrate_only = false;
        if (ho->dirty_cfg && ho->enc && ho->enc->avctx &&
            (is_native == ho->enc_is_native) && (cfg_hevc == ho->enc_is_hevc) &&
            cw == ho->enc->width && ch == ho->enc->height &&
            cfps == ho->enc->fps && cgpu == ho->enc->gpu_pref &&
            cbr != ho->enc->bitrate_kbps) {
            const char *en = ho->enc->name;
            if (strstr(en, "NVENC") || strstr(en, "x264") || strstr(en, "x265")) {
                bitrate_only = true;
            }
        }
        bool need_reenc = !bitrate_only &&
            (ho->dirty_cfg || (is_native != ho->enc_is_native) || (cfg_hevc != ho->enc_is_hevc));
        if (bitrate_only) {
            ho->dirty_cfg = false;
            AVCodecContext *c = ho->enc->avctx;
            int64_t bps = (int64_t)cbr * 1000;
            c->bit_rate = bps;
            c->rc_max_rate = bps * 5 / 4;
            int64_t vbv = bps / 2;
            if (vbv < 500000) vbv = 500000;
            c->rc_buffer_size = (int)vbv;
            ho->enc->bitrate_kbps = cbr;
        } else if (need_reenc) {
            ho->dirty_cfg = false;
        }
        pthread_mutex_unlock(&ho->lock);

        if (need_reenc) {
            LRLinuxH264Encoder *new_enc = lr_linux_priv_h264_encoder_create_ex(
                cw, ch, cfps, cbr, cgpu, is_native, cfg_hevc, ho->sess->cb, ho->sess->ctx
            );
            if (new_enc) {
                if (ho->enc) lr_linux_h264_encoder_destroy(ho->enc);
                ho->enc = new_enc;
                ho->enc_is_native = is_native;
                ho->enc_is_hevc = cfg_hevc;
                pthread_mutex_lock(&ho->sess->lock);
                snprintf(
                    ho->sess->encoder_name,
                    sizeof(ho->sess->encoder_name),
                    "%s",
                    lr_linux_h264_encoder_name(ho->enc)
                );
                pthread_mutex_unlock(&ho->sess->lock);
                force_kf = true;
            }
        }

        if (ho->enc && ptr) {
            lr_linux_h264_encoder_encode_bgra(ho->enc, ptr, sw, sh, stride, pts, force_kf);
        }

        pthread_mutex_lock(&ho->lock);
        ho->encoding_idx = -1;
        pthread_cond_signal(&ho->cond);
        pthread_mutex_unlock(&ho->lock);
    }
    return NULL;
}

static void destroy_shm_slot(Display *dpy, XImage **img, XShmSegmentInfo *shminfo) {
    if (*img) {
        XShmDetach(dpy, shminfo);
        XDestroyImage(*img);
        shmdt(shminfo->shmaddr);
        shmctl(shminfo->shmid, IPC_RMID, NULL);
        *img = NULL;
    }
}

static bool init_shm_slot(Display *dpy, int screen, int gw, int gh, XImage **img, XShmSegmentInfo *shminfo) {
    *img = XShmCreateImage(
        dpy, DefaultVisual(dpy, screen), (unsigned)DefaultDepth(dpy, screen),
        ZPixmap, NULL, shminfo, (unsigned)gw, (unsigned)gh
    );
    if (!*img) return false;
    size_t bytes = (size_t)(*img)->bytes_per_line * (size_t)(*img)->height;
    shminfo->shmid = shmget(IPC_PRIVATE, bytes, IPC_CREAT | 0600);
    if (shminfo->shmid < 0) {
        XDestroyImage(*img);
        *img = NULL;
        return false;
    }
    shminfo->shmaddr = (*img)->data = (char *)shmat(shminfo->shmid, NULL, 0);
    shminfo->readOnly = False;
    lr_linux_priv_x11_last_error = 0;
    if (shminfo->shmaddr == (char *)-1 || !XShmAttach(dpy, shminfo)) {
        if (shminfo->shmaddr != (char *)-1) shmdt(shminfo->shmaddr);
        shmctl(shminfo->shmid, IPC_RMID, NULL);
        XDestroyImage(*img);
        *img = NULL;
        return false;
    }
    XSync(dpy, False);
    // Mark segment for removal immediately so the kernel reclaims it even on SIGKILL/crash.
    shmctl(shminfo->shmid, IPC_RMID, NULL);
    if (lr_linux_priv_x11_last_error != 0) {
        shmdt(shminfo->shmaddr);
        XDestroyImage(*img);
        *img = NULL;
        return false;
    }
    return true;
}

// ============================================================================
// Zero-Copy X11 -> GLX TFP -> FBO -> CUDA -> NVENC Pipeline (dlopen)
// ============================================================================

typedef unsigned int LRGLenum;
typedef unsigned int LRGLuint;
typedef unsigned int LRGLbitfield;
typedef int LRGLint;
typedef int LRGLsizei;
typedef float LRGLfloat;
typedef void *LRGLXFBConfig;
typedef void *LRGLXContext;
typedef XID LRGLXPbuffer;
typedef XID LRGLXPixmap;
typedef XID LRGLXDrawable;

#define LR_GL_TEXTURE_2D 0x0DE1
#define LR_GL_TEXTURE_MIN_FILTER 0x2801
#define LR_GL_TEXTURE_MAG_FILTER 0x2800
#define LR_GL_NEAREST 0x2600
#define LR_GL_LINEAR 0x2601
#define LR_GL_RGBA 0x1908
#define LR_GL_RGBA8 0x8058
#define LR_GL_UNSIGNED_BYTE 0x1401
#define LR_GL_FRAMEBUFFER 0x8D40
#define LR_GL_COLOR_ATTACHMENT0 0x8CE0
#define LR_GL_FRAMEBUFFER_COMPLETE 0x8CD5
#define LR_GL_PROJECTION 0x1701
#define LR_GL_MODELVIEW 0x1700
#define LR_GL_QUADS 0x0007
#define LR_GL_BLEND 0x0BE2
#define LR_GL_ONE 1
#define LR_GL_ONE_MINUS_SRC_ALPHA 0x0303
#define LR_GL_UNPACK_ALIGNMENT 0x0CF5

#define LR_GLX_DRAWABLE_TYPE 0x8010
#define LR_GLX_RENDER_TYPE 0x8011
#define LR_GLX_PIXMAP_BIT 0x0002
#define LR_GLX_PBUFFER_BIT 0x0004
#define LR_GLX_RGBA_BIT 0x0001
#define LR_GLX_RGBA_TYPE 0x8014
#define LR_GLX_RED_SIZE 8
#define LR_GLX_GREEN_SIZE 9
#define LR_GLX_BLUE_SIZE 10
#define LR_GLX_PBUFFER_WIDTH 0x8041
#define LR_GLX_PBUFFER_HEIGHT 0x8040
#define LR_GLX_BIND_TO_TEXTURE_RGBA_EXT 0x20D1
#define LR_GLX_BIND_TO_TEXTURE_TARGETS_EXT 0x20D3
#define LR_GLX_TEXTURE_2D_BIT_EXT 0x0002
#define LR_GLX_TEXTURE_TARGET_EXT 0x20D6
#define LR_GLX_TEXTURE_2D_EXT 0x20DC
#define LR_GLX_TEXTURE_FORMAT_EXT 0x20D5
#define LR_GLX_TEXTURE_FORMAT_RGB_EXT 0x20D9
#define LR_GLX_FRONT_LEFT_EXT 0x20DE
#define LR_GLX_Y_INVERTED_EXT 0x20D4

typedef struct {
    void *h_gl;
    void *h_cuda;
    bool loaded;
    bool ok;

    LRGLXFBConfig *(*glXChooseFBConfig)(Display *, int, const int *, int *);
    LRGLXContext (*glXCreateNewContext)(Display *, LRGLXFBConfig, int, LRGLXContext, Bool);
    LRGLXPbuffer (*glXCreatePbuffer)(Display *, LRGLXFBConfig, const int *);
    Bool (*glXMakeCurrent)(Display *, LRGLXDrawable, LRGLXContext);
    LRGLXPixmap (*glXCreatePixmap)(Display *, LRGLXFBConfig, Pixmap, const int *);
    void (*glXDestroyPixmap)(Display *, LRGLXPixmap);
    void (*glXDestroyPbuffer)(Display *, LRGLXPbuffer);
    void (*glXDestroyContext)(Display *, LRGLXContext);
    int (*glXGetFBConfigAttrib)(Display *, LRGLXFBConfig, int, int *);
    void *(*glXGetProcAddress)(const unsigned char *);
    void (*glXBindTexImageEXT)(Display *, LRGLXDrawable, int, const int *);
    void (*glXReleaseTexImageEXT)(Display *, LRGLXDrawable, int);
    void (*glXWaitX)(void);

    void (*glGenTextures)(LRGLsizei, LRGLuint *);
    void (*glDeleteTextures)(LRGLsizei, const LRGLuint *);
    void (*glBindTexture)(LRGLenum, LRGLuint);
    void (*glTexParameteri)(LRGLenum, LRGLenum, LRGLint);
    void (*glTexImage2D)(LRGLenum, LRGLint, LRGLint, LRGLsizei, LRGLsizei, LRGLint, LRGLenum, LRGLenum, const void *);
    void (*glPixelStorei)(LRGLenum, LRGLint);
    void (*glViewport)(LRGLint, LRGLint, LRGLsizei, LRGLsizei);
    void (*glMatrixMode)(LRGLenum);
    void (*glLoadIdentity)(void);
    void (*glEnable)(LRGLenum);
    void (*glDisable)(LRGLenum);
    void (*glBlendFunc)(LRGLenum, LRGLenum);
    void (*glBegin)(LRGLenum);
    void (*glEnd)(void);
    void (*glTexCoord2f)(LRGLfloat, LRGLfloat);
    void (*glVertex2f)(LRGLfloat, LRGLfloat);
    void (*glColor4f)(LRGLfloat, LRGLfloat, LRGLfloat, LRGLfloat);
    void (*glFlush)(void);
    void (*glFinish)(void);
    LRGLenum (*glGetError)(void);

    void (*glGenFramebuffers)(LRGLsizei, LRGLuint *);
    void (*glDeleteFramebuffers)(LRGLsizei, const LRGLuint *);
    void (*glBindFramebuffer)(LRGLenum, LRGLuint);
    void (*glFramebufferTexture2D)(LRGLenum, LRGLenum, LRGLenum, LRGLuint, LRGLint);
    LRGLenum (*glCheckFramebufferStatus)(LRGLenum);

    LRCUresult (*cuCtxPushCurrent)(LRCUcontext);
    LRCUresult (*cuCtxPopCurrent)(LRCUcontext *);
    LRCUresult (*cuGraphicsGLRegisterImage)(LRCUgraphicsResource *, LRGLuint, LRGLenum, unsigned int);
    LRCUresult (*cuGraphicsMapResources)(unsigned int, LRCUgraphicsResource *, void *);
    LRCUresult (*cuGraphicsSubResourceGetMappedArray)(LRCUarray *, LRCUgraphicsResource, unsigned int, unsigned int);
    LRCUresult (*cuGraphicsUnmapResources)(unsigned int, LRCUgraphicsResource *, void *);
    LRCUresult (*cuGraphicsUnregisterResource)(LRCUgraphicsResource);
    LRCUresult (*cuMemcpy2D)(const LRCUDA_MEMCPY2D_v2 *);
    LRCUresult (*cuMemcpy2DAsync)(const LRCUDA_MEMCPY2D_v2 *, void *);
} LRCudaGlxFuncs;

static pthread_mutex_t g_zc_fn_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRCudaGlxFuncs g_zc_fn;

static bool ensure_cuda_glx_funcs(void) {
    pthread_mutex_lock(&g_zc_fn_mutex);
    if (g_zc_fn.loaded) {
        bool r = g_zc_fn.ok;
        pthread_mutex_unlock(&g_zc_fn_mutex);
        return r;
    }
    g_zc_fn.loaded = true;
    g_zc_fn.h_gl = dlopen("libGL.so.1", RTLD_LAZY);
    g_zc_fn.h_cuda = dlopen("libcuda.so.1", RTLD_LAZY);
    if (!g_zc_fn.h_gl || !g_zc_fn.h_cuda) {
        pthread_mutex_unlock(&g_zc_fn_mutex);
        return false;
    }

    #define LOAD_GL(name) g_zc_fn.name = dlsym(g_zc_fn.h_gl, #name)
    LOAD_GL(glXChooseFBConfig);
    LOAD_GL(glXCreateNewContext);
    LOAD_GL(glXCreatePbuffer);
    LOAD_GL(glXMakeCurrent);
    LOAD_GL(glXCreatePixmap);
    LOAD_GL(glXDestroyPixmap);
    LOAD_GL(glXDestroyPbuffer);
    LOAD_GL(glXDestroyContext);
    LOAD_GL(glXGetFBConfigAttrib);
    LOAD_GL(glXGetProcAddress);
    LOAD_GL(glXWaitX);
    LOAD_GL(glGenTextures);
    LOAD_GL(glDeleteTextures);
    LOAD_GL(glBindTexture);
    LOAD_GL(glTexParameteri);
    LOAD_GL(glTexImage2D);
    LOAD_GL(glPixelStorei);
    LOAD_GL(glViewport);
    LOAD_GL(glMatrixMode);
    LOAD_GL(glLoadIdentity);
    LOAD_GL(glEnable);
    LOAD_GL(glDisable);
    LOAD_GL(glBlendFunc);
    LOAD_GL(glBegin);
    LOAD_GL(glEnd);
    LOAD_GL(glTexCoord2f);
    LOAD_GL(glVertex2f);
    LOAD_GL(glColor4f);
    LOAD_GL(glFlush);
    LOAD_GL(glFinish);
    LOAD_GL(glGetError);
    #undef LOAD_GL

    if (g_zc_fn.glXGetProcAddress) {
        g_zc_fn.glXBindTexImageEXT = g_zc_fn.glXGetProcAddress((const unsigned char *)"glXBindTexImageEXT");
        g_zc_fn.glXReleaseTexImageEXT = g_zc_fn.glXGetProcAddress((const unsigned char *)"glXReleaseTexImageEXT");
        g_zc_fn.glGenFramebuffers = g_zc_fn.glXGetProcAddress((const unsigned char *)"glGenFramebuffers");
        g_zc_fn.glDeleteFramebuffers = g_zc_fn.glXGetProcAddress((const unsigned char *)"glDeleteFramebuffers");
        g_zc_fn.glBindFramebuffer = g_zc_fn.glXGetProcAddress((const unsigned char *)"glBindFramebuffer");
        g_zc_fn.glFramebufferTexture2D = g_zc_fn.glXGetProcAddress((const unsigned char *)"glFramebufferTexture2D");
        g_zc_fn.glCheckFramebufferStatus = g_zc_fn.glXGetProcAddress((const unsigned char *)"glCheckFramebufferStatus");
    }

    g_zc_fn.cuCtxPushCurrent = lr_linux_priv_dl_sym_either(g_zc_fn.h_cuda, "cuCtxPushCurrent_v2", "cuCtxPushCurrent");
    g_zc_fn.cuCtxPopCurrent = lr_linux_priv_dl_sym_either(g_zc_fn.h_cuda, "cuCtxPopCurrent_v2", "cuCtxPopCurrent");
    g_zc_fn.cuGraphicsGLRegisterImage = dlsym(g_zc_fn.h_cuda, "cuGraphicsGLRegisterImage");
    g_zc_fn.cuGraphicsMapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsMapResources");
    g_zc_fn.cuGraphicsSubResourceGetMappedArray = dlsym(g_zc_fn.h_cuda, "cuGraphicsSubResourceGetMappedArray");
    g_zc_fn.cuGraphicsUnmapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnmapResources");
    g_zc_fn.cuGraphicsUnregisterResource = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnregisterResource");
    g_zc_fn.cuMemcpy2D = lr_linux_priv_dl_sym_either(g_zc_fn.h_cuda, "cuMemcpy2D_v2", "cuMemcpy2D");
    g_zc_fn.cuMemcpy2DAsync = lr_linux_priv_dl_sym_either(g_zc_fn.h_cuda, "cuMemcpy2DAsync_v2", "cuMemcpy2DAsync");

    g_zc_fn.ok = g_zc_fn.glXChooseFBConfig && g_zc_fn.glXCreateNewContext &&
                 g_zc_fn.glXCreatePbuffer && g_zc_fn.glXMakeCurrent &&
                 g_zc_fn.glXCreatePixmap && g_zc_fn.glXDestroyPixmap &&
                 g_zc_fn.glXDestroyPbuffer && g_zc_fn.glXDestroyContext &&
                 g_zc_fn.glXGetFBConfigAttrib && g_zc_fn.glXBindTexImageEXT &&
                 g_zc_fn.glXReleaseTexImageEXT && g_zc_fn.glGenTextures &&
                 g_zc_fn.glDeleteTextures && g_zc_fn.glBindTexture &&
                 g_zc_fn.glTexParameteri && g_zc_fn.glTexImage2D &&
                 g_zc_fn.glPixelStorei && g_zc_fn.glViewport &&
                 g_zc_fn.glMatrixMode && g_zc_fn.glLoadIdentity &&
                 g_zc_fn.glEnable && g_zc_fn.glDisable && g_zc_fn.glBlendFunc &&
                 g_zc_fn.glBegin && g_zc_fn.glEnd && g_zc_fn.glTexCoord2f &&
                 g_zc_fn.glVertex2f && g_zc_fn.glColor4f && g_zc_fn.glFlush &&
                 g_zc_fn.glFinish && g_zc_fn.glGetError &&
                 g_zc_fn.glGenFramebuffers && g_zc_fn.glDeleteFramebuffers &&
                 g_zc_fn.glBindFramebuffer && g_zc_fn.glFramebufferTexture2D &&
                 g_zc_fn.glCheckFramebufferStatus && g_zc_fn.cuCtxPushCurrent &&
                 g_zc_fn.cuCtxPopCurrent && g_zc_fn.cuGraphicsGLRegisterImage &&
                 g_zc_fn.cuGraphicsMapResources && g_zc_fn.cuGraphicsSubResourceGetMappedArray &&
                 g_zc_fn.cuGraphicsUnmapResources && g_zc_fn.cuGraphicsUnregisterResource &&
                 g_zc_fn.cuMemcpy2D;

    bool r = g_zc_fn.ok;
    pthread_mutex_unlock(&g_zc_fn_mutex);
    return r;
}

static bool should_use_cuda_zerocopy(int32_t gpu_pref) {
    if (gpu_pref == 3) return false; // SoftwareOnly
    LRLinuxGpuInfo gpus[16];
    int n_gpu = lr_linux_list_gpus(gpus, 16, gpu_pref);
    bool has_nvidia = false;
    bool has_non_nvidia_igpu = false;
    for (int i = 0; i < n_gpu; i++) {
        if (strcmp(gpus[i].vendor, "NVIDIA") == 0) has_nvidia = true;
        if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
            has_non_nvidia_igpu = true;
        }
    }
    // Respect dual-GPU iGPU priority for Auto/PreferIntegrated.
    if ((gpu_pref == 0 || gpu_pref == 2) && has_non_nvidia_igpu) return false;
    return has_nvidia || (gpu_pref == 1);
}

typedef struct {
    Display *dpy;
    int screen;
    Window root;
    LRGLXFBConfig fb;
    LRGLXContext glx_ctx;
    LRGLXPbuffer pbuf;

    // Source X11 pixmap bound via GLX_EXT_texture_from_pixmap
    Pixmap pm;
    LRXRenderID pm_pic;
    LRDesktopBgCache bg_cache;
    GC gc;
    LRGLXPixmap glx_pm;
    LRGLuint src_tex;
    int src_w;
    int src_h;
    int y_inv;

    // Destination GL texture + FBO + CUDA + NVENC encoder
    LRGLuint dst_tex;
    LRGLuint fbo;
    AVBufferRef *hw_dev;
    AVBufferRef *hw_frames_ref;
    AVCodecContext *avctx;
    AVFrame *hw_frame;
    AVPacket *pkt;
    LRCUgraphicsResource cu_res;
    bool cu_ctx_pushed;
    uint32_t out_w;
    uint32_t out_h;
    uint32_t fps;
    uint32_t bitrate_kbps;
    bool is_hevc;
    int64_t frame_idx;
    char enc_name[48];

    // Cursor GPU texture cache
    LRGLuint cursor_tex;
    unsigned long cursor_serial;
    int cursor_w;
    int cursor_h;
    uint8_t *cursor_rgba;
    size_t cursor_cap;
} LRZeroCopyCtx;

static void zc_destroy_src(LRZeroCopyCtx *zc) {
    if (zc->glx_pm) {
        if (zc->src_tex) {
            g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->src_tex);
        }
        g_zc_fn.glXReleaseTexImageEXT(zc->dpy, zc->glx_pm, LR_GLX_FRONT_LEFT_EXT);
        g_zc_fn.glXDestroyPixmap(zc->dpy, zc->glx_pm);
        zc->glx_pm = 0;
    }
    if (zc->src_tex) {
        g_zc_fn.glDeleteTextures(1, &zc->src_tex);
        zc->src_tex = 0;
    }
    if (zc->gc) {
        XFreeGC(zc->dpy, zc->gc);
        zc->gc = NULL;
    }
    if (zc->pm_pic && lr_linux_priv_libs.XRenderFreePicture) {
        lr_linux_priv_libs.XRenderFreePicture(zc->dpy, zc->pm_pic);
        zc->pm_pic = 0;
    }
    if (zc->pm) {
        XFreePixmap(zc->dpy, zc->pm);
        zc->pm = 0;
    }
    zc->src_w = 0;
    zc->src_h = 0;
}

static bool zc_ensure_src(LRZeroCopyCtx *zc, int gw, int gh, bool linear_filter) {
    if (zc->pm && zc->glx_pm && zc->src_tex && zc->src_w == gw && zc->src_h == gh) {
        g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->src_tex);
        LRGLint filt = linear_filter ? LR_GL_LINEAR : LR_GL_NEAREST;
        g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MIN_FILTER, filt);
        g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MAG_FILTER, filt);
        return true;
    }
    zc_destroy_src(zc);
    int depth = DefaultDepth(zc->dpy, zc->screen);
    lr_linux_priv_x11_last_error = 0;
    zc->pm = XCreatePixmap(zc->dpy, zc->root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
    XSync(zc->dpy, False);
    if (!zc->pm || lr_linux_priv_x11_last_error != 0) {
        zc_destroy_src(zc);
        return false;
    }
    XGCValues gcv;
    memset(&gcv, 0, sizeof(gcv));
    gcv.subwindow_mode = IncludeInferiors;
    zc->gc = XCreateGC(zc->dpy, zc->pm, GCSubwindowMode, &gcv);
    if (!zc->gc) {
        zc_destroy_src(zc);
        return false;
    }
    // Zero-fill newly allocated pixmap so recycled VRAM (e.g. from a freed curtain pixmap) can never leak.
    XSetForeground(zc->dpy, zc->gc, 0);
    XFillRectangle(zc->dpy, zc->pm, zc->gc, 0, 0, (unsigned)gw, (unsigned)gh);
    XSync(zc->dpy, False);
    int pm_attrs[] = {
        LR_GLX_TEXTURE_TARGET_EXT, LR_GLX_TEXTURE_2D_EXT,
        LR_GLX_TEXTURE_FORMAT_EXT, LR_GLX_TEXTURE_FORMAT_RGB_EXT,
        None
    };
    lr_linux_priv_x11_last_error = 0;
    zc->glx_pm = g_zc_fn.glXCreatePixmap(zc->dpy, zc->fb, zc->pm, pm_attrs);
    XSync(zc->dpy, False);
    if (!zc->glx_pm || lr_linux_priv_x11_last_error != 0) {
        zc_destroy_src(zc);
        return false;
    }
    g_zc_fn.glGenTextures(1, &zc->src_tex);
    g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->src_tex);
    LRGLint filt = linear_filter ? LR_GL_LINEAR : LR_GL_NEAREST;
    g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MIN_FILTER, filt);
    g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MAG_FILTER, filt);
    g_zc_fn.glXBindTexImageEXT(zc->dpy, zc->glx_pm, LR_GLX_FRONT_LEFT_EXT, NULL);
    g_zc_fn.glFinish();
    zc->src_w = gw;
    zc->src_h = gh;
    return true;
}

static void zc_destroy_encoder(LRZeroCopyCtx *zc) {
    if (zc->pkt) av_packet_free(&zc->pkt);
    if (zc->hw_frame) av_frame_free(&zc->hw_frame);
    if (zc->avctx) avcodec_free_context(&zc->avctx);
    if (zc->hw_frames_ref) av_buffer_unref(&zc->hw_frames_ref);
    if (zc->cu_res) {
        g_zc_fn.cuGraphicsUnregisterResource(zc->cu_res);
        zc->cu_res = NULL;
    }
    if (zc->cu_ctx_pushed) {
        LRCUcontext dummy = NULL;
        g_zc_fn.cuCtxPopCurrent(&dummy);
        zc->cu_ctx_pushed = false;
    }
    if (zc->hw_dev) av_buffer_unref(&zc->hw_dev);
    if (zc->fbo) {
        g_zc_fn.glDeleteFramebuffers(1, &zc->fbo);
        zc->fbo = 0;
    }
    if (zc->dst_tex) {
        g_zc_fn.glDeleteTextures(1, &zc->dst_tex);
        zc->dst_tex = 0;
    }
    zc->out_w = 0;
    zc->out_h = 0;
    zc->frame_idx = 0;
}

static bool zc_open_nvenc(LRZeroCopyCtx *zc, uint32_t w, uint32_t h, uint32_t fps, uint32_t bitrate_kbps, bool is_hevc) {
    const char *codec_name = is_hevc ? "hevc_nvenc" : "h264_nvenc";
    const AVCodec *codec = avcodec_find_encoder_by_name(codec_name);
    if (!codec) return false;

    int32_t preset_tier = __atomic_load_n(&lr_linux_priv_nvenc_preset, __ATOMIC_SEQ_CST);
    AVCodecContext *c = NULL;
    int ret = -1;
    for (int attempt = 0; attempt < 2; attempt++) {
        c = avcodec_alloc_context3(codec);
        if (!c) return false;
        c->width = (int)w;
        c->height = (int)h;
        c->time_base = (AVRational){1, (int)fps};
        c->framerate = (AVRational){(int)fps, 1};
        c->pix_fmt = AV_PIX_FMT_CUDA;
        c->hw_frames_ctx = av_buffer_ref(zc->hw_frames_ref);
        c->bit_rate = (int64_t)bitrate_kbps * 1000;
        c->rc_max_rate = c->bit_rate * 5 / 4;
        int64_t vbv = c->bit_rate / 2;
        if (vbv < 500000) vbv = 500000;
        c->rc_buffer_size = (int)vbv;
        c->gop_size = (int)(fps * 10);
        c->max_b_frames = 0;
        c->colorspace = AVCOL_SPC_BT709;
        c->color_primaries = AVCOL_PRI_BT709;
        c->color_trc = AVCOL_TRC_BT709;
        c->color_range = AVCOL_RANGE_MPEG;
        c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
        c->flags |= AV_CODEC_FLAG_LOW_DELAY;

        AVDictionary *opts = NULL;
        int32_t use_preset = (attempt == 0) ? preset_tier : 0;
        lr_linux_priv_apply_nvenc_preset_opts(&opts, is_hevc, use_preset);

        ret = avcodec_open2(c, codec, &opts);
        av_dict_free(&opts);
        if (ret >= 0) break;
        avcodec_free_context(&c);
        if (preset_tier == 0) break;
    }
    if (ret < 0 || !c) {
        return false;
    }

    zc->avctx = c;
    zc->is_hevc = is_hevc;
    snprintf(zc->enc_name, sizeof(zc->enc_name), "%s", is_hevc ? "dGPU NVENC H.265" : "dGPU NVENC H.264");
    return true;
}

static bool zc_init_encoder(LRZeroCopyCtx *zc, uint32_t w, uint32_t h, uint32_t fps, uint32_t bitrate_kbps, bool is_hevc) {
    w &= ~1u;
    h &= ~1u;
    if (w < 320) w = 320;
    if (h < 240) h = 240;
    if (fps == 0) fps = 60;
    if (bitrate_kbps == 0) bitrate_kbps = 12000;

    zc_destroy_encoder(zc);

    g_zc_fn.glGenTextures(1, &zc->dst_tex);
    g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->dst_tex);
    g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MIN_FILTER, LR_GL_NEAREST);
    g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MAG_FILTER, LR_GL_NEAREST);
    g_zc_fn.glTexImage2D(LR_GL_TEXTURE_2D, 0, LR_GL_RGBA8, (LRGLsizei)w, (LRGLsizei)h, 0,
                         LR_GL_RGBA, LR_GL_UNSIGNED_BYTE, NULL);

    g_zc_fn.glGenFramebuffers(1, &zc->fbo);
    g_zc_fn.glBindFramebuffer(LR_GL_FRAMEBUFFER, zc->fbo);
    g_zc_fn.glFramebufferTexture2D(LR_GL_FRAMEBUFFER, LR_GL_COLOR_ATTACHMENT0,
                                   LR_GL_TEXTURE_2D, zc->dst_tex, 0);
    if (g_zc_fn.glCheckFramebufferStatus(LR_GL_FRAMEBUFFER) != LR_GL_FRAMEBUFFER_COMPLETE) {
        zc_destroy_encoder(zc);
        return false;
    }

    AVDictionary *hw_opts = NULL;
    av_dict_set(&hw_opts, "primary_ctx", "1", 0);
    int ret = av_hwdevice_ctx_create(&zc->hw_dev, AV_HWDEVICE_TYPE_CUDA, "0", hw_opts, 0);
    av_dict_free(&hw_opts);
    if (ret < 0 || !zc->hw_dev) {
        zc_destroy_encoder(zc);
        return false;
    }

    AVHWDeviceContext *dev_ctx = (AVHWDeviceContext *)zc->hw_dev->data;
    LRCUcontext cu_ctx = ((LRAVCUDADeviceContext *)dev_ctx->hwctx)->cuda_ctx;
    if (g_zc_fn.cuCtxPushCurrent(cu_ctx) != 0) {
        zc_destroy_encoder(zc);
        return false;
    }
    zc->cu_ctx_pushed = true;

    // CU_GRAPHICS_REGISTER_FLAGS_READ_ONLY = 1
    if (g_zc_fn.cuGraphicsGLRegisterImage(&zc->cu_res, zc->dst_tex, LR_GL_TEXTURE_2D, 1) != 0 ||
        !zc->cu_res) {
        zc_destroy_encoder(zc);
        return false;
    }

    zc->hw_frames_ref = av_hwframe_ctx_alloc(zc->hw_dev);
    if (!zc->hw_frames_ref) {
        zc_destroy_encoder(zc);
        return false;
    }
    AVHWFramesContext *fctx = (AVHWFramesContext *)zc->hw_frames_ref->data;
    fctx->format = AV_PIX_FMT_CUDA;
    fctx->sw_format = AV_PIX_FMT_RGB0;
    fctx->width = (int)w;
    fctx->height = (int)h;
    fctx->initial_pool_size = 4;
    if (av_hwframe_ctx_init(zc->hw_frames_ref) < 0) {
        zc_destroy_encoder(zc);
        return false;
    }

    if (!zc_open_nvenc(zc, w, h, fps, bitrate_kbps, is_hevc)) {
        if (!is_hevc || !zc_open_nvenc(zc, w, h, fps, bitrate_kbps, false)) {
            zc_destroy_encoder(zc);
            return false;
        }
    }

    zc->hw_frame = av_frame_alloc();
    zc->pkt = av_packet_alloc();
    if (!zc->hw_frame || !zc->pkt) {
        zc_destroy_encoder(zc);
        return false;
    }
    zc->out_w = w;
    zc->out_h = h;
    zc->fps = fps;
    zc->bitrate_kbps = bitrate_kbps;
    zc->frame_idx = 0;
    return true;
}

static void zc_destroy(LRZeroCopyCtx *zc) {
    zc_destroy_encoder(zc);
    zc_destroy_src(zc);
    lr_linux_priv_desktop_bg_cache_destroy(zc->dpy, &zc->bg_cache);
    if (zc->cursor_tex) {
        g_zc_fn.glDeleteTextures(1, &zc->cursor_tex);
        zc->cursor_tex = 0;
    }
    if (zc->cursor_rgba) {
        free(zc->cursor_rgba);
        zc->cursor_rgba = NULL;
        zc->cursor_cap = 0;
    }
    if (zc->dpy) {
        g_zc_fn.glXMakeCurrent(zc->dpy, None, NULL);
        if (zc->pbuf) g_zc_fn.glXDestroyPbuffer(zc->dpy, zc->pbuf);
        if (zc->glx_ctx) g_zc_fn.glXDestroyContext(zc->dpy, zc->glx_ctx);
    }
    memset(zc, 0, sizeof(*zc));
}

static bool zc_init(
    LRZeroCopyCtx *zc,
    Display *dpy,
    int screen,
    Window root,
    uint32_t out_w,
    uint32_t out_h,
    uint32_t fps,
    uint32_t bitrate_kbps,
    bool is_hevc
) {
    memset(zc, 0, sizeof(*zc));
    if (!ensure_cuda_glx_funcs()) return false;

    int fb_attrs[] = {
        LR_GLX_DRAWABLE_TYPE, LR_GLX_PIXMAP_BIT | LR_GLX_PBUFFER_BIT,
        LR_GLX_RENDER_TYPE, LR_GLX_RGBA_BIT,
        LR_GLX_BIND_TO_TEXTURE_RGBA_EXT, True,
        LR_GLX_BIND_TO_TEXTURE_TARGETS_EXT, LR_GLX_TEXTURE_2D_BIT_EXT,
        LR_GLX_RED_SIZE, 8, LR_GLX_GREEN_SIZE, 8, LR_GLX_BLUE_SIZE, 8,
        None
    };
    int nfb = 0;
    LRGLXFBConfig *fbs = g_zc_fn.glXChooseFBConfig(dpy, screen, fb_attrs, &nfb);
    if (!fbs || nfb <= 0) {
        if (fbs) XFree(fbs);
        return false;
    }

    zc->dpy = dpy;
    zc->screen = screen;
    zc->root = root;
    zc->fb = fbs[0];
    g_zc_fn.glXGetFBConfigAttrib(dpy, zc->fb, LR_GLX_Y_INVERTED_EXT, &zc->y_inv);
    zc->glx_ctx = g_zc_fn.glXCreateNewContext(dpy, zc->fb, LR_GLX_RGBA_TYPE, NULL, True);
    int pb_attrs[] = { LR_GLX_PBUFFER_WIDTH, 16, LR_GLX_PBUFFER_HEIGHT, 16, None };
    zc->pbuf = g_zc_fn.glXCreatePbuffer(dpy, zc->fb, pb_attrs);
    XFree(fbs);
    if (!zc->glx_ctx || !zc->pbuf) {
        zc_destroy(zc);
        return false;
    }
    if (!g_zc_fn.glXMakeCurrent(dpy, zc->pbuf, zc->glx_ctx)) {
        zc_destroy(zc);
        return false;
    }
    if (!zc_init_encoder(zc, out_w, out_h, fps, bitrate_kbps, is_hevc)) {
        zc_destroy(zc);
        return false;
    }
    return true;
}

static void zc_draw_cursor(LRZeroCopyCtx *zc, int gx, int gy, int gw, int gh) {
    XFixesCursorImage *cur = XFixesGetCursorImage(zc->dpy);
    if (!cur || cur->width <= 0 || cur->height <= 0 || !cur->pixels) {
        if (cur) XFree(cur);
        return;
    }
    if (!zc->cursor_tex || cur->cursor_serial != zc->cursor_serial ||
        cur->width != zc->cursor_w || cur->height != zc->cursor_h) {
        size_t px_count = (size_t)cur->width * (size_t)cur->height;
        size_t need = px_count * 4;
        if (need > zc->cursor_cap) {
            uint8_t *nb = (uint8_t *)realloc(zc->cursor_rgba, need);
            if (!nb) {
                XFree(cur);
                return;
            }
            zc->cursor_rgba = nb;
            zc->cursor_cap = need;
        }
        // XFixesCursorImage pixels are premultiplied ARGB packed in unsigned long.
        for (size_t i = 0; i < px_count; i++) {
            unsigned long p = cur->pixels[i];
            zc->cursor_rgba[i * 4 + 0] = (uint8_t)((p >> 16) & 0xFF);
            zc->cursor_rgba[i * 4 + 1] = (uint8_t)((p >> 8) & 0xFF);
            zc->cursor_rgba[i * 4 + 2] = (uint8_t)(p & 0xFF);
            zc->cursor_rgba[i * 4 + 3] = (uint8_t)((p >> 24) & 0xFF);
        }
        if (!zc->cursor_tex) {
            g_zc_fn.glGenTextures(1, &zc->cursor_tex);
        }
        g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->cursor_tex);
        g_zc_fn.glPixelStorei(LR_GL_UNPACK_ALIGNMENT, 4);
        g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MIN_FILTER, LR_GL_LINEAR);
        g_zc_fn.glTexParameteri(LR_GL_TEXTURE_2D, LR_GL_TEXTURE_MAG_FILTER, LR_GL_LINEAR);
        g_zc_fn.glTexImage2D(LR_GL_TEXTURE_2D, 0, LR_GL_RGBA8,
                             cur->width, cur->height, 0,
                             LR_GL_RGBA, LR_GL_UNSIGNED_BYTE, zc->cursor_rgba);
        zc->cursor_serial = cur->cursor_serial;
        zc->cursor_w = cur->width;
        zc->cursor_h = cur->height;
    }

    float cx = (float)(cur->x - (int)cur->xhot - gx);
    float cy = (float)(cur->y - (int)cur->yhot - gy);
    float x0 = 2.0f * (cx / (float)gw) - 1.0f;
    float x1 = 2.0f * ((cx + (float)cur->width) / (float)gw) - 1.0f;
    float y0 = 2.0f * (cy / (float)gh) - 1.0f;
    float y1 = 2.0f * ((cy + (float)cur->height) / (float)gh) - 1.0f;

    g_zc_fn.glEnable(LR_GL_BLEND);
    g_zc_fn.glBlendFunc(LR_GL_ONE, LR_GL_ONE_MINUS_SRC_ALPHA);
    g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->cursor_tex);
    g_zc_fn.glColor4f(1.0f, 1.0f, 1.0f, 1.0f);
    g_zc_fn.glBegin(LR_GL_QUADS);
    g_zc_fn.glTexCoord2f(0.0f, 0.0f); g_zc_fn.glVertex2f(x0, y0);
    g_zc_fn.glTexCoord2f(1.0f, 0.0f); g_zc_fn.glVertex2f(x1, y0);
    g_zc_fn.glTexCoord2f(1.0f, 1.0f); g_zc_fn.glVertex2f(x1, y1);
    g_zc_fn.glTexCoord2f(0.0f, 1.0f); g_zc_fn.glVertex2f(x0, y1);
    g_zc_fn.glEnd();
    g_zc_fn.glDisable(LR_GL_BLEND);
    XFree(cur);
}

static bool zc_capture_and_encode(
    LRZeroCopyCtx *zc,
    LRLinuxCaptureSession *sess,
    int gx, int gy, int gw, int gh,
    bool show_cursor,
    bool force_kf,
    uint64_t pts_us
) {
    bool scaling = ((uint32_t)gw != zc->out_w || (uint32_t)gh != zc->out_h);
    if (!zc_ensure_src(zc, gw, gh, scaling)) return false;

    lr_linux_priv_x11_last_error = 0;
    Window cw = __atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST);
    bool used_comp = false;
    if (cw != None) {
        lr_linux_priv_ensure_priv_libs();
        if (lr_linux_priv_libs.has_comp_render) {
            if (!zc->pm_pic) {
                LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(zc->dpy, DefaultVisual(zc->dpy, zc->screen));
                if (fmt) {
                    zc->pm_pic = lr_linux_priv_libs.XRenderCreatePicture(zc->dpy, zc->pm, fmt, 0, NULL);
                }
            }
            if (zc->pm_pic) {
                used_comp = lr_linux_priv_composite_desktop_excluding_window(
                    zc->dpy, zc->root, zc->pm_pic, gx, gy, gw, gh, cw, &zc->bg_cache, false
                );
                if (used_comp) {
                    // XSync only waits for Xorg CPU queueing, not Xorg's GPU channel.
                    // Reading 1 pixel from zc->pm forces Xorg's GPU pipeline to finish
                    // all 4 XRender compositing passes before OpenGL samples zc->src_tex.
                    XImage *gpu_fence = XGetImage(zc->dpy, zc->pm, gw - 1, gh - 1, 1, 1, AllPlanes, ZPixmap);
                    if (gpu_fence) XDestroyImage(gpu_fence);
                }
            }
        }
    }
    if (!used_comp) {
        XCopyArea(zc->dpy, zc->root, zc->pm, zc->gc, gx, gy, (unsigned)gw, (unsigned)gh, 0, 0);
        XFlush(zc->dpy);
        if (g_zc_fn.glXWaitX) {
            g_zc_fn.glXWaitX();
        } else {
            XSync(zc->dpy, False);
        }
        if (lr_linux_priv_x11_last_error != 0) return false;
    }

    g_zc_fn.glBindFramebuffer(LR_GL_FRAMEBUFFER, zc->fbo);
    g_zc_fn.glViewport(0, 0, (LRGLsizei)zc->out_w, (LRGLsizei)zc->out_h);
    g_zc_fn.glMatrixMode(LR_GL_PROJECTION);
    g_zc_fn.glLoadIdentity();
    g_zc_fn.glMatrixMode(LR_GL_MODELVIEW);
    g_zc_fn.glLoadIdentity();
    g_zc_fn.glEnable(LR_GL_TEXTURE_2D);
    g_zc_fn.glColor4f(1.0f, 1.0f, 1.0f, 1.0f);

    float t_top = zc->y_inv ? 0.0f : 1.0f;
    float t_bot = zc->y_inv ? 1.0f : 0.0f;
    g_zc_fn.glBindTexture(LR_GL_TEXTURE_2D, zc->src_tex);
    g_zc_fn.glBegin(LR_GL_QUADS);
    g_zc_fn.glTexCoord2f(0.0f, t_top); g_zc_fn.glVertex2f(-1.0f, -1.0f);
    g_zc_fn.glTexCoord2f(1.0f, t_top); g_zc_fn.glVertex2f( 1.0f, -1.0f);
    g_zc_fn.glTexCoord2f(1.0f, t_bot); g_zc_fn.glVertex2f( 1.0f,  1.0f);
    g_zc_fn.glTexCoord2f(0.0f, t_bot); g_zc_fn.glVertex2f(-1.0f,  1.0f);
    g_zc_fn.glEnd();

    if (!zc || !zc->avctx || !zc->hw_frames_ref || !zc->hw_frame || !zc->cu_res || !zc->fbo) {
        return false;
    }
    if (show_cursor) {
        zc_draw_cursor(zc, gx, gy, gw, gh);
    }
    g_zc_fn.glFlush();

    av_frame_unref(zc->hw_frame);
    if (av_hwframe_get_buffer(zc->hw_frames_ref, zc->hw_frame, 0) < 0) return false;

    if (g_zc_fn.cuGraphicsMapResources(1, &zc->cu_res, NULL) != 0) return false;
    LRCUarray arr = NULL;
    bool copied = false;
    if (g_zc_fn.cuGraphicsSubResourceGetMappedArray(&arr, zc->cu_res, 0, 0) == 0 && arr) {
        LRCUDA_MEMCPY2D_v2 cp;
        memset(&cp, 0, sizeof(cp));
        cp.srcMemoryType = 3; // CU_MEMORYTYPE_ARRAY
        cp.srcArray = arr;
        cp.dstMemoryType = 2; // CU_MEMORYTYPE_DEVICE
        cp.dstDevice = (LRCUdeviceptr)zc->hw_frame->data[0];
        cp.dstPitch = (size_t)zc->hw_frame->linesize[0];
        cp.WidthInBytes = (size_t)zc->out_w * 4;
        cp.Height = (size_t)zc->out_h;
        copied = g_zc_fn.cuMemcpy2DAsync
            ? (g_zc_fn.cuMemcpy2DAsync(&cp, NULL) == 0)
            : (g_zc_fn.cuMemcpy2D(&cp) == 0);
    }
    g_zc_fn.cuGraphicsUnmapResources(1, &zc->cu_res, NULL);
    if (!copied) return false;

    zc->hw_frame->pts = zc->frame_idx++;
    zc->hw_frame->pict_type = (force_kf || zc->hw_frame->pts == 0)
        ? AV_PICTURE_TYPE_I
        : AV_PICTURE_TYPE_NONE;

    if (avcodec_send_frame(zc->avctx, zc->hw_frame) < 0) return false;

    while (avcodec_receive_packet(zc->avctx, zc->pkt) == 0) {
        bool is_kf = (zc->pkt->flags & AV_PKT_FLAG_KEY) != 0;
        const uint8_t *out_ptr = zc->pkt->data;
        size_t out_len = (size_t)zc->pkt->size;
        uint8_t *combined = NULL;

        if (is_kf && zc->avctx->extradata && zc->avctx->extradata_size > 0 &&
            !lr_linux_priv_packet_has_sps(out_ptr, out_len, zc->is_hevc)) {
            size_t total = (size_t)zc->avctx->extradata_size + out_len;
            combined = (uint8_t *)malloc(total);
            if (combined) {
                memcpy(combined, zc->avctx->extradata, (size_t)zc->avctx->extradata_size);
                memcpy(combined + zc->avctx->extradata_size, out_ptr, out_len);
                out_ptr = combined;
                out_len = total;
            }
        }
        if (sess->cb && out_len > 0) {
            sess->cb(sess->ctx, out_ptr, out_len, zc->out_w, zc->out_h, pts_us, is_kf, zc->is_hevc);
        }
        if (combined) free(combined);
        av_packet_unref(zc->pkt);
    }
    return true;
}

static void *capture_thread_fn(void *arg) {
    LRLinuxCaptureSession *sess = (LRLinuxCaptureSession *)arg;
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) {
        pthread_mutex_lock(&sess->lock);
        sess->running = false;
        sess->init_ok = false;
        sess->init_done = true;
        pthread_cond_signal(&sess->init_cond);
        pthread_mutex_unlock(&sess->lock);
        return NULL;
    }

    Window root = DefaultRootWindow(dpy);
    int screen = DefaultScreen(dpy);

    pthread_mutex_lock(&sess->lock);
    uint32_t cur_did = sess->display_id;
    uint32_t cur_w = sess->width;
    uint32_t cur_h = sess->height;
    uint32_t cur_fps = sess->fps > 0 ? sess->fps : 60;
    uint32_t cur_br = sess->bitrate_kbps;
    int32_t cur_gpu_pref = sess->gpu_pref;
    bool cur_is_hevc = sess->is_hevc;
    pthread_mutex_unlock(&sess->lock);

    int init_gx = 0, init_gy = 0, init_gw = 0, init_gh = 0;
    if (!lr_linux_priv_get_output_geometry(dpy, cur_did, &init_gx, &init_gy, &init_gw, &init_gh, NULL) ||
        init_gw < 2 || init_gh < 2) {
        init_gx = 0;
        init_gy = 0;
        init_gw = DisplayWidth(dpy, screen);
        init_gh = DisplayHeight(dpy, screen);
    }

    // Fast path: zero-copy GPU capture -> GLX TFP -> FBO -> CUDA -> NVENC (keeps 4K at 110-120+ FPS).
    LRZeroCopyCtx zc;
    bool use_zc = should_use_cuda_zerocopy(cur_gpu_pref) &&
                  zc_init(&zc, dpy, screen, root, cur_w, cur_h, cur_fps, cur_br, cur_is_hevc);
    if (use_zc) {
        pthread_mutex_lock(&sess->lock);
        snprintf(sess->encoder_name, sizeof(sess->encoder_name), "%s", zc.enc_name);
        sess->init_ok = true;
        sess->init_done = true;
        pthread_cond_signal(&sess->init_cond);
        pthread_mutex_unlock(&sess->lock);

        uint64_t frame_interval_ns = 1000000000ULL / cur_fps;
        uint64_t start_us = lr_linux_priv_monotonic_us();
        struct timespec next_ts;
        clock_gettime(CLOCK_MONOTONIC, &next_ts);
        int cached_gx = init_gx, cached_gy = init_gy, cached_gw = init_gw, cached_gh = init_gh;
        uint32_t cached_did = cur_did;
        uint64_t cached_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);
        uint64_t seen_nvenc_gen = __atomic_load_n(&lr_linux_priv_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
        uint64_t geom_cache_ts = lr_linux_priv_monotonic_us();

        bool zc_failed = false;
        while (true) {
            pthread_mutex_lock(&sess->lock);
            bool keep_going = sess->running;
            bool dirty = sess->dirty_cfg;
            bool force_kf = sess->force_keyframe;
            bool show_cursor = sess->show_cursor;
            sess->dirty_cfg = false;
            sess->force_keyframe = false;
            if (dirty) {
                cur_did = sess->display_id;
                cur_w = sess->width;
                cur_h = sess->height;
                cur_fps = sess->fps > 0 ? sess->fps : 60;
                cur_br = sess->bitrate_kbps;
                cur_is_hevc = sess->is_hevc;
                frame_interval_ns = 1000000000ULL / cur_fps;
                clock_gettime(CLOCK_MONOTONIC, &next_ts);
            }
            pthread_mutex_unlock(&sess->lock);

            if (!keep_going) break;

            uint64_t cur_nvenc_gen = __atomic_load_n(&lr_linux_priv_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
            bool nvenc_changed = (cur_nvenc_gen != seen_nvenc_gen);
            if (nvenc_changed) {
                seen_nvenc_gen = cur_nvenc_gen;
            }
            if (dirty || nvenc_changed) {
                bool bitrate_only = !nvenc_changed && zc.avctx &&
                    cur_w == zc.out_w && cur_h == zc.out_h &&
                    cur_fps == (uint32_t)zc.avctx->framerate.num &&
                    cur_is_hevc == zc.is_hevc;
                if (bitrate_only) {
                    int64_t bps = (int64_t)cur_br * 1000;
                    zc.avctx->bit_rate = bps;
                    zc.avctx->rc_max_rate = bps * 5 / 4;
                    int64_t vbv = bps / 2;
                    if (vbv < 500000) vbv = 500000;
                    zc.avctx->rc_buffer_size = (int)vbv;
                } else if (zc_init_encoder(&zc, cur_w, cur_h, cur_fps, cur_br, cur_is_hevc)) {
                    pthread_mutex_lock(&sess->lock);
                    snprintf(sess->encoder_name, sizeof(sess->encoder_name), "%s", zc.enc_name);
                    pthread_mutex_unlock(&sess->lock);
                    force_kf = true;
                } else {
                    // Encoder pointers were torn down; exit zero-copy and fall back to XShm/CPU.
                    zc_failed = true;
                    break;
                }
            }

            uint64_t now_geom_us = lr_linux_priv_monotonic_us();
            uint64_t cur_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);
            if (dirty || cached_did != cur_did || cur_geom_gen != cached_geom_gen ||
                cached_gw < 2 || cached_gh < 2 ||
                (now_geom_us - geom_cache_ts) >= 2000000ULL) {
                int gx = 0, gy = 0, gw = 0, gh = 0;
                if (!lr_linux_priv_get_output_geometry(dpy, cur_did, &gx, &gy, &gw, &gh, NULL) || gw < 2 || gh < 2) {
                    gx = 0;
                    gy = 0;
                    gw = DisplayWidth(dpy, screen);
                    gh = DisplayHeight(dpy, screen);
                }
                cached_gx = gx;
                cached_gy = gy;
                cached_gw = gw;
                cached_gh = gh;
                cached_did = cur_did;
                cached_geom_gen = cur_geom_gen;
                geom_cache_ts = now_geom_us;
            }

            uint64_t pts = lr_linux_priv_monotonic_us() - start_us;
            if (!zc_capture_and_encode(&zc, sess, cached_gx, cached_gy, cached_gw, cached_gh,
                                       show_cursor, force_kf, pts)) {
                geom_cache_ts = 0;
            }

            next_ts.tv_nsec += (long)frame_interval_ns;
            while (next_ts.tv_nsec >= 1000000000L) {
                next_ts.tv_sec += 1;
                next_ts.tv_nsec -= 1000000000L;
            }
            struct timespec now_ts;
            clock_gettime(CLOCK_MONOTONIC, &now_ts);
            int64_t behind_ns = (int64_t)(now_ts.tv_sec - next_ts.tv_sec) * 1000000000LL +
                                (int64_t)(now_ts.tv_nsec - next_ts.tv_nsec);
            if (behind_ns > (int64_t)(frame_interval_ns * 2)) {
                next_ts = now_ts;
            } else if (behind_ns < 0) {
                clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next_ts, NULL);
            }
        }

        zc_destroy(&zc);
        if (!zc_failed) {
            XCloseDisplay(dpy);
            return NULL;
        }
    }

    bool use_shm = XShmQueryExtension(dpy);
    XShmSegmentInfo shminfos[2];
    memset(shminfos, 0, sizeof(shminfos));
    XImage *imgs[2] = {NULL, NULL};
    int shm_w = 0, shm_h = 0;
    Pixmap priv_pm = 0;
    LRXRenderID priv_pic = 0;
    int priv_w = 0, priv_h = 0;
    LRDesktopBgCache priv_bg_cache;
    memset(&priv_bg_cache, 0, sizeof(priv_bg_cache));

    bool init_is_native = (cur_w == (uint32_t)init_gw && cur_h == (uint32_t)init_gh);

    LRLinuxH264Encoder *enc = lr_linux_priv_h264_encoder_create_ex(
        cur_w, cur_h, cur_fps, cur_br, cur_gpu_pref, init_is_native, cur_is_hevc, sess->cb, sess->ctx
    );
    if (!enc) {
        XCloseDisplay(dpy);
        pthread_mutex_lock(&sess->lock);
        sess->running = false;
        sess->init_ok = false;
        sess->init_done = true;
        pthread_cond_signal(&sess->init_cond);
        pthread_mutex_unlock(&sess->lock);
        return NULL;
    }
    pthread_mutex_lock(&sess->lock);
    snprintf(sess->encoder_name, sizeof(sess->encoder_name), "%s", lr_linux_h264_encoder_name(enc));
    sess->init_ok = true;
    sess->init_done = true;
    pthread_cond_signal(&sess->init_cond);
    pthread_mutex_unlock(&sess->lock);

    LREncodeHandoff ho;
    memset(&ho, 0, sizeof(ho));
    pthread_mutex_init(&ho.lock, NULL);
    pthread_cond_init(&ho.cond, NULL);
    ho.sess = sess;
    ho.enc = enc;
    ho.pending_idx = -1;
    ho.encoding_idx = -1;
    ho.cfg_w = cur_w;
    ho.cfg_h = cur_h;
    ho.cfg_fps = cur_fps;
    ho.cfg_br = cur_br;
    ho.cfg_gpu_pref = cur_gpu_pref;
    ho.cfg_is_hevc = cur_is_hevc;
    ho.enc_is_native = init_is_native;
    ho.enc_is_hevc = cur_is_hevc;

    pthread_t enc_thread;
    bool enc_thread_started = (pthread_create(&enc_thread, NULL, encode_thread_fn, &ho) == 0);

    uint64_t frame_interval_ns = 1000000000ULL / cur_fps;
    uint64_t start_us = lr_linux_priv_monotonic_us();
    struct timespec next_ts;
    clock_gettime(CLOCK_MONOTONIC, &next_ts);
    int cached_gx = init_gx, cached_gy = init_gy, cached_gw = init_gw, cached_gh = init_gh;
    uint32_t cached_did = cur_did;
    uint64_t cached_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);
    uint64_t seen_nvenc_gen = __atomic_load_n(&lr_linux_priv_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
    uint64_t geom_cache_ts = lr_linux_priv_monotonic_us();

    while (true) {
        pthread_mutex_lock(&sess->lock);
        bool keep_going = sess->running;
        bool dirty = sess->dirty_cfg;
        bool force_kf = sess->force_keyframe;
        bool show_cursor = sess->show_cursor;
        sess->dirty_cfg = false;
        sess->force_keyframe = false;
        if (dirty) {
            cur_did = sess->display_id;
            cur_w = sess->width;
            cur_h = sess->height;
            cur_fps = sess->fps > 0 ? sess->fps : 60;
            cur_br = sess->bitrate_kbps;
            cur_is_hevc = sess->is_hevc;
            frame_interval_ns = 1000000000ULL / cur_fps;
            clock_gettime(CLOCK_MONOTONIC, &next_ts);
        }
        pthread_mutex_unlock(&sess->lock);

        if (!keep_going) break;

        uint64_t cur_nvenc_gen = __atomic_load_n(&lr_linux_priv_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
        if (cur_nvenc_gen != seen_nvenc_gen) {
            seen_nvenc_gen = cur_nvenc_gen;
            dirty = true;
        }

        if (dirty && use_shm && enc_thread_started) {
            pthread_mutex_lock(&ho.lock);
            ho.cfg_w = cur_w;
            ho.cfg_h = cur_h;
            ho.cfg_fps = cur_fps;
            ho.cfg_br = cur_br;
            ho.cfg_gpu_pref = cur_gpu_pref;
            ho.cfg_is_hevc = cur_is_hevc;
            ho.dirty_cfg = true;
            pthread_mutex_unlock(&ho.lock);
        } else if (dirty) {
            if (enc_thread_started) {
                pthread_mutex_lock(&ho.lock);
                ho.pending_idx = -1;
                while (ho.encoding_idx != -1) {
                    pthread_cond_wait(&ho.cond, &ho.lock);
                }
                ho.dirty_cfg = false;
                pthread_mutex_unlock(&ho.lock);
            }
            bool is_nat = (cur_w == (uint32_t)cached_gw && cur_h == (uint32_t)cached_gh);
            LRLinuxH264Encoder *new_enc = lr_linux_priv_h264_encoder_create_ex(
                cur_w, cur_h, cur_fps, cur_br, cur_gpu_pref, is_nat, cur_is_hevc, sess->cb, sess->ctx
            );
            if (new_enc) {
                lr_linux_h264_encoder_destroy(ho.enc);
                ho.enc = new_enc;
                ho.enc_is_native = is_nat;
                ho.enc_is_hevc = cur_is_hevc;
                pthread_mutex_lock(&sess->lock);
                snprintf(sess->encoder_name, sizeof(sess->encoder_name), "%s", lr_linux_h264_encoder_name(ho.enc));
                pthread_mutex_unlock(&sess->lock);
                force_kf = true;
            }
        }

        uint64_t now_geom_us = lr_linux_priv_monotonic_us();
        uint64_t cur_geom_gen = __atomic_load_n(&lr_linux_priv_display_geom_gen, __ATOMIC_SEQ_CST);
        if (dirty || cached_did != cur_did || cur_geom_gen != cached_geom_gen ||
            cached_gw < 2 || cached_gh < 2 ||
            (now_geom_us - geom_cache_ts) >= 2000000ULL) {
            int gx = 0, gy = 0, gw = 0, gh = 0;
            if (!lr_linux_priv_get_output_geometry(dpy, cur_did, &gx, &gy, &gw, &gh, NULL) || gw < 2 || gh < 2) {
                gx = 0;
                gy = 0;
                gw = DisplayWidth(dpy, screen);
                gh = DisplayHeight(dpy, screen);
            }
            cached_gx = gx;
            cached_gy = gy;
            cached_gw = gw;
            cached_gh = gh;
            cached_did = cur_did;
            cached_geom_gen = cur_geom_gen;
            geom_cache_ts = now_geom_us;
        }
        int gx = cached_gx, gy = cached_gy, gw = cached_gw, gh = cached_gh;

        if (use_shm) {
            if (!imgs[0] || !imgs[1] || shm_w != gw || shm_h != gh) {
                if (enc_thread_started) {
                    pthread_mutex_lock(&ho.lock);
                    ho.pending_idx = -1;
                    while (ho.encoding_idx != -1) {
                        pthread_cond_wait(&ho.cond, &ho.lock);
                    }
                    pthread_mutex_unlock(&ho.lock);
                }
                destroy_shm_slot(dpy, &imgs[0], &shminfos[0]);
                destroy_shm_slot(dpy, &imgs[1], &shminfos[1]);
                if (init_shm_slot(dpy, screen, gw, gh, &imgs[0], &shminfos[0]) &&
                    init_shm_slot(dpy, screen, gw, gh, &imgs[1], &shminfos[1])) {
                    shm_w = gw;
                    shm_h = gh;
                } else {
                    destroy_shm_slot(dpy, &imgs[0], &shminfos[0]);
                    destroy_shm_slot(dpy, &imgs[1], &shminfos[1]);
                    use_shm = false;
                }
            }

            if (use_shm && imgs[0] && imgs[1]) {
                int write_idx = 0;
                if (enc_thread_started) {
                    pthread_mutex_lock(&ho.lock);
                    // Pick the slot not currently being read by encode_thread, and preserve pending keyframe request if overwriting.
                    write_idx = (ho.encoding_idx == 0) ? 1 : 0;
                    if (ho.pending_idx == write_idx) {
                        force_kf = force_kf || ho.slot_force_kf[write_idx];
                        ho.slot_force_kf[write_idx] = false;
                        ho.pending_idx = -1;
                    }
                    pthread_mutex_unlock(&ho.lock);
                }
                lr_linux_priv_x11_last_error = 0;
                Window cw = __atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST);
                Drawable cap_drawable = root;
                int cap_x = gx, cap_y = gy;
                if (cw != None) {
                    lr_linux_priv_ensure_priv_libs();
                    if (lr_linux_priv_libs.has_comp_render) {
                        if (!priv_pm || !priv_pic || priv_w != gw || priv_h != gh) {
                            if (priv_pic) {
                                lr_linux_priv_libs.XRenderFreePicture(dpy, priv_pic);
                                priv_pic = 0;
                            }
                            if (priv_pm) {
                                XFreePixmap(dpy, priv_pm);
                                priv_pm = 0;
                            }
                            priv_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)DefaultDepth(dpy, screen));
                            LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
                            if (priv_pm && fmt) {
                                priv_pic = lr_linux_priv_libs.XRenderCreatePicture(dpy, priv_pm, fmt, 0, NULL);
                                priv_w = gw;
                                priv_h = gh;
                            }
                        }
                        if (priv_pm && priv_pic && lr_linux_priv_composite_desktop_excluding_window(dpy, root, priv_pic, gx, gy, gw, gh, cw, &priv_bg_cache, true)) {
                            cap_drawable = priv_pm;
                            cap_x = 0;
                            cap_y = 0;
                        }
                    }
                }
                lr_linux_priv_x11_last_error = 0;
                bool shm_ok = XShmGetImage(dpy, cap_drawable, imgs[write_idx], cap_x, cap_y, AllPlanes) &&
                              lr_linux_priv_x11_last_error == 0;
                if (!shm_ok) {
                    geom_cache_ts = 0;
                } else {
                    if (show_cursor) {
                        composite_cursor(
                            dpy, (uint8_t *)imgs[write_idx]->data,
                            gx, gy, gw, gh, imgs[write_idx]->bytes_per_line
                        );
                    }
                    uint64_t pts = lr_linux_priv_monotonic_us() - start_us;
                    if (enc_thread_started) {
                        pthread_mutex_lock(&ho.lock);
                        ho.slot_ptrs[write_idx] = (const uint8_t *)imgs[write_idx]->data;
                        ho.slot_w[write_idx] = (uint32_t)gw;
                        ho.slot_h[write_idx] = (uint32_t)gh;
                        ho.slot_stride[write_idx] = (uint32_t)imgs[write_idx]->bytes_per_line;
                        ho.slot_pts[write_idx] = pts;
                        ho.slot_force_kf[write_idx] = force_kf;
                        ho.pending_idx = write_idx;
                        pthread_cond_signal(&ho.cond);
                        pthread_mutex_unlock(&ho.lock);
                    } else if (ho.enc) {
                        lr_linux_h264_encoder_encode_bgra(
                            ho.enc, (const uint8_t *)imgs[write_idx]->data,
                            (uint32_t)gw, (uint32_t)gh, (uint32_t)imgs[write_idx]->bytes_per_line,
                            pts, force_kf
                        );
                    }
                }
            }
        } else {
            Window cw = __atomic_load_n(&lr_linux_priv_curtain_win, __ATOMIC_SEQ_CST);
            Drawable cap_drawable = root;
            int cap_x = gx, cap_y = gy;
            if (cw != None) {
                lr_linux_priv_ensure_priv_libs();
                if (lr_linux_priv_libs.has_comp_render) {
                    if (!priv_pm || !priv_pic || priv_w != gw || priv_h != gh) {
                        if (priv_pic) {
                            lr_linux_priv_libs.XRenderFreePicture(dpy, priv_pic);
                            priv_pic = 0;
                        }
                        if (priv_pm) {
                            XFreePixmap(dpy, priv_pm);
                            priv_pm = 0;
                        }
                        priv_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)DefaultDepth(dpy, screen));
                        LRXRenderPictFormat *fmt = lr_linux_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
                        if (priv_pm && fmt) {
                            priv_pic = lr_linux_priv_libs.XRenderCreatePicture(dpy, priv_pm, fmt, 0, NULL);
                            priv_w = gw;
                            priv_h = gh;
                        }
                    }
                    if (priv_pm && priv_pic && lr_linux_priv_composite_desktop_excluding_window(dpy, root, priv_pic, gx, gy, gw, gh, cw, &priv_bg_cache, true)) {
                        cap_drawable = priv_pm;
                        cap_x = 0;
                        cap_y = 0;
                    }
                }
            }
            lr_linux_priv_x11_last_error = 0;
            XImage *raw = XGetImage(dpy, cap_drawable, cap_x, cap_y, (unsigned)gw, (unsigned)gh, AllPlanes, ZPixmap);
            if (raw && lr_linux_priv_x11_last_error != 0) {
                XDestroyImage(raw);
                raw = NULL;
                geom_cache_ts = 0;
            }
            if (raw) {
                if (show_cursor) {
                    composite_cursor(
                        dpy, (uint8_t *)raw->data,
                        gx, gy, gw, gh, raw->bytes_per_line
                    );
                }
                uint64_t pts = lr_linux_priv_monotonic_us() - start_us;
                if (enc_thread_started) {
                    pthread_mutex_lock(&ho.lock);
                    while (ho.encoding_idx != -1) {
                        pthread_cond_wait(&ho.cond, &ho.lock);
                    }
                    pthread_mutex_unlock(&ho.lock);
                }
                if (ho.enc) {
                    lr_linux_h264_encoder_encode_bgra(
                        ho.enc, (const uint8_t *)raw->data,
                        (uint32_t)gw, (uint32_t)gh, (uint32_t)raw->bytes_per_line,
                        pts, force_kf
                    );
                }
                XDestroyImage(raw);
            }
        }

        next_ts.tv_nsec += (long)frame_interval_ns;
        while (next_ts.tv_nsec >= 1000000000L) {
            next_ts.tv_sec += 1;
            next_ts.tv_nsec -= 1000000000L;
        }
        struct timespec now_ts;
        clock_gettime(CLOCK_MONOTONIC, &now_ts);
        int64_t behind_ns = (int64_t)(now_ts.tv_sec - next_ts.tv_sec) * 1000000000LL +
                            (int64_t)(now_ts.tv_nsec - next_ts.tv_nsec);
        if (behind_ns > (int64_t)(frame_interval_ns * 2)) {
            // Reset pacing after a stall so we never burst frames.
            next_ts = now_ts;
        } else if (behind_ns < 0) {
            clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &next_ts, NULL);
        }
    }

    if (enc_thread_started) {
        pthread_mutex_lock(&ho.lock);
        ho.stop = true;
        pthread_cond_signal(&ho.cond);
        pthread_mutex_unlock(&ho.lock);
        pthread_join(enc_thread, NULL);
    }
    pthread_cond_destroy(&ho.cond);
    pthread_mutex_destroy(&ho.lock);

    destroy_shm_slot(dpy, &imgs[0], &shminfos[0]);
    destroy_shm_slot(dpy, &imgs[1], &shminfos[1]);
    if (priv_pic && lr_linux_priv_libs.XRenderFreePicture) {
        lr_linux_priv_libs.XRenderFreePicture(dpy, priv_pic);
    }
    if (priv_pm) {
        XFreePixmap(dpy, priv_pm);
    }
    lr_linux_priv_desktop_bg_cache_destroy(dpy, &priv_bg_cache);
    if (ho.enc) lr_linux_h264_encoder_destroy(ho.enc);
    XCloseDisplay(dpy);
    return NULL;
}

LRLinuxCaptureSession *lr_linux_capture_start(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    lr_linux_ensure_x11_env();
    if (!lr_linux_x11_available()) {
        lr_linux_priv_write_err(err_buf, err_buf_len, "Cannot open X11 display");
        return NULL;
    }

    LRLinuxCaptureSession *sess = (LRLinuxCaptureSession *)calloc(1, sizeof(LRLinuxCaptureSession));
    if (!sess) {
        lr_linux_priv_write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    pthread_mutex_init(&sess->lock, NULL);
    pthread_cond_init(&sess->init_cond, NULL);
    sess->init_done = false;
    sess->init_ok = false;
    sess->running = true;
    sess->display_id = display_id;
    sess->width = width & ~1u;
    sess->height = height & ~1u;
    sess->fps = fps > 0 ? fps : 60;
    sess->bitrate_kbps = bitrate_kbps > 0 ? bitrate_kbps : 12000;
    sess->gpu_pref = gpu_pref;
    sess->is_hevc = is_hevc;
    snprintf(sess->encoder_name, sizeof(sess->encoder_name), "Initializing");
    sess->cb = cb;
    sess->ctx = ctx;

    if (pthread_create(&sess->thread, NULL, capture_thread_fn, sess) != 0) {
        pthread_cond_destroy(&sess->init_cond);
        pthread_mutex_destroy(&sess->lock);
        free(sess);
        lr_linux_priv_write_err(err_buf, err_buf_len, "Failed to spawn capture thread");
        return NULL;
    }

    // Wait via condvar until encoder opens (or fails) instead of fixed 300ms sleep.
    pthread_mutex_lock(&sess->lock);
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_sec += 5;
    while (!sess->init_done) {
        if (pthread_cond_timedwait(&sess->init_cond, &sess->lock, &ts) == ETIMEDOUT) {
            break;
        }
    }
    bool ok = sess->init_ok;
    pthread_mutex_unlock(&sess->lock);
    if (!ok) {
        pthread_mutex_lock(&sess->lock);
        sess->running = false;
        pthread_mutex_unlock(&sess->lock);
        pthread_join(sess->thread, NULL);
        pthread_cond_destroy(&sess->init_cond);
        pthread_mutex_destroy(&sess->lock);
        free(sess);
        lr_linux_priv_write_err(err_buf, err_buf_len, "X11 capture thread exited during init");
        return NULL;
    }
    return sess;
}

const char *lr_linux_capture_encoder_name(const LRLinuxCaptureSession *sess) {
    return sess ? sess->encoder_name : "unavailable";
}

void lr_linux_capture_get_encoder_name(const LRLinuxCaptureSession *sess, char *buf, size_t buf_len) {
    if (!buf || buf_len == 0) return;
    if (!sess) {
        snprintf(buf, buf_len, "%s", "unavailable");
        return;
    }
    LRLinuxCaptureSession *msess = (LRLinuxCaptureSession *)sess;
    pthread_mutex_lock(&msess->lock);
    snprintf(buf, buf_len, "%s", msess->encoder_name);
    pthread_mutex_unlock(&msess->lock);
}

bool lr_linux_capture_reconfigure(
    LRLinuxCaptureSession *sess,
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps
) {
    if (!sess) return false;
    pthread_mutex_lock(&sess->lock);
    sess->display_id = display_id;
    sess->width = width & ~1u;
    sess->height = height & ~1u;
    if (fps > 0) sess->fps = fps;
    if (bitrate_kbps > 0) sess->bitrate_kbps = bitrate_kbps;
    sess->dirty_cfg = true;
    sess->force_keyframe = true;
    pthread_mutex_unlock(&sess->lock);
    lr_linux_priv_invalidate_pointer_cache();
    return true;
}

void lr_linux_capture_request_keyframe(LRLinuxCaptureSession *sess) {
    if (!sess) return;
    pthread_mutex_lock(&sess->lock);
    sess->force_keyframe = true;
    pthread_mutex_unlock(&sess->lock);
}

void lr_linux_capture_set_show_cursor(LRLinuxCaptureSession *sess, bool show) {
    if (!sess) return;
    pthread_mutex_lock(&sess->lock);
    sess->show_cursor = show;
    pthread_mutex_unlock(&sess->lock);
}

bool lr_linux_capture_set_codec(LRLinuxCaptureSession *sess, bool is_hevc) {
    if (!sess) return false;
    pthread_mutex_lock(&sess->lock);
    sess->is_hevc = is_hevc;
    sess->dirty_cfg = true;
    sess->force_keyframe = true;
    pthread_mutex_unlock(&sess->lock);
    return true;
}

void lr_linux_capture_stop(LRLinuxCaptureSession *sess) {
    if (!sess) return;
    pthread_mutex_lock(&sess->lock);
    sess->running = false;
    pthread_mutex_unlock(&sess->lock);
    pthread_join(sess->thread, NULL);
    pthread_cond_destroy(&sess->init_cond);
    pthread_mutex_destroy(&sess->lock);
    free(sess);
}

