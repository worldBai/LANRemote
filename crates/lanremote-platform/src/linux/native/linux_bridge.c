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
static pthread_once_t g_x11_env_once = PTHREAD_ONCE_INIT;
static pthread_once_t g_runtime_env_once = PTHREAD_ONCE_INIT;
static _Thread_local int g_x11_last_error = 0;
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

static bool is_desktop_session_proc(const char *comm) {
    return strcmp(comm, "gnome-shell") == 0 ||
           strcmp(comm, "cinnamon") == 0 ||
           strcmp(comm, "mate-session") == 0 ||
           strcmp(comm, "xfdesktop") == 0 ||
           strcmp(comm, "plasmashell") == 0;
}

static void inherit_env_from_proc_environ(pid_t pid) {
    char path[64];
    snprintf(path, sizeof(path), "/proc/%d/environ", (int)pid);
    FILE *fp = fopen(path, "rb");
    if (!fp) return;
    char *buf = (char *)malloc(65536);
    if (!buf) {
        fclose(fp);
        return;
    }
    size_t n = fread(buf, 1, 65535, fp);
    fclose(fp);
    buf[n] = '\0';

    const char *keys[] = {"XDG_CURRENT_DESKTOP", "XDG_DATA_DIRS", "DBUS_SESSION_BUS_ADDRESS"};
    for (size_t pos = 0; pos < n; ) {
        char *entry = buf + pos;
        size_t len = strlen(entry);
        pos += len + 1;
        char *eq = strchr(entry, '=');
        if (!eq) continue;
        *eq = '\0';
        for (size_t k = 0; k < 3; k++) {
            if (strcmp(entry, keys[k]) == 0 && eq[1] != '\0') {
                const char *cur = getenv(keys[k]);
                if (!cur || !cur[0]) {
                    setenv(keys[k], eq + 1, 0);
                }
            }
        }
    }
    free(buf);
}

// Inherit desktop session env vars (e.g. XDG_CURRENT_DESKTOP=ubuntu:GNOME) when launched from SSH/systemd,
// otherwise gsettings returns upstream GNOME defaults instead of distro-configured wallpaper URIs.
static void inherit_desktop_session_env_from_proc(void) {
    const char *cur_desk = getenv("XDG_CURRENT_DESKTOP");
    const char *cur_dirs = getenv("XDG_DATA_DIRS");
    if (cur_desk && cur_desk[0] && cur_dirs && cur_dirs[0]) {
        return;
    }
    uid_t my_uid = getuid();
    DIR *dir = opendir("/proc");
    if (!dir) return;
    struct dirent *ent;
    while ((ent = readdir(dir))) {
        if (!isdigit((unsigned char)ent->d_name[0])) continue;
        char ppath[300];
        snprintf(ppath, sizeof(ppath), "/proc/%s", ent->d_name);
        struct stat st;
        if (stat(ppath, &st) != 0 || st.st_uid != my_uid) continue;

        char cpath[300];
        snprintf(cpath, sizeof(cpath), "/proc/%s/comm", ent->d_name);
        FILE *cf = fopen(cpath, "r");
        if (!cf) continue;
        char comm[64] = {0};
        bool got = fgets(comm, sizeof(comm), cf) != NULL;
        fclose(cf);
        if (!got) continue;
        size_t clen = strlen(comm);
        while (clen > 0 && (comm[clen - 1] == '\n' || comm[clen - 1] == '\r')) {
            comm[--clen] = '\0';
        }
        if (is_desktop_session_proc(comm)) {
            inherit_env_from_proc_environ((pid_t)atoi(ent->d_name));
            cur_desk = getenv("XDG_CURRENT_DESKTOP");
            cur_dirs = getenv("XDG_DATA_DIRS");
            if (cur_desk && cur_desk[0] && cur_dirs && cur_dirs[0]) break;
        }
    }
    closedir(dir);
}

static void do_ensure_x11_env_once(void) {
    inherit_desktop_session_env_from_proc();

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
}

void lr_linux_ensure_x11_env(void) {
    pthread_once(&g_xinit_once, do_xinit_threads);
    // Run setenv() strictly once to avoid POSIX/glibc environ races on background threads.
    pthread_once(&g_x11_env_once, do_ensure_x11_env_once);
}

static void do_ensure_runtime_env_once(void) {
    const char *cur_xdg = getenv("XDG_RUNTIME_DIR");
    if (!cur_xdg || !cur_xdg[0]) {
        char path[128];
        snprintf(path, sizeof(path), "/run/user/%u", (unsigned)getuid());
        if (access(path, R_OK | X_OK) == 0) {
            setenv("XDG_RUNTIME_DIR", path, 0);
        }
    }
}

void lr_linux_ensure_runtime_env(void) {
    pthread_once(&g_runtime_env_once, do_ensure_runtime_env_once);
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

static volatile int32_t g_nvenc_preset = 0; // 0=P1(ULL), 1=P2(Fast), 2=P4(Balanced), 3=P6(Quality)
static volatile uint64_t g_nvenc_cfg_gen = 0;

void lr_linux_nvenc_set_preset(int32_t preset) {
    int32_t norm_p = preset;
    if (norm_p < 0) norm_p = 0;
    if (norm_p > 3) norm_p = 3;
    int32_t prev_p = __atomic_exchange_n(&g_nvenc_preset, norm_p, __ATOMIC_SEQ_CST);
    if (prev_p != norm_p) {
        __atomic_add_fetch(&g_nvenc_cfg_gen, 1, __ATOMIC_SEQ_CST);
    }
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
        if (selected_idx < 0 && count > 0) {
            selected_idx = 0;
        }
    } else if (gpu_pref == 1) {
        // PreferDiscrete: pick dGPU first, fall back to iGPU.
        for (int i = 0; i < count; i++) {
            if (!out[i].is_integrated) {
                selected_idx = i;
                break;
            }
        }
        if (selected_idx < 0 && count > 0) {
            selected_idx = 0;
        }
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
    if (pipe2(fds, O_CLOEXEC) < 0) return false;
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

static void build_clean_nvidia_metamode(
    char *out,
    size_t out_cap,
    const char *out_name,
    uint32_t w,
    uint32_t h
) {
    if (!out || out_cap == 0) return;
    out[0] = '\0';
    if (!out_name || !out_name[0] || w == 0 || h == 0) return;
    snprintf(
        out, out_cap,
        "%s: nvidia-auto-select @%ux%u +0+0 {ViewPortIn=%ux%u, ViewPortOut=%ux%u+0+0}",
        out_name, w, h, w, h, w, h
    );
}

static bool run_xrandr_mode(const char *out_name, uint32_t w, uint32_t h, uint32_t hz);
static bool verify_output_size(Display *dpy, uint32_t oid, uint32_t target_w, uint32_t target_h);

static bool apply_native_mode_verified(
    Display *dpy,
    RROutput oid,
    RRCrtc crtc,
    int x,
    int y,
    Rotation rot,
    RRMode phys_mode,
    const char *out_name,
    uint32_t phys_w,
    uint32_t phys_h,
    uint32_t phys_hz,
    bool try_nvidia,
    const char *orig_metamode
) {
    if (try_nvidia) {
        if (orig_metamode && orig_metamode[0] &&
            try_set_nvidia_metamode(orig_metamode) &&
            verify_output_size(dpy, (uint32_t)oid, phys_w, phys_h)) {
            return true;
        }
        char clean_mm[512];
        build_clean_nvidia_metamode(clean_mm, sizeof(clean_mm), out_name, phys_w, phys_h);
        if (clean_mm[0] &&
            try_set_nvidia_metamode(clean_mm) &&
            verify_output_size(dpy, (uint32_t)oid, phys_w, phys_h)) {
            return true;
        }
    }
    if (out_name && out_name[0] && phys_w > 0 && phys_h > 0 &&
        run_xrandr_mode(out_name, phys_w, phys_h, phys_hz) &&
        verify_output_size(dpy, (uint32_t)oid, phys_w, phys_h)) {
        return true;
    }
    if (dpy && crtc != None && phys_mode != None) {
        XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, DefaultRootWindow(dpy));
        if (res) {
            XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, crtc);
            if (cinfo) {
                XTransform ident;
                memset(&ident, 0, sizeof(ident));
                ident.matrix[0][0] = XDoubleToFixed(1.0);
                ident.matrix[1][1] = XDoubleToFixed(1.0);
                ident.matrix[2][2] = XDoubleToFixed(1.0);
                XRRSetCrtcTransform(dpy, crtc, &ident, "nearest", NULL, 0);
                Status st = XRRSetCrtcConfig(
                    dpy, res, crtc, CurrentTime,
                    x, y, phys_mode, rot,
                    cinfo->outputs, cinfo->noutput
                );
                XSync(dpy, False);
                XRRFreeCrtcInfo(cinfo);
                XRRFreeScreenResources(res);
                if (st == RRSetConfigSuccess &&
                    verify_output_size(dpy, (uint32_t)oid, phys_w, phys_h)) {
                    return true;
                }
            } else {
                XRRFreeScreenResources(res);
            }
        }
    }
    return false;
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

    RROutput primary = (display_id == 0) ? XRRGetOutputPrimary(dpy, root) : None;
    int32_t written = 0;
    for (int pass = 0; pass < 2 && written == 0; pass++) {
        for (int i = 0; i < res->noutput; i++) {
            RROutput oid = res->outputs[i];
            if (display_id != 0) {
                if ((uint32_t)oid != display_id) continue;
            } else if (pass == 0 && primary != None && oid != primary) {
                continue;
            }
            XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
            if (!oinfo) continue;
            if (oinfo->nmode == 0 || oinfo->connection != RR_Connected) {
                XRRFreeOutputInfo(oinfo);
                continue;
            }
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
            if (written > 0) break;
        }
        if (display_id != 0) break;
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
    RROutput target_oid = (RROutput)display_id;
    if (target_oid == 0) {
        RROutput primary = XRRGetOutputPrimary(dpy, root);
        if (primary != None) {
            XRROutputInfo *pinfo = XRRGetOutputInfo(dpy, res, primary);
            if (pinfo && pinfo->connection == RR_Connected && pinfo->crtc != None) {
                target_oid = primary;
            }
            if (pinfo) XRRFreeOutputInfo(pinfo);
        }
    }
    for (int i = 0; i < res->noutput; i++) {
        RROutput oid = res->outputs[i];
        if (target_oid != 0 && oid != target_oid) continue;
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
            // If the process started while already stuck in a virtual viewport (ViewPortIn != backing mode),
            // record a clean 1:1 MetaMode for the physical backing mode instead of the scaled one.
            if (entry.has_nvidia_metamode &&
                (cinfo->width != cur_mode_w || cinfo->height != cur_mode_h)) {
                build_clean_nvidia_metamode(
                    entry.orig_metamode, sizeof(entry.orig_metamode),
                    out_name, cur_mode_w, cur_mode_h
                );
            }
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
            } else {
                ok = apply_native_mode_verified(
                    dpy, oid, oinfo->crtc, cinfo->x, cinfo->y, cinfo->rotation,
                    exact_mode, out_name, width, height, exact_hz,
                    use_nvidia, (width == phys_w && height == phys_h) ? saved_ref.orig_metamode : NULL
                );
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
    memset(&saved, 0, sizeof(saved));
    bool found = false;
    pthread_mutex_lock(&g_mode_mutex);
    for (int i = 0; i < g_saved_mode_count; i++) {
        if (display_id == 0 || g_saved_modes[i].display_id == display_id) {
            saved = g_saved_modes[i];
            g_saved_modes[i] = g_saved_modes[--g_saved_mode_count];
            found = true;
            break;
        }
    }
    pthread_mutex_unlock(&g_mode_mutex);

    lr_linux_ensure_x11_env();

    // If no saved entry exists (e.g. restarted while stuck in a virtual viewport, or repeated
    // Native clicks), inspect XRandR and heal back to the true physical backing mode if mismatched.
    if (!found) {
        Display *dpy = XOpenDisplay(NULL);
        if (!dpy) return false;
        Window root = DefaultRootWindow(dpy);
        XRRScreenResources *res = XRRGetScreenResourcesCurrent(dpy, root);
        if (!res) {
            XCloseDisplay(dpy);
            return false;
        }
        RROutput primary = XRRGetOutputPrimary(dpy, root);
        bool need_heal = false;
        for (int pass = 0; pass < 2 && !need_heal; pass++) {
            for (int i = 0; i < res->noutput; i++) {
                RROutput oid = res->outputs[i];
                if (display_id != 0) {
                    if ((uint32_t)oid != display_id) continue;
                } else if (pass == 0 && primary != None && oid != primary) {
                    continue;
                }
                XRROutputInfo *oinfo = XRRGetOutputInfo(dpy, res, oid);
                if (!oinfo || oinfo->connection != RR_Connected || oinfo->crtc == None) {
                    if (oinfo) XRRFreeOutputInfo(oinfo);
                    continue;
                }
                XRRCrtcInfo *cinfo = XRRGetCrtcInfo(dpy, res, oinfo->crtc);
                if (!cinfo) {
                    XRRFreeOutputInfo(oinfo);
                    continue;
                }
                const XRRModeInfo *phys_minfo = find_mode_info(res, cinfo->mode);
                if (!phys_minfo && oinfo->nmode > 0) {
                    phys_minfo = find_mode_info(res, oinfo->modes[0]);
                }
                if (phys_minfo &&
                    (cinfo->width != phys_minfo->width || cinfo->height != phys_minfo->height)) {
                    const char *out_name = oinfo->name ? oinfo->name : "";
                    saved.display_id = (uint32_t)oid;
                    snprintf(saved.output_name, sizeof(saved.output_name), "%s", out_name);
                    saved.orig_mode = phys_minfo->id;
                    saved.orig_mode_w = phys_minfo->width;
                    saved.orig_mode_h = phys_minfo->height;
                    saved.orig_refresh_hz = mode_refresh_hz(phys_minfo);
                    saved.crtc = oinfo->crtc;
                    saved.x = cinfo->x;
                    saved.y = cinfo->y;
                    saved.rotation = cinfo->rotation;
                    char tmp_mm[512];
                    saved.has_nvidia_metamode = query_nvidia_metamode(tmp_mm, sizeof(tmp_mm));
                    if (saved.has_nvidia_metamode) {
                        build_clean_nvidia_metamode(
                            saved.orig_metamode, sizeof(saved.orig_metamode),
                            out_name, saved.orig_mode_w, saved.orig_mode_h
                        );
                    }
                    need_heal = true;
                }
                XRRFreeCrtcInfo(cinfo);
                XRRFreeOutputInfo(oinfo);
                break;
            }
        }
        XRRFreeScreenResources(res);
        XCloseDisplay(dpy);
        if (!need_heal) return false;
    }

    bool ok = false;
    for (int attempt = 0; attempt < 2 && !ok; attempt++) {
        if (attempt > 0) {
            usleep(150000);
        }
        Display *dpy = XOpenDisplay(NULL);
        if (dpy) {
            ok = apply_native_mode_verified(
                dpy, (RROutput)saved.display_id, saved.crtc, saved.x, saved.y, saved.rotation,
                saved.orig_mode, saved.output_name, saved.orig_mode_w, saved.orig_mode_h,
                saved.orig_refresh_hz, saved.has_nvidia_metamode, saved.orig_metamode
            );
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
    if (n == 0) {
        lr_linux_restore_display_mode(0);
        return;
    }
    for (int i = 0; i < n; i++) {
        lr_linux_restore_display_mode(ids[i]);
    }
}

// ============================================================================
// Privacy Blackout (Gentle GNOME Backlight + High-Contrast X11 Curtain)
// Excluded from remote capture via XComposite + XRender per-window compositing.
// Falls back to XRandR CRTC gamma zeroing only if curtain/XComposite unavailable.
// ============================================================================

#define LR_SHAPE_INPUT 2
#define LR_PICT_OP_OVER 3
#define LR_COMPOSITE_REDIRECT_AUTOMATIC 0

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

static pthread_once_t g_priv_libs_once = PTHREAD_ONCE_INIT;
static LRX11PrivacyLibs g_priv_libs;

static void load_priv_libs_once(void) {
    memset(&g_priv_libs, 0, sizeof(g_priv_libs));
    void *h_comp = dlopen("libXcomposite.so.1", RTLD_LAZY | RTLD_LOCAL);
    void *h_ren = dlopen("libXrender.so.1", RTLD_LAZY | RTLD_LOCAL);
    if (h_comp && h_ren) {
        g_priv_libs.XCompositeQueryExtension = dlsym(h_comp, "XCompositeQueryExtension");
        g_priv_libs.XCompositeRedirectSubwindows = dlsym(h_comp, "XCompositeRedirectSubwindows");
        g_priv_libs.XCompositeNameWindowPixmap = dlsym(h_comp, "XCompositeNameWindowPixmap");
        g_priv_libs.XRenderQueryExtension = dlsym(h_ren, "XRenderQueryExtension");
        g_priv_libs.XRenderFindVisualFormat = dlsym(h_ren, "XRenderFindVisualFormat");
        g_priv_libs.XRenderFindStandardFormat = dlsym(h_ren, "XRenderFindStandardFormat");
        g_priv_libs.XRenderCreatePicture = dlsym(h_ren, "XRenderCreatePicture");
        g_priv_libs.XRenderFreePicture = dlsym(h_ren, "XRenderFreePicture");
        g_priv_libs.XRenderComposite = dlsym(h_ren, "XRenderComposite");
        g_priv_libs.XRenderFillRectangle = dlsym(h_ren, "XRenderFillRectangle");
        g_priv_libs.has_comp_render =
            g_priv_libs.XCompositeQueryExtension &&
            g_priv_libs.XCompositeRedirectSubwindows &&
            g_priv_libs.XCompositeNameWindowPixmap &&
            g_priv_libs.XRenderQueryExtension &&
            g_priv_libs.XRenderFindVisualFormat &&
            g_priv_libs.XRenderCreatePicture &&
            g_priv_libs.XRenderFreePicture &&
            g_priv_libs.XRenderComposite &&
            g_priv_libs.XRenderFillRectangle;
    }

    void *h_cairo = dlopen("libcairo.so.2", RTLD_LAZY | RTLD_LOCAL);
    void *h_pcairo = dlopen("libpangocairo-1.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_pango = dlopen("libpango-1.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    void *h_gobj = dlopen("libgobject-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (h_cairo && h_pcairo) {
        if (!h_pango) h_pango = h_pcairo;
        if (!h_gobj) h_gobj = h_pcairo;
        g_priv_libs.cairo_xlib_surface_create = dlsym(h_cairo, "cairo_xlib_surface_create");
        g_priv_libs.cairo_create = dlsym(h_cairo, "cairo_create");
        g_priv_libs.cairo_destroy = dlsym(h_cairo, "cairo_destroy");
        g_priv_libs.cairo_surface_destroy = dlsym(h_cairo, "cairo_surface_destroy");
        g_priv_libs.cairo_set_source_rgb = dlsym(h_cairo, "cairo_set_source_rgb");
        g_priv_libs.cairo_set_source_rgba = dlsym(h_cairo, "cairo_set_source_rgba");
        g_priv_libs.cairo_rectangle = dlsym(h_cairo, "cairo_rectangle");
        g_priv_libs.cairo_new_sub_path = dlsym(h_cairo, "cairo_new_sub_path");
        g_priv_libs.cairo_arc = dlsym(h_cairo, "cairo_arc");
        g_priv_libs.cairo_close_path = dlsym(h_cairo, "cairo_close_path");
        g_priv_libs.cairo_fill = dlsym(h_cairo, "cairo_fill");
        g_priv_libs.cairo_fill_preserve = dlsym(h_cairo, "cairo_fill_preserve");
        g_priv_libs.cairo_stroke = dlsym(h_cairo, "cairo_stroke");
        g_priv_libs.cairo_set_line_width = dlsym(h_cairo, "cairo_set_line_width");
        g_priv_libs.cairo_move_to = dlsym(h_cairo, "cairo_move_to");
        g_priv_libs.cairo_paint = dlsym(h_cairo, "cairo_paint");
        g_priv_libs.pango_cairo_create_layout = dlsym(h_pcairo, "pango_cairo_create_layout");
        g_priv_libs.pango_cairo_show_layout = dlsym(h_pcairo, "pango_cairo_show_layout");
        g_priv_libs.pango_layout_set_text = dlsym(h_pango, "pango_layout_set_text");
        g_priv_libs.pango_font_description_from_string = dlsym(h_pango, "pango_font_description_from_string");
        g_priv_libs.pango_layout_set_font_description = dlsym(h_pango, "pango_layout_set_font_description");
        g_priv_libs.pango_font_description_free = dlsym(h_pango, "pango_font_description_free");
        g_priv_libs.pango_layout_get_pixel_size = dlsym(h_pango, "pango_layout_get_pixel_size");
        g_priv_libs.g_object_unref = dlsym(h_gobj, "g_object_unref");
        g_priv_libs.has_cairo_pango =
            g_priv_libs.cairo_xlib_surface_create &&
            g_priv_libs.cairo_create &&
            g_priv_libs.cairo_destroy &&
            g_priv_libs.cairo_surface_destroy &&
            g_priv_libs.cairo_set_source_rgb &&
            g_priv_libs.cairo_rectangle &&
            g_priv_libs.cairo_new_sub_path &&
            g_priv_libs.cairo_arc &&
            g_priv_libs.cairo_close_path &&
            g_priv_libs.cairo_fill &&
            g_priv_libs.cairo_fill_preserve &&
            g_priv_libs.cairo_stroke &&
            g_priv_libs.cairo_set_line_width &&
            g_priv_libs.cairo_move_to &&
            g_priv_libs.cairo_paint &&
            g_priv_libs.pango_cairo_create_layout &&
            g_priv_libs.pango_cairo_show_layout &&
            g_priv_libs.pango_layout_set_text &&
            g_priv_libs.pango_font_description_from_string &&
            g_priv_libs.pango_layout_set_font_description &&
            g_priv_libs.pango_font_description_free &&
            g_priv_libs.pango_layout_get_pixel_size &&
            g_priv_libs.g_object_unref;
    }

    if (!g_priv_libs.g_object_unref) {
        void *h_gobj_only = h_gobj ? h_gobj : dlopen("libgobject-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
        if (h_gobj_only) {
            g_priv_libs.g_object_unref = dlsym(h_gobj_only, "g_object_unref");
        }
    }
    void *h_pixbuf = dlopen("libgdk_pixbuf-2.0.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (h_pixbuf && g_priv_libs.g_object_unref) {
        g_priv_libs.gdk_pixbuf_new_from_file = dlsym(h_pixbuf, "gdk_pixbuf_new_from_file");
        g_priv_libs.gdk_pixbuf_get_width = dlsym(h_pixbuf, "gdk_pixbuf_get_width");
        g_priv_libs.gdk_pixbuf_get_height = dlsym(h_pixbuf, "gdk_pixbuf_get_height");
        g_priv_libs.gdk_pixbuf_get_rowstride = dlsym(h_pixbuf, "gdk_pixbuf_get_rowstride");
        g_priv_libs.gdk_pixbuf_get_n_channels = dlsym(h_pixbuf, "gdk_pixbuf_get_n_channels");
        g_priv_libs.gdk_pixbuf_get_pixels = dlsym(h_pixbuf, "gdk_pixbuf_get_pixels");
        g_priv_libs.has_gdk_pixbuf =
            g_priv_libs.gdk_pixbuf_new_from_file &&
            g_priv_libs.gdk_pixbuf_get_width &&
            g_priv_libs.gdk_pixbuf_get_height &&
            g_priv_libs.gdk_pixbuf_get_rowstride &&
            g_priv_libs.gdk_pixbuf_get_n_channels &&
            g_priv_libs.gdk_pixbuf_get_pixels;
    }
    g_priv_libs.loaded = true;
}

static void ensure_priv_libs(void) {
    pthread_once(&g_priv_libs_once, load_priv_libs_once);
}

#define LR_PICT_OP_SRC 1
#define LR_PICT_STD_ARGB32 0
#define LR_PICT_STD_RGB24 1
#define LR_DEFAULT_BG_RGB 0x181B22u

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
static volatile uint64_t g_privacy_bg_gen = 1;

static bool is_gnome_shell_wm(Display *dpy);

static void desktop_chrome_cache_destroy(Display *dpy, LRDesktopBgCache *cache) {
    if (!cache) return;
    if (dpy) {
        for (int i = 0; i < 4; i++) {
            if (cache->chrome_pic[i] && g_priv_libs.XRenderFreePicture) {
                g_priv_libs.XRenderFreePicture(dpy, cache->chrome_pic[i]);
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
            if (cache->win_entries[i].wpic && g_priv_libs.XRenderFreePicture) {
                g_priv_libs.XRenderFreePicture(dpy, cache->win_entries[i].wpic);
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

static void desktop_bg_cache_destroy(Display *dpy, LRDesktopBgCache *cache) {
    if (!cache) return;
    desktop_chrome_cache_destroy(dpy, cache);
    free_viewable_win_entries(dpy, cache);
    if (dpy) {
        if (cache->backdrop_pic && g_priv_libs.XRenderFreePicture) {
            g_priv_libs.XRenderFreePicture(dpy, cache->backdrop_pic);
        }
        if (cache->backdrop_pm) {
            XFreePixmap(dpy, cache->backdrop_pm);
        }
        if (cache->pic && g_priv_libs.XRenderFreePicture) {
            g_priv_libs.XRenderFreePicture(dpy, cache->pic);
        }
        if (cache->pm) {
            XFreePixmap(dpy, cache->pm);
        }
    }
    free(cache->win_entries);
    memset(cache, 0, sizeof(*cache));
}

static void clear_shell_chrome_snapshot(void) {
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
        g_x11_last_error = 0;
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
    g_x11_last_error = 0;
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
    g_x11_last_error = 0;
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
        g_x11_last_error = 0;
        if (!XGetWindowAttributes(dpy, w, &attr) || g_x11_last_error != 0) continue;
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

    g_x11_last_error = 0;
    XImage *img = XGetImage(dpy, root, sx, sy, (unsigned)sw, (unsigned)sh, AllPlanes, ZPixmap);
    XSync(dpy, False);
    if (!img || g_x11_last_error != 0) {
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
static void capture_shell_chrome_snapshot(
    Display *dpy,
    Window root,
    int gx, int gy, int gw, int gh
) {
    if (!is_gnome_shell_wm(dpy) || gw < 16 || gh < 16) return;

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

    g_x11_last_error = 0;
    Pixmap pm = XCreatePixmap(dpy, root, (unsigned)dst_w, (unsigned)dst_h, (unsigned)depth);
    if (!pm || g_x11_last_error != 0) {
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

    g_x11_last_error = 0;
    LRXRenderID pic = g_priv_libs.XRenderCreatePicture(dpy, pm, fmt, 0, NULL);
    XSync(dpy, False);
    if (!pic || g_x11_last_error != 0) {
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
    LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, vis);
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
    uint64_t now_us = monotonic_us();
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
        g_x11_last_error = 0;
        if (XGetWindowProperty(dpy, root, atom, 0, 1, False, XA_PIXMAP,
                               &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success) {
            continue;
        }
        Pixmap rpm = None;
        if (prop && actual_type == XA_PIXMAP && actual_fmt == 32 && nitems >= 1) {
            rpm = *(Pixmap *)prop;
        }
        if (prop) XFree(prop);
        if (rpm == None || g_x11_last_error != 0) continue;

        Window rret = None;
        int rx = 0, ry = 0;
        unsigned int rw = 0, rh = 0, rbw = 0, rdepth = 0;
        g_x11_last_error = 0;
        Status ok = XGetGeometry(dpy, rpm, &rret, &rx, &ry, &rw, &rh, &rbw, &rdepth);
        XSync(dpy, False);
        if (!ok || g_x11_last_error != 0 || rw == 0 || rh == 0) continue;

        int screen = DefaultScreen(dpy);
        LRXRenderPictFormat *fmt = NULL;
        if ((int)rdepth == DefaultDepth(dpy, screen)) {
            fmt = g_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
        } else if (g_priv_libs.XRenderFindStandardFormat) {
            if (rdepth == 32) fmt = g_priv_libs.XRenderFindStandardFormat(dpy, LR_PICT_STD_ARGB32);
            else if (rdepth == 24) fmt = g_priv_libs.XRenderFindStandardFormat(dpy, LR_PICT_STD_RGB24);
        }
        if (!fmt) continue;

        g_x11_last_error = 0;
        LRXRenderID rpic = g_priv_libs.XRenderCreatePicture(dpy, rpm, fmt, 0, NULL);
        if (!rpic || g_x11_last_error != 0) continue;

        if ((int)rw >= gx + gw && (int)rh >= gy + gh && gx >= 0 && gy >= 0) {
            g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, rpic, 0, dst_pic,
                                         gx, gy, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        } else {
            int pw = (int)rw;
            int ph = (int)rh;
            int ox = ((gx % pw) + pw) % pw;
            int oy = ((gy % ph) + ph) % ph;
            for (int dy = -oy; dy < gh; dy += ph) {
                for (int dx = -ox; dx < gw; dx += pw) {
                    g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, rpic, 0, dst_pic,
                                                 0, 0, 0, 0, dx, dy, (unsigned)pw, (unsigned)ph);
                }
            }
        }
        g_priv_libs.XRenderFreePicture(dpy, rpic);
        XSync(dpy, False);
        if (g_x11_last_error == 0) {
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
    if (!g_priv_libs.has_gdk_pixbuf) return false;
    void *pb = g_priv_libs.gdk_pixbuf_new_from_file(path, NULL);
    if (!pb) return false;

    int w = g_priv_libs.gdk_pixbuf_get_width(pb);
    int h = g_priv_libs.gdk_pixbuf_get_height(pb);
    int src_stride = g_priv_libs.gdk_pixbuf_get_rowstride(pb);
    int nch = g_priv_libs.gdk_pixbuf_get_n_channels(pb);
    const uint8_t *src = g_priv_libs.gdk_pixbuf_get_pixels(pb);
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
    g_priv_libs.g_object_unref(pb);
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
    uint64_t cur_gen = __atomic_load_n(&g_privacy_bg_gen, __ATOMIC_SEQ_CST);
    if (cache->attempted && cache->gen == cur_gen &&
        cache->gx == gx && cache->gy == gy && cache->gw == gw && cache->gh == gh) {
        return cache->valid;
    }

    // Only release wallpaper pixmap/picture so active win_entries, backdrop, and chrome caches stay valid.
    if (cache->pic && g_priv_libs.XRenderFreePicture) {
        g_priv_libs.XRenderFreePicture(dpy, cache->pic);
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

    LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, vis);
    if (!fmt) {
        free(pixels);
        return false;
    }

    g_x11_last_error = 0;
    Pixmap pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
    if (!pm || g_x11_last_error != 0) {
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

    g_x11_last_error = 0;
    LRXRenderID pic = g_priv_libs.XRenderCreatePicture(dpy, pm, fmt, 0, NULL);
    XSync(dpy, False);
    if (!pic || g_x11_last_error != 0) {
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
        g_priv_libs.XRenderComposite(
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
    LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, ent->visual);
    if (!fmt) return false;

    g_x11_last_error = 0;
    Pixmap wpm = g_priv_libs.XCompositeNameWindowPixmap(dpy, ent->w);
    if (!wpm || g_x11_last_error != 0) return false;

    bool ok = false;
    g_x11_last_error = 0;
    LRXRenderID wpic = g_priv_libs.XRenderCreatePicture(dpy, wpm, fmt, 0, NULL);
    if (wpic && g_x11_last_error == 0) {
        g_priv_libs.XRenderComposite(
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
        g_priv_libs.XRenderFreePicture(dpy, wpic);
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
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[0], 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)top_h);
    }
    if (bg_cache->chrome_pic[1] && left_w > 0 && mid_h > 0) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[1], 0, dst_pic,
                                     0, 0, 0, 0, 0, top_h, (unsigned)left_w, (unsigned)mid_h);
    }
    if (bg_cache->chrome_pic[2] && right_w > 0 && mid_h > 0) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[2], 0, dst_pic,
                                     0, 0, 0, 0, gw - right_w, top_h, (unsigned)right_w, (unsigned)mid_h);
    }
    if (bg_cache->chrome_pic[3] && bottom_h > 0) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->chrome_pic[3], 0, dst_pic,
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
        g_x11_last_error = 0;
        XSelectInput(dpy, root, SubstructureNotifyMask);
        cache->substruct_selected = true;
    }
    // Non-blocking drain of root SubstructureNotify events to invalidate on map/unmap/move/restack.
    (void)XEventsQueued(dpy, QueuedAfterReading);
    XEvent ev;
    while (XCheckMaskEvent(dpy, SubstructureNotifyMask, &ev)) {
        cache->win_list_valid = false;
    }

    uint64_t now_us = monotonic_us();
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
            g_x11_last_error = 0;
            if (!XGetWindowAttributes(dpy, w, &attr) || g_x11_last_error != 0) continue;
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
            LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, attr.visual);
            if (fmt) {
                g_x11_last_error = 0;
                Pixmap wpm = g_priv_libs.XCompositeNameWindowPixmap(dpy, w);
                XSync(dpy, False);
                if (wpm && g_x11_last_error == 0) {
                    g_x11_last_error = 0;
                    LRXRenderID wpic = g_priv_libs.XRenderCreatePicture(dpy, wpm, fmt, 0, NULL);
                    XSync(dpy, False);
                    if (wpic && g_x11_last_error == 0) {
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

    uint64_t cur_gen = __atomic_load_n(&g_privacy_bg_gen, __ATOMIC_SEQ_CST);
    uint64_t now_us = monotonic_us();
    if (cache->backdrop_pm && cache->backdrop_pic && cache->backdrop_valid &&
        cache->backdrop_gw == gw && cache->backdrop_gh == gh &&
        cache->backdrop_gen == cur_gen && (now_us - cache->backdrop_ts_us) < 1000000ULL) {
        return true;
    }

    if (!cache->backdrop_pm || !cache->backdrop_pic ||
        cache->backdrop_gw != gw || cache->backdrop_gh != gh) {
        if (cache->backdrop_pic && g_priv_libs.XRenderFreePicture) {
            g_priv_libs.XRenderFreePicture(dpy, cache->backdrop_pic);
            cache->backdrop_pic = 0;
        }
        if (cache->backdrop_pm) {
            XFreePixmap(dpy, cache->backdrop_pm);
            cache->backdrop_pm = 0;
        }
        int screen = DefaultScreen(dpy);
        int depth = DefaultDepth(dpy, screen);
        LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
        g_x11_last_error = 0;
        cache->backdrop_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)depth);
        if (cache->backdrop_pm && fmt && g_x11_last_error == 0) {
            g_x11_last_error = 0;
            cache->backdrop_pic = g_priv_libs.XRenderCreatePicture(dpy, cache->backdrop_pm, fmt, 0, NULL);
        }
        if (!cache->backdrop_pm || !cache->backdrop_pic || g_x11_last_error != 0) {
            cache->backdrop_valid = false;
            return false;
        }
        cache->backdrop_gw = gw;
        cache->backdrop_gh = gh;
    }

    if (ensure_desktop_bg_cache(dpy, root, cache, gx, gy, gw, gh)) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, cache->pic, 0, cache->backdrop_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
    } else {
        uint32_t rgb = cache->fallback_rgb ? cache->fallback_rgb : LR_DEFAULT_BG_RGB;
        unsigned short r = (unsigned short)(((rgb >> 16) & 0xFF) * 257u);
        unsigned short g = (unsigned short)(((rgb >> 8) & 0xFF) * 257u);
        unsigned short b = (unsigned short)((rgb & 0xFF) * 257u);
        LRXRenderColor bg = {r, g, b, 0xFFFF};
        g_priv_libs.XRenderFillRectangle(dpy, LR_PICT_OP_SRC, cache->backdrop_pic, &bg, 0, 0, (unsigned)gw, (unsigned)gh);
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

static bool composite_desktop_excluding_window(
    Display *dpy,
    Window root,
    LRXRenderID dst_pic,
    int gx, int gy, int gw, int gh,
    Window exclude_win,
    LRDesktopBgCache *bg_cache,
    bool sync_after
) {
    ensure_priv_libs();
    if (!g_priv_libs.has_comp_render || !dst_pic || exclude_win == None) {
        return false;
    }
    if (bg_cache) {
        if (!bg_cache->ext_checked) {
            int ev_base = 0, err_base = 0;
            bg_cache->ext_ok = g_priv_libs.XCompositeQueryExtension(dpy, &ev_base, &err_base) &&
                               g_priv_libs.XRenderQueryExtension(dpy, &ev_base, &err_base);
            bg_cache->ext_checked = true;
        }
        if (!bg_cache->ext_ok) return false;
        if (!refresh_viewable_window_list(dpy, root, bg_cache, gx, gy, gw, gh, exclude_win)) {
            return false;
        }
    } else {
        int ev_base = 0, err_base = 0;
        if (!g_priv_libs.XCompositeQueryExtension(dpy, &ev_base, &err_base) ||
            !g_priv_libs.XRenderQueryExtension(dpy, &ev_base, &err_base)) {
            return false;
        }
    }

    // Pass 1: Wallpaper / root background (or pre-composited wallpaper + DING desktop layer).
    bool bg_drawn = try_composite_root_pixmap(dpy, root, dst_pic, gx, gy, gw, gh, bg_cache);
    bool skip_desktop = false;
    if (!bg_drawn && bg_cache && ensure_precomposited_backdrop(dpy, root, bg_cache, gx, gy, gw, gh)) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->backdrop_pic, 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        bg_drawn = true;
        skip_desktop = true;
    }
    if (!bg_drawn && bg_cache && ensure_desktop_bg_cache(dpy, root, bg_cache, gx, gy, gw, gh)) {
        g_priv_libs.XRenderComposite(dpy, LR_PICT_OP_SRC, bg_cache->pic, 0, dst_pic,
                                     0, 0, 0, 0, 0, 0, (unsigned)gw, (unsigned)gh);
        bg_drawn = true;
    }
    if (!bg_drawn) {
        uint32_t rgb = bg_cache ? bg_cache->fallback_rgb : LR_DEFAULT_BG_RGB;
        unsigned short r = (unsigned short)(((rgb >> 16) & 0xFF) * 257u);
        unsigned short g = (unsigned short)(((rgb >> 8) & 0xFF) * 257u);
        unsigned short b = (unsigned short)((rgb & 0xFF) * 257u);
        LRXRenderColor bg = {r, g, b, 0xFFFF};
        g_priv_libs.XRenderFillRectangle(dpy, LR_PICT_OP_SRC, dst_pic, &bg, 0, 0, (unsigned)gw, (unsigned)gh);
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
                g_x11_last_error = 0;
                if (!XGetWindowAttributes(dpy, w, &attr) || g_x11_last_error != 0) continue;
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

static pthread_mutex_t g_privacy_op_mutex = PTHREAD_MUTEX_INITIALIZER;
static pthread_mutex_t g_privacy_mutex = PTHREAD_MUTEX_INITIALIZER;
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

static volatile Window g_privacy_curtain_win = None;
static volatile uint64_t g_last_remote_click_us = 0;
static volatile uint64_t g_privacy_label_gen = 0;
static char g_privacy_hotkey_label[96] = "Ctrl + Shift + Alt + Esc";
static int g_curtain_gx = 0, g_curtain_gy = 0, g_curtain_gw = 0, g_curtain_gh = 0;
static volatile int g_curtain_btn_gx = 0, g_curtain_btn_gy = 0;
static volatile int g_curtain_btn_w = 196, g_curtain_btn_h = 46;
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
    pthread_mutex_lock(&g_privacy_mutex);
    cb = g_privacy_emergency_cb;
    ctx = g_privacy_emergency_ctx;
    g_privacy_emergency_cb = NULL;
    g_privacy_emergency_ctx = NULL;
    pthread_mutex_unlock(&g_privacy_mutex);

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
    g_priv_libs.cairo_new_sub_path(cr);
    g_priv_libs.cairo_arc(cr, x + w - r, y + r, r, -pi / 2.0, 0.0);
    g_priv_libs.cairo_arc(cr, x + w - r, y + h - r, r, 0.0, pi / 2.0);
    g_priv_libs.cairo_arc(cr, x + r, y + h - r, r, pi / 2.0, pi);
    g_priv_libs.cairo_arc(cr, x + r, y + r, r, pi, 3.0 * pi / 2.0);
    g_priv_libs.cairo_close_path(cr);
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
    void *layout = g_priv_libs.pango_cairo_create_layout(cr);
    if (!layout) return;
    void *desc = g_priv_libs.pango_font_description_from_string(font_desc_str);
    if (desc) {
        g_priv_libs.pango_layout_set_font_description(layout, desc);
    }
    g_priv_libs.pango_layout_set_text(layout, text, -1);
    int tw = 0, th = 0;
    g_priv_libs.pango_layout_get_pixel_size(layout, &tw, &th);
    double x = center_x - (double)tw / 2.0;
    double y = (box_h > 0.0) ? (top_y + (box_h - (double)th) / 2.0) : top_y;
    g_priv_libs.cairo_set_source_rgb(cr, r, g, b);
    g_priv_libs.cairo_move_to(cr, x, y);
    g_priv_libs.pango_cairo_show_layout(cr, layout);
    if (desc) {
        g_priv_libs.pango_font_description_free(desc);
    }
    g_priv_libs.g_object_unref(layout);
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
    g_x11_last_error = 0;
    Pixmap buf_pm = XCreatePixmap(dpy, win, (unsigned)w, (unsigned)h, (unsigned)depth);
    if (!buf_pm || g_x11_last_error != 0) buf_pm = 0;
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
    ensure_priv_libs();
    const double card_w = 460.0;
    const double card_h = 250.0;
    const double card_x = ((double)w - card_w) / 2.0;
    const double card_y = ((double)h - card_h) / 2.0;
    const double cx = (double)w / 2.0;
    const double btn_w = 196.0;
    const double btn_h = 46.0;
    const double btn_x = cx - btn_w / 2.0;
    const double btn_y = card_y + card_h - 26.0 - btn_h;

    if (!g_priv_libs.has_cairo_pango) {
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
    void *surface = g_priv_libs.cairo_xlib_surface_create(dpy, target, vis, w, h);
    void *cr = surface ? g_priv_libs.cairo_create(surface) : NULL;
    if (!cr) {
        if (surface) g_priv_libs.cairo_surface_destroy(surface);
        if (buf_pm) XFreePixmap(dpy, buf_pm);
        return;
    }

    // Full-screen opaque backdrop: #0B0E14
    g_priv_libs.cairo_set_source_rgb(cr, 0.043, 0.055, 0.078);
    g_priv_libs.cairo_paint(cr);

    // Centered floating card: 460 x 250, radius 18, fill #151A24, 1px border #334155
    cairo_rounded_rect(cr, card_x, card_y, card_w, card_h, 18.0);
    g_priv_libs.cairo_set_source_rgb(cr, 0.082, 0.102, 0.141);
    g_priv_libs.cairo_fill_preserve(cr);
    g_priv_libs.cairo_set_source_rgb(cr, 0.200, 0.255, 0.333);
    g_priv_libs.cairo_set_line_width(cr, 1.0);
    g_priv_libs.cairo_stroke(cr);

    // Amber status dot: 10 x 10, #F59E0B
    const double pi = 3.14159265358979323846;
    g_priv_libs.cairo_new_sub_path(cr);
    g_priv_libs.cairo_arc(cr, cx, card_y + 31.0, 5.0, 0.0, 2.0 * pi);
    g_priv_libs.cairo_set_source_rgb(cr, 0.961, 0.620, 0.043);
    g_priv_libs.cairo_fill(cr);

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
    g_priv_libs.cairo_set_source_rgb(cr, 0.118, 0.161, 0.231);
    g_priv_libs.cairo_fill_preserve(cr);
    g_priv_libs.cairo_set_source_rgb(cr, 0.200, 0.255, 0.333);
    g_priv_libs.cairo_set_line_width(cr, 1.0);
    g_priv_libs.cairo_stroke(cr);
    draw_centered_pango(cr, pill_text, "Noto Sans CJK SC, Sans Medium 9.5", cx, pill_y, pill_h, 0.886, 0.910, 0.941);

    // High-contrast red pill button: 196 x 46, radius 23, #EF4444 / hover #F87171, 1px #FCA5A5 border
    cairo_rounded_rect(cr, btn_x, btn_y, btn_w, btn_h, btn_h / 2.0);
    if (hovered) {
        g_priv_libs.cairo_set_source_rgb(cr, 0.973, 0.443, 0.443);
    } else {
        g_priv_libs.cairo_set_source_rgb(cr, 0.937, 0.267, 0.267);
    }
    g_priv_libs.cairo_fill_preserve(cr);
    g_priv_libs.cairo_set_source_rgb(cr, 0.988, 0.647, 0.647);
    g_priv_libs.cairo_set_line_width(cr, 1.0);
    g_priv_libs.cairo_stroke(cr);
    draw_centered_pango(cr, "退出被控", "Noto Sans CJK SC, Sans Bold 11.5", cx, btn_y, btn_h, 1.0, 1.0, 1.0);

    // Destroy Cairo context and surface first so all drawing flushes into buf_pm before blitting.
    g_priv_libs.cairo_destroy(cr);
    g_priv_libs.cairo_surface_destroy(surface);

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
    ensure_priv_libs();

    int gx = 0, gy = 0, gw = 0, gh = 0;
    pthread_mutex_lock(&g_privacy_mutex);
    gx = g_curtain_gx;
    gy = g_curtain_gy;
    gw = g_curtain_gw;
    gh = g_curtain_gh;
    pthread_mutex_unlock(&g_privacy_mutex);

    Display *dpy = XOpenDisplay(NULL);
    if (!dpy || gw < 2 || gh < 2) {
        if (dpy) XCloseDisplay(dpy);
        pthread_mutex_lock(&g_privacy_mutex);
        g_curtain_init_ok = false;
        g_curtain_ready = true;
        g_curtain_thread_running = false;
        pthread_cond_signal(&g_curtain_ready_cond);
        pthread_mutex_unlock(&g_privacy_mutex);
        return NULL;
    }

    Window root = DefaultRootWindow(dpy);
    // Only redirect subwindows when no compositing manager owns _NET_WM_CM_S<n>;
    // adding Automatic redirection alongside Mutter/Compiz/KWin causes flicker.
    if (g_priv_libs.has_comp_render && !is_compositor_active(dpy)) {
        g_x11_last_error = 0;
        g_priv_libs.XCompositeRedirectSubwindows(dpy, root, LR_COMPOSITE_REDIRECT_AUTOMATIC);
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
        pthread_mutex_lock(&g_privacy_mutex);
        g_curtain_init_ok = false;
        g_curtain_ready = true;
        pthread_cond_signal(&g_curtain_ready_cond);
        pthread_mutex_unlock(&g_privacy_mutex);
        return NULL;
    }

    int btn_w = 196;
    int btn_h = 46;
    int btn_local_x = (gw - btn_w) / 2;
    int btn_local_y = (gh - 250) / 2 + 250 - 26 - btn_h;
    __atomic_store_n(&g_curtain_btn_gx, gx + btn_local_x, __ATOMIC_SEQ_CST);
    __atomic_store_n(&g_curtain_btn_gy, gy + btn_local_y, __ATOMIC_SEQ_CST);
    __atomic_store_n(&g_curtain_btn_w, btn_w, __ATOMIC_SEQ_CST);
    __atomic_store_n(&g_curtain_btn_h, btn_h, __ATOMIC_SEQ_CST);

    // Only the "退出被控" button accepts input in Hint mode; FullBlack passes all events through.
    if (curtain_mode == 1) {
        __atomic_store_n(&g_curtain_btn_w, 0, __ATOMIC_SEQ_CST);
        __atomic_store_n(&g_curtain_btn_h, 0, __ATOMIC_SEQ_CST);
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
        capture_shell_chrome_snapshot(dpy, root, gx, gy, gw, gh);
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
    pthread_mutex_lock(&g_privacy_mutex);
    snprintf(label_buf, sizeof(label_buf), "%s", g_privacy_hotkey_label);
    uint64_t seen_label_gen = __atomic_load_n(&g_privacy_label_gen, __ATOMIC_SEQ_CST);
    pthread_mutex_unlock(&g_privacy_mutex);

    draw_linux_curtain(dpy, win, gw, gh, false, label_buf);
    // Prevent Xorg from auto-clearing the window to CWBackPixel before future Expose redraws.
    XSetWindowBackgroundPixmap(dpy, win, None);
    XSync(dpy, False);

    __atomic_store_n(&g_privacy_curtain_win, win, __ATOMIC_SEQ_CST);
    pthread_mutex_lock(&g_privacy_mutex);
    g_curtain_init_ok = true;
    g_curtain_ready = true;
    pthread_cond_signal(&g_curtain_ready_cond);
    pthread_mutex_unlock(&g_privacy_mutex);

    int xfd = ConnectionNumber(dpy);
    bool hovered = false;
    uint64_t last_raise_us = monotonic_us();
    uint64_t last_geom_check_us = last_raise_us;
    uint64_t seen_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);

    for (;;) {
        pthread_mutex_lock(&g_privacy_mutex);
        bool stop = g_curtain_should_stop;
        pthread_mutex_unlock(&g_privacy_mutex);
        if (stop) break;

        uint64_t cur_gen = __atomic_load_n(&g_privacy_label_gen, __ATOMIC_SEQ_CST);
        if (cur_gen != seen_label_gen) {
            seen_label_gen = cur_gen;
            pthread_mutex_lock(&g_privacy_mutex);
            snprintf(label_buf, sizeof(label_buf), "%s", g_privacy_hotkey_label);
            pthread_mutex_unlock(&g_privacy_mutex);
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
                        uint64_t now = monotonic_us();
                        uint64_t last_remote = __atomic_load_n(&g_last_remote_click_us, __ATOMIC_SEQ_CST);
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

        uint64_t now_us = monotonic_us();
        uint64_t cur_geom_gen = __atomic_load_n(&g_display_geom_gen, __ATOMIC_SEQ_CST);
        if (cur_geom_gen != seen_geom_gen || now_us - last_geom_check_us >= 500000ULL) {
            seen_geom_gen = cur_geom_gen;
            last_geom_check_us = now_us;
            uint32_t did = 0;
            pthread_mutex_lock(&g_privacy_mutex);
            did = g_privacy_last_display_id;
            pthread_mutex_unlock(&g_privacy_mutex);
            int nx = 0, ny = 0, nw = 0, nh = 0;
            if (!get_output_geometry(dpy, did, &nx, &ny, &nw, &nh, NULL) || nw < 2 || nh < 2) {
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
                __atomic_store_n(&g_curtain_gx, gx, __ATOMIC_SEQ_CST);
                __atomic_store_n(&g_curtain_gy, gy, __ATOMIC_SEQ_CST);
                XMoveResizeWindow(dpy, win, gx, gy, (unsigned)gw, (unsigned)gh);
                if (curtain_mode == 0) {
                    int nbtn_x = (gw - btn_w) / 2;
                    int nbtn_y = (gh - 250) / 2 + 250 - 26 - btn_h;
                    __atomic_store_n(&g_curtain_btn_gx, gx + nbtn_x, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&g_curtain_btn_gy, gy + nbtn_y, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&g_curtain_btn_w, btn_w, __ATOMIC_SEQ_CST);
                    __atomic_store_n(&g_curtain_btn_h, btn_h, __ATOMIC_SEQ_CST);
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

    __atomic_store_n(&g_privacy_curtain_win, None, __ATOMIC_SEQ_CST);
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
    pthread_mutex_lock(&g_privacy_mutex);
    g_gamma_watchdog_should_stop = true;
    if (g_gamma_watchdog_running) {
        g_gamma_watchdog_running = false;
        th = g_gamma_watchdog_thread;
        join_wd = true;
    }
    pthread_mutex_unlock(&g_privacy_mutex);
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
            pthread_mutex_lock(&g_privacy_mutex);
            stop = g_gamma_watchdog_should_stop;
            pthread_mutex_unlock(&g_privacy_mutex);
            if (stop) break;
            struct timespec ts = {0, 50000000L}; // 50ms slices for fast shutdown
            nanosleep(&ts, NULL);
        }
        if (stop) break;

        pthread_mutex_lock(&g_privacy_mutex);
        RRCrtc crtc = g_privacy_crtc;
        stop = g_gamma_watchdog_should_stop;
        pthread_mutex_unlock(&g_privacy_mutex);
        if (stop) break;
        if (crtc == None) continue;

        g_x11_last_error = 0;
        XRRCrtcGamma *cur = XRRGetCrtcGamma(dpy, crtc);
        if (cur && g_x11_last_error == 0) {
            if (!is_gamma_all_zero(cur)) {
                XRRCrtcGamma *zero = XRRAllocGamma(cur->size);
                if (zero) {
                    memset(zero->red, 0, (size_t)cur->size * sizeof(unsigned short));
                    memset(zero->green, 0, (size_t)cur->size * sizeof(unsigned short));
                    memset(zero->blue, 0, (size_t)cur->size * sizeof(unsigned short));
                    g_x11_last_error = 0;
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
    g_x11_last_error = 0;
    int gsize = XRRGetCrtcGammaSize(gdpy, crtc);
    if (gsize > 0 && g_x11_last_error == 0) {
        pthread_mutex_lock(&g_privacy_mutex);
        if (!g_saved_gamma) {
            g_x11_last_error = 0;
            XRRCrtcGamma *orig = XRRGetCrtcGamma(gdpy, crtc);
            if (orig && g_x11_last_error == 0) {
                if (is_gamma_all_zero(orig)) {
                    fill_linear_gamma(orig);
                }
                g_saved_gamma = orig;
                g_privacy_crtc = crtc;
            } else if (orig) {
                XRRFreeGamma(orig);
            }
        }
        pthread_mutex_unlock(&g_privacy_mutex);

        XRRCrtcGamma *zero = XRRAllocGamma(gsize);
        if (zero) {
            memset(zero->red, 0, (size_t)gsize * sizeof(unsigned short));
            memset(zero->green, 0, (size_t)gsize * sizeof(unsigned short));
            memset(zero->blue, 0, (size_t)gsize * sizeof(unsigned short));
            g_x11_last_error = 0;
            XRRSetCrtcGamma(gdpy, crtc, zero);
            XSync(gdpy, False);
            XRRFreeGamma(zero);
            if (g_x11_last_error == 0) {
                gamma_ok = true;
            }
        }
    }
    XCloseDisplay(gdpy);

    if (gamma_ok) {
        pthread_mutex_lock(&g_privacy_mutex);
        if (!g_gamma_watchdog_running) {
            g_gamma_watchdog_should_stop = false;
            g_gamma_watchdog_running = true;
            if (pthread_create(&g_gamma_watchdog_thread, NULL, gamma_watchdog_thread_fn, NULL) != 0) {
                g_gamma_watchdog_running = false;
            }
        }
        pthread_mutex_unlock(&g_privacy_mutex);
    }
    return gamma_ok;
}

// On GNOME Shell / Mutter X11, the top bar, dock, and shell menus are drawn on the
// Composite Overlay Window rather than separate X11 child windows, so per-window
// XComposite exclusion hides them. CRTC hardware gamma zeroing keeps the monitor
// pitch black while preserving the full desktop for remote capture.
static bool is_gnome_shell_wm(Display *dpy) {
    if (!dpy) return false;
    Window root = DefaultRootWindow(dpy);
    Atom check_atom = XInternAtom(dpy, "_NET_SUPPORTING_WM_CHECK", True);
    if (check_atom == None) return false;

    Atom actual_type = None;
    int actual_fmt = 0;
    unsigned long nitems = 0, bytes_after = 0;
    unsigned char *prop = NULL;
    g_x11_last_error = 0;
    if (XGetWindowProperty(dpy, root, check_atom, 0, 1, False, XA_WINDOW,
                           &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) != Success) {
        return false;
    }
    Window wm_win = None;
    if (prop && actual_type == XA_WINDOW && actual_fmt == 32 && nitems >= 1) {
        wm_win = *(Window *)prop;
    }
    if (prop) XFree(prop);
    if (wm_win == None || g_x11_last_error != 0) return false;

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
        g_x11_last_error = 0;
        if (XGetWindowProperty(dpy, wm_win, name_atom, 0, 64, False, try_types[i],
                               &actual_type, &actual_fmt, &nitems, &bytes_after, &prop) == Success &&
            prop && actual_fmt == 8 && nitems > 0 && g_x11_last_error == 0) {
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
    ensure_priv_libs();
    pthread_mutex_lock(&g_privacy_op_mutex);
    if (preserve_brightness) {
        pthread_mutex_lock(&g_privacy_mutex);
        bool still_active = g_privacy_status.active;
        LRLinuxPrivacyStatus cur_st = g_privacy_status;
        pthread_mutex_unlock(&g_privacy_mutex);
        if (!still_active) {
            pthread_mutex_unlock(&g_privacy_op_mutex);
            return cur_st;
        }
    }
    __atomic_add_fetch(&g_privacy_bg_gen, 1, __ATOMIC_SEQ_CST);

    int32_t mode = __atomic_load_n(&g_privacy_display_mode, __ATOMIC_SEQ_CST);

    // Stop any active curtain and gamma watchdog threads before re-applying.
    stop_gamma_watchdog();
    bool join_curtain = false;
    pthread_t th;
    pthread_mutex_lock(&g_privacy_mutex);
    g_curtain_should_stop = true;
    if (g_curtain_thread_running) {
        g_curtain_thread_running = false;
        th = g_curtain_thread;
        join_curtain = true;
    }
    pthread_mutex_unlock(&g_privacy_mutex);
    __atomic_store_n(&g_privacy_curtain_win, None, __ATOMIC_SEQ_CST);
    if (join_curtain) {
        pthread_join(th, NULL);
    }

    int gx = 0, gy = 0, gw = 0, gh = 0;
    RRCrtc crtc = None;
    Display *dpy = XOpenDisplay(NULL);
    if (dpy) {
        if (!get_output_geometry(dpy, display_id, &gx, &gy, &gw, &gh, &crtc) || gw < 2 || gh < 2) {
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
    pthread_mutex_lock(&g_privacy_mutex);
    g_privacy_last_display_id = display_id;
    g_privacy_last_block_local = block_local_input;
    g_privacy_emergency_cb = emergency_cb;
    g_privacy_emergency_ctx = ctx;
    prev_saved_b = g_saved_gnome_brightness;
    pthread_mutex_unlock(&g_privacy_mutex);

    if (!preserve_brightness && prev_saved_b < 0) {
        int cur_b = gnome_get_brightness();
        pthread_mutex_lock(&g_privacy_mutex);
        if (g_saved_gnome_brightness < 0) {
            g_saved_gnome_brightness = cur_b;
        }
        prev_saved_b = g_saved_gnome_brightness;
        pthread_mutex_unlock(&g_privacy_mutex);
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
        if (!gamma_ok && g_priv_libs.has_comp_render && gw >= 2 && gh >= 2) {
            bool need_join_fail = false;
            pthread_t fail_th;
            pthread_mutex_lock(&g_privacy_mutex);
            __atomic_store_n(&g_curtain_gx, gx, __ATOMIC_SEQ_CST);
            __atomic_store_n(&g_curtain_gy, gy, __ATOMIC_SEQ_CST);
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
                    if (pthread_cond_timedwait(&g_curtain_ready_cond, &g_privacy_mutex, &ts) == ETIMEDOUT) {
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
            pthread_mutex_unlock(&g_privacy_mutex);
            if (need_join_fail) {
                pthread_join(fail_th, NULL);
            }
        }
    } else {
        // Hint mode: restore CRTC gamma if previously zeroed so the card and button are visible.
        pthread_mutex_lock(&g_privacy_mutex);
        XRRCrtcGamma *saved_g = g_saved_gamma;
        RRCrtc saved_crtc = g_privacy_crtc;
        g_saved_gamma = NULL;
        g_privacy_crtc = None;
        pthread_mutex_unlock(&g_privacy_mutex);
        if (saved_g && saved_crtc != None) {
            Display *rdpy = XOpenDisplay(NULL);
            if (rdpy) {
                XRRSetCrtcGamma(rdpy, saved_crtc, saved_g);
                XSync(rdpy, False);
                XCloseDisplay(rdpy);
            }
            XRRFreeGamma(saved_g);
        }

        if (g_priv_libs.has_comp_render && gw >= 2 && gh >= 2) {
            bool need_join_fail = false;
            pthread_t fail_th;
            pthread_mutex_lock(&g_privacy_mutex);
            __atomic_store_n(&g_curtain_gx, gx, __ATOMIC_SEQ_CST);
            __atomic_store_n(&g_curtain_gy, gy, __ATOMIC_SEQ_CST);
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
                    if (pthread_cond_timedwait(&g_curtain_ready_cond, &g_privacy_mutex, &ts) == ETIMEDOUT) {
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
            pthread_mutex_unlock(&g_privacy_mutex);
            if (need_join_fail) {
                pthread_join(fail_th, NULL);
            }
        }

        // Fall back to CRTC gamma zeroing only if curtain/XComposite is unavailable.
        if (!curtain_ok && crtc != None) {
            gamma_ok = privacy_apply_zero_gamma(crtc);
        }
    }

    pthread_mutex_lock(&g_privacy_mutex);
    g_privacy_status.active = true;
    g_privacy_status.brightness_dimmed = dimmed;
    g_privacy_status.curtain_active = curtain_ok || gamma_ok;
    g_privacy_status.local_input_blocked = false;
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    pthread_mutex_unlock(&g_privacy_op_mutex);
    return st;
}

void lr_linux_privacy_set_mode(int32_t mode) {
    int32_t normalized = (mode == 1) ? 1 : 0;
    int32_t prev = __atomic_exchange_n(&g_privacy_display_mode, normalized, __ATOMIC_SEQ_CST);
    if (prev == normalized) return;

    pthread_mutex_lock(&g_privacy_mutex);
    bool active = g_privacy_status.active;
    uint32_t did = g_privacy_last_display_id;
    bool block = g_privacy_last_block_local;
    LRLinuxHotkeyCb cb = g_privacy_emergency_cb;
    void *ctx = g_privacy_emergency_ctx;
    pthread_mutex_unlock(&g_privacy_mutex);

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
    clear_shell_chrome_snapshot();

    bool join_curtain = false;
    pthread_t th;
    pthread_mutex_lock(&g_privacy_mutex);
    g_curtain_should_stop = true;
    g_privacy_emergency_cb = NULL;
    g_privacy_emergency_ctx = NULL;
    if (g_curtain_thread_running) {
        g_curtain_thread_running = false;
        th = g_curtain_thread;
        join_curtain = true;
    }
    pthread_mutex_unlock(&g_privacy_mutex);

    __atomic_store_n(&g_privacy_curtain_win, None, __ATOMIC_SEQ_CST);
    if (join_curtain) {
        pthread_join(th, NULL);
    }

    pthread_mutex_lock(&g_privacy_mutex);
    XRRCrtcGamma *saved_g = g_saved_gamma;
    RRCrtc saved_crtc = g_privacy_crtc;
    g_saved_gamma = NULL;
    g_privacy_crtc = None;
    int saved_b = g_saved_gnome_brightness;
    g_saved_gnome_brightness = -1;
    pthread_mutex_unlock(&g_privacy_mutex);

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

    pthread_mutex_lock(&g_privacy_mutex);
    g_privacy_status.active = false;
    g_privacy_status.brightness_dimmed = false;
    g_privacy_status.curtain_active = false;
    g_privacy_status.local_input_blocked = false;
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    pthread_mutex_unlock(&g_privacy_op_mutex);
    return st;
}

LRLinuxPrivacyStatus lr_linux_privacy_status(void) {
    pthread_mutex_lock(&g_privacy_mutex);
    LRLinuxPrivacyStatus st = g_privacy_status;
    pthread_mutex_unlock(&g_privacy_mutex);
    return st;
}

int32_t lr_linux_privacy_get_excluded_window_ids(uint32_t *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    Window cw = __atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST);
    if (cw == None) return 0;
    out[0] = (uint32_t)cw;
    return 1;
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

static void apply_nvenc_preset_opts(AVDictionary **opts, bool is_hevc_enc, int32_t preset_tier) {
    av_dict_set(opts, "zerolatency", "1", 0);
    av_dict_set(opts, "delay", "0", 0);
    av_dict_set(opts, "forced-idr", "1", 0);
    av_dict_set(opts, "repeat-headers", "1", 0);
    av_dict_set(opts, "rc", "vbr", 0);
    av_dict_set(opts, "profile", is_hevc_enc ? "main" : "high", 0);
    av_dict_set(opts, "rc-lookahead", "0", 0);
    av_dict_set(opts, "no-scenecut", "1", 0);
    av_dict_set(opts, "b_ref_mode", "disabled", 0);
    av_dict_set(opts, "surfaces", "4", 0);

    switch (preset_tier) {
        case 1: // Performance (P2)
            av_dict_set(opts, "preset", "p2", 0);
            av_dict_set(opts, "tune", "ull", 0);
            av_dict_set(opts, "multipass", "disabled", 0);
            av_dict_set(opts, "spatial-aq", "1", 0);
            av_dict_set(opts, "temporal-aq", "0", 0);
            av_dict_set(opts, "cq", is_hevc_enc ? "22" : "21", 0);
            break;
        case 2: // Balanced (P4)
            av_dict_set(opts, "preset", "p4", 0);
            av_dict_set(opts, "tune", "ll", 0);
            av_dict_set(opts, "multipass", "qres", 0);
            av_dict_set(opts, "spatial-aq", "1", 0);
            av_dict_set(opts, "temporal-aq", "0", 0);
            av_dict_set(opts, "cq", is_hevc_enc ? "20" : "19", 0);
            break;
        case 3: // Quality (P6) - Pascal HEVC rejects temporal-aq=1
            av_dict_set(opts, "preset", "p6", 0);
            av_dict_set(opts, "tune", "ll", 0);
            av_dict_set(opts, "multipass", "fullres", 0);
            av_dict_set(opts, "spatial-aq", "1", 0);
            av_dict_set(opts, "temporal-aq", is_hevc_enc ? "0" : "1", 0);
            av_dict_set(opts, "cq", is_hevc_enc ? "18" : "17", 0);
            break;
        default: // UltraLowLatency (P1)
            av_dict_set(opts, "preset", "p1", 0);
            av_dict_set(opts, "tune", "ull", 0);
            av_dict_set(opts, "multipass", "disabled", 0);
            av_dict_set(opts, "spatial-aq", "0", 0);
            av_dict_set(opts, "temporal-aq", "0", 0);
            av_dict_set(opts, "cq", is_hevc_enc ? "23" : "22", 0);
            break;
    }
}

static bool try_open_encoder(
    LRLinuxH264Encoder *enc,
    const char *codec_name,
    enum AVPixelFormat pix_fmt,
    const char *friendly_name
) {
    const AVCodec *codec = avcodec_find_encoder_by_name(codec_name);
    if (!codec) return false;

    bool is_nvenc = (strcmp(codec_name, "h264_nvenc") == 0 || strcmp(codec_name, "hevc_nvenc") == 0);
    bool is_hevc_enc = (strcmp(codec_name, "hevc_nvenc") == 0 || strcmp(codec_name, "libx265") == 0);
    int32_t preset_tier = __atomic_load_n(&g_nvenc_preset, __ATOMIC_SEQ_CST);

    AVCodecContext *c = NULL;
    int ret = -1;
    for (int attempt = 0; attempt < 2; attempt++) {
        c = avcodec_alloc_context3(codec);
        if (!c) return false;

        c->width = (int)enc->width;
        c->height = (int)enc->height;
        c->time_base = (AVRational){1, (int)enc->fps};
        c->framerate = (AVRational){(int)enc->fps, 1};
        c->pix_fmt = pix_fmt;
        c->bit_rate = (int64_t)enc->bitrate_kbps * 1000;
        c->rc_max_rate = c->bit_rate * 3 / 2;
        c->rc_buffer_size = (int)(c->bit_rate);
        c->gop_size = (int)(enc->fps * 10);
        c->max_b_frames = 0;
        c->colorspace = AVCOL_SPC_BT709;
        c->color_primaries = AVCOL_PRI_BT709;
        c->color_trc = AVCOL_TRC_BT709;
        c->color_range = AVCOL_RANGE_MPEG;
        // Keep SPS/PPS in-band (Annex-B) so macOS VideoToolbox decoder handles every IDR immediately.
        c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
        c->flags |= AV_CODEC_FLAG_LOW_DELAY;

        AVDictionary *opts = NULL;
        if (is_nvenc) {
            c->rc_max_rate = c->bit_rate * 5 / 4;
            int64_t vbv = c->bit_rate / 2;
            if (vbv < 500000) vbv = 500000;
            c->rc_buffer_size = (int)vbv;
            int32_t use_preset = (attempt == 0) ? preset_tier : 0;
            apply_nvenc_preset_opts(&opts, is_hevc_enc, use_preset);
        } else if (strcmp(codec_name, "libx264") == 0) {
            const char *sw_preset = "ultrafast";
            if (preset_tier == 1) sw_preset = "superfast";
            else if (preset_tier == 2) sw_preset = "veryfast";
            else if (preset_tier == 3) sw_preset = "faster";
            av_dict_set(&opts, "preset", sw_preset, 0);
            av_dict_set(&opts, "tune", "zerolatency", 0);
            av_dict_set(&opts, "repeat-headers", "1", 0);
            av_dict_set(&opts, "x264-params", "bframes=0:repeat-headers=1:annexb=1", 0);
        } else if (strcmp(codec_name, "libx265") == 0) {
            const char *sw_preset = "ultrafast";
            if (preset_tier == 1) sw_preset = "superfast";
            else if (preset_tier == 2) sw_preset = "veryfast";
            else if (preset_tier == 3) sw_preset = "faster";
            av_dict_set(&opts, "preset", sw_preset, 0);
            av_dict_set(&opts, "tune", "zerolatency", 0);
            av_dict_set(&opts, "x265-params", "bframes=0:repeat-headers=1:annexb=1:keyint=120", 0);
        }

        ret = avcodec_open2(c, codec, &opts);
        av_dict_free(&opts);
        if (ret >= 0) break;
        avcodec_free_context(&c);
        if (!is_nvenc || preset_tier == 0) break;
    }
    if (ret < 0 || !c) {
        return false;
    }

    enc->avctx = c;
    enc->sw_pix_fmt = pix_fmt;
    enc->use_hw_transfer = false;
    enc->is_hevc = is_hevc_enc;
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
    c->rc_max_rate = c->bit_rate * 5 / 4;
    {
        int64_t vbv = c->bit_rate / 2;
        if (vbv < 500000) vbv = 500000;
        c->rc_buffer_size = (int)vbv;
    }
    c->gop_size = (int)(enc->fps * 10);
    c->max_b_frames = 0;
    c->colorspace = AVCOL_SPC_BT709;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    c->color_range = AVCOL_RANGE_MPEG;
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;
    c->hw_frames_ctx = av_buffer_ref(hw_frames_ref);
    av_buffer_unref(&hw_frames_ref);

    AVDictionary *opts = NULL;
    int32_t va_tier = __atomic_load_n(&g_nvenc_preset, __ATOMIC_SEQ_CST);
    const char *va_comp = "1";
    if (va_tier == 1) va_comp = "3";
    else if (va_tier == 2) va_comp = "5";
    else if (va_tier == 3) va_comp = "7";
    av_dict_set(&opts, "rc_mode", "VBR", 0);
    av_dict_set(&opts, "profile", is_hevc ? "main" : "high", 0);
    av_dict_set(&opts, "compression_level", va_comp, 0);
    av_dict_set(&opts, "async_depth", "1", 0);
    av_dict_set(&opts, "aud", "0", 0);
    if (low_power) {
        av_dict_set(&opts, "low_power", "1", 0);
    }

    int ret = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (ret < 0) {
        // Fallback to CBR without explicit profile for older VA-API drivers.
        avcodec_free_context(&c);
        c = avcodec_alloc_context3(codec);
        if (!c) {
            av_buffer_unref(&hw_dev);
            return false;
        }
        c->width = (int)enc->width;
        c->height = (int)enc->height;
        c->time_base = (AVRational){1, (int)enc->fps};
        c->framerate = (AVRational){(int)enc->fps, 1};
        c->pix_fmt = AV_PIX_FMT_VAAPI;
        c->bit_rate = (int64_t)enc->bitrate_kbps * 1000;
        c->rc_max_rate = c->bit_rate * 5 / 4;
        c->rc_buffer_size = (int)((c->bit_rate / 2) > 500000 ? (c->bit_rate / 2) : 500000);
        c->gop_size = (int)(enc->fps * 10);
        c->max_b_frames = 0;
        c->colorspace = AVCOL_SPC_BT709;
        c->color_primaries = AVCOL_PRI_BT709;
        c->color_trc = AVCOL_TRC_BT709;
        c->color_range = AVCOL_RANGE_MPEG;
        c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
        c->flags |= AV_CODEC_FLAG_LOW_DELAY;
        AVBufferRef *hw_frames_ref2 = av_hwframe_ctx_alloc(hw_dev);
        if (!hw_frames_ref2) {
            avcodec_free_context(&c);
            av_buffer_unref(&hw_dev);
            return false;
        }
        AVHWFramesContext *fctx2 = (AVHWFramesContext *)hw_frames_ref2->data;
        fctx2->format = AV_PIX_FMT_VAAPI;
        fctx2->sw_format = AV_PIX_FMT_NV12;
        fctx2->width = (int)enc->width;
        fctx2->height = (int)enc->height;
        fctx2->initial_pool_size = 8;
        if (av_hwframe_ctx_init(hw_frames_ref2) < 0) {
            av_buffer_unref(&hw_frames_ref2);
            avcodec_free_context(&c);
            av_buffer_unref(&hw_dev);
            return false;
        }
        c->hw_frames_ctx = av_buffer_ref(hw_frames_ref2);
        av_buffer_unref(&hw_frames_ref2);
        AVDictionary *opts2 = NULL;
        av_dict_set(&opts2, "rc_mode", "CBR", 0);
        av_dict_set(&opts2, "async_depth", "1", 0);
        av_dict_set(&opts2, "aud", "0", 0);
        if (low_power) av_dict_set(&opts2, "low_power", "1", 0);
        ret = avcodec_open2(c, codec, &opts2);
        av_dict_free(&opts2);
    }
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
    c->rc_max_rate = c->bit_rate * 5 / 4;
    {
        int64_t vbv = c->bit_rate / 2;
        if (vbv < 500000) vbv = 500000;
        c->rc_buffer_size = (int)vbv;
    }
    c->gop_size = (int)(enc->fps * 10);
    c->max_b_frames = 0;
    c->colorspace = AVCOL_SPC_BT709;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    c->color_range = AVCOL_RANGE_MPEG;
    c->flags &= ~AV_CODEC_FLAG_GLOBAL_HEADER;
    c->flags |= AV_CODEC_FLAG_LOW_DELAY;
    c->hw_frames_ctx = av_buffer_ref(hw_frames_ref);
    av_buffer_unref(&hw_frames_ref);

    AVDictionary *opts = NULL;
    int32_t qsv_tier = __atomic_load_n(&g_nvenc_preset, __ATOMIC_SEQ_CST);
    const char *qsv_preset = "veryfast";
    if (qsv_tier == 1) qsv_preset = "faster";
    else if (qsv_tier == 2) qsv_preset = "fast";
    else if (qsv_tier == 3) qsv_preset = "medium";
    av_dict_set(&opts, "preset", qsv_preset, 0);
    av_dict_set(&opts, "async_depth", "1", 0);
    av_dict_set(&opts, "look_ahead", "0", 0);
    av_dict_set(&opts, "low_delay_brc", "1", 0);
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
    if ((uint64_t)src_stride < (uint64_t)src_width * 4 || src_stride > (uint32_t)INT_MAX) return false;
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
                ? (SWS_AREA | SWS_ACCURATE_RND)
                : SWS_AREA;
            enc->sws = sws_getContext(
                (int)src_width, (int)src_height, AV_PIX_FMT_BGRA,
                (int)enc->width, (int)enc->height, enc->sw_pix_fmt,
                sws_flags, NULL, NULL, NULL
            );
            if (enc->sws) {
                const int *coeffs = sws_getCoefficients(SWS_CS_ITU709);
                sws_setColorspaceDetails(enc->sws, coeffs, 1, coeffs, 0, 0, 1 << 16, 1 << 16);
            }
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
// H.264/H.265 Decoder (iGPU VA-API / dGPU CUDA NVDEC -> FF_THREAD_SLICE CPU fallback)
// ============================================================================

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

static void *dl_sym_either(void *h, const char *a, const char *b) {
    void *p = dlsym(h, a);
    return p ? p : dlsym(h, b);
}

typedef struct {
    void *h_cuda;
    bool loaded;
    bool ok;
    LRCUresult (*cuCtxPushCurrent)(LRCUcontext);
    LRCUresult (*cuCtxPopCurrent)(LRCUcontext *);
    LRCUresult (*cuMemAllocHost)(void **, size_t);
    LRCUresult (*cuMemFreeHost)(void *);
    LRCUresult (*cuMemcpy2D)(const LRCUDA_MEMCPY2D_v2 *);
    LRCUresult (*cuMemcpy2DAsync)(const LRCUDA_MEMCPY2D_v2 *, void *);
} LRCudaDecFuncs;

static pthread_mutex_t g_cuda_dec_fn_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRCudaDecFuncs g_cuda_dec_fn;

static bool ensure_cuda_dec_funcs(void) {
    pthread_mutex_lock(&g_cuda_dec_fn_mutex);
    if (g_cuda_dec_fn.loaded) {
        bool r = g_cuda_dec_fn.ok;
        pthread_mutex_unlock(&g_cuda_dec_fn_mutex);
        return r;
    }
    g_cuda_dec_fn.loaded = true;
    g_cuda_dec_fn.h_cuda = dlopen("libcuda.so.1", RTLD_LAZY);
    if (!g_cuda_dec_fn.h_cuda) {
        pthread_mutex_unlock(&g_cuda_dec_fn_mutex);
        return false;
    }
    g_cuda_dec_fn.cuCtxPushCurrent = dl_sym_either(g_cuda_dec_fn.h_cuda, "cuCtxPushCurrent_v2", "cuCtxPushCurrent");
    g_cuda_dec_fn.cuCtxPopCurrent = dl_sym_either(g_cuda_dec_fn.h_cuda, "cuCtxPopCurrent_v2", "cuCtxPopCurrent");
    g_cuda_dec_fn.cuMemAllocHost = dl_sym_either(g_cuda_dec_fn.h_cuda, "cuMemAllocHost_v2", "cuMemAllocHost");
    g_cuda_dec_fn.cuMemFreeHost = dlsym(g_cuda_dec_fn.h_cuda, "cuMemFreeHost");
    g_cuda_dec_fn.cuMemcpy2D = dl_sym_either(g_cuda_dec_fn.h_cuda, "cuMemcpy2D_v2", "cuMemcpy2D");
    g_cuda_dec_fn.ok = g_cuda_dec_fn.cuCtxPushCurrent &&
                       g_cuda_dec_fn.cuCtxPopCurrent &&
                       g_cuda_dec_fn.cuMemAllocHost &&
                       g_cuda_dec_fn.cuMemFreeHost &&
                       g_cuda_dec_fn.cuMemcpy2D;
    bool r = g_cuda_dec_fn.ok;
    pthread_mutex_unlock(&g_cuda_dec_fn_mutex);
    return r;
}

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
    int last_out_fmt;
    uint8_t *in_buf;
    size_t in_buf_cap;
    uint8_t *rgba_buf;
    size_t rgba_cap;
    uint8_t *nv12_buf;
    size_t nv12_cap;
    void *pinned_nv12;
    size_t pinned_cap;
    bool use_cuda;
    char name[48];
    LRLinuxDecodedFrameCb cb;
    LRLinuxDecodedNv12Cb nv12_cb;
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

static enum AVPixelFormat lr_select_cuda_format(AVCodecContext *ctx, const enum AVPixelFormat *pix_fmts) {
    (void)ctx;
    for (const enum AVPixelFormat *p = pix_fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == AV_PIX_FMT_CUDA) return *p;
    }
    return pix_fmts[0];
}

static bool try_init_vaapi_decoder(
    LRLinuxH264Decoder *dec,
    const char *vaapi_node,
    bool is_igpu,
    bool is_hevc
) {
    if (!vaapi_node) return false;
    AVBufferRef *hw_dev = NULL;
    if (av_hwdevice_ctx_create(&hw_dev, AV_HWDEVICE_TYPE_VAAPI, vaapi_node, NULL, 0) != 0) {
        return false;
    }
    dec->hw_device_ctx = hw_dev;
    dec->avctx->hw_device_ctx = av_buffer_ref(hw_dev);
    dec->avctx->get_format = lr_select_vaapi_format;
    dec->use_cuda = false;
    snprintf(
        dec->name,
        sizeof(dec->name),
        "%s",
        is_hevc
            ? (is_igpu ? "iGPU VAAPI H.265" : "dGPU VAAPI H.265")
            : (is_igpu ? "iGPU VAAPI H.264" : "dGPU VAAPI H.264")
    );
    return true;
}

static bool try_init_cuda_decoder(LRLinuxH264Decoder *dec, bool is_hevc) {
    if (!ensure_cuda_dec_funcs()) return false;
    AVBufferRef *hw_dev = NULL;
    if (av_hwdevice_ctx_create(&hw_dev, AV_HWDEVICE_TYPE_CUDA, "0", NULL, 0) != 0) {
        return false;
    }
    dec->hw_device_ctx = hw_dev;
    dec->avctx->hw_device_ctx = av_buffer_ref(hw_dev);
    dec->avctx->get_format = lr_select_cuda_format;
    dec->avctx->thread_count = 1;
    dec->avctx->extra_hw_frames = 4;
    dec->use_cuda = true;
    snprintf(dec->name, sizeof(dec->name), "%s", is_hevc ? "dGPU NVDEC H.265" : "dGPU NVDEC H.264");
    return true;
}

static LRLinuxH264Decoder *linux_h264_decoder_create_common(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedFrameCb rgba_cb,
    LRLinuxDecodedNv12Cb nv12_cb,
    void *ctx
) {
    const AVCodec *codec = avcodec_find_decoder(is_hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
    if (!codec) return NULL;

    LRLinuxH264Decoder *dec = (LRLinuxH264Decoder *)calloc(1, sizeof(LRLinuxH264Decoder));
    if (!dec) return NULL;
    dec->cb = rgba_cb;
    dec->nv12_cb = nv12_cb;
    dec->ctx = ctx;
    pthread_mutex_init(&dec->lock, NULL);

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

    // Dual-GPU aware selection: prefer non-NVIDIA iGPU VA-API when available, then CUDA NVDEC.
    if (gpu_pref != 3) {
        LRLinuxGpuInfo gpus[16];
        int n_gpu = lr_linux_list_gpus(gpus, 16, gpu_pref);
        const char *igpu_vaapi = NULL;
        const char *dgpu_vaapi = NULL;
        bool has_nvidia = false;
        for (int i = 0; i < n_gpu; i++) {
            if (strcmp(gpus[i].vendor, "NVIDIA") == 0) {
                has_nvidia = true;
            } else if (gpus[i].is_integrated && !igpu_vaapi) {
                igpu_vaapi = gpus[i].render_node;
            } else if (!gpus[i].is_integrated && !dgpu_vaapi) {
                dgpu_vaapi = gpus[i].render_node;
            }
        }

        if (gpu_pref == 0 || gpu_pref == 2) {
            if (!try_init_vaapi_decoder(dec, igpu_vaapi, true, is_hevc)) {
                if (!has_nvidia || !try_init_cuda_decoder(dec, is_hevc)) {
                    (void)try_init_vaapi_decoder(dec, dgpu_vaapi, false, is_hevc);
                }
            }
        } else if (gpu_pref == 1) {
            if (!has_nvidia || !try_init_cuda_decoder(dec, is_hevc)) {
                if (!try_init_vaapi_decoder(dec, dgpu_vaapi, false, is_hevc)) {
                    (void)try_init_vaapi_decoder(dec, igpu_vaapi, true, is_hevc);
                }
            }
        }
    }

    if (avcodec_open2(dec->avctx, codec, NULL) < 0) {
        if (dec->hw_device_ctx) {
            avcodec_free_context(&dec->avctx);
            av_buffer_unref(&dec->hw_device_ctx);
            dec->use_cuda = false;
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
    if (!dec->frame || !dec->sw_frame || !dec->pkt) {
        lr_linux_h264_decoder_destroy(dec);
        return NULL;
    }
    dec->last_fmt = -1;
    dec->last_out_fmt = -1;
    return dec;
}

LRLinuxH264Decoder *lr_linux_h264_decoder_create(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedFrameCb cb,
    void *ctx
) {
    return linux_h264_decoder_create_common(gpu_pref, is_hevc, cb, NULL, ctx);
}

LRLinuxH264Decoder *lr_linux_h264_decoder_create_nv12(
    int32_t gpu_pref,
    bool is_hevc,
    LRLinuxDecodedNv12Cb nv12_cb,
    void *ctx
) {
    return linux_h264_decoder_create_common(gpu_pref, is_hevc, NULL, nv12_cb, ctx);
}

const char *lr_linux_h264_decoder_name(const LRLinuxH264Decoder *dec) {
    return dec ? dec->name : "unavailable";
}

static bool dec_ensure_nv12_buf(LRLinuxH264Decoder *dec, size_t need) {
    if (need <= dec->nv12_cap) return true;
    uint8_t *nb = (uint8_t *)realloc(dec->nv12_buf, need);
    if (!nb) return false;
    dec->nv12_buf = nb;
    dec->nv12_cap = need;
    return true;
}

static bool dec_deliver_cuda_nv12_pinned(
    LRLinuxH264Decoder *dec,
    const AVFrame *cuda_frame,
    uint64_t pts_us
) {
    if (!dec->use_cuda || !dec->hw_device_ctx || !ensure_cuda_dec_funcs()) return false;
    if (!cuda_frame->hw_frames_ctx) return false;
    AVHWFramesContext *fctx = (AVHWFramesContext *)cuda_frame->hw_frames_ctx->data;
    if (!fctx || fctx->sw_format != AV_PIX_FMT_NV12) return false;

    int w = cuda_frame->width;
    int h = cuda_frame->height;
    if (w <= 0 || h <= 0) return false;
    int uv_h = (h + 1) / 2;
    size_t uv_stride = (size_t)(((w + 1) / 2) * 2);
    size_t y_bytes = (size_t)w * (size_t)h;
    size_t need = y_bytes + uv_stride * (size_t)uv_h;

    AVHWDeviceContext *dctx = (AVHWDeviceContext *)dec->hw_device_ctx->data;
    LRCUcontext cu_ctx = ((LRAVCUDADeviceContext *)dctx->hwctx)->cuda_ctx;
    if (g_cuda_dec_fn.cuCtxPushCurrent(cu_ctx) != 0) return false;

    LRCUcontext dummy = NULL;
    if (need > dec->pinned_cap) {
        if (dec->pinned_nv12) {
            g_cuda_dec_fn.cuMemFreeHost(dec->pinned_nv12);
            dec->pinned_nv12 = NULL;
            dec->pinned_cap = 0;
        }
        if (g_cuda_dec_fn.cuMemAllocHost(&dec->pinned_nv12, need) != 0 || !dec->pinned_nv12) {
            g_cuda_dec_fn.cuCtxPopCurrent(&dummy);
            return false;
        }
        dec->pinned_cap = need;
    }

    uint8_t *dst_y = (uint8_t *)dec->pinned_nv12;
    uint8_t *dst_uv = dst_y + y_bytes;
    LRCUDA_MEMCPY2D_v2 cp;
    memset(&cp, 0, sizeof(cp));
    cp.srcMemoryType = 2; // CU_MEMORYTYPE_DEVICE
    cp.srcDevice = (LRCUdeviceptr)cuda_frame->data[0];
    cp.srcPitch = (size_t)cuda_frame->linesize[0];
    cp.dstMemoryType = 1; // CU_MEMORYTYPE_HOST
    cp.dstHost = dst_y;
    cp.dstPitch = (size_t)w;
    cp.WidthInBytes = (size_t)w;
    cp.Height = (size_t)h;
    LRCUresult r1 = g_cuda_dec_fn.cuMemcpy2D(&cp);

    memset(&cp, 0, sizeof(cp));
    cp.srcMemoryType = 2;
    cp.srcDevice = (LRCUdeviceptr)cuda_frame->data[1];
    cp.srcPitch = (size_t)cuda_frame->linesize[1];
    cp.dstMemoryType = 1;
    cp.dstHost = dst_uv;
    cp.dstPitch = uv_stride;
    cp.WidthInBytes = (size_t)w <= (size_t)cuda_frame->linesize[1] ? (size_t)w : (size_t)cuda_frame->linesize[1];
    cp.Height = (size_t)uv_h;
    LRCUresult r2 = (r1 == 0) ? g_cuda_dec_fn.cuMemcpy2D(&cp) : r1;
    g_cuda_dec_fn.cuCtxPopCurrent(&dummy);

    if (r1 != 0 || r2 != 0) return false;
    dec->nv12_cb(dec->ctx, dst_y, (uint32_t)w, dst_uv, (uint32_t)uv_stride, (uint32_t)w, (uint32_t)h, pts_us);
    return true;
}

static void dec_deliver_sw_nv12(
    LRLinuxH264Decoder *dec,
    const AVFrame *src_frame,
    uint64_t pts_us
) {
    int w = src_frame->width;
    int h = src_frame->height;
    int fmt = src_frame->format;
    if (w <= 0 || h <= 0) return;
    int uv_row_bytes = ((w + 1) / 2) * 2;

    if (fmt == AV_PIX_FMT_NV12) {
        if (src_frame->data[0] && src_frame->data[1] &&
            src_frame->linesize[0] >= w && src_frame->linesize[1] >= uv_row_bytes) {
            dec->nv12_cb(
                dec->ctx,
                src_frame->data[0], (uint32_t)src_frame->linesize[0],
                src_frame->data[1], (uint32_t)src_frame->linesize[1],
                (uint32_t)w, (uint32_t)h, pts_us
            );
            return;
        }
    }

    int uv_h = (h + 1) / 2;
    int uv_w = w / 2;
    size_t uv_stride = (size_t)uv_row_bytes;
    size_t y_bytes = (size_t)w * (size_t)h;
    size_t need = y_bytes + uv_stride * (size_t)uv_h;
    if (!dec_ensure_nv12_buf(dec, need)) return;
    uint8_t *dst_y = dec->nv12_buf;
    uint8_t *dst_uv = dst_y + y_bytes;

    if (fmt == AV_PIX_FMT_YUV420P &&
        src_frame->data[0] && src_frame->data[1] && src_frame->data[2] &&
        src_frame->linesize[0] > 0 && src_frame->linesize[1] > 0 && src_frame->linesize[2] > 0) {
        for (int row = 0; row < h; row++) {
            memcpy(dst_y + (size_t)row * (size_t)w,
                   src_frame->data[0] + (size_t)row * (size_t)src_frame->linesize[0],
                   (size_t)w);
        }
        for (int row = 0; row < uv_h; row++) {
            const uint8_t *u_src = src_frame->data[1] + (size_t)row * (size_t)src_frame->linesize[1];
            const uint8_t *v_src = src_frame->data[2] + (size_t)row * (size_t)src_frame->linesize[2];
            uint8_t *uv_dst = dst_uv + (size_t)row * uv_stride;
            for (int col = 0; col < uv_w; col++) {
                uv_dst[col * 2] = u_src[col];
                uv_dst[col * 2 + 1] = v_src[col];
            }
            if ((w & 1) != 0) {
                int last_idx = uv_w > 0 ? uv_w - 1 : 0;
                uv_dst[uv_w * 2] = u_src[last_idx];
                uv_dst[uv_w * 2 + 1] = v_src[last_idx];
            }
        }
        dec->nv12_cb(dec->ctx, dst_y, (uint32_t)w, dst_uv, (uint32_t)uv_stride, (uint32_t)w, (uint32_t)h, pts_us);
        return;
    }

    if (!dec->sws || dec->last_w != w || dec->last_h != h ||
        dec->last_fmt != fmt || dec->last_out_fmt != AV_PIX_FMT_NV12) {
        if (dec->sws) sws_freeContext(dec->sws);
        dec->sws = sws_getContext(
            w, h, (enum AVPixelFormat)fmt,
            w, h, AV_PIX_FMT_NV12,
            SWS_FAST_BILINEAR, NULL, NULL, NULL
        );
        dec->last_w = w;
        dec->last_h = h;
        dec->last_fmt = fmt;
        dec->last_out_fmt = AV_PIX_FMT_NV12;
    }
    if (!dec->sws) return;
    uint8_t *dst_slices[4] = {dst_y, dst_uv, NULL, NULL};
    int dst_strides[4] = {w, (int)uv_stride, 0, 0};
    sws_scale(dec->sws, (const uint8_t *const *)src_frame->data, src_frame->linesize,
              0, h, dst_slices, dst_strides);
    dec->nv12_cb(dec->ctx, dst_y, (uint32_t)w, dst_uv, (uint32_t)uv_stride, (uint32_t)w, (uint32_t)h, pts_us);
}

static void dec_drain_frames(LRLinuxH264Decoder *dec, uint64_t fallback_pts_us) {
    while (avcodec_receive_frame(dec->avctx, dec->frame) == 0) {
        uint64_t out_pts = (dec->frame->pts != AV_NOPTS_VALUE && dec->frame->pts >= 0)
            ? (uint64_t)dec->frame->pts
            : fallback_pts_us;
        if (dec->nv12_cb) {
            if (dec->frame->format == AV_PIX_FMT_CUDA &&
                dec_deliver_cuda_nv12_pinned(dec, dec->frame, out_pts)) {
                av_frame_unref(dec->frame);
                continue;
            }
            AVFrame *src_frame = dec->frame;
            if (dec->frame->format == AV_PIX_FMT_VAAPI || dec->frame->format == AV_PIX_FMT_CUDA) {
                av_frame_unref(dec->sw_frame);
                if (av_hwframe_transfer_data(dec->sw_frame, dec->frame, 0) < 0) {
                    av_frame_unref(dec->frame);
                    continue;
                }
                src_frame = dec->sw_frame;
            }
            dec_deliver_sw_nv12(dec, src_frame, out_pts);
            av_frame_unref(dec->frame);
            continue;
        }

        AVFrame *src_frame = dec->frame;
        if (dec->frame->format == AV_PIX_FMT_VAAPI || dec->frame->format == AV_PIX_FMT_CUDA) {
            av_frame_unref(dec->sw_frame);
            if (av_hwframe_transfer_data(dec->sw_frame, dec->frame, 0) < 0) {
                av_frame_unref(dec->frame);
                continue;
            }
            src_frame = dec->sw_frame;
        }
        int w = src_frame->width;
        int h = src_frame->height;
        int fmt = src_frame->format;
        if (w <= 0 || h <= 0) {
            av_frame_unref(dec->frame);
            continue;
        }

        if (!dec->sws || dec->last_w != w || dec->last_h != h ||
            dec->last_fmt != fmt || dec->last_out_fmt != AV_PIX_FMT_RGBA) {
            if (dec->sws) sws_freeContext(dec->sws);
            dec->sws = sws_getContext(
                w, h, (enum AVPixelFormat)fmt,
                w, h, AV_PIX_FMT_RGBA,
                SWS_FAST_BILINEAR, NULL, NULL, NULL
            );
            dec->last_w = w;
            dec->last_h = h;
            dec->last_fmt = fmt;
            dec->last_out_fmt = AV_PIX_FMT_RGBA;
        }
        if (!dec->sws) {
            av_frame_unref(dec->frame);
            continue;
        }

        size_t need = (size_t)w * (size_t)h * 4;
        if (need > dec->rgba_cap) {
            uint8_t *nb = (uint8_t *)realloc(dec->rgba_buf, need);
            if (!nb) {
                av_frame_unref(dec->frame);
                continue;
            }
            dec->rgba_buf = nb;
            dec->rgba_cap = need;
        }

        uint8_t *dst_slices[4] = {dec->rgba_buf, NULL, NULL, NULL};
        int dst_strides[4] = {w * 4, 0, 0, 0};
        sws_scale(dec->sws, (const uint8_t *const *)src_frame->data, src_frame->linesize,
                  0, h, dst_slices, dst_strides);

        if (dec->cb) {
            dec->cb(dec->ctx, dec->rgba_buf, (uint32_t)w, (uint32_t)h, out_pts);
        }
        av_frame_unref(dec->frame);
    }
}

bool lr_linux_h264_decoder_decode_annexb(
    LRLinuxH264Decoder *dec,
    const uint8_t *data,
    size_t len,
    uint64_t pts_us
) {
    if (!dec || !data || len == 0 || len > (size_t)(INT_MAX - AV_INPUT_BUFFER_PADDING_SIZE)) {
        return false;
    }
    pthread_mutex_lock(&dec->lock);

    // FFmpeg bitstream readers legally overread up to AV_INPUT_BUFFER_PADDING_SIZE bytes.
    size_t padded_cap = len + AV_INPUT_BUFFER_PADDING_SIZE;
    if (padded_cap > dec->in_buf_cap) {
        uint8_t *nb = (uint8_t *)realloc(dec->in_buf, padded_cap);
        if (!nb) {
            pthread_mutex_unlock(&dec->lock);
            return false;
        }
        dec->in_buf = nb;
        dec->in_buf_cap = padded_cap;
    }
    memcpy(dec->in_buf, data, len);
    memset(dec->in_buf + len, 0, AV_INPUT_BUFFER_PADDING_SIZE);

    av_packet_unref(dec->pkt);
    dec->pkt->data = dec->in_buf;
    dec->pkt->size = (int)len;
    dec->pkt->pts = (int64_t)pts_us;

    int ret = avcodec_send_packet(dec->avctx, dec->pkt);
    if (ret == AVERROR(EAGAIN)) {
        dec_drain_frames(dec, pts_us);
        ret = avcodec_send_packet(dec->avctx, dec->pkt);
    }
    if (ret < 0) {
        av_packet_unref(dec->pkt);
        pthread_mutex_unlock(&dec->lock);
        return false;
    }

    dec_drain_frames(dec, pts_us);
    av_packet_unref(dec->pkt);
    pthread_mutex_unlock(&dec->lock);
    return true;
}

void lr_linux_h264_decoder_destroy(LRLinuxH264Decoder *dec) {
    if (!dec) return;
    pthread_mutex_lock(&dec->lock);
    if (dec->sws) sws_freeContext(dec->sws);
    if (dec->in_buf) free(dec->in_buf);
    if (dec->rgba_buf) free(dec->rgba_buf);
    if (dec->nv12_buf) free(dec->nv12_buf);
    if (dec->pinned_nv12 && dec->hw_device_ctx && ensure_cuda_dec_funcs()) {
        AVHWDeviceContext *dctx = (AVHWDeviceContext *)dec->hw_device_ctx->data;
        LRCUcontext cu_ctx = ((LRAVCUDADeviceContext *)dctx->hwctx)->cuda_ctx;
        LRCUcontext dummy = NULL;
        if (g_cuda_dec_fn.cuCtxPushCurrent(cu_ctx) == 0) {
            g_cuda_dec_fn.cuMemFreeHost(dec->pinned_nv12);
            g_cuda_dec_fn.cuCtxPopCurrent(&dummy);
        }
        dec->pinned_nv12 = NULL;
        dec->pinned_cap = 0;
    }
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
    g_x11_last_error = 0;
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
    if (g_x11_last_error != 0) {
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

    g_zc_fn.cuCtxPushCurrent = dl_sym_either(g_zc_fn.h_cuda, "cuCtxPushCurrent_v2", "cuCtxPushCurrent");
    g_zc_fn.cuCtxPopCurrent = dl_sym_either(g_zc_fn.h_cuda, "cuCtxPopCurrent_v2", "cuCtxPopCurrent");
    g_zc_fn.cuGraphicsGLRegisterImage = dlsym(g_zc_fn.h_cuda, "cuGraphicsGLRegisterImage");
    g_zc_fn.cuGraphicsMapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsMapResources");
    g_zc_fn.cuGraphicsSubResourceGetMappedArray = dlsym(g_zc_fn.h_cuda, "cuGraphicsSubResourceGetMappedArray");
    g_zc_fn.cuGraphicsUnmapResources = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnmapResources");
    g_zc_fn.cuGraphicsUnregisterResource = dlsym(g_zc_fn.h_cuda, "cuGraphicsUnregisterResource");
    g_zc_fn.cuMemcpy2D = dl_sym_either(g_zc_fn.h_cuda, "cuMemcpy2D_v2", "cuMemcpy2D");
    g_zc_fn.cuMemcpy2DAsync = dl_sym_either(g_zc_fn.h_cuda, "cuMemcpy2DAsync_v2", "cuMemcpy2DAsync");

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
    if (zc->pm_pic && g_priv_libs.XRenderFreePicture) {
        g_priv_libs.XRenderFreePicture(zc->dpy, zc->pm_pic);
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
    // Zero-fill newly allocated pixmap so recycled VRAM (e.g. from a freed curtain pixmap) can never leak.
    XSetForeground(zc->dpy, zc->gc, 0);
    XFillRectangle(zc->dpy, zc->pm, zc->gc, 0, 0, (unsigned)gw, (unsigned)gh);
    XSync(zc->dpy, False);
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

    int32_t preset_tier = __atomic_load_n(&g_nvenc_preset, __ATOMIC_SEQ_CST);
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
        apply_nvenc_preset_opts(&opts, is_hevc, use_preset);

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
    desktop_bg_cache_destroy(zc->dpy, &zc->bg_cache);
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
    Window cw = __atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST);
    bool used_comp = false;
    if (cw != None) {
        ensure_priv_libs();
        if (g_priv_libs.has_comp_render) {
            if (!zc->pm_pic) {
                LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(zc->dpy, DefaultVisual(zc->dpy, zc->screen));
                if (fmt) {
                    zc->pm_pic = g_priv_libs.XRenderCreatePicture(zc->dpy, zc->pm, fmt, 0, NULL);
                }
            }
            if (zc->pm_pic) {
                used_comp = composite_desktop_excluding_window(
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
        if (g_x11_last_error != 0) return false;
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
        uint64_t seen_nvenc_gen = __atomic_load_n(&g_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
        uint64_t geom_cache_ts = monotonic_us();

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

            uint64_t cur_nvenc_gen = __atomic_load_n(&g_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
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
    uint64_t seen_nvenc_gen = __atomic_load_n(&g_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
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

        uint64_t cur_nvenc_gen = __atomic_load_n(&g_nvenc_cfg_gen, __ATOMIC_SEQ_CST);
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
                    // Pick the slot not currently being read by encode_thread, and preserve pending keyframe request if overwriting.
                    write_idx = (ho.encoding_idx == 0) ? 1 : 0;
                    if (ho.pending_idx == write_idx) {
                        force_kf = force_kf || ho.slot_force_kf[write_idx];
                        ho.slot_force_kf[write_idx] = false;
                        ho.pending_idx = -1;
                    }
                    pthread_mutex_unlock(&ho.lock);
                }
                g_x11_last_error = 0;
                Window cw = __atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST);
                Drawable cap_drawable = root;
                int cap_x = gx, cap_y = gy;
                if (cw != None) {
                    ensure_priv_libs();
                    if (g_priv_libs.has_comp_render) {
                        if (!priv_pm || !priv_pic || priv_w != gw || priv_h != gh) {
                            if (priv_pic) {
                                g_priv_libs.XRenderFreePicture(dpy, priv_pic);
                                priv_pic = 0;
                            }
                            if (priv_pm) {
                                XFreePixmap(dpy, priv_pm);
                                priv_pm = 0;
                            }
                            priv_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)DefaultDepth(dpy, screen));
                            LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
                            if (priv_pm && fmt) {
                                priv_pic = g_priv_libs.XRenderCreatePicture(dpy, priv_pm, fmt, 0, NULL);
                                priv_w = gw;
                                priv_h = gh;
                            }
                        }
                        if (priv_pm && priv_pic && composite_desktop_excluding_window(dpy, root, priv_pic, gx, gy, gw, gh, cw, &priv_bg_cache, true)) {
                            cap_drawable = priv_pm;
                            cap_x = 0;
                            cap_y = 0;
                        }
                    }
                }
                g_x11_last_error = 0;
                bool shm_ok = XShmGetImage(dpy, cap_drawable, imgs[write_idx], cap_x, cap_y, AllPlanes) &&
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
            Window cw = __atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST);
            Drawable cap_drawable = root;
            int cap_x = gx, cap_y = gy;
            if (cw != None) {
                ensure_priv_libs();
                if (g_priv_libs.has_comp_render) {
                    if (!priv_pm || !priv_pic || priv_w != gw || priv_h != gh) {
                        if (priv_pic) {
                            g_priv_libs.XRenderFreePicture(dpy, priv_pic);
                            priv_pic = 0;
                        }
                        if (priv_pm) {
                            XFreePixmap(dpy, priv_pm);
                            priv_pm = 0;
                        }
                        priv_pm = XCreatePixmap(dpy, root, (unsigned)gw, (unsigned)gh, (unsigned)DefaultDepth(dpy, screen));
                        LRXRenderPictFormat *fmt = g_priv_libs.XRenderFindVisualFormat(dpy, DefaultVisual(dpy, screen));
                        if (priv_pm && fmt) {
                            priv_pic = g_priv_libs.XRenderCreatePicture(dpy, priv_pm, fmt, 0, NULL);
                            priv_w = gw;
                            priv_h = gh;
                        }
                    }
                    if (priv_pm && priv_pic && composite_desktop_excluding_window(dpy, root, priv_pic, gx, gy, gw, gh, cw, &priv_bg_cache, true)) {
                        cap_drawable = priv_pm;
                        cap_x = 0;
                        cap_y = 0;
                    }
                }
            }
            g_x11_last_error = 0;
            XImage *raw = XGetImage(dpy, cap_drawable, cap_x, cap_y, (unsigned)gw, (unsigned)gh, AllPlanes, ZPixmap);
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
    if (priv_pic && g_priv_libs.XRenderFreePicture) {
        g_priv_libs.XRenderFreePicture(dpy, priv_pic);
    }
    if (priv_pm) {
        XFreePixmap(dpy, priv_pm);
    }
    desktop_bg_cache_destroy(dpy, &priv_bg_cache);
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
    int bx = __atomic_load_n(&g_curtain_btn_gx, __ATOMIC_SEQ_CST);
    int by = __atomic_load_n(&g_curtain_btn_gy, __ATOMIC_SEQ_CST);
    int bw = __atomic_load_n(&g_curtain_btn_w, __ATOMIC_SEQ_CST);
    int bh = __atomic_load_n(&g_curtain_btn_h, __ATOMIC_SEQ_CST);
    return x >= bx && x < bx + bw && y >= by && y < by + bh;
}

static void inject_button_bypassing_curtain(unsigned int xbtn, bool pressed, int x, int y) {
    __atomic_store_n(&g_last_remote_click_us, monotonic_us(), __ATOMIC_SEQ_CST);
    Window cw = __atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST);
    if (cw != None && point_in_curtain_button(x, y)) {
        XserverRegion empty = XFixesCreateRegion(g_input_dpy, NULL, 0);
        XFixesSetWindowShapeRegion(g_input_dpy, cw, LR_SHAPE_INPUT, 0, 0, empty);
        XFixesDestroyRegion(g_input_dpy, empty);
        XSync(g_input_dpy, False);

        g_fake_button(g_input_dpy, xbtn, pressed ? True : False, CurrentTime);
        XSync(g_input_dpy, False);

        XRectangle r;
        r.x = (short)(__atomic_load_n(&g_curtain_btn_gx, __ATOMIC_SEQ_CST) -
                      __atomic_load_n(&g_curtain_gx, __ATOMIC_SEQ_CST));
        r.y = (short)(__atomic_load_n(&g_curtain_btn_gy, __ATOMIC_SEQ_CST) -
                      __atomic_load_n(&g_curtain_gy, __ATOMIC_SEQ_CST));
        r.width = (unsigned short)__atomic_load_n(&g_curtain_btn_w, __ATOMIC_SEQ_CST);
        r.height = (unsigned short)__atomic_load_n(&g_curtain_btn_h, __ATOMIC_SEQ_CST);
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
    if (__atomic_load_n(&g_privacy_curtain_win, __ATOMIC_SEQ_CST) != None) {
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

    uint64_t deadline = monotonic_us() + 250000ULL;
    while (monotonic_us() < deadline) {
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

// Async PulseAudio capture (libpulse.so.0 via dlopen) so stop never hangs in pa_simple_read.
#define LR_PA_CONTEXT_READY 4
#define LR_PA_CONTEXT_FAILED 5
#define LR_PA_CONTEXT_TERMINATED 6
#define LR_PA_STREAM_READY 2
#define LR_PA_STREAM_FAILED 3
#define LR_PA_STREAM_TERMINATED 4
#define LR_PA_STREAM_ADJUST_LATENCY 0x2000

typedef void (*PaNotifyCb)(void *obj, void *userdata);
typedef void (*PaStreamReadCb)(void *stream, size_t nbytes, void *userdata);

typedef struct {
    void *handle;
    void *(*mainloop_new)(void);
    void (*mainloop_free)(void *m);
    int (*mainloop_start)(void *m);
    void (*mainloop_stop)(void *m);
    void (*mainloop_lock)(void *m);
    void (*mainloop_unlock)(void *m);
    void (*mainloop_wait)(void *m);
    void (*mainloop_signal)(void *m, int wait_for_accept);
    void *(*mainloop_get_api)(void *m);
    void *(*context_new)(void *api, const char *name);
    void (*context_unref)(void *c);
    void (*context_set_state_callback)(void *c, PaNotifyCb cb, void *userdata);
    int (*context_connect)(void *c, const char *server, int flags, const void *api);
    void (*context_disconnect)(void *c);
    int (*context_get_state)(void *c);
    void *(*stream_new)(void *c, const char *name, const LRPaSampleSpec *ss, const void *map);
    void (*stream_unref)(void *s);
    void (*stream_set_state_callback)(void *s, PaNotifyCb cb, void *userdata);
    void (*stream_set_read_callback)(void *s, PaStreamReadCb cb, void *userdata);
    void (*stream_set_write_callback)(void *s, void (*cb)(void *, size_t, void *), void *userdata);
    int (*stream_connect_record)(void *s, const char *dev, const LRPaBufferAttr *attr, int flags);
    int (*stream_connect_playback)(void *s, const char *dev, const LRPaBufferAttr *attr, int flags, const void *vol, void *sync_stream);
    int (*stream_write)(void *s, const void *data, size_t nbytes, void (*free_cb)(void *), int64_t offset, int seek);
    size_t (*stream_writable_size)(void *s);
    int (*stream_disconnect)(void *s);
    int (*stream_get_state)(void *s);
    int (*stream_peek)(void *s, const void **data, size_t *nbytes);
    int (*stream_drop)(void *s);
    bool loaded;
} LRPaAsyncApi;

static pthread_mutex_t g_pa_async_mutex = PTHREAD_MUTEX_INITIALIZER;
static LRPaAsyncApi g_pa_async = {0};

static bool ensure_pulse_async_loaded(void) {
    pthread_mutex_lock(&g_pa_async_mutex);
    if (g_pa_async.loaded) {
        pthread_mutex_unlock(&g_pa_async_mutex);
        return true;
    }
    lr_linux_ensure_runtime_env();
    void *h = dlopen("libpulse.so.0", RTLD_LAZY);
    if (h) {
        g_pa_async.handle = h;
        g_pa_async.mainloop_new = dlsym(h, "pa_threaded_mainloop_new");
        g_pa_async.mainloop_free = dlsym(h, "pa_threaded_mainloop_free");
        g_pa_async.mainloop_start = dlsym(h, "pa_threaded_mainloop_start");
        g_pa_async.mainloop_stop = dlsym(h, "pa_threaded_mainloop_stop");
        g_pa_async.mainloop_lock = dlsym(h, "pa_threaded_mainloop_lock");
        g_pa_async.mainloop_unlock = dlsym(h, "pa_threaded_mainloop_unlock");
        g_pa_async.mainloop_wait = dlsym(h, "pa_threaded_mainloop_wait");
        g_pa_async.mainloop_signal = dlsym(h, "pa_threaded_mainloop_signal");
        g_pa_async.mainloop_get_api = dlsym(h, "pa_threaded_mainloop_get_api");
        g_pa_async.context_new = dlsym(h, "pa_context_new");
        g_pa_async.context_unref = dlsym(h, "pa_context_unref");
        g_pa_async.context_set_state_callback = dlsym(h, "pa_context_set_state_callback");
        g_pa_async.context_connect = dlsym(h, "pa_context_connect");
        g_pa_async.context_disconnect = dlsym(h, "pa_context_disconnect");
        g_pa_async.context_get_state = dlsym(h, "pa_context_get_state");
        g_pa_async.stream_new = dlsym(h, "pa_stream_new");
        g_pa_async.stream_unref = dlsym(h, "pa_stream_unref");
        g_pa_async.stream_set_state_callback = dlsym(h, "pa_stream_set_state_callback");
        g_pa_async.stream_set_read_callback = dlsym(h, "pa_stream_set_read_callback");
        g_pa_async.stream_set_write_callback = dlsym(h, "pa_stream_set_write_callback");
        g_pa_async.stream_connect_record = dlsym(h, "pa_stream_connect_record");
        g_pa_async.stream_connect_playback = dlsym(h, "pa_stream_connect_playback");
        g_pa_async.stream_write = dlsym(h, "pa_stream_write");
        g_pa_async.stream_writable_size = dlsym(h, "pa_stream_writable_size");
        g_pa_async.stream_disconnect = dlsym(h, "pa_stream_disconnect");
        g_pa_async.stream_get_state = dlsym(h, "pa_stream_get_state");
        g_pa_async.stream_peek = dlsym(h, "pa_stream_peek");
        g_pa_async.stream_drop = dlsym(h, "pa_stream_drop");
        g_pa_async.loaded = g_pa_async.mainloop_new && g_pa_async.mainloop_free &&
            g_pa_async.mainloop_start && g_pa_async.mainloop_stop &&
            g_pa_async.mainloop_lock && g_pa_async.mainloop_unlock &&
            g_pa_async.mainloop_wait && g_pa_async.mainloop_signal &&
            g_pa_async.mainloop_get_api && g_pa_async.context_new &&
            g_pa_async.context_unref && g_pa_async.context_set_state_callback &&
            g_pa_async.context_connect && g_pa_async.context_disconnect &&
            g_pa_async.context_get_state && g_pa_async.stream_new &&
            g_pa_async.stream_unref && g_pa_async.stream_set_state_callback &&
            g_pa_async.stream_set_read_callback && g_pa_async.stream_connect_record &&
            g_pa_async.stream_disconnect && g_pa_async.stream_get_state &&
            g_pa_async.stream_peek && g_pa_async.stream_drop;
    }
    bool ok = g_pa_async.loaded;
    pthread_mutex_unlock(&g_pa_async_mutex);
    return ok;
}

struct LRLinuxAudioCapture {
    void *ml;
    void *pa_ctx;
    void *stream;
    bool running;
    LRLinuxAudioPacketCb cb;
    void *ctx;
    int16_t accum[LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS];
    size_t accum_samples;
};

static void pa_cap_state_cb(void *obj, void *userdata) {
    (void)obj;
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)userdata;
    if (cap && cap->ml) {
        g_pa_async.mainloop_signal(cap->ml, 0);
    }
}

static void pa_cap_read_cb(void *stream, size_t nbytes, void *userdata) {
    (void)nbytes;
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)userdata;
    if (!cap || !__atomic_load_n(&cap->running, __ATOMIC_ACQUIRE)) return;

    while (__atomic_load_n(&cap->running, __ATOMIC_ACQUIRE)) {
        const void *data = NULL;
        size_t avail = 0;
        if (g_pa_async.stream_peek(stream, &data, &avail) < 0 || avail == 0) {
            break;
        }
        if (data && cap->cb) {
            const int16_t *samples = (const int16_t *)data;
            size_t count = avail / sizeof(int16_t);
            const size_t chunk_samples = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS;
            size_t off = 0;
            while (off < count) {
                size_t need = chunk_samples - cap->accum_samples;
                size_t take = (count - off) < need ? (count - off) : need;
                memcpy(cap->accum + cap->accum_samples, samples + off, take * sizeof(int16_t));
                cap->accum_samples += take;
                off += take;
                if (cap->accum_samples == chunk_samples) {
                    cap->cb(cap->ctx, cap->accum, LR_AUDIO_CHUNK_FRAMES);
                    cap->accum_samples = 0;
                }
            }
        }
        (void)g_pa_async.stream_drop(stream);
    }
}

LRLinuxAudioCapture *lr_linux_audio_capture_start(
    LRLinuxAudioPacketCb cb,
    void *ctx,
    char *err_buf,
    int32_t err_buf_len
) {
    if (!ensure_pulse_async_loaded()) {
        write_err(err_buf, err_buf_len, "libpulse.so.0 not available");
        return NULL;
    }
    LRLinuxAudioCapture *cap = (LRLinuxAudioCapture *)calloc(1, sizeof(LRLinuxAudioCapture));
    if (!cap) {
        write_err(err_buf, err_buf_len, "Out of memory");
        return NULL;
    }
    cap->cb = cb;
    cap->ctx = ctx;
    cap->running = true;

    cap->ml = g_pa_async.mainloop_new();
    if (!cap->ml || g_pa_async.mainloop_start(cap->ml) < 0) {
        if (cap->ml) g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio mainloop start failed");
        return NULL;
    }

    g_pa_async.mainloop_lock(cap->ml);
    cap->pa_ctx = g_pa_async.context_new(g_pa_async.mainloop_get_api(cap->ml), "LANRemote");
    if (!cap->pa_ctx) {
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio context creation failed");
        return NULL;
    }
    g_pa_async.context_set_state_callback(cap->pa_ctx, pa_cap_state_cb, cap);
    if (g_pa_async.context_connect(cap->pa_ctx, NULL, 0, NULL) < 0) {
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio context connect failed");
        return NULL;
    }
    int cstate = g_pa_async.context_get_state(cap->pa_ctx);
    while (cstate != LR_PA_CONTEXT_READY &&
           cstate != LR_PA_CONTEXT_FAILED &&
           cstate != LR_PA_CONTEXT_TERMINATED) {
        g_pa_async.mainloop_wait(cap->ml);
        cstate = g_pa_async.context_get_state(cap->pa_ctx);
    }
    if (cstate != LR_PA_CONTEXT_READY) {
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio context not ready");
        return NULL;
    }

    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = (uint32_t)-1;
    attr.prebuf = (uint32_t)-1;
    attr.minreq = (uint32_t)-1;
    attr.fragsize = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
    cap->stream = g_pa_async.stream_new(cap->pa_ctx, "Desktop Audio", &ss, NULL);
    if (!cap->stream) {
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio stream creation failed");
        return NULL;
    }
    g_pa_async.stream_set_state_callback(cap->stream, pa_cap_state_cb, cap);
    g_pa_async.stream_set_read_callback(cap->stream, pa_cap_read_cb, cap);
    if (g_pa_async.stream_connect_record(cap->stream, "@DEFAULT_MONITOR@", &attr, LR_PA_STREAM_ADJUST_LATENCY) < 0) {
        g_pa_async.stream_unref(cap->stream);
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio monitor open failed");
        return NULL;
    }
    int sstate = g_pa_async.stream_get_state(cap->stream);
    while (sstate != LR_PA_STREAM_READY &&
           sstate != LR_PA_STREAM_FAILED &&
           sstate != LR_PA_STREAM_TERMINATED) {
        g_pa_async.mainloop_wait(cap->ml);
        sstate = g_pa_async.stream_get_state(cap->stream);
    }
    if (sstate != LR_PA_STREAM_READY) {
        g_pa_async.stream_disconnect(cap->stream);
        g_pa_async.stream_unref(cap->stream);
        g_pa_async.context_disconnect(cap->pa_ctx);
        g_pa_async.context_unref(cap->pa_ctx);
        g_pa_async.mainloop_unlock(cap->ml);
        g_pa_async.mainloop_stop(cap->ml);
        g_pa_async.mainloop_free(cap->ml);
        free(cap);
        write_err(err_buf, err_buf_len, "PulseAudio monitor stream failed");
        return NULL;
    }
    g_pa_async.mainloop_unlock(cap->ml);
    return cap;
}

void lr_linux_audio_capture_stop(LRLinuxAudioCapture *sess) {
    if (!sess) return;
    __atomic_store_n(&sess->running, false, __ATOMIC_SEQ_CST);
    if (sess->ml) {
        g_pa_async.mainloop_lock(sess->ml);
        if (sess->stream) {
            g_pa_async.stream_set_read_callback(sess->stream, NULL, NULL);
            g_pa_async.stream_set_state_callback(sess->stream, NULL, NULL);
            g_pa_async.stream_disconnect(sess->stream);
            g_pa_async.stream_unref(sess->stream);
            sess->stream = NULL;
        }
        if (sess->pa_ctx) {
            g_pa_async.context_set_state_callback(sess->pa_ctx, NULL, NULL);
            g_pa_async.context_disconnect(sess->pa_ctx);
            g_pa_async.context_unref(sess->pa_ctx);
            sess->pa_ctx = NULL;
        }
        g_pa_async.mainloop_unlock(sess->ml);
        g_pa_async.mainloop_stop(sess->ml);
        g_pa_async.mainloop_free(sess->ml);
        sess->ml = NULL;
    }
    free(sess);
}

struct LRLinuxAudioPlayer {
    void *pa;
    void *ml;
    void *pa_ctx;
    void *stream;
    bool use_async;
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

static void pa_play_state_cb(void *obj, void *userdata) {
    (void)obj;
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)userdata;
    if (p && p->ml) {
        g_pa_async.mainloop_signal(p->ml, 0);
    }
}

static void pa_play_write_cb(void *stream, size_t nbytes, void *userdata) {
    LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)userdata;
    if (!p || !stream || nbytes == 0) return;
    size_t max_frames = nbytes / (LR_AUDIO_CHANNELS * sizeof(int16_t));
    if (max_frames == 0) return;
    if (max_frames > 1920) max_frames = 1920;
    int16_t chunk[1920 * LR_AUDIO_CHANNELS];
    pthread_mutex_lock(&p->lock);
    float vol = p->muted ? 0.0f : p->volume;
    size_t take = p->avail < max_frames ? p->avail : max_frames;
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
    if (take < max_frames) {
        size_t sil = max_frames - take;
        if (sil > LR_AUDIO_CHUNK_FRAMES) sil = LR_AUDIO_CHUNK_FRAMES;
        memset(chunk + take * 2, 0, sil * LR_AUDIO_CHANNELS * sizeof(int16_t));
        take += sil;
    }
    if (take > 0) {
        g_pa_async.stream_write(stream, chunk, take * LR_AUDIO_CHANNELS * sizeof(int16_t), NULL, 0, 0 /* PA_SEEK_RELATIVE */);
    }
}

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
    // Prefer async libpulse playback with PA_STREAM_ADJUST_LATENCY (pa_simple ignores this flag).
    if (ensure_pulse_async_loaded() && g_pa_async.stream_connect_playback &&
        g_pa_async.stream_write && g_pa_async.stream_set_write_callback) {
        {
            LRLinuxAudioPlayer *p = (LRLinuxAudioPlayer *)calloc(1, sizeof(LRLinuxAudioPlayer));
            if (p) {
                p->volume = 1.0f;
                p->muted = false;
                pthread_mutex_init(&p->lock, NULL);
                pthread_cond_init(&p->cond, NULL);
                p->ml = g_pa_async.mainloop_new();
                if (p->ml && g_pa_async.mainloop_start(p->ml) >= 0) {
                    g_pa_async.mainloop_lock(p->ml);
                    p->pa_ctx = g_pa_async.context_new(g_pa_async.mainloop_get_api(p->ml), "LANRemote");
                    if (p->pa_ctx) {
                        g_pa_async.context_set_state_callback(p->pa_ctx, pa_play_state_cb, p);
                        if (g_pa_async.context_connect(p->pa_ctx, NULL, 0, NULL) >= 0) {
                            int cstate = g_pa_async.context_get_state(p->pa_ctx);
                            while (cstate != 4 /* READY */ && cstate != 5 /* FAILED */ && cstate != 6 /* TERMINATED */) {
                                g_pa_async.mainloop_wait(p->ml);
                                cstate = g_pa_async.context_get_state(p->pa_ctx);
                            }
                            if (cstate == 4) {
                                LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
                                LRPaBufferAttr attr;
                                attr.maxlength = (uint32_t)-1;
                                attr.tlength = 480 * LR_AUDIO_CHANNELS * 2;
                                attr.prebuf = 240 * LR_AUDIO_CHANNELS * 2;
                                attr.minreq = LR_AUDIO_CHUNK_FRAMES * LR_AUDIO_CHANNELS * 2;
                                attr.fragsize = (uint32_t)-1;
                                p->stream = g_pa_async.stream_new(p->pa_ctx, "Remote Audio", &ss, NULL);
                                if (p->stream) {
                                    g_pa_async.stream_set_state_callback(p->stream, pa_play_state_cb, p);
                                    g_pa_async.stream_set_write_callback(p->stream, pa_play_write_cb, p);
                                    if (g_pa_async.stream_connect_playback(p->stream, NULL, &attr, LR_PA_STREAM_ADJUST_LATENCY, NULL, NULL) >= 0) {
                                        int sstate = g_pa_async.stream_get_state(p->stream);
                                        while (sstate != 2 /* READY */ && sstate != 3 /* FAILED */ && sstate != 4 /* TERMINATED */) {
                                            g_pa_async.mainloop_wait(p->ml);
                                            sstate = g_pa_async.stream_get_state(p->stream);
                                        }
                                        if (sstate == 2) {
                                            p->use_async = true;
                                            p->running = true;
                                            g_pa_async.mainloop_unlock(p->ml);
                                            return p;
                                        }
                                    }
                                    g_pa_async.stream_set_state_callback(p->stream, NULL, NULL);
                                    g_pa_async.stream_set_write_callback(p->stream, NULL, NULL);
                                    g_pa_async.stream_disconnect(p->stream);
                                    g_pa_async.stream_unref(p->stream);
                                    p->stream = NULL;
                                }
                            }
                            g_pa_async.context_set_state_callback(p->pa_ctx, NULL, NULL);
                            g_pa_async.context_disconnect(p->pa_ctx);
                        }
                        g_pa_async.context_unref(p->pa_ctx);
                        p->pa_ctx = NULL;
                    }
                    g_pa_async.mainloop_unlock(p->ml);
                    g_pa_async.mainloop_stop(p->ml);
                }
                if (p->ml) g_pa_async.mainloop_free(p->ml);
                pthread_cond_destroy(&p->cond);
                pthread_mutex_destroy(&p->lock);
                free(p);
            }
        }
    }
    if (!ensure_pulse_loaded()) {
        write_err(err_buf, err_buf_len, "libpulse-simple.so.0 not available");
        return NULL;
    }
    LRPaSampleSpec ss = {3 /* PA_SAMPLE_S16LE */, LR_AUDIO_RATE, LR_AUDIO_CHANNELS};
    LRPaBufferAttr attr;
    attr.maxlength = (uint32_t)-1;
    attr.tlength = 480 * LR_AUDIO_CHANNELS * 2;
    attr.prebuf = 240 * LR_AUDIO_CHANNELS * 2;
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
    const size_t max_latency_frames = 960; // 20 ms cap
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
    if (!player || !isfinite(volume)) return;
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
    if (player->use_async) {
        if (player->ml) {
            g_pa_async.mainloop_lock(player->ml);
            if (player->stream) {
                if (g_pa_async.stream_set_write_callback) g_pa_async.stream_set_write_callback(player->stream, NULL, NULL);
                g_pa_async.stream_set_state_callback(player->stream, NULL, NULL);
                g_pa_async.stream_disconnect(player->stream);
                g_pa_async.stream_unref(player->stream);
                player->stream = NULL;
            }
            if (player->pa_ctx) {
                g_pa_async.context_set_state_callback(player->pa_ctx, NULL, NULL);
                g_pa_async.context_disconnect(player->pa_ctx);
                g_pa_async.context_unref(player->pa_ctx);
                player->pa_ctx = NULL;
            }
            g_pa_async.mainloop_unlock(player->ml);
            g_pa_async.mainloop_stop(player->ml);
            g_pa_async.mainloop_free(player->ml);
            player->ml = NULL;
        }
        pthread_cond_destroy(&player->cond);
        pthread_mutex_destroy(&player->lock);
        free(player);
        return;
    }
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
    write_err(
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
    g_x11_last_error = 0;
    for (int i = 0; i < 4; i++) {
        XGrabKey(dpy, (int)kc, base_mask | lock_variants[i], root, False, GrabModeAsync, GrabModeAsync);
    }
    XSync(dpy, False);

    int xfd = ConnectionNumber(dpy);
    for (;;) {
        pthread_mutex_lock(&g_hotkey_mutex);
        bool stop = g_hotkey_should_stop;
        pthread_mutex_unlock(&g_hotkey_mutex);
        if (stop) break;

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
    }

    for (int i = 0; i < 4; i++) {
        XUngrabKey(dpy, (int)kc, base_mask | lock_variants[i], root);
    }
    XSync(dpy, False);
    XCloseDisplay(dpy);
    return NULL;
}

void lr_linux_hotkey_configure(const char *display_label) {
    const char *src = (display_label && display_label[0]) ? display_label : "Ctrl + Shift + Alt + Esc";
    pthread_mutex_lock(&g_privacy_mutex);
    snprintf(g_privacy_hotkey_label, sizeof(g_privacy_hotkey_label), "%s", src);
    pthread_mutex_unlock(&g_privacy_mutex);
    __atomic_add_fetch(&g_privacy_label_gen, 1, __ATOMIC_SEQ_CST);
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
