#define _GNU_SOURCE
#include "linux_internal.h"

volatile uint64_t lr_linux_priv_display_geom_gen = 0;

bool lr_linux_priv_get_output_geometry(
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
    if (!lr_linux_priv_get_output_geometry(dpy, oid, &gx, &gy, &gw, &gh, NULL)) return false;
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
        __atomic_add_fetch(&lr_linux_priv_display_geom_gen, 1, __ATOMIC_SEQ_CST);
        lr_linux_priv_invalidate_pointer_cache();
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
        __atomic_add_fetch(&lr_linux_priv_display_geom_gen, 1, __ATOMIC_SEQ_CST);
        lr_linux_priv_invalidate_pointer_cache();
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

