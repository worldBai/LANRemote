#define _GNU_SOURCE
#include "linux_internal.h"

void lr_linux_priv_write_err(char *buf, int32_t len, const char *msg) {
    if (!buf || len <= 0) return;
    snprintf(buf, (size_t)len, "%s", msg ? msg : "unknown error");
}

uint64_t lr_linux_priv_monotonic_us(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000ULL + (uint64_t)(ts.tv_nsec / 1000ULL);
}

void *lr_linux_priv_dl_sym_either(void *h, const char *a, const char *b) {
    void *p = dlsym(h, a);
    return p ? p : dlsym(h, b);
}

// ============================================================================
// X11 Init & Auto Environment Detection
// ============================================================================

static pthread_once_t g_xinit_once = PTHREAD_ONCE_INIT;
static pthread_once_t g_x11_env_once = PTHREAD_ONCE_INIT;
static pthread_once_t g_runtime_env_once = PTHREAD_ONCE_INIT;
_Thread_local int lr_linux_priv_x11_last_error = 0;

static int lr_x11_error_handler(Display *dpy, XErrorEvent *ev) {
    (void)dpy;
    if (ev) {
        lr_linux_priv_x11_last_error = ev->error_code;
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

volatile int32_t lr_linux_priv_nvenc_preset = 0; // 0=P1(ULL), 1=P2(Fast), 2=P4(Balanced), 3=P6(Quality)
volatile uint64_t lr_linux_priv_nvenc_cfg_gen = 0;

void lr_linux_nvenc_set_preset(int32_t preset) {
    int32_t norm_p = preset;
    if (norm_p < 0) norm_p = 0;
    if (norm_p > 3) norm_p = 3;
    int32_t prev_p = __atomic_exchange_n(&lr_linux_priv_nvenc_preset, norm_p, __ATOMIC_SEQ_CST);
    if (prev_p != norm_p) {
        __atomic_add_fetch(&lr_linux_priv_nvenc_cfg_gen, 1, __ATOMIC_SEQ_CST);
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
