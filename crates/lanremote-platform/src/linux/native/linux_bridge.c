#define _GNU_SOURCE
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

#include <dirent.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/joystick.h>
#include <linux/uinput.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/ipc.h>
#include <sys/shm.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void write_err(char *buf, int32_t len, const char *msg) {
    if (!buf || len <= 0) return;
    snprintf(buf, (size_t)len, "%s", msg ? msg : "unknown error");
}

static uint64_t monotonic_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000ULL + (uint64_t)(ts.tv_nsec / 1000ULL);
}

// ============================================================================
// X11 Init & Auto Environment Detection
// ============================================================================

static pthread_once_t g_xinit_once = PTHREAD_ONCE_INIT;
static pthread_mutex_t g_env_mutex = PTHREAD_MUTEX_INITIALIZER;
static volatile int g_x11_last_error = 0;
static volatile uint64_t g_display_geom_gen = 0;

static int lr_x11_error_handler(Display *dpy, XErrorEvent *ev) {
    (void)dpy;
    if (ev) {
        g_x11_last_error = ev->error_code;
    }
    return 0;
}

static void do_xinit_threads(void) {
    XInitThreads();
    XSetErrorHandler(lr_x11_error_handler);
}

static bool file_exists(const char *path) {
    return path && access(path, R_OK) == 0;
}

void lr_linux_ensure_x11_env(void) {
    pthread_once(&g_xinit_once, do_xinit_threads);
    pthread_mutex_lock(&g_env_mutex);

    uid_t uid = getuid();

    const char *cur_xauth = getenv("XAUTHORITY");
    if (!cur_xauth || !cur_xauth[0]) {
        char candidate[256];
        snprintf(candidate, sizeof(candidate), "/run/user/%u/gdm/Xauthority", (unsigned)uid);
        if (file_exists(candidate)) {
            setenv("XAUTHORITY", candidate, 0);
        } else {
            const char *home = getenv("HOME");
            if (home) {
                snprintf(candidate, sizeof(candidate), "%s/.Xauthority", home);
                if (file_exists(candidate)) {
                    setenv("XAUTHORITY", candidate, 0);
                }
            }
        }
    }

    const char *cur_dbus = getenv("DBUS_SESSION_BUS_ADDRESS");
    if (!cur_dbus || !cur_dbus[0]) {
        char dbus_path[256];
        snprintf(dbus_path, sizeof(dbus_path), "/run/user/%u/bus", (unsigned)uid);
        if (file_exists(dbus_path)) {
            char dbus_addr[280];
            snprintf(dbus_addr, sizeof(dbus_addr), "unix:path=%s", dbus_path);
            setenv("DBUS_SESSION_BUS_ADDRESS", dbus_addr, 0);
        }
    }

    const char *cur_display = getenv("DISPLAY");
    if (!cur_display || !cur_display[0]) {
        const char *fallbacks[] = {":1", ":0", ":2"};
        bool found = false;
        for (size_t i = 0; i < 3; i++) {
            Display *d = XOpenDisplay(fallbacks[i]);
            if (d) {
                XCloseDisplay(d);
                setenv("DISPLAY", fallbacks[i], 1);
                found = true;
                break;
            }
        }
        if (!found) {
            DIR *dir = opendir("/tmp/.X11-unix");
            if (dir) {
                struct dirent *ent;
                while ((ent = readdir(dir))) {
                    if (ent->d_name[0] == 'X' && ent->d_name[1] >= '0' && ent->d_name[1] <= '9') {
                        char disp[32];
                        snprintf(disp, sizeof(disp), ":%s", ent->d_name + 1);
                        Display *d = XOpenDisplay(disp);
                        if (d) {
                            XCloseDisplay(d);
                            setenv("DISPLAY", disp, 1);
                            break;
                        }
                    }
                }
                closedir(dir);
            }
        }
    }

    pthread_mutex_unlock(&g_env_mutex);
}

void lr_linux_ensure_runtime_env(void) {
    const char *cur_xdg = getenv("XDG_RUNTIME_DIR");
    if (!cur_xdg || !cur_xdg[0]) {
        char path[128];
        snprintf(path, sizeof(path), "/run/user/%u", (unsigned)getuid());
        if (access(path, R_OK | X_OK) == 0) {
            setenv("XDG_RUNTIME_DIR", path, 0);
        }
    }
}

static bool read_sysfs_line(const char *path, char *buf, size_t buf_len) {
    if (!buf || buf_len == 0) return false;
    buf[0] = '\0';
    FILE *fp = fopen(path, "r");
    if (!fp) return false;
    bool ok = fgets(buf, (int)buf_len, fp) != NULL;
    fclose(fp);
    if (!ok) return false;
    size_t n = strlen(buf);
    while (n > 0 && (buf[n - 1] == '\n' || buf[n - 1] == '\r' || buf[n - 1] == ' ')) {
        buf[--n] = '\0';
    }
    return n > 0;
}

static void parse_uevent_field(const char *uevent_path, const char *key, char *out, size_t out_len) {
    out[0] = '\0';
    FILE *fp = fopen(uevent_path, "r");
    if (!fp) return;
    size_t klen = strlen(key);
    char line[256];
    while (fgets(line, sizeof(line), fp)) {
        if (strncmp(line, key, klen) == 0 && line[klen] == '=') {
            snprintf(out, out_len, "%s", line + klen + 1);
            size_t n = strlen(out);
            while (n > 0 && (out[n - 1] == '\n' || out[n - 1] == '\r')) {
                out[--n] = '\0';
            }
            break;
        }
    }
    fclose(fp);
}

int32_t lr_linux_list_gpus(LRLinuxGpuInfo *out, int32_t max_count, int32_t gpu_pref) {
    if (!out || max_count <= 0) return 0;

    typedef struct {
        char node[64];
        char vendor_hex[32];
        char device_hex[32];
        char driver[64];
        char pci_slot[64];
        uint64_t vram_bytes;
        bool is_integrated;
    } RawGpu;

    RawGpu raws[16];
    int n = 0;
    bool has_nvidia_dgpu = false;

    for (int i = 128; i < 144 && n < 16; i++) {
        char node[64];
        snprintf(node, sizeof(node), "/dev/dri/renderD%d", i);
        if (access(node, F_OK) != 0) continue;

        char vpath[160], dpath[160], upath[160], mpath[160];
        snprintf(vpath, sizeof(vpath), "/sys/class/drm/renderD%d/device/vendor", i);
        snprintf(dpath, sizeof(dpath), "/sys/class/drm/renderD%d/device/device", i);
        snprintf(upath, sizeof(upath), "/sys/class/drm/renderD%d/device/uevent", i);
        snprintf(mpath, sizeof(mpath), "/sys/class/drm/renderD%d/device/mem_info_vram_total", i);

        memset(&raws[n], 0, sizeof(raws[n]));
        snprintf(raws[n].node, sizeof(raws[n].node), "%s", node);
        read_sysfs_line(vpath, raws[n].vendor_hex, sizeof(raws[n].vendor_hex));
        read_sysfs_line(dpath, raws[n].device_hex, sizeof(raws[n].device_hex));
        parse_uevent_field(upath, "DRIVER", raws[n].driver, sizeof(raws[n].driver));
        parse_uevent_field(upath, "PCI_SLOT_NAME", raws[n].pci_slot, sizeof(raws[n].pci_slot));

        char vram_str[64];
        if (read_sysfs_line(mpath, vram_str, sizeof(vram_str))) {
            raws[n].vram_bytes = strtoull(vram_str, NULL, 10);
        }
        if (strcasecmp(raws[n].vendor_hex, "0x10de") == 0) {
            has_nvidia_dgpu = true;
        }
        n++;
    }

    int count = n < max_count ? n : max_count;
    int selected_idx = -1;

    for (int i = 0; i < count; i++) {
        const char *vh = raws[i].vendor_hex;
        bool is_igpu = false;
        const char *vendor_name = "Unknown";
        if (strcasecmp(vh, "0x8086") == 0) {
            vendor_name = "Intel";
            is_igpu = (strncmp(raws[i].pci_slot, "0000:00:", 8) == 0);
        } else if (strcasecmp(vh, "0x1002") == 0) {
            vendor_name = "AMD";
            is_igpu = (strncmp(raws[i].pci_slot, "0000:00:", 8) == 0) ||
                      (raws[i].vram_bytes > 0 && raws[i].vram_bytes <= (2ULL * 1024 * 1024 * 1024)) ||
                      has_nvidia_dgpu;
        } else if (strcasecmp(vh, "0x10de") == 0) {
            vendor_name = "NVIDIA";
            is_igpu = false;
        }
        raws[i].is_integrated = is_igpu;

        memset(&out[i], 0, sizeof(out[i]));
        snprintf(out[i].vendor, sizeof(out[i].vendor), "%s", vendor_name);
        snprintf(out[i].render_node, sizeof(out[i].render_node), "%s", raws[i].node);
        snprintf(
            out[i].name,
            sizeof(out[i].name),
            "%s %s (%s %s)",
            vendor_name,
            is_igpu ? "Integrated GPU" : "Discrete GPU",
            raws[i].driver[0] ? raws[i].driver : "drm",
            raws[i].device_hex
        );
        out[i].is_integrated = is_igpu;
        out[i].selected_for_codec = false;
    }

    if (gpu_pref == 0 || gpu_pref == 2) {
        // PreferIntegrated / Auto: pick iGPU first, fall back to dGPU.
        for (int i = 0; i < count; i++) {
            if (out[i].is_integrated) {
                selected_idx = i;
                break;
            }
        }
        if (selected_idx < 0 && count > 0) selected_idx = 0;
    } else if (gpu_pref == 1) {
        // PreferDiscrete: pick dGPU first, fall back to iGPU.
        for (int i = 0; i < count; i++) {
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

bool lr_linux_x11_available(void) {
    lr_linux_ensure_x11_env();
    Display *d = XOpenDisplay(NULL);
    if (!d) return false;
    XCloseDisplay(d);
    return true;
}

static bool get_output_geometry(
    Display *dpy,
    uint32_t display_id,
    int *out_x,
    int *out_y,
    int *out_w,
    int *out_h,
    RRCrtc *out_crtc
) {
    Window root = DefaultRootWindow(dpy);
    XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
    if (!res) return false;

    RROutput primary = XRRGetOutputPrimary(dpy, root);
    bool found = false;
    RRCrtc chosen_crtc = None;

    for (int i = 0; i < res->noutput; i++) {
        RROutput oid = res->outputs[i];
        XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
        if (!oinfo) continue;
        bool active = (oinfo->connection == RR_Connected && oinfo->crtc != None);
        if (active) {
            bool match = (display_id != 0 && (uint32_t)oid == display_id) ||
                         (display_id == 0 && oid == primary);
            if (match || !found) {
                XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, oinfo->crtc);
                if (cinfo) {
                    *out_x = cinfo->x;
                    *out_y = cinfo->y;
                    *out_w = (int)cinfo->width;
                    *out_h = (int)cinfo->height;
                    chosen_crtc = oinfo->crtc;
                    found = true;
                    XRRFreeCrtcInfo(cinfo);
                }
                if (match) {
                    XRRFreeOutputInfo(oinfo);
                    break;
                }
            }
        }
        XRRFreeOutputInfo(oinfo);
    }

    if (out_crtc) *out_crtc = chosen_crtc;
    XRRFreeScreenResources(res);
    return found;
}

// ============================================================================
// Displays (XRandR)
// ============================================================================

typedef struct {
    uint32_t display_id;
    char output_name[64];
    RRMode orig_mode;
    uint32_t orig_mode_w;
    uint32_t orig_mode_h;
    uint32_t orig_refresh_hz;
    RRCrtc crtc;
    int x;
    int y;
    Rotation rotation;
    bool has_nvidia_metamode;
    char orig_metamode[512];
} SavedOutputMode;

static pthread_mutex_t g_mode_mutex = PTHREAD_MUTEX_INITIALIZER;
static SavedOutputMode g_saved_modes[16];
static int g_saved_mode_count = 0;

static bool run_cmd_argv(char *const argv[]) {
    pid_t pid = fork();
    if (pid < 0) return false;
    if (pid == 0) {
        int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            dup2(devnull, STDOUT_FILENO);
            dup2(devnull, STDERR_FILENO);
            if (devnull > STDERR_FILENO) close(devnull);
        }
        execvp(argv[0], argv);
        _exit(127);
    }
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return false;
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0;
}

static bool read_cmd_stdout(char *const argv[], char *out, size_t out_cap) {
    if (!out || out_cap == 0) return false;
    out[0] = '\0';
    int fds[2];
    if (pipe(fds) < 0) return false;
    pid_t pid = fork();
    if (pid < 0) {
        close(fds[0]);
        close(fds[1]);
        return false;
    }
    if (pid == 0) {
        close(fds[0]);
        dup2(fds[1], STDOUT_FILENO);
        close(fds[1]);
        int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            dup2(devnull, STDERR_FILENO);
            if (devnull > STDERR_FILENO) close(devnull);
        }
        execvp(argv[0], argv);
        _exit(127);
    }
    close(fds[1]);
    size_t total = 0;
    while (total + 1 < out_cap) {
        ssize_t n = read(fds[0], out + total, out_cap - 1 - total);
        if (n > 0) {
            total += (size_t)n;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            break;
        }
    }
    close(fds[0]);
    out[total] = '\0';
    int status = 0;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) return false;
    }
    return WIFEXITED(status) && WEXITSTATUS(status) == 0 && total > 0;
}

static void strip_metamode_prefix(const char *raw, char *out, size_t out_cap) {
    if (!out || out_cap == 0) return;
    out[0] = '\0';
    if (!raw || !raw[0]) return;
    const char *sep = strstr(raw, " :: ");
    const char *start = sep ? (sep + 4) : raw;
    while (*start == ' ' || *start == '\t') start++;
    snprintf(out, out_cap, "%s", start);
    size_t len = strlen(out);
    while (len > 0 && (out[len - 1] == '\n' || out[len - 1] == '\r' ||
                       out[len - 1] == ' ' || out[len - 1] == '\t')) {
        out[--len] = '\0';
    }
}

static bool query_nvidia_metamode(char *out, size_t out_cap) {
    char raw[768];
    char *const argv[] = {"nvidia-settings", "-q", "CurrentMetaMode", "-t", NULL};
    if (!read_cmd_stdout(argv, raw, sizeof(raw))) return false;
    strip_metamode_prefix(raw, out, out_cap);
    return out[0] != '\0';
}

static bool try_set_nvidia_metamode(const char *metamode) {
    if (!metamode || !metamode[0]) return false;
    char assign[640];
    snprintf(assign, sizeof(assign), "CurrentMetaMode=%s", metamode);
    char *const argv[] = {"nvidia-settings", "--assign", assign, NULL};
    return run_cmd_argv(argv);
}

static bool run_xrandr_mode(const char *out_name, uint32_t w, uint32_t h, uint32_t hz) {
    if (!out_name || !out_name[0]) return false;
    char mode_str[64];
    char rate_str[32];
    snprintf(mode_str, sizeof(mode_str), "%ux%u", w, h);
    if (hz > 0) {
        snprintf(rate_str, sizeof(rate_str), "%u", hz);
        char *const argv[] = {
            "xrandr", "--output", (char *)out_name,
            "--mode", mode_str, "--rate", rate_str,
            "--scale", "1x1", "--panning", "0x0",
            NULL
        };
        if (run_cmd_argv(argv)) return true;
    }
    char *const argv_no_rate[] = {
        "xrandr", "--output", (char *)out_name,
        "--mode", mode_str,
        "--scale", "1x1", "--panning", "0x0",
        NULL
    };
    return run_cmd_argv(argv_no_rate);
}

static bool run_xrandr_scale_from(
    const char *out_name,
    uint32_t orig_w,
    uint32_t orig_h,
    uint32_t target_w,
    uint32_t target_h
) {
    if (!out_name || !out_name[0]) return false;
    char mode_str[64];
    char target_str[64];
    snprintf(mode_str, sizeof(mode_str), "%ux%u", orig_w, orig_h);
    snprintf(target_str, sizeof(target_str), "%ux%u", target_w, target_h);
    char *const argv[] = {
        "xrandr", "--output", (char *)out_name,
        "--mode", mode_str,
        "--scale-from", target_str,
        "--panning", target_str,
        NULL
    };
    return run_cmd_argv(argv);
}

static bool verify_output_size(Display *dpy, uint32_t oid, uint32_t target_w, uint32_t target_h) {
    int gx = 0, gy = 0, gw = 0, gh = 0;
    if (!get_output_geometry(dpy, oid, &gx, &gy, &gw, &gh, NULL)) return false;
    return llabs((int64_t)gw - (int64_t)target_w) <= 4 &&
           llabs((int64_t)gh - (int64_t)target_h) <= 4;
}

static uint32_t mode_refresh_hz(const XRRModeInfo *m) {
    if (!m || m->hTotal == 0 || m->vTotal == 0) return 60;
    double hz = (double)m->dotClock / ((double)m->hTotal * (double)m->vTotal);
    return hz > 0.0 ? (uint32_t)(hz + 0.5) : 60;
}

static const XRRModeInfo *find_mode_info(const XRRScreenResources *res, RRMode id) {
    for (int i = 0; i < res->nmode; i++) {
        if (res->modes[i].id == id) return &res->modes[i];
    }
    return NULL;
}

int32_t lr_linux_list_displays(LRLinuxDisplayInfo *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    lr_linux_ensure_x11_env();
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) return 0;

    Window root = DefaultRootWindow(dpy);
    XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
    if (!res) {
        XCloseDisplay(dpy);
        return 0;
    }

    RROutput primary = XRRGetOutputPrimary(dpy, root);
    int32_t written = 0;
    for (int i = 0; i < res->noutput && written < max_count; i++) {
        RROutput oid = res->outputs[i];
        XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
        if (!oinfo) continue;
        if (oinfo->connection == RR_Connected && oinfo->crtc != None) {
            XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, oinfo->crtc);
            if (cinfo) {
                const XRRModeInfo *minfo = find_mode_info(res, cinfo->mode);
                LRLinuxDisplayInfo info;
                memset(&info, 0, sizeof(info));
                info.display_id = (uint32_t)oid;
                info.width = cinfo->width;
                info.height = cinfo->height;
                info.scale_percent = 100;
                info.refresh_hz = mode_refresh_hz(minfo);
                info.is_primary = (oid == primary);
                snprintf(info.name, sizeof(info.name), "%s", oinfo->name ? oinfo->name : "X11");
                out[written++] = info;
                XRRFreeCrtcInfo(cinfo);
            }
        }
        XRRFreeOutputInfo(oinfo);
    }

    XRRFreeScreenResources(res);
    XCloseDisplay(dpy);
    return written;
}

int32_t lr_linux_list_display_modes(uint32_t display_id, LRLinuxDisplayMode *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    lr_linux_ensure_x11_env();
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) return 0;

    Window root = DefaultRootWindow(dpy);
    XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
    if (!res) {
        XCloseDisplay(dpy);
        return 0;
    }

    int32_t written = 0;
    for (int i = 0; i < res->noutput; i++) {
        RROutput oid = res->outputs[i];
        if (display_id != 0 && (uint32_t)oid != display_id) continue;
        XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
        if (!oinfo) continue;
        for (int j = 0; j < oinfo->nmode && written < max_count; j++) {
            const XRRModeInfo *m = find_mode_info(res, oinfo->modes[j]);
            if (!m) continue;
            uint32_t w = m->width;
            uint32_t h = m->height;
            uint32_t r = mode_refresh_hz(m);
            bool dup = false;
            for (int32_t k = 0; k < written; k++) {
                if (out[k].width == w && out[k].height == h && out[k].refresh_hz == r) {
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
        XRRFreeOutputInfo(oinfo);
        break;
    }

    XRRFreeScreenResources(res);
    XCloseDisplay(dpy);
    return written;
}

static void invalidate_pointer_cache(void);

bool lr_linux_set_display_mode(uint32_t display_id, uint32_t width, uint32_t height, uint32_t refresh_hz) {
    lr_linux_ensure_x11_env();
    width &= ~1u;
    height &= ~1u;
    if (width < 320) width = 320;
    if (width > 7680) width = 7680;
    if (height < 240) height = 240;
    if (height > 4320) height = 4320;

    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) return false;

    Window root = DefaultRootWindow(dpy);
    XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
    if (!res) {
        XCloseDisplay(dpy);
        return false;
    }

    bool ok = false;
    for (int i = 0; i < res->noutput; i++) {
        RROutput oid = res->outputs[i];
        if (display_id != 0 && (uint32_t)oid != display_id) continue;
        XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
        if (!oinfo || oinfo->crtc == None) {
            if (oinfo) XRRFreeOutputInfo(oinfo);
            continue;
        }
        XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, oinfo->crtc);
        if (!cinfo) {
            XRRFreeOutputInfo(oinfo);
            continue;
        }

        const char *out_name = oinfo->name ? oinfo->name : "";
        const XRRModeInfo *cur_minfo = find_mode_info(res, cinfo->mode);
        uint32_t cur_mode_w = cur_minfo ? cur_minfo->width : cinfo->width;
        uint32_t cur_mode_h = cur_minfo ? cur_minfo->height : cinfo->height;
        uint32_t cur_mode_hz = cur_minfo ? mode_refresh_hz(cur_minfo) : 60;

        // Save original display state once before the first change so repeated switches
        // always reference the true physical backing mode.
        SavedOutputMode saved_ref;
        memset(&saved_ref, 0, sizeof(saved_ref));
        bool have_saved = false;
        pthread_mutex_lock(&g_mode_mutex);
        for (int s = 0; s < g_saved_mode_count; s++) {
            if (g_saved_modes[s].display_id == (uint32_t)oid) {
                saved_ref = g_saved_modes[s];
                have_saved = true;
                break;
            }
        }
        if (!have_saved && g_saved_mode_count < 16) {
            SavedOutputMode entry;
            memset(&entry, 0, sizeof(entry));
            entry.display_id = (uint32_t)oid;
            snprintf(entry.output_name, sizeof(entry.output_name), "%s", out_name);
            entry.orig_mode = cinfo->mode;
            entry.orig_mode_w = cur_mode_w;
            entry.orig_mode_h = cur_mode_h;
            entry.orig_refresh_hz = cur_mode_hz;
            entry.crtc = oinfo->crtc;
            entry.x = cinfo->x;
            entry.y = cinfo->y;
            entry.rotation = cinfo->rotation;
            entry.has_nvidia_metamode =
                query_nvidia_metamode(entry.orig_metamode, sizeof(entry.orig_metamode));
            g_saved_modes[g_saved_mode_count++] = entry;
            saved_ref = entry;
            have_saved = true;
        }
        pthread_mutex_unlock(&g_mode_mutex);

        uint32_t phys_w = (have_saved && saved_ref.orig_mode_w > 0) ? saved_ref.orig_mode_w : cur_mode_w;
        uint32_t phys_h = (have_saved && saved_ref.orig_mode_h > 0) ? saved_ref.orig_mode_h : cur_mode_h;
        bool use_nvidia = have_saved && saved_ref.has_nvidia_metamode;

        // Check for an exact EDID hardware mode first.
        RRMode exact_mode = None;
        uint32_t exact_hz = 0;
        int64_t best_hz_diff = INT64_MAX;
        for (int j = 0; j < oinfo->nmode; j++) {
            const XRRModeInfo *m = find_mode_info(res, oinfo->modes[j]);
            if (!m) continue;
            if (m->width == width && m->height == height) {
                uint32_t r = mode_refresh_hz(m);
                int64_t hd = refresh_hz > 0
                    ? llabs((int64_t)r - (int64_t)refresh_hz)
                    : -((int64_t)r);
                if (hd < best_hz_diff) {
                    best_hz_diff = hd;
                    exact_mode = m->id;
                    exact_hz = r;
                }
            }
        }

        if (exact_mode != None) {
            // Already at exact target size and no transform/viewport mismatch.
            if (exact_mode == cinfo->mode && cinfo->width == width && cinfo->height == height) {
                ok = true;
            } else if (run_xrandr_mode(out_name, width, height, exact_hz) &&
                       verify_output_size(dpy, (uint32_t)oid, width, height)) {
                ok = true;
            } else {
                Status st = XRRSetCrtcConfig(
                    dpy, res, oinfo->crtc, CurrentTime,
                    cinfo->x, cinfo->y, exact_mode, cinfo->rotation,
                    cinfo->outputs, cinfo->noutput
                );
                XSync(dpy, False);
                ok = (st == RRSetConfigSuccess) &&
                     verify_output_size(dpy, (uint32_t)oid, width, height);
            }
        } else {
            // Virtual rendering resolution for single-EDID panels and custom/ultrawide sizes.
            if (use_nvidia) {
                char mm[512];
                snprintf(
                    mm, sizeof(mm),
                    "%s: nvidia-auto-select @%ux%u +0+0 {ViewPortIn=%ux%u, ViewPortOut=%ux%u+0+0}",
                    out_name, width, height, width, height, phys_w, phys_h
                );
                if (try_set_nvidia_metamode(mm) &&
                    verify_output_size(dpy, (uint32_t)oid, width, height)) {
                    ok = true;
                }
            }
            if (!ok && run_xrandr_scale_from(out_name, phys_w, phys_h, width, height) &&
                verify_output_size(dpy, (uint32_t)oid, width, height)) {
                ok = true;
            }
        }

        XRRFreeCrtcInfo(cinfo);
        XRRFreeOutputInfo(oinfo);
        break;
    }

    XRRFreeScreenResources(res);
    XCloseDisplay(dpy);
    if (ok) {
        __atomic_add_fetch(&g_display_geom_gen, 1, __ATOMIC_SEQ_CST);
        invalidate_pointer_cache();
    }
    return ok;
}

bool lr_linux_restore_display_mode(uint32_t display_id) {
    SavedOutputMode saved;
    bool found = false;
    pthread_mutex_lock(&g_mode_mutex);
    for (int i = 0; i < g_saved_mode_count; i++) {
        if (g_saved_modes[i].display_id == display_id) {
            saved = g_saved_modes[i];
            g_saved_modes[i] = g_saved_modes[--g_saved_mode_count];
            found = true;
            break;
        }
    }
    pthread_mutex_unlock(&g_mode_mutex);
    if (!found) return false;

    lr_linux_ensure_x11_env();
    bool ok = false;
    for (int attempt = 0; attempt < 2 && !ok; attempt++) {
        if (attempt > 0) {
            usleep(150000);
        }
        if (saved.has_nvidia_metamode && saved.orig_metamode[0]) {
            ok = try_set_nvidia_metamode(saved.orig_metamode);
        }
        if (!ok && saved.output_name[0] && saved.orig_mode_w > 0 && saved.orig_mode_h > 0) {
            ok = run_xrandr_mode(saved.output_name, saved.orig_mode_w, saved.orig_mode_h, saved.orig_refresh_hz);
        }

        Display *dpy = XOpenDisplay(NULL);
        if (dpy) {
            if (!ok) {
                Window root = DefaultRootWindow(dpy);
                XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
                if (res) {
                    XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, saved.crtc);
                    if (cinfo) {
                        Status st = XRRSetCrtcConfig(
                            dpy, res, saved.crtc, CurrentTime,
                            saved.x, saved.y, saved.orig_mode, saved.rotation,
                            cinfo->outputs, cinfo->noutput
                        );
                        XSync(dpy, False);
                        ok = (st == RRSetConfigSuccess);
                        XRRFreeCrtcInfo(cinfo);
                    }
                    XRRFreeScreenResources(res);
                }
            }
            XCloseDisplay(dpy);
        }
    }
    if (ok) {
        __atomic_add_fetch(&g_display_geom_gen, 1, __ATOMIC_SEQ_CST);
        invalidate_pointer_cache();
    }
    return ok;
}

void lr_linux_restore_all_display_modes(void) {
    uint32_t ids[16];
    int n = 0;
    pthread_mutex_lock(&g_mode_mutex);
    for (int i = 0; i < g_saved_mode_count && i < 16; i++) {
        ids[n++] = g_saved_modes[i].display_id;
    }
    pthread_mutex_unlock(&g_mode_mutex);
    for (int i = 0; i < n; i++) {
        lr_linux_restore_display_mode(ids[i]);
    }
}

// ============================================================================
// Privacy Blackout (GNOME D-Bus Brightness + XRandR CRTC Gamma Zeroing)
// ============================================================================

static pthread_mutex_t g_privacy_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRLinuxPrivacyStatus g_privacy_status = {false, false, false, false};
static int g_saved_gnome_brightness = -1;
static RRCrtc g_privacy_crtc = None;
static XRRCrtcGamma *g_saved_gamma = NULL;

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
        // Format: (<30>,)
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

LRLinuxPrivacyStatus lr_linux_privacy_enable(uint32_t display_id) {
    lr_linux_ensure_x11_env();
    pthread_mutex_lock(&g_privacy_mutex);

    if (g_saved_gnome_brightness < 0) {
        g_saved_gnome_brightness = gnome_get_brightness();
    }
    bool dimmed = gnome_set_brightness(0);

    bool gamma_ok = false;
    Display *dpy = XOpenDisplay(NULL);
    if (dpy) {
        int gx = 0, gy = 0, gw = 0, gh = 0;
        RRCrtc crtc = None;
        if (get_output_geometry(dpy, display_id, &gx, &gy, &gw, &gh, &crtc) && crtc != None) {
            if (g_saved_gamma && g_privacy_crtc != None && g_privacy_crtc != crtc) {
                XRRSetCrtcGamma(dpy, g_privacy_crtc, g_saved_gamma);
                XSync(dpy, False);
                XRRFreeGamma(g_saved_gamma);
                g_saved_gamma = NULL;
                g_privacy_crtc = None;
            }
            int gsize = XRRGetCrtcGammaSize(dpy, crtc);
            if (gsize > 0) {
                if (!g_saved_gamma) {
                    g_saved_gamma = XRRGetCrtcGamma(dpy, crtc);
                    g_privacy_crtc = crtc;
                }
                XRRCrtcGamma *zero = XRRAllocGamma(gsize);
                if (zero) {
                    memset(zero->red, 0, (size_t)gsize * sizeof(unsigned short));
                    memset(zero->green, 0, (size_t)gsize * sizeof(unsigned short));
                    memset(zero->blue, 0, (size_t)gsize * sizeof(unsigned short));
                    XRRSetCrtcGamma(dpy, crtc, zero);
                    XSync(dpy, False);
                    XRRFreeGamma(zero);
                    gamma_ok = true;
                }
            }
        }
        XCloseDisplay(dpy);
    }

    g_privacy_status.active = true;
    g_privacy_status.brightness_dimmed = dimmed;
    g_privacy_status.curtain_active = gamma_ok;
    g_privacy_status.local_input_blocked = false;

    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    return st;
}

LRLinuxPrivacyStatus lr_linux_privacy_disable(void) {
    lr_linux_ensure_x11_env();
    pthread_mutex_lock(&g_privacy_mutex);

    if (g_saved_gamma && g_privacy_crtc != None) {
        Display *dpy = XOpenDisplay(NULL);
        if (dpy) {
            XRRSetCrtcGamma(dpy, g_privacy_crtc, g_saved_gamma);
            XSync(dpy, False);
            XCloseDisplay(dpy);
        }
        XRRFreeGamma(g_saved_gamma);
        g_saved_gamma = NULL;
        g_privacy_crtc = None;
    }

    if (g_saved_gnome_brightness >= 0) {
        gnome_set_brightness(g_saved_gnome_brightness);
        g_saved_gnome_brightness = -1;
    }

    g_privacy_status.active = false;
    g_privacy_status.brightness_dimmed = false;
    g_privacy_status.curtain_active = false;
    g_privacy_status.local_input_blocked = false;

    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    return st;
}

LRLinuxPrivacyStatus lr_linux_privacy_status(void) {
    pthread_mutex_lock(&g_privacy_mutex);
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    return st;
}

// ============================================================================
// H.264 Encoder (iGPU VA-API / QSV -> dGPU NVENC -> dGPU VA-API -> libx264)
// ============================================================================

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

static bool packet_has_sps(const uint8_t *data, size_t len, bool is_hevc) {
    for (size_t i = 0; i + 4 < len; i++) {
        if (data[i] == 0 && data[i + 1] == 0) {
            size_t sc = 0;
            if (data[i + 2] == 1) sc = 3;
            else if (i + 5 < len && data[i + 2] == 0 && data[i + 3] == 1) sc = 4;
            if (sc > 0) {
                uint8_t nal = data[i + sc];
                if (is_hevc) {
                    if (((nal >> 1) & 0x3F) == 33) return true; // HEVC SPS
                } else {
                    if ((nal & 0x1F) == 7) return true; // H.264 SPS
                }
            }
        }
    }
    return false;
}

static bool try_open_encoder(
    LRLinuxH264Encoder *enc,
    const char *codec_name,
    enum AVPixelFormat pix_fmt,
    const char *friendly_name
) {
    const AVCodec *codec = avcodec_find_encoder_by_name(codec_name);
    if (!codec) return false;

    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c) return false;

    c->width = (int)enc->width;
    c->height = (int)enc->height;
    c->time_base = (AVRational){1, (int)enc->fps};
    c->framerate = (AVRational){(int)enc->fps, 1};
    c->pix_fmt = pix_fmt;
    c->bit_rate = (int64_t)enc->bitrate_kbps * 1000;
    c->rc_max_rate = c->bit_rate * 3 / 2;
    c->rc_buffer_size = (int)(c->bit_rate);
    c->gop_size = (int)(enc->fps * 2);
    c->max_b_frames = 0;
    // Keep SPS/PPS in-band (Annex-B) so macOS VideoToolbox decoder handles every IDR immediately.
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;

    AVDictionary *opts = NULL;
    if (strcmp(codec_name, "h264_nvenc") == 0 || strcmp(codec_name, "hevc_nvenc") == 0) {
        bool is_hevc_enc = (strcmp(codec_name, "hevc_nvenc") == 0);
        c->rc_max_rate = c->bit_rate;
        int64_t vbv = c->bit_rate / 4;
        if (vbv < 500000) vbv = 500000;
        c->rc_buffer_size = (int)vbv;
        av_dict_set(&opts, "preset", "p1", 0);
        av_dict_set(&opts, "tune", "ull", 0);
        av_dict_set(&opts, "zerolatency", "1", 0);
        av_dict_set(&opts, "delay", "0", 0);
        av_dict_set(&opts, "forced-idr", "1", 0);
        av_dict_set(&opts, "repeat-headers", "1", 0);
        av_dict_set(&opts, "rc", "vbr", 0);
        av_dict_set(&opts, "cq", is_hevc_enc ? "23" : "22", 0);
        av_dict_set(&opts, "profile", is_hevc_enc ? "main" : "high", 0);
        av_dict_set(&opts, "rc-lookahead", "0", 0);
        av_dict_set(&opts, "no-scenecut", "1", 0);
        av_dict_set(&opts, "surfaces", "4", 0);
        av_dict_set(&opts, "strict_gop", "1", 0);
    } else if (strcmp(codec_name, "libx264") == 0) {
        av_dict_set(&opts, "preset", "ultrafast", 0);
        av_dict_set(&opts, "tune", "zerolatency", 0);
        av_dict_set(&opts, "repeat-headers", "1", 0);
        av_dict_set(&opts, "x264-params", "bframes=0:repeat-headers=1:annexb=1", 0);
    } else if (strcmp(codec_name, "libx265") == 0) {
        av_dict_set(&opts, "preset", "ultrafast", 0);
        av_dict_set(&opts, "tune", "zerolatency", 0);
        av_dict_set(&opts, "x265-params", "bframes=0:repeat-headers=1:annexb=1:keyint=120", 0);
    }

    int ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        avcodec_free_context(&c);
        return false;
    }

    enc->avctx = c;
    enc->sw_pix_fmt = pix_fmt;
    enc->use_hw_transfer = false;
    enc->is_hevc = (strcmp(codec_name, "hevc_nvenc") == 0 || strcmp(codec_name, "libx265") == 0);
    snprintf(enc->name, sizeof(enc->name), "%s", friendly_name);
    return true;
}

static bool try_open_vaapi_encoder_once(
    LRLinuxH264Encoder *enc,
    const char *render_node,
    const char *friendly_name,
    bool low_power,
    bool is_hevc
) {
    const AVCodec *codec = avcodec_find_encoder_by_name(is_hevc ? "hevc_vaapi" : "h264_vaapi");
    if (!codec || !render_node || !render_node[0]) return false;

    AVBufferRef *hw_dev = NULL;
    if (av_hwdevice_ctx_create(&hw_dev, AV_HWDEVICE_TYPE_VAAPI, render_node, NULL, 0) < 0) {
        return false;
    }

    AVBufferRef *hw_frames_ref = av_hwframe_ctx_alloc(hw_dev);
    if (!hw_frames_ref) {
        av_buffer_unref(&hw_dev);
        return false;
    }
    AVHWFramesContext *frames_ctx = (AVHWFramesContext *)hw_frames_ref->data;
    frames_ctx->format = AV_PIX_FMT_VAAPI;
    frames_ctx->sw_format = AV_PIX_FMT_NV12;
    frames_ctx->width = (int)enc->width;
    frames_ctx->height = (int)enc->height;
    frames_ctx->initial_pool_size = 8;
    if (av_hwframe_ctx_init(hw_frames_ref) < 0) {
        av_buffer_unref(&hw_frames_ref);
        av_buffer_unref(&hw_dev);
        return false;
    }

    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c) {
        av_buffer_unref(&hw_frames_ref);
        av_buffer_unref(&hw_dev);
        return false;
    }
    c->width = (int)enc->width;
    c->height = (int)enc->height;
    c->time_base = (AVRational){1, (int)enc->fps};
    c->framerate = (AVRational){(int)enc->fps, 1};
    c->pix_fmt = AV_PIX_FMT_VAAPI;
    c->bit_rate = (int64_t)enc->bitrate_kbps * 1000;
    c->rc_max_rate = c->bit_rate * 3 / 2;
    c->rc_buffer_size = (int)c->bit_rate;
    c->gop_size = (int)(enc->fps * 2);
    c->max_b_frames = 0;
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;
    c->hw_frames_ctx = av_buffer_ref(hw_frames_ref);
    av_buffer_unref(&hw_frames_ref);

    AVDictionary *opts = NULL;
    av_dict_set(&opts, "rc_mode", "CBR", 0);
    av_dict_set(&opts, "async_depth", "1", 0);
    av_dict_set(&opts, "aud", "0", 0);
    if (low_power) {
        av_dict_set(&opts, "low_power", "1", 0);
    }

    int ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        avcodec_free_context(&c);
        av_buffer_unref(&hw_dev);
        return false;
    }

    enc->avctx = c;
    enc->hw_device_ctx = hw_dev;
    enc->sw_pix_fmt = AV_PIX_FMT_NV12;
    enc->use_hw_transfer = true;
    enc->is_hevc = is_hevc;
    snprintf(enc->name, sizeof(enc->name), "%s", friendly_name);
    return true;
}

static bool try_open_vaapi_encoder(
    LRLinuxH264Encoder *enc,
    const char *render_node,
    const char *friendly_name,
    bool is_hevc
) {
    if (try_open_vaapi_encoder_once(enc, render_node, friendly_name, true, is_hevc)) return true;
    return try_open_vaapi_encoder_once(enc, render_node, friendly_name, false, is_hevc);
}

static bool try_open_qsv_encoder(
    LRLinuxH264Encoder *enc,
    const char *render_node,
    const char *friendly_name,
    bool is_hevc
) {
    const AVCodec *codec = avcodec_find_encoder_by_name(is_hevc ? "hevc_qsv" : "h264_qsv");
    if (!codec || !render_node || !render_node[0]) return false;

    AVBufferRef *hw_dev = NULL;
    if (av_hwdevice_ctx_create(&hw_dev, AV_HWDEVICE_TYPE_QSV, render_node, NULL, 0) < 0) {
        return false;
    }

    AVBufferRef *hw_frames_ref = av_hwframe_ctx_alloc(hw_dev);
    if (!hw_frames_ref) {
        av_buffer_unref(&hw_dev);
        return false;
    }
    AVHWFramesContext *frames_ctx = (AVHWFramesContext *)hw_frames_ref->data;
    frames_ctx->format = AV_PIX_FMT_QSV;
    frames_ctx->sw_format = AV_PIX_FMT_NV12;
    frames_ctx->width = (int)enc->width;
    frames_ctx->height = (int)enc->height;
    frames_ctx->initial_pool_size = 8;
    if (av_hwframe_ctx_init(hw_frames_ref) < 0) {
        av_buffer_unref(&hw_frames_ref);
        av_buffer_unref(&hw_dev);
        return false;
    }

    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c) {
        av_buffer_unref(&hw_frames_ref);
        av_buffer_unref(&hw_dev);
        return false;
    }
    c->width = (int)enc->width;
    c->height = (int)enc->height;
    c->time_base = (AVRational){1, (int)enc->fps};
    c->framerate = (AVRational){(int)enc->fps, 1};
    c->pix_fmt = AV_PIX_FMT_QSV;
    c->bit_rate = (int64_t)enc->bitrate_kbps * 1000;
    c->rc_max_rate = c->bit_rate * 3 / 2;
    c->rc_buffer_size = (int)c->bit_rate;
    c->gop_size = (int)(enc->fps * 2);
    c->max_b_frames = 0;
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;
    c->hw_frames_ctx = av_buffer_ref(hw_frames_ref);
    av_buffer_unref(&hw_frames_ref);

    AVDictionary *opts = NULL;
    av_dict_set(&opts, "preset", "veryfast", 0);
    av_dict_set(&opts, "async_depth", "1", 0);
    av_dict_set(&opts, "bf", "0", 0);
    av_dict_set(&opts, "repeat_pps", "1", 0);

    int ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        avcodec_free_context(&c);
        av_buffer_unref(&hw_dev);
        return false;
    }

    enc->avctx = c;
    enc->hw_device_ctx = hw_dev;
    enc->sw_pix_fmt = AV_PIX_FMT_NV12;
    enc->use_hw_transfer = true;
    enc->is_hevc = is_hevc;
    snprintf(enc->name, sizeof(enc->name), "%s", friendly_name);
    return true;
}

static bool open_preferred_encoder_for_codec(
    LRLinuxH264Encoder *enc,
    int32_t gpu_pref,
    bool prefer_bgr0,
    bool is_hevc
) {
    const char *nvenc_name = is_hevc ? "hevc_nvenc" : "h264_nvenc";
    const char *sw_name = is_hevc ? "libx265" : "libx264";
    const char *label_igpu_vaapi = is_hevc ? "iGPU VAAPI H.265" : "iGPU VAAPI H.264";
    const char *label_igpu_qsv = is_hevc ? "iGPU QSV H.265" : "iGPU QSV H.264";
    const char *label_dgpu_nvenc = is_hevc ? "dGPU NVENC H.265" : "dGPU NVENC H.264";
    const char *label_dgpu_vaapi = is_hevc ? "dGPU VAAPI H.265" : "dGPU VAAPI H.264";
    const char *label_sw = is_hevc ? "CPU x265 H.265" : "CPU x264 H.264";

    if (gpu_pref == 3) {
        return try_open_encoder(enc, sw_name, AV_PIX_FMT_YUV420P, label_sw);
    }

    LRLinuxGpuInfo gpus[16];
    int n_gpu = lr_linux_list_gpus(gpus, 16, gpu_pref);

    if (gpu_pref == 0 || gpu_pref == 2) {
        // iGPU-first: keep dGPU free for gaming.
        for (int i = 0; i < n_gpu; i++) {
            if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                if (try_open_vaapi_encoder(enc, gpus[i].render_node, label_igpu_vaapi, is_hevc)) return true;
            }
        }
        for (int i = 0; i < n_gpu; i++) {
            if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "Intel") == 0) {
                if (try_open_qsv_encoder(enc, gpus[i].render_node, label_igpu_qsv, is_hevc)) return true;
            }
        }
        // Native-res uses zero-copy BGR0 into NVENC; scaled-res uses NV12 for AVX2 sws_scale.
        if (prefer_bgr0 && try_open_encoder(enc, nvenc_name, AV_PIX_FMT_BGR0, label_dgpu_nvenc)) return true;
        if (try_open_encoder(enc, nvenc_name, AV_PIX_FMT_NV12, label_dgpu_nvenc)) return true;
        for (int i = 0; i < n_gpu; i++) {
            if (!gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                if (try_open_vaapi_encoder(enc, gpus[i].render_node, label_dgpu_vaapi, is_hevc)) return true;
            }
        }
        return try_open_encoder(enc, sw_name, AV_PIX_FMT_YUV420P, label_sw);
    }

    // gpu_pref == 1 (PreferDiscrete)
    if (prefer_bgr0 && try_open_encoder(enc, nvenc_name, AV_PIX_FMT_BGR0, label_dgpu_nvenc)) return true;
    if (try_open_encoder(enc, nvenc_name, AV_PIX_FMT_NV12, label_dgpu_nvenc)) return true;
    for (int i = 0; i < n_gpu; i++) {
        if (!gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
            if (try_open_vaapi_encoder(enc, gpus[i].render_node, label_dgpu_vaapi, is_hevc)) return true;
        }
    }
    for (int i = 0; i < n_gpu; i++) {
        if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
            if (try_open_vaapi_encoder(enc, gpus[i].render_node, label_igpu_vaapi, is_hevc)) return true;
        }
    }
    for (int i = 0; i < n_gpu; i++) {
        if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "Intel") == 0) {
            if (try_open_qsv_encoder(enc, gpus[i].render_node, label_igpu_qsv, is_hevc)) return true;
        }
    }
    return try_open_encoder(enc, sw_name, AV_PIX_FMT_YUV420P, label_sw);
}

static bool open_preferred_encoder(
    LRLinuxH264Encoder *enc,
    int32_t gpu_pref,
    bool prefer_bgr0,
    bool is_hevc
) {
    if (open_preferred_encoder_for_codec(enc, gpu_pref, prefer_bgr0, is_hevc)) {
        return true;
    }
    if (is_hevc) {
        return open_preferred_encoder_for_codec(enc, gpu_pref, prefer_bgr0, false);
    }
    return false;
}

static LRLinuxH264Encoder *lr_linux_h264_encoder_create_ex(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool prefer_bgr0,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx
) {
    LRLinuxH264Encoder *enc = (LRLinuxH264Encoder *)calloc(1, sizeof(LRLinuxH264Encoder));
    if (!enc) return NULL;
    enc->width = width & ~1u;
    enc->height = height & ~1u;
    if (enc->width < 320) enc->width = 320;
    if (enc->height < 240) enc->height = 240;
    enc->fps = fps > 0 ? fps : 60;
    enc->bitrate_kbps = bitrate_kbps > 0 ? bitrate_kbps : 12000;
    enc->gpu_pref = gpu_pref;
    enc->is_hevc = is_hevc;
    enc->cb = cb;
    enc->ctx = ctx;
    pthread_mutex_init(&enc->lock, NULL);

    if (!open_preferred_encoder(enc, gpu_pref, prefer_bgr0, is_hevc)) {
        pthread_mutex_destroy(&enc->lock);
        free(enc);
        return NULL;
    }

    enc->frame = av_frame_alloc();
    enc->wrap_frame = av_frame_alloc();
    enc->pkt = av_packet_alloc();
    if (enc->use_hw_transfer) {
        enc->hw_frame = av_frame_alloc();
    }
    if (!enc->frame || !enc->wrap_frame || !enc->pkt || (enc->use_hw_transfer && !enc->hw_frame)) {
        lr_linux_h264_encoder_destroy(enc);
        return NULL;
    }
    enc->frame->format = enc->sw_pix_fmt;
    enc->frame->width = (int)enc->width;
    enc->frame->height = (int)enc->height;
    if (av_frame_get_buffer(enc->frame, 32) < 0) {
        lr_linux_h264_encoder_destroy(enc);
        return NULL;
    }
    return enc;
}

LRLinuxH264Encoder *lr_linux_h264_encoder_create(
    uint32_t width,
    uint32_t height,
    uint32_t fps,
    uint32_t bitrate_kbps,
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxEncodedPacketCb cb,
    void *ctx
) {
    return lr_linux_h264_encoder_create_ex(width, height, fps, bitrate_kbps, gpu_pref, false, is_hevc, cb, ctx);
}

const char *lr_linux_h264_encoder_name(const LRLinuxH264Encoder *enc) {
    return enc ? enc->name : "unavailable";
}

bool lr_linux_h264_encoder_encode_bgra(
    LRLinuxH264Encoder *enc,
    const uint8_t *bgra,
    uint32_t src_width,
    uint32_t src_height,
    uint32_t src_stride,
    uint64_t pts_us,
    bool force_keyframe
) {
    if (!enc || !bgra || src_width < 2 || src_height < 2) return false;
    pthread_mutex_lock(&enc->lock);
    if (!enc->avctx || !enc->frame || !enc->pkt) {
        pthread_mutex_unlock(&enc->lock);
        return false;
    }

    AVFrame *send_frame = enc->frame;
    if (!enc->use_hw_transfer &&
        enc->sw_pix_fmt == AV_PIX_FMT_BGR0 &&
        src_width == enc->width &&
        src_height == enc->height &&
        enc->wrap_frame != NULL) {
        // Zero-copy BGR0 handoff directly from XShm buffer into NVENC.
        av_frame_unref(enc->wrap_frame);
        enc->wrap_frame->format = AV_PIX_FMT_BGR0;
        enc->wrap_frame->width = (int)enc->width;
        enc->wrap_frame->height = (int)enc->height;
        enc->wrap_frame->data[0] = (uint8_t *)bgra;
        enc->wrap_frame->linesize[0] = (int)src_stride;
        enc->wrap_frame->pts = enc->frame_idx++;
        enc->wrap_frame->pict_type = (force_keyframe || enc->wrap_frame->pts == 0)
            ? AV_PICTURE_TYPE_I
            : AV_PICTURE_TYPE_NONE;
        send_frame = enc->wrap_frame;
    } else {
        if (!enc->sws || enc->src_w != src_width || enc->src_h != src_height) {
            if (enc->sws) sws_freeContext(enc->sws);
            int sws_flags = (src_width == enc->width && src_height == enc->height)
                ? SWS_POINT
                : SWS_FAST_BILINEAR;
            enc->sws = sws_getContext(
                (int)src_width, (int)src_height, AV_PIX_FMT_BGRA,
                (int)enc->width, (int)enc->height, enc->sw_pix_fmt,
                sws_flags, NULL, NULL, NULL
            );
            enc->src_w = src_width;
            enc->src_h = src_height;
            if (!enc->sws) {
                pthread_mutex_unlock(&enc->lock);
                return false;
            }
        }

        if (av_frame_make_writable(enc->frame) < 0) {
            pthread_mutex_unlock(&enc->lock);
            return false;
        }

        const uint8_t *src_slices[4] = {bgra, NULL, NULL, NULL};
        int src_strides[4] = {(int)src_stride, 0, 0, 0};
        sws_scale(enc->sws, src_slices, src_strides, 0, (int)src_height,
                  enc->frame->data, enc->frame->linesize);

        enc->frame->pts = enc->frame_idx++;
        enc->frame->pict_type = (force_keyframe || enc->frame->pts == 0)
            ? AV_PICTURE_TYPE_I
            : AV_PICTURE_TYPE_NONE;
    }

    int ret = 0;
    if (enc->use_hw_transfer) {
        ret = av_hwframe_get_buffer(enc->avctx->hw_frames_ctx, enc->hw_frame, 0);
        if (ret < 0) {
            pthread_mutex_unlock(&enc->lock);
            return false;
        }
        ret = av_hwframe_transfer_data(enc->hw_frame, send_frame, 0);
        if (ret < 0) {
            av_frame_unref(enc->hw_frame);
            pthread_mutex_unlock(&enc->lock);
            return false;
        }
        enc->hw_frame->pts = send_frame->pts;
        enc->hw_frame->pict_type = send_frame->pict_type;
        ret = avcodec_send_frame(enc->avctx, enc->hw_frame);
        av_frame_unref(enc->hw_frame);
    } else {
        ret = avcodec_send_frame(enc->avctx, send_frame);
    }
    if (ret < 0) {
        pthread_mutex_unlock(&enc->lock);
        return false;
    }

    while ((ret = avcodec_receive_packet(enc->avctx, enc->pkt)) == 0) {
        bool is_kf = (enc->pkt->flags & AV_PKT_FLAG_KEY) != 0;
        const uint8_t *out_ptr = enc->pkt->data;
        size_t out_len = (size_t)enc->pkt->size;
        uint8_t *combined = NULL;

        if (is_kf && enc->avctx->extradata && enc->avctx->extradata_size > 0 &&
            !packet_has_sps(out_ptr, out_len, enc->is_hevc)) {
            size_t total = (size_t)enc->avctx->extradata_size + out_len;
            combined = (uint8_t *)malloc(total);
            if (combined) {
                memcpy(combined, enc->avctx->extradata, (size_t)enc->avctx->extradata_size);
                memcpy(combined + enc->avctx->extradata_size, out_ptr, out_len);
                out_ptr = combined;
                out_len = total;
            }
        }

        if (enc->cb && out_len > 0) {
            enc->cb(enc->ctx, out_ptr, out_len, enc->width, enc->height, pts_us, is_kf, enc->is_hevc);
        }
        if (combined) free(combined);
        av_packet_unref(enc->pkt);
    }

    pthread_mutex_unlock(&enc->lock);
    return true;
}

void lr_linux_h264_encoder_destroy(LRLinuxH264Encoder *enc) {
    if (!enc) return;
    pthread_mutex_lock(&enc->lock);
    if (enc->sws) {
        sws_freeContext(enc->sws);
        enc->sws = NULL;
    }
    if (enc->pkt) av_packet_free(&enc->pkt);
    if (enc->hw_frame) av_frame_free(&enc->hw_frame);
    if (enc->wrap_frame) av_frame_free(&enc->wrap_frame);
    if (enc->frame) av_frame_free(&enc->frame);
    if (enc->avctx) avcodec_free_context(&enc->avctx);
    if (enc->hw_device_ctx) av_buffer_unref(&enc->hw_device_ctx);
    pthread_mutex_unlock(&enc->lock);
    pthread_mutex_destroy(&enc->lock);
    free(enc);
}

// ============================================================================
// H.264 Decoder (iGPU VA-API when available -> FF_THREAD_SLICE CPU fallback)
// ============================================================================

struct LRLinuxH264Decoder {
    AVCodecContext *avctx;
    AVBufferRef *hw_device_ctx;
    AVFrame *frame;
    AVFrame *sw_frame;
    AVPacket *pkt;
    struct SwsContext *sws;
    int last_w;
    int last_h;
    int last_fmt;
    uint8_t *rgba_buf;
    size_t rgba_cap;
    char name[48];
    LRLinuxDecodedFrameCb cb;
    void *ctx;
    pthread_mutex_t lock;
};

static enum AVPixelFormat lr_select_vaapi_format(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    (void)ctx;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == AV_PIX_FMT_VAAPI) return *p;
    }
    return pix_fmts[0];
}

LRLinuxH264Decoder *lr_linux_h264_decoder_create(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedFrameCb cb,
    void *ctx
) {
    const AVCodec *codec = avcodec_find_decoder(is_hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
    if (!codec) return NULL;

    LRLinuxH264Decoder *dec = (LRLinuxH264Decoder *)calloc(1, sizeof(LRLinuxH264Decoder));
    if (!dec) return NULL;
    dec->cb = cb;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);

    dec->avctx = avcodec_alloc_context3(codec);
    if (!dec->avctx) {
        free(dec);
        return NULL;
    }
    dec->avctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    dec->avctx->flags2 |= AV_CODEC_FLAG2_FAST;
    snprintf(dec->name, sizeof(dec->name), "%s", is_hevc ? "FFmpeg H.265" : "FFmpeg H.264");

    // Try VA-API on non-NVIDIA render nodes only (h264_cuvid is known to hang on GTX 1060).
    if (gpu_pref != 3) {
        LRLinuxGpuInfo gpus[16];
        int n_gpu = lr_linux_list_gpus(gpus, 16, gpu_pref);
        const char *vaapi_node = NULL;
        bool is_igpu = false;
        if (gpu_pref == 0 || gpu_pref == 2) {
            for (int i = 0; i < n_gpu; i++) {
                if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                    vaapi_node = gpus[i].render_node;
                    is_igpu = true;
                    break;
                }
            }
            if (!vaapi_node) {
                for (int i = 0; i < n_gpu; i++) {
                    if (!gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                        vaapi_node = gpus[i].render_node;
                        break;
                    }
                }
            }
        } else if (gpu_pref == 1) {
            for (int i = 0; i < n_gpu; i++) {
                if (!gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                    vaapi_node = gpus[i].render_node;
                    break;
                }
            }
            if (!vaapi_node) {
                for (int i = 0; i < n_gpu; i++) {
                    if (gpus[i].is_integrated && strcmp(gpus[i].vendor, "NVIDIA") != 0) {
                        vaapi_node = gpus[i].render_node;
                        is_igpu = true;
                        break;
                    }
                }
            }
        }

        if (vaapi_node) {
            AVBufferRef *hw_dev = NULL;
            if (av_hwdevice_ctx_create(&hw_dev, AV_HWDEVICE_TYPE_VAAPI, vaapi_node, NULL, 0) == 0) {
                dec->hw_device_ctx = hw_dev;
                dec->avctx->hw_device_ctx = av_buffer_ref(hw_dev);
                dec->avctx->get_format = lr_select_vaapi_format;
                snprintf(
                    dec->name,
                    sizeof(dec->name),
                    "%s",
                    is_hevc
                        ? (is_igpu ? "iGPU VAAPI H.265" : "dGPU VAAPI H.265")
                        : (is_igpu ? "iGPU VAAPI H.264" : "dGPU VAAPI H.264")
                );
            }
        }
    }

    // Use slice threading only; frame threading buffers 3-4 frames (50-66ms delay).
    dec->avctx->thread_type = FF_THREAD_SLICE;
    dec->avctx->thread_count = 4;
    if (avcodec_open2(dec->avctx, codec, NULL) < 0) {
        if (dec->hw_device_ctx) {
            // Fall back cleanly to pure software decoding if VA-API init fails.
            avcodec_free_context(&dec->avctx);
            av_buffer_unref(&dec->hw_device_ctx);
            dec->avctx = avcodec_alloc_context3(codec);
            if (!dec->avctx) {
                pthread_mutex_destroy(&dec->lock);
                free(dec);
                return NULL;
            }
            dec->avctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
            dec->avctx->flags2 |= AV_CODEC_FLAG2_FAST;
            dec->avctx->thread_type = FF_THREAD_SLICE;
            dec->avctx->thread_count = 4;
            snprintf(dec->name, sizeof(dec->name), "%s", is_hevc ? "FFmpeg H.265" : "FFmpeg H.264");
            if (avcodec_open2(dec->avctx, codec, NULL) < 0) {
                avcodec_free_context(&dec->avctx);
                pthread_mutex_destroy(&dec->lock);
                free(dec);
                return NULL;
            }
        } else {
            avcodec_free_context(&dec->avctx);
            pthread_mutex_destroy(&dec->lock);
            free(dec);
            return NULL;
        }
    }

    dec->frame = av_frame_alloc();
    dec->sw_frame = av_frame_alloc();
    dec->pkt = av_packet_alloc();
    dec->last_fmt = -1;
    return dec;
}

const char *lr_linux_h264_decoder_name(const LRLinuxH264Decoder *dec) {
    return dec ? dec->name : "unavailable";
}

bool lr_linux_h264_decoder_decode_annexb(
    LRLinuxH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
) {
    if (!dec || !data || len == 0) return false;
    pthread_mutex_lock(&dec->lock);

    dec->pkt->data = (uint8_t *)data;
    dec->pkt->size = (int)len;
    dec->pkt->pts = (int64_t)pts_us;

    int ret = avcodec_send_packet(dec->avctx, dec->pkt);
    if (ret < 0 && ret != AVERROR(EAGAIN)) {
        pthread_mutex_unlock(&dec->lock);
        return false;
    }

    while ((ret = avcodec_receive_frame(dec->avctx, dec->frame)) == 0) {
        AVFrame *src_frame = dec->frame;
        if (dec->frame->format == AV_PIX_FMT_VAAPI) {
            av_frame_unref(dec->sw_frame);
            if (av_hwframe_transfer_data(dec->sw_frame, dec->frame, 0) < 0) {
                continue;
            }
            src_frame = dec->sw_frame;
        }
        int w = src_frame->width;
        int h = src_frame->height;
        int fmt = src_frame->format;
        if (w <= 0 || h <= 0) continue;

        if (!dec->sws || dec->last_w != w || dec->last_h != h || dec->last_fmt != fmt) {
            if (dec->sws) sws_freeContext(dec->sws);
            dec->sws = sws_getContext(
                w, h, (enum AVPixelFormat)fmt,
                w, h, AV_PIX_FMT_RGBA,
                SWS_FAST_BILINEAR, NULL, NULL, NULL
            );
            dec->last_w = w;
            dec->last_h = h;
            dec->last_fmt = fmt;
        }

        size_t need = (size_t)w * (size_t)h * 4;
        if (need > dec->rgba_cap) {
            uint8_t *nb = (uint8_t *)realloc(dec->rgba_buf, need);
            if (!nb) continue;
            dec->rgba_buf = nb;
            dec->rgba_cap = need;
        }

        uint8_t *dst_slices[4] = {dec->rgba_buf, NULL, NULL, NULL};
        int dst_strides[4] = {w * 4, 0, 0, 0};
        sws_scale(dec->sws, (const uint8_t *const *)src_frame->data, src_frame->linesize,
                  0, h, dst_slices, dst_strides);

        if (dec->cb) {
            dec->cb(dec->ctx, dec->rgba_buf, (uint32_t)w, (uint32_t)h, pts_us);
        }
    }

    pthread_mutex_unlock(&dec->lock);
    return true;
}

void lr_linux_h264_decoder_destroy(LRLinuxH264Decoder *dec) {
    if (!dec) return;
    pthread_mutex_lock(&dec->lock);
    if (dec->sws) sws_freeContext(dec->sws);
    if (dec->rgba_buf) free(dec->rgba_buf);
    if (dec->pkt) av_packet_free(&dec->pkt);
    if (dec->sw_frame) av_frame_free(&dec->sw_frame);
    if (dec->frame) av_frame_free(&dec->frame);
    if (dec->avctx) avcodec_free_context(&dec->avctx);
    if (dec->hw_device_ctx) av_buffer_unref(&dec->hw_device_ctx);
    pthread_mutex_unlock(&dec->lock);
    pthread_mutex_destroy(&dec->lock);
    free(dec);
}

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
    XFixesCursorImage *cur = XFixesGetCursorImage(dpy);
    if (!cur) return;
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
        bool need_reenc = ho->dirty_cfg || (is_native != ho->enc_is_native) || (cfg_hevc != ho->enc_is_hevc);
        uint32_t cw = ho->cfg_w;
        uint32_t ch = ho->cfg_h;
        uint32_t cfps = ho->cfg_fps;
        uint32_t cbr = ho->cfg_br;
        int32_t cgpu = ho->cfg_gpu_pref;
        if (need_reenc) {
            ho->dirty_cfg = false;
        }
        pthread_mutex_unlock(&ho->lock);

        if (need_reenc) {
            LRLinuxH264Encoder *new_enc = lr_linux_h264_encoder_create_ex(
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
    if (shminfo->shmaddr == (char *)-1 || !XShmAttach(dpy, shminfo)) {
        if (shminfo->shmaddr != (char *)-1) shmdt(shminfo->shmaddr);
        shmctl(shminfo->shmid, IPC_RMID, NULL);
        XDestroyImage(*img);
        *img = NULL;
        return false;
    }
    XSync(dpy, False);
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
    void *stream;
    void *internal;
} LRAVCUDADeviceContext;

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
} LRCudaGlxFuncs;

static pthread_mutex_t g_zc_fn_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRCudaGlxFuncs g_zc_fn;

static void *dl_sym_either(void *h, const char *a, const char *b) {
    void *p = dlsym(h, a);
    return p ? p : dlsym(h, b);
}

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

    g_zc_fn.cuCtxPushCurrent = dl_sym_either(g_zc_fn.h_cuda, "cuCtxPushCurrent_v2", "cuCtxPushCurrent");
    g_zc_fn.cuCtxPopCurrent = dl_sym_either(g_zc_fn.h_cuda, "cuCtxPopCurrent_v2", "cuCtxPopCurrent");
    g_zc_fn.cuGraphicsGLRegisterImage = dlsym(g_zc_fn.h_cuda, "cuGraphicsGLRegisterImage");
    g_zc_fn.cuGraphicsMapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsMapResources");
    g_zc_fn.cuGraphicsSubResourceGetMappedArray = dlsym(g_zc_fn.h_cuda, "cuGraphicsSubResourceGetMappedArray");
    g_zc_fn.cuGraphicsUnmapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnmapResources");
    g_zc_fn.cuGraphicsUnregisterResource = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnregisterResource");
    g_zc_fn.cuMemcpy2D = dl_sym_either(g_zc_fn.h_cuda, "cuMemcpy2D_v2", "cuMemcpy2D");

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
    g_x11_last_error = 0;
    zc->pm = XCreatePixmap(zc->dpy, zc->root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
    XSync(zc->dpy, False);
    if (!zc->pm || g_x11_last_error != 0) {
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
    int pm_attrs[] = {
        LR_GLX_TEXTURE_TARGET_EXT, LR_GLX_TEXTURE_2D_EXT,
        LR_GLX_TEXTURE_FORMAT_EXT, LR_GLX_TEXTURE_FORMAT_RGB_EXT,
        None
    };
    g_x11_last_error = 0;
    zc->glx_pm = g_zc_fn.glXCreatePixmap(zc->dpy, zc->fb, zc->pm, pm_attrs);
    XSync(zc->dpy, False);
    if (!zc->glx_pm || g_x11_last_error != 0) {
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

    AVCodecContext *c = avcodec_alloc_context3(codec);
    if (!c) return false;
    c->width = (int)w;
    c->height = (int)h;
    c->time_base = (AVRational){1, (int)fps};
    c->framerate = (AVRational){(int)fps, 1};
    c->pix_fmt = AV_PIX_FMT_CUDA;
    c->hw_frames_ctx = av_buffer_ref(zc->hw_frames_ref);
    c->bit_rate = (int64_t)bitrate_kbps * 1000;
    c->rc_max_rate = c->bit_rate;
    int64_t vbv = c->bit_rate / 4;
    if (vbv < 500000) vbv = 500000;
    c->rc_buffer_size = (int)vbv;
    c->gop_size = (int)(fps * 2);
    c->max_b_frames = 0;
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;

    AVDictionary *opts = NULL;
    av_dict_set(&opts, "preset", "p1", 0);
    av_dict_set(&opts, "tune", "ull", 0);
    av_dict_set(&opts, "zerolatency", "1", 0);
    av_dict_set(&opts, "delay", "0", 0);
    av_dict_set(&opts, "forced-idr", "1", 0);
    av_dict_set(&opts, "repeat-headers", "1", 0);
    av_dict_set(&opts, "rc", "vbr", 0);
    av_dict_set(&opts, "cq", is_hevc ? "23" : "22", 0);
    av_dict_set(&opts, "profile", is_hevc ? "main" : "high", 0);
    av_dict_set(&opts, "rc-lookahead", "0", 0);
    av_dict_set(&opts, "no-scenecut", "1", 0);
    av_dict_set(&opts, "surfaces", "4", 0);
    av_dict_set(&opts, "strict_gop", "1", 0);

    int ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        avcodec_free_context(&c);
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

    g_x11_last_error = 0;
    XCopyArea(zc->dpy, zc->root, zc->pm, zc->gc, gx, gy, (unsigned)gw, (unsigned)gh, 0, 0);
    XSync(zc->dpy, False);
    if (g_x11_last_error != 0) return false;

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
        copied = (g_zc_fn.cuMemcpy2D(&cp) == 0);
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
            !packet_has_sps(out_ptr, out_len, zc->is_hevc)) {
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
    if (!get_output_geometry(dpy, cur_did, &init_gx, &init_gy, &init_gw, &init_gh, NULL) ||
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
        uint64_t start_us = monotonic_us();
        struct timespec next_ts;
        clock_gettime(CLOCK_MONOTONIC, &next_ts);
        int cached_gx = init_gx, cached_gy = init_gy, cached_gw = init_gw, cached_gh = init_gh;
        uint32_t cached_did = cur_did;
        uint64_t cached_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);
        uint64_t geom_cache_ts = monotonic_us();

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

            if (dirty) {
                if (zc_init_encoder(&zc, cur_w, cur_h, cur_fps, cur_br, cur_is_hevc)) {
                    pthread_mutex_lock(&sess->lock);
                    snprintf(sess->encoder_name, sizeof(sess->encoder_name), "%s", zc.enc_name);
                    pthread_mutex_unlock(&sess->lock);
                    force_kf = true;
                }
            }

            uint64_t now_geom_us = monotonic_us();
            uint64_t cur_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);
            if (dirty || cached_did != cur_did || cur_geom_gen != cached_geom_gen ||
                cached_gw < 2 || cached_gh < 2 ||
                (now_geom_us - geom_cache_ts) >= 2000000ULL) {
                int gx = 0, gy = 0, gw = 0, gh = 0;
                if (!get_output_geometry(dpy, cur_did, &gx, &gy, &gw, &gh, NULL) || gw < 2 || gh < 2) {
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

            uint64_t pts = monotonic_us() - start_us;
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
        XCloseDisplay(dpy);
        return NULL;
    }

    bool use_shm = XShmQueryExtension(dpy);
    XShmSegmentInfo shminfos[2];
    memset(shminfos, 0, sizeof(shminfos));
    XImage *imgs[2] = {NULL, NULL};
    int shm_w = 0, shm_h = 0;

    bool init_is_native = (cur_w == (uint32_t)init_gw && cur_h == (uint32_t)init_gh);

    LRLinuxH264Encoder *enc = lr_linux_h264_encoder_create_ex(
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
    uint64_t start_us = monotonic_us();
    struct timespec next_ts;
    clock_gettime(CLOCK_MONOTONIC, &next_ts);
    int cached_gx = init_gx, cached_gy = init_gy, cached_gw = init_gw, cached_gh = init_gh;
    uint32_t cached_did = cur_did;
    uint64_t cached_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);
    uint64_t geom_cache_ts = monotonic_us();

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

        if (dirty && enc_thread_started) {
            pthread_mutex_lock(&ho.lock);
            ho.cfg_w = cur_w;
            ho.cfg_h = cur_h;
            ho.cfg_fps = cur_fps;
            ho.cfg_br = cur_br;
            ho.cfg_gpu_pref = cur_gpu_pref;
            ho.cfg_is_hevc = cur_is_hevc;
            ho.dirty_cfg = true;
            pthread_mutex_unlock(&ho.lock);
        } else if (dirty && !enc_thread_started) {
            bool is_nat = (cur_w == (uint32_t)cached_gw && cur_h == (uint32_t)cached_gh);
            LRLinuxH264Encoder *new_enc = lr_linux_h264_encoder_create_ex(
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

        uint64_t now_geom_us = monotonic_us();
        uint64_t cur_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);
        if (dirty || cached_did != cur_did || cur_geom_gen != cached_geom_gen ||
            cached_gw < 2 || cached_gh < 2 ||
            (now_geom_us - geom_cache_ts) >= 2000000ULL) {
            int gx = 0, gy = 0, gw = 0, gh = 0;
            if (!get_output_geometry(dpy, cur_did, &gx, &gy, &gw, &gh, NULL) || gw < 2 || gh < 2) {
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
                    // Pick the slot not currently being read by encode_thread.
                    write_idx = (ho.encoding_idx == 0) ? 1 : 0;
                    pthread_mutex_unlock(&ho.lock);
                }
                g_x11_last_error = 0;
                bool shm_ok = XShmGetImage(dpy, root, imgs[write_idx], gx, gy, AllPlanes) &&
                              g_x11_last_error == 0;
                if (!shm_ok) {
                    geom_cache_ts = 0;
                } else {
                    if (show_cursor) {
                        composite_cursor(
                            dpy, (uint8_t *)imgs[write_idx]->data,
                            gx, gy, gw, gh, imgs[write_idx]->bytes_per_line
                        );
                    }
                    uint64_t pts = monotonic_us() - start_us;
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
            g_x11_last_error = 0;
            XImage *raw = XGetImage(dpy, root, gx, gy, (unsigned)gw, (unsigned)gh, AllPlanes, ZPixmap);
            if (raw && g_x11_last_error != 0) {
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
                uint64_t pts = monotonic_us() - start_us;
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
        write_err(err_buf, err_buf_len, "Cannot open X11 display");
        return NULL;
    }

    LRLinuxCaptureSession *sess = (LRLinuxCaptureSession *)calloc(1, sizeof(LRLinuxCaptureSession));
    if (!sess) {
        write_err(err_buf, err_buf_len, "Out of memory");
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
        write_err(err_buf, err_buf_len, "Failed to spawn capture thread");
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
        write_err(err_buf, err_buf_len, "X11 capture thread exited during init");
        return NULL;
    }
    return sess;
}

const char *lr_linux_capture_encoder_name(const LRLinuxCaptureSession *sess) {
    return sess ? sess->encoder_name : "unavailable";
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
    invalidate_pointer_cache();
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

static void invalidate_pointer_cache(void) {
    pthread_mutex_lock(&g_input_mutex);
    g_ptr_did = 0xFFFFFFFFu;
    g_ptr_cache_ts = 0;
    pthread_mutex_unlock(&g_input_mutex);
}

static bool map_pointer(uint32_t display_id, float norm_x, float norm_y, int *out_x, int *out_y) {
    uint64_t now = monotonic_us();
    if (g_ptr_did != display_id || g_ptr_gw <= 0 || g_ptr_gh <= 0 ||
        (now - g_ptr_cache_ts) >= 15000000ULL) {
        int gx = 0, gy = 0, gw = 0, gh = 0;
        if (!get_output_geometry(g_input_dpy, display_id, &gx, &gy, &gw, &gh, NULL) || gw <= 0 || gh <= 0) {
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
    float nx = norm_x < 0.0f ? 0.0f : (norm_x > 1.0f ? 1.0f : norm_x);
    float ny = norm_y < 0.0f ? 0.0f : (norm_y > 1.0f ? 1.0f : norm_y);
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
    g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
    XFlush(g_input_dpy);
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
    g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
    XFlush(g_input_dpy);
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
    return XStringToKeysym(name);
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

    if (pressed) {
        if (shift) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Shift_L), True, CurrentTime);
        if (ctrl) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Control_L), True, CurrentTime);
        if (alt) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Alt_L), True, CurrentTime);
        if (meta) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Super_L), True, CurrentTime);
    }

    g_fake_key(g_input_dpy, kc, pressed ? True : False, CurrentTime);

    if (!pressed) {
        if (shift) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Shift_L), False, CurrentTime);
        if (ctrl) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Control_L), False, CurrentTime);
        if (alt) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Alt_L), False, CurrentTime);
        if (meta) g_fake_key(g_input_dpy, XKeysymToKeycode(g_input_dpy, XK_Super_L), False, CurrentTime);
    }

    XFlush(g_input_dpy);
    pthread_mutex_unlock(&g_input_mutex);
    return true;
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
        if (i + 7 <= len && strncmp((const char *)(src + i), "file://", 7) == 0) {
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
    dst[di] = '\0';
    *out = (uint8_t *)dst;
    return di;
}

static uint8_t *fetch_selection_sync(
    Display *dpy,
    Window win,
    Atom clip_atom,
    Atom target,
    Atom prop,
    size_t *out_len
) {
    *out_len = 0;
    XDeleteProperty(dpy, win, prop);
    XConvertSelection(dpy, clip_atom, target, prop, win, CurrentTime);
    XFlush(dpy);

    uint64_t deadline = monotonic_us() + 250000ULL;
    while (monotonic_us() < deadline) {
        while (XPending(dpy) > 0) {
            XEvent ev;
            XNextEvent(dpy, &ev);
            if (ev.type == SelectionNotify && ev.xselection.selection == clip_atom) {
                if (ev.xselection.property == None) return NULL;
                Atom actual_type;
                int actual_format;
                unsigned long nitems, bytes_after;
                unsigned char *prop_data = NULL;
                if (XGetWindowProperty(
                        dpy, win, prop, 0, (12 * 1024 * 1024) / 4, False,
                        AnyPropertyType, &actual_type, &actual_format,
                        &nitems, &bytes_after, &prop_data) == Success && prop_data) {
                    size_t bytes = (size_t)nitems * (size_t)(actual_format / 8);
                    uint8_t *copy = NULL;
                    if (bytes > 0) {
                        copy = (uint8_t *)malloc(bytes);
                        if (copy) memcpy(copy, prop_data, bytes);
                        *out_len = bytes;
                    }
                    XFree(prop_data);
                    return copy;
                }
                return NULL;
            }
        }
        usleep(3000);
    }
    return NULL;
}

static void *clipboard_thread_fn(void *arg) {
    (void)arg;
    Display *dpy = XOpenDisplay(NULL);
    if (!dpy) return NULL;

    Window root = DefaultRootWindow(dpy);
    Window win = XCreateSimpleWindow(dpy, root, -10, -10, 1, 1, 0, 0, 0);
    Atom a_clip = XInternAtom(dpy, "CLIPBOARD", False);
    Atom a_targets = XInternAtom(dpy, "TARGETS", False);
    Atom a_utf8 = XInternAtom(dpy, "UTF8_STRING", False);
    Atom a_string = XA_STRING;
    Atom a_png = XInternAtom(dpy, "image/png", False);
    Atom a_uri = XInternAtom(dpy, "text/uri-list", False);
    Atom a_gnome = XInternAtom(dpy, "x-special/gnome-copied-files", False);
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
            if (has_xfixes && ev.type == xfixes_ev + XFixesSelectionNotify) {
                XFixesSelectionNotifyEvent *sev = (XFixesSelectionNotifyEvent *)&ev;
                if (sev->selection == a_clip && sev->owner != win) {
                    pthread_mutex_lock(&g_clip_mutex);
                    g_clip_change_count++;
                    pthread_mutex_unlock(&g_clip_mutex);
                }
            } else if (ev.type == SelectionRequest) {
                XSelectionRequestEvent *req = &ev.xselectionrequest;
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
                if (req->target == a_targets) {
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

        pthread_mutex_lock(&g_clip_mutex);
        bool do_set_owner = g_set_owner_req;
        g_set_owner_req = false;
        bool do_read = g_read_req;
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
                uint8_t *raw = fetch_selection_sync(dpy, win, a_clip, a_uri, a_prop, &len);
                if (raw && len > 0) {
                    kind = 3;
                    out_len = uris_to_paths(raw, len, &out_data);
                    free(raw);
                } else {
                    if (raw) free(raw);
                    raw = fetch_selection_sync(dpy, win, a_clip, a_png, a_prop, &len);
                    if (raw && len > 0) {
                        kind = 2;
                        out_data = raw;
                        out_len = len;
                    } else {
                        if (raw) free(raw);
                        raw = fetch_selection_sync(dpy, win, a_clip, a_utf8, a_prop, &len);
                        if (!raw || len == 0) {
                            if (raw) free(raw);
                            raw = fetch_selection_sync(dpy, win, a_clip, a_string, a_prop, &len);
                        }
                        if (raw && len > 0) {
                            kind = 1;
                            out_data = raw;
                            out_len = len;
                        }
                    }
                }
            }

            pthread_mutex_lock(&g_clip_mutex);
            g_read_kind = kind;
            g_read_data = out_data;
            g_read_len = out_len;
            g_read_done = true;
            pthread_cond_signal(&g_clip_cond);
            pthread_mutex_unlock(&g_clip_mutex);
        }

        usleep(10000);
    }
    return NULL;
}

static void ensure_clipboard_thread(void) {
    lr_linux_ensure_x11_env();
    pthread_mutex_lock(&g_clip_mutex);
    if (!g_clip_started) {
        g_clip_started = true;
        pthread_t th;
        if (pthread_create(&th, NULL, clipboard_thread_fn, NULL) == 0) {
            pthread_detach(th);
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

    pthread_mutex_lock(&g_clip_mutex);
    g_read_done = false;
    g_read_req = true;

    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    ts.tv_nsec += 500000000L;
    if (ts.tv_nsec >= 1000000000L) {
        ts.tv_sec += 1;
        ts.tv_nsec -= 1000000000L;
    }
    while (!g_read_done) {
        if (pthread_cond_timedwait(&g_clip_cond, &g_clip_mutex, &ts) == ETIMEDOUT) {
            g_read_req = false;
            pthread_mutex_unlock(&g_clip_mutex);
            return 0;
        }
    }
    int32_t kind = g_read_kind;
    *out_data = g_read_data;
    *out_len = g_read_len;
    g_read_data = NULL;
    g_read_len = 0;
    pthread_mutex_unlock(&g_clip_mutex);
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
// Low-Latency Audio Capture & Playback (libpulse-simple.so.0 via dlopen)
// ============================================================================

#define LR_AUDIO_RATE 48000
#define LR_AUDIO_CHANNELS 2
#define LR_AUDIO_CHUNK_FRAMES 240
#define LR_AUDIO_RING_FRAMES 2048

typedef struct {
    int format;
    uint32_t rate;
    uint8_t channels;
} LRPaSampleSpec;

typedef struct {
    uint32_t maxlength;
    uint32_t tlength;
    uint32_t prebuf;
    uint32_t minreq;
    uint32_t fragsize;
} LRPaBufferAttr;

typedef void *(*PaSimpleNewFn)(
    const char *server,
    const char *name,
    int dir,
    const char *dev,
    const char *stream_name,
    const LRPaSampleSpec *ss,
    const void *map,
    const LRPaBufferAttr *attr,
    int *error
);
typedef int (*PaSimpleReadFn)(void *s, void *data, size_t bytes, int *error);
typedef int (*PaSimpleWriteFn)(void *s, const void *data, size_t bytes, int *error);
typedef void (*PaSimpleFreeFn)(void *s);

static pthread_mutex_t g_pa_load_mutex = PTHREAD_MUTEX_INITIALIZER;
static void *g_pa_handle = NULL;
static PaSimpleNewFn g_pa_new = NULL;
static PaSimpleReadFn g_pa_read = NULL;
static PaSimpleWriteFn g_pa_write = NULL;
static PaSimpleFreeFn g_pa_free = NULL;

static bool ensure_pulse_loaded(void) {
    pthread_mutex_lock(&g_pa_load_mutex);
    if (g_pa_new && g_pa_read && g_pa_write && g_pa_free) {
        pthread_mutex_unlock(&g_pa_load_mutex);
        return true;
    }
    lr_linux_ensure_runtime_env();
    g_pa_handle = dlopen("libpulse-simple.so.0", RTLD_LAZY);
    if (g_pa_handle) {
        g_pa_new = (PaSimpleNewFn)dlsym(g_pa_handle, "pa_simple_new");
        g_pa_read = (PaSimpleReadFn)dlsym(g_pa_handle, "pa_simple_read");
        g_pa_write = (PaSimpleWriteFn)dlsym(g_pa_handle, "pa_simple_write");
        g_pa_free = (PaSimpleFreeFn)dlsym(g_pa_handle, "pa_simple_free");
    }
    bool ok = (g_pa_new && g_pa_read && g_pa_write && g_pa_free);
    pthread_mutex_unlock(&g_pa_load_mutex);
    return ok;
}

struct LRLinuxAudioCapture {
    void *pa;
    pthread_t thread;
    bool running;
    LRLinuxAudioPacketCb cb;
    void *ctx;
};

static void *audio_capture_thread_fn(void *arg) {
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)arg;
    int16_t buf[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    const size_t bytes = sizeof(buf);
    while (__atomic_load_n(&cap->running, __ATOMIC_RELAXED)) {
        int err = 0;
        if (g_pa_read(cap->pa, buf, bytes, &err) < 0) {
            usleep(5000);
            continue;
        }
        if (cap->cb) {
            cap->cb(cap->ctx, buf, LR_AUDIO_CHUNK_FRAMES);
        }
    }
    return NULL;
}

LRLinuxAudioCapture *lr_linux_audio_capture_start(
    LRLinuxAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (!ensure_pulse_loaded()) {
        write_err(err_buf, err_buf_len, "libpulse-simple.so.0 not available");
        return NULL;
    }
    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = (uint32_t)-1;
    attr.prebuf = (uint32_t)-1;
    attr.minreq = (uint32_t)-1;
    attr.fragsize = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
    int err = 0;
    void *pa = g_pa_new(
        NULL,
        "LANRemote",
        2 /* PA_STREAM_RECORD */,
        "@DEFAULT_MONITOR@",
        "Desktop Audio",
        &ss,
        NULL,
        &attr,
        &err
    );
    if (!pa) {
        char msg[128];
        snprintf(msg, sizeof(msg), "PulseAudio monitor open failed (err=%d)", err);
        write_err(err_buf, err_buf_len, msg);
        return NULL;
    }
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)calloc(1, sizeof(LRLinuxAudioCapture));
    if (!cap) {
        g_pa_free(pa);
        write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    cap->pa = pa;
    cap->running = true;
    cap->cb = cb;
    cap->ctx = ctx;
    if (pthread_create(&cap->thread, NULL, audio_capture_thread_fn, cap) != 0) {
        g_pa_free(pa);
        free(cap);
        write_err(err_buf, err_buf_len, "Failed to spawn audio capture thread");
        return NULL;
    }
    return cap;
}

void lr_linux_audio_capture_stop(LRLinuxAudioCapture *sess) {
    if (!sess) return;
    __atomic_store_n(&sess->running, false, __ATOMIC_SEQ_CST);
    pthread_join(sess->thread, NULL);
    if (sess->pa) {
        g_pa_free(sess->pa);
        sess->pa = NULL;
    }
    free(sess);
}

struct LRLinuxAudioPlayer {
    void *pa;
    pthread_t thread;
    pthread_mutex_t lock;
    pthread_cond_t cond;
    bool running;
    float volume;
    bool muted;
    int16_t ring[LR_AUDIO_RING_FRAMES * LR_AUDIO_CHANNELS];
    size_t read_pos;
    size_t write_pos;
    size_t avail;
};

static void *audio_player_thread_fn(void *arg) {
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)arg;
    int16_t chunk[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    while (true) {
        pthread_mutex_lock(&p->lock);
        while (p->running && p->avail < LR_AUDIO_CHUNK_FRAMES) {
            struct timespec ts;
            clock_gettime(CLOCK_REALTIME, &ts);
            ts.tv_nsec += 5000000L;
            if (ts.tv_nsec >= 1000000000L) {
                ts.tv_sec += 1;
                ts.tv_nsec -= 1000000000L;
            }
            pthread_cond_timedwait(&p->cond, &p->lock, &ts);
        }
        if (!p->running) {
            pthread_mutex_unlock(&p->lock);
            break;
        }
        float vol = p->muted ? 0.0f : p->volume;
        size_t take = p->avail < LR_AUDIO_CHUNK_FRAMES ? p->avail : LR_AUDIO_CHUNK_FRAMES;
        for (size_t i = 0; i < take; i++) {
            size_t idx = (p->read_pos + i) % LR_AUDIO_RING_FRAMES;
            float l = (float)p->ring[idx * 2] * vol;
            float r = (float)p->ring[idx * 2 + 1] * vol;
            if (l > 32767.0f) l = 32767.0f;
            if (l < -32768.0f) l = -32768.0f;
            if (r > 32767.0f) r = 32767.0f;
            if (r < -32768.0f) r = -32768.0f;
            chunk[i * 2] = (int16_t)l;
            chunk[i * 2 + 1] = (int16_t)r;
        }
        p->read_pos = (p->read_pos + take) % LR_AUDIO_RING_FRAMES;
        p->avail -= take;
        pthread_mutex_unlock(&p->lock);
        if (take > 0) {
            int err = 0;
            g_pa_write(p->pa, chunk, take * LR_AUDIO_CHANNELS * 2, &err);
        }
    }
    return NULL;
}

LRLinuxAudioPlayer *lr_linux_audio_player_create(char *err_buf, int32_t err_buf_len) {
    if (!ensure_pulse_loaded()) {
        write_err(err_buf, err_buf_len, "libpulse-simple.so.0 not available");
        return NULL;
    }
    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = 960 * LR_AUDIO_CHANNELS * 2;
    attr.prebuf = 480 * LR_AUDIO_CHANNELS * 2;
    attr.minreq = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
    attr.fragsize = (uint32_t)-1;
    int err = 0;
    void *pa = g_pa_new(
        NULL,
        "LANRemote",
        1 /* PA_STREAM_PLAYBACK */,
        NULL,
        "Remote Audio",
        &ss,
        NULL,
        &attr,
        &err
    );
    if (!pa) {
        char msg[128];
        snprintf(msg, sizeof(msg), "PulseAudio playback open failed (err=%d)", err);
        write_err(err_buf, err_buf_len, msg);
        return NULL;
    }
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)calloc(1, sizeof(LRLinuxAudioPlayer));
    if (!p) {
        g_pa_free(pa);
        write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    p->pa = pa;
    p->running = true;
    p->volume = 1.0f;
    p->muted = false;
    pthread_mutex_init(&p->lock, NULL);
    pthread_cond_init(&p->cond, NULL);
    if (pthread_create(&p->thread, NULL, audio_player_thread_fn, p) != 0) {
        pthread_cond_destroy(&p->cond);
        pthread_mutex_destroy(&p->lock);
        g_pa_free(pa);
        free(p);
        write_err(err_buf, err_buf_len, "Failed to spawn audio player thread");
        return NULL;
    }
    return p;
}

void lr_linux_audio_player_push(LRLinuxAudioPlayer *player, const int16_t *pcm, size_t frames) {
    if (!player || !pcm || frames == 0) return;
    pthread_mutex_lock(&player->lock);
    const size_t max_latency_frames = 1440; // 30 ms cap
    if (player->avail + frames > max_latency_frames) {
        size_t drop = (player->avail + frames) - max_latency_frames;
        if (drop > player->avail) drop = player->avail;
        player->read_pos = (player->read_pos + drop) % LR_AUDIO_RING_FRAMES;
        player->avail -= drop;
    }
    for (size_t i = 0; i < frames; i++) {
        size_t idx = (player->write_pos + i) % LR_AUDIO_RING_FRAMES;
        player->ring[idx * 2] = pcm[i * 2];
        player->ring[idx * 2 + 1] = pcm[i * 2 + 1];
    }
    player->write_pos = (player->write_pos + frames) % LR_AUDIO_RING_FRAMES;
    player->avail += frames;
    if (player->avail > LR_AUDIO_RING_FRAMES) {
        size_t over = player->avail - LR_AUDIO_RING_FRAMES;
        player->read_pos = (player->read_pos + over) % LR_AUDIO_RING_FRAMES;
        player->avail = LR_AUDIO_RING_FRAMES;
    }
    pthread_cond_signal(&player->cond);
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_set_volume(LRLinuxAudioPlayer *player, float volume) {
    if (!player) return;
    if (volume < 0.0f) volume = 0.0f;
    if (volume > 1.5f) volume = 1.5f;
    pthread_mutex_lock(&player->lock);
    player->volume = volume;
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_set_muted(LRLinuxAudioPlayer *player, bool muted) {
    if (!player) return;
    pthread_mutex_lock(&player->lock);
    player->muted = muted;
    pthread_mutex_unlock(&player->lock);
}

void lr_linux_audio_player_destroy(LRLinuxAudioPlayer *player) {
    if (!player) return;
    pthread_mutex_lock(&player->lock);
    player->running = false;
    pthread_cond_signal(&player->cond);
    pthread_mutex_unlock(&player->lock);
    pthread_join(player->thread, NULL);
    pthread_cond_destroy(&player->cond);
    pthread_mutex_destroy(&player->lock);
    if (player->pa) {
        g_pa_free(player->pa);
        player->pa = NULL;
    }
    free(player);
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
        int fd = open(path, O_RDONLY | O_NONBLOCK);
        if (fd < 0) {
            pthread_mutex_unlock(&g_js_mutex);
            return false;
        }
        g_js_fd[index] = fd;
        memset(&g_js_state[index], 0, sizeof(LRLinuxGamepadState));
        g_js_state[index].index = (uint8_t)index;
    }

    struct js_event ev;
    while (read(g_js_fd[index], &ev, sizeof(ev)) == sizeof(ev)) {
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
    }
    if (errno == ENODEV) {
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
    write_err(
        err_buf,
        err_buf_len,
        "无 /dev/uinput 写权限。请执行: echo 'KERNEL==\"uinput\", MODE=\"0660\", GROUP=\"input\"' | sudo tee /etc/udev/rules.d/99-lanremote-uinput.rules && sudo usermod -aG input $USER && sudo udevadm control --reload-rules && sudo udevadm trigger"
    );
    return false;
}

static void uinput_emit(int fd, uint16_t type, uint16_t code, int32_t val) {
    struct input_event ie;
    memset(&ie, 0, sizeof(ie));
    ie.type = type;
    ie.code = code;
    ie.value = val;
    (void)write(fd, &ie, sizeof(ie));
}

static bool uinput_ensure_open_locked(void) {
    if (g_uinput_fd >= 0) return true;
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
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
    uinput_emit(fd, EV_KEY, BTN_SOUTH, (b & (1u << 0)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_EAST, (b & (1u << 1)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_WEST, (b & (1u << 2)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_NORTH, (b & (1u << 3)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_TL, (b & (1u << 4)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_TR, (b & (1u << 5)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_SELECT, (b & (1u << 6)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_START, (b & (1u << 7)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_MODE, (b & (1u << 8)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_THUMBL, (b & (1u << 9)) ? 1 : 0);
    uinput_emit(fd, EV_KEY, BTN_THUMBR, (b & (1u << 10)) ? 1 : 0);

    int hat_x = ((b & (1u << 14)) ? 1 : 0) - ((b & (1u << 13)) ? 1 : 0);
    int hat_y = ((b & (1u << 12)) ? 1 : 0) - ((b & (1u << 11)) ? 1 : 0);
    uinput_emit(fd, EV_ABS, ABS_HAT0X, hat_x);
    uinput_emit(fd, EV_ABS, ABS_HAT0Y, hat_y);

    uinput_emit(fd, EV_ABS, ABS_Z, st->left_trigger);
    uinput_emit(fd, EV_ABS, ABS_RZ, st->right_trigger);
    uinput_emit(fd, EV_ABS, ABS_X, st->left_stick_x);
    uinput_emit(fd, EV_ABS, ABS_Y, st->left_stick_y);
    uinput_emit(fd, EV_ABS, ABS_RX, st->right_stick_x);
    uinput_emit(fd, EV_ABS, ABS_RY, st->right_stick_y);
    uinput_emit(fd, EV_SYN, SYN_REPORT, 0);
    pthread_mutex_unlock(&g_uinput_mutex);
    return true;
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
