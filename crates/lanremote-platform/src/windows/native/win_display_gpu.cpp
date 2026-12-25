#include "win_internal.h"

#include <dxgi.h>
#include <dxgi1_2.h>
#include <physicalmonitorenumerationapi.h>
#include <highlevelmonitorconfigurationapi.h>
#include <math.h>

static volatile LONG g_win_nvenc_preset = 0; // 0=P1, 1=P2, 2=P4, 3=P6
static volatile LONG64 g_win_nvenc_cfg_gen = 0;

void lr_win_nvenc_set_preset(int32_t preset) {
    if (preset < 0) preset = 0;
    if (preset > 3) preset = 3;
    LONG prev = InterlockedExchange(&g_win_nvenc_preset, (LONG)preset);
    if (prev != (LONG)preset) {
        InterlockedIncrement64(&g_win_nvenc_cfg_gen);
    }
}

int32_t lr_win_nvenc_get_preset(void) {
    return (int32_t)InterlockedCompareExchange(&g_win_nvenc_preset, 0, 0);
}

uint64_t lr_win_nvenc_get_gen(void) {
    return (uint64_t)InterlockedCompareExchange64(&g_win_nvenc_cfg_gen, 0, 0);
}

// ============================================================================
// DPI awareness (Per-Monitor V2 with fallback)
// ============================================================================

typedef BOOL(WINAPI *PFN_SetProcessDpiAwarenessContext)(HANDLE value);

void lr_win_init_dpi_awareness(void) {
    static volatile LONG done = 0;
    if (InterlockedCompareExchange(&done, 1, 0) != 0) return;

    HMODULE user32 = GetModuleHandleW(L"user32.dll");
    if (user32) {
        auto fn = (PFN_SetProcessDpiAwarenessContext)GetProcAddress(
            user32,
            "SetProcessDpiAwarenessContext"
        );
        if (fn) {
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 == (HANDLE)-4
            if (fn((HANDLE)(LONG_PTR)-4)) return;
            // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE == (HANDLE)-3
            if (fn((HANDLE)(LONG_PTR)-3)) return;
        }
    }
    SetProcessDPIAware();
}

// ============================================================================
// GPU enumeration (DXGI)
// ============================================================================

int32_t lr_win_list_gpus(LRWinGpuInfo *out, int32_t max_count, int32_t gpu_pref) {
    if (!out || max_count <= 0) return 0;

    IDXGIFactory1 *factory = nullptr;
    if (FAILED(CreateDXGIFactory1(__uuidof(IDXGIFactory1), (void **)&factory)) || !factory) {
        return 0;
    }

    struct RawAdapter {
        DXGI_ADAPTER_DESC1 desc;
        bool is_nvidia;
        bool is_amd;
        bool is_intel;
        bool is_integrated;
    };

    RawAdapter raws[16] = {};
    int n = 0;
    bool has_other_dgpu = false;

    for (UINT idx = 0; n < 16; idx++) {
        IDXGIAdapter1 *adapter = nullptr;
        if (factory->EnumAdapters1(idx, &adapter) == DXGI_ERROR_NOT_FOUND) break;
        if (!adapter) continue;

        DXGI_ADAPTER_DESC1 desc = {};
        if (SUCCEEDED(adapter->GetDesc1(&desc))) {
            bool is_sw = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 ||
                         (desc.VendorId == 0x1414 && desc.DeviceId == 0x008C);
            if (!is_sw) {
                raws[n].desc = desc;
                raws[n].is_nvidia = (desc.VendorId == 0x10DE);
                raws[n].is_amd = (desc.VendorId == 0x1002);
                raws[n].is_intel = (desc.VendorId == 0x8086);
                if (raws[n].is_nvidia ||
                    (raws[n].is_amd && desc.DedicatedVideoMemory > (1024ULL * 1024ULL * 1024ULL)) ||
                    (raws[n].is_intel && desc.DedicatedVideoMemory >= (2ULL * 1024ULL * 1024ULL * 1024ULL))) {
                    has_other_dgpu = true;
                }
                n++;
            }
        }
        SafeRelease(adapter);
    }
    SafeRelease(factory);

    int count = n < max_count ? n : max_count;
    const uint64_t MB512 = 512ULL * 1024ULL * 1024ULL;
    const uint64_t GB1 = 1024ULL * 1024ULL * 1024ULL;

    for (int i = 0; i < count; i++) {
        const RawAdapter &r = raws[i];
        bool igpu = false;
        const char *vendor = "Unknown";
        if (r.is_nvidia) {
            vendor = "NVIDIA";
            igpu = false;
        } else if (r.is_intel) {
            vendor = "Intel";
            igpu = (r.desc.DedicatedVideoMemory < MB512);
        } else if (r.is_amd) {
            vendor = "AMD";
            igpu = (r.desc.DedicatedVideoMemory < MB512) ||
                   (has_other_dgpu && r.desc.DedicatedVideoMemory <= GB1);
        }

        memset(&out[i], 0, sizeof(out[i]));
        lr_win_utf16_to_utf8(r.desc.Description, out[i].name, sizeof(out[i].name));
        lr_win_copy_utf8(out[i].vendor, sizeof(out[i].vendor), vendor);
        snprintf(
            out[i].render_node,
            sizeof(out[i].render_node),
            "luid:%08lx:%08lx",
            (unsigned long)r.desc.AdapterLuid.HighPart,
            (unsigned long)r.desc.AdapterLuid.LowPart
        );
        out[i].is_integrated = igpu;
        out[i].selected_for_codec = false;
    }

    int selected = -1;
    if (gpu_pref == 0 || gpu_pref == 2) {
        // PreferIntegrated / Auto: choose iGPU first, fall back to dGPU.
        for (int i = 0; i < count; i++) {
            if (out[i].is_integrated) {
                selected = i;
                break;
            }
        }
        if (selected < 0 && count > 0) selected = 0;
    } else if (gpu_pref == 1) {
        // PreferDiscrete: choose dGPU first, fall back to iGPU.
        for (int i = 0; i < count; i++) {
            if (!out[i].is_integrated) {
                selected = i;
                break;
            }
        }
        if (selected < 0 && count > 0) selected = 0;
    }
    if (selected >= 0) {
        out[selected].selected_for_codec = true;
    }
    return count;
}

// ============================================================================
// Display enumeration & mode switching
// ============================================================================

struct MonEntry {
    HMONITOR hmon;
    RECT rect;
    wchar_t device[32];
    bool is_primary;
};

struct MonEnumCtx {
    MonEntry entries[16];
    int count;
};

static BOOL CALLBACK enum_monitors_cb(HMONITOR hmon, HDC, LPRECT, LPARAM lparam) {
    MonEnumCtx *ctx = (MonEnumCtx *)lparam;
    if (!ctx || ctx->count >= 16) return FALSE;
    MONITORINFOEXW mi = {};
    mi.cbSize = sizeof(mi);
    if (!GetMonitorInfoW(hmon, &mi)) return TRUE;

    MonEntry &e = ctx->entries[ctx->count++];
    e.hmon = hmon;
    e.rect = mi.rcMonitor;
    wcsncpy_s(e.device, 32, mi.szDevice, _TRUNCATE);
    e.is_primary = (mi.dwFlags & MONITORINFOF_PRIMARY) != 0;
    return TRUE;
}

static int compare_mon_entry(const void *pa, const void *pb) {
    const MonEntry *a = (const MonEntry *)pa;
    const MonEntry *b = (const MonEntry *)pb;
    if (a->is_primary != b->is_primary) return a->is_primary ? -1 : 1;
    if (a->rect.left != b->rect.left) return (a->rect.left < b->rect.left) ? -1 : 1;
    if (a->rect.top != b->rect.top) return (a->rect.top < b->rect.top) ? -1 : 1;
    return wcscmp(a->device, b->device);
}

static int collect_sorted_monitors(MonEntry out[16]) {
    MonEnumCtx ctx = {};
    EnumDisplayMonitors(nullptr, nullptr, enum_monitors_cb, (LPARAM)&ctx);
    if (ctx.count > 1) {
        qsort(ctx.entries, (size_t)ctx.count, sizeof(MonEntry), compare_mon_entry);
    }
    memcpy(out, ctx.entries, sizeof(MonEntry) * (size_t)ctx.count);
    return ctx.count;
}

typedef HRESULT(WINAPI *PFN_GetDpiForMonitor)(
    HMONITOR hmonitor,
    int dpi_type,
    UINT *dpi_x,
    UINT *dpi_y
);

static uint32_t query_monitor_scale_percent(HMONITOR hmon) {
    static volatile LONG loaded = 0;
    static PFN_GetDpiForMonitor fn_get_dpi = nullptr;
    if (InterlockedCompareExchange(&loaded, 1, 0) == 0) {
        HMODULE shcore = LoadLibraryW(L"shcore.dll");
        if (shcore) {
            fn_get_dpi = (PFN_GetDpiForMonitor)GetProcAddress(shcore, "GetDpiForMonitor");
        }
        InterlockedExchange(&loaded, 2);
    } else {
        while (InterlockedCompareExchange(&loaded, 2, 2) != 2) {
            YieldProcessor();
        }
    }
    if (fn_get_dpi) {
        UINT dx = 96, dy = 96;
        // MDT_EFFECTIVE_DPI == 0
        if (SUCCEEDED(fn_get_dpi(hmon, 0, &dx, &dy)) && dx > 0) {
            uint32_t pct = (uint32_t)((dx * 100U + 48U) / 96U);
            if (pct >= 100) return pct;
        }
    }
    return 100;
}

bool lr_win_get_display_device_name(
    uint32_t display_id,
    wchar_t out_device[32],
    RECT *rect_out,
    HMONITOR *hmon_out
) {
    MonEntry mons[16];
    int n = collect_sorted_monitors(mons);
    if (n <= 0) return false;
    int idx = (display_id >= 1 && (int)display_id <= n) ? (int)(display_id - 1) : 0;
    if (out_device) {
        wcsncpy_s(out_device, 32, mons[idx].device, _TRUNCATE);
    }
    if (rect_out) {
        *rect_out = mons[idx].rect;
    }
    if (hmon_out) {
        *hmon_out = mons[idx].hmon;
    }
    return true;
}

bool lr_win_get_display_rect(
    uint32_t display_id,
    int32_t *left,
    int32_t *top,
    int32_t *right,
    int32_t *bottom
) {
    RECT rc = {};
    if (!lr_win_get_display_device_name(display_id, nullptr, &rc, nullptr)) {
        return false;
    }
    if (left) *left = rc.left;
    if (top) *top = rc.top;
    if (right) *right = rc.right;
    if (bottom) *bottom = rc.bottom;
    return true;
}

int32_t lr_win_list_displays(LRWinDisplayInfo *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    lr_win_init_dpi_awareness();

    MonEntry mons[16];
    int n = collect_sorted_monitors(mons);
    int count = n < max_count ? n : max_count;

    for (int i = 0; i < count; i++) {
        memset(&out[i], 0, sizeof(out[i]));
        out[i].display_id = (uint32_t)(i + 1);
        out[i].is_primary = mons[i].is_primary;
        out[i].scale_percent = query_monitor_scale_percent(mons[i].hmon);

        DEVMODEW dm = {};
        dm.dmSize = sizeof(dm);
        if (EnumDisplaySettingsW(mons[i].device, ENUM_CURRENT_SETTINGS, &dm)) {
            out[i].width = dm.dmPelsWidth;
            out[i].height = dm.dmPelsHeight;
            out[i].refresh_hz = dm.dmDisplayFrequency > 1 ? dm.dmDisplayFrequency : 60;
        } else {
            out[i].width = (uint32_t)(mons[i].rect.right - mons[i].rect.left);
            out[i].height = (uint32_t)(mons[i].rect.bottom - mons[i].rect.top);
            out[i].refresh_hz = 60;
        }

        DISPLAY_DEVICEW dd = {};
        dd.cb = sizeof(dd);
        if (EnumDisplayDevicesW(mons[i].device, 0, &dd, 0) && dd.DeviceString[0]) {
            lr_win_utf16_to_utf8(dd.DeviceString, out[i].name, sizeof(out[i].name));
        } else {
            lr_win_utf16_to_utf8(mons[i].device, out[i].name, sizeof(out[i].name));
        }
    }
    return count;
}

static int compare_display_mode(const void *pa, const void *pb) {
    const LRWinDisplayMode *a = (const LRWinDisplayMode *)pa;
    const LRWinDisplayMode *b = (const LRWinDisplayMode *)pb;
    uint64_t area_a = (uint64_t)a->width * a->height;
    uint64_t area_b = (uint64_t)b->width * b->height;
    if (area_a != area_b) return (area_a > area_b) ? -1 : 1;
    if (a->width != b->width) return (a->width > b->width) ? -1 : 1;
    if (a->refresh_hz != b->refresh_hz) return (a->refresh_hz > b->refresh_hz) ? -1 : 1;
    return 0;
}

int32_t lr_win_list_display_modes(uint32_t display_id, LRWinDisplayMode *out, int32_t max_count) {
    if (!out || max_count <= 0) return 0;
    wchar_t dev[32] = {};
    if (!lr_win_get_display_device_name(display_id, dev, nullptr, nullptr)) {
        return 0;
    }

    int count = 0;
    DEVMODEW dm = {};
    dm.dmSize = sizeof(dm);
    for (DWORD i = 0; EnumDisplaySettingsExW(dev, i, &dm, 0); i++) {
        if (dm.dmBitsPerPel < 32 || dm.dmPelsWidth < 640 || dm.dmPelsHeight < 480) {
            dm.dmSize = sizeof(dm);
            continue;
        }
        uint32_t hz = dm.dmDisplayFrequency > 1 ? dm.dmDisplayFrequency : 60;
        bool dup = false;
        for (int j = 0; j < count; j++) {
            if (out[j].width == dm.dmPelsWidth &&
                out[j].height == dm.dmPelsHeight &&
                out[j].refresh_hz == hz) {
                dup = true;
                break;
            }
        }
        if (!dup && count < max_count) {
            out[count].width = dm.dmPelsWidth;
            out[count].height = dm.dmPelsHeight;
            out[count].refresh_hz = hz;
            count++;
        }
        dm.dmSize = sizeof(dm);
    }

    if (count > 1) {
        qsort(out, (size_t)count, sizeof(LRWinDisplayMode), compare_display_mode);
    }
    return count;
}

struct SavedDisplayMode {
    bool valid;
    wchar_t device[32];
    DEVMODEW orig_mode;
};

static SRWLOCK g_mode_lock = SRWLOCK_INIT;
static SavedDisplayMode g_saved_modes[16] = {};

static void save_original_mode_locked(const wchar_t dev[32]) {
    for (int i = 0; i < 16; i++) {
        if (g_saved_modes[i].valid && _wcsicmp(g_saved_modes[i].device, dev) == 0) {
            return; // Keep the very first pre-session mode.
        }
    }
    for (int i = 0; i < 16; i++) {
        if (!g_saved_modes[i].valid) {
            DEVMODEW cur = {};
            cur.dmSize = sizeof(cur);
            if (EnumDisplaySettingsW(dev, ENUM_CURRENT_SETTINGS, &cur)) {
                g_saved_modes[i].valid = true;
                wcsncpy_s(g_saved_modes[i].device, 32, dev, _TRUNCATE);
                g_saved_modes[i].orig_mode = cur;
            }
            return;
        }
    }
}

bool lr_win_set_display_mode(
    uint32_t display_id,
    uint32_t width,
    uint32_t height,
    uint32_t refresh_hz
) {
    wchar_t dev[32] = {};
    if (!lr_win_get_display_device_name(display_id, dev, nullptr, nullptr)) {
        return false;
    }

    DEVMODEW best = {};
    bool found = false;
    int64_t best_hz_diff = 1000000;
    DWORD target_hz = refresh_hz;

    DEVMODEW dm = {};
    dm.dmSize = sizeof(dm);
    for (DWORD i = 0; EnumDisplaySettingsExW(dev, i, &dm, 0); i++) {
        if (dm.dmBitsPerPel >= 32 && dm.dmPelsWidth == width && dm.dmPelsHeight == height) {
            DWORD hz = dm.dmDisplayFrequency > 1 ? dm.dmDisplayFrequency : 60;
            int64_t diff = target_hz > 0
                ? ((hz > target_hz) ? (int64_t)(hz - target_hz) : (int64_t)(target_hz - hz))
                : -(int64_t)hz; // Pick highest refresh when unspecified.
            if (!found || diff < best_hz_diff) {
                found = true;
                best = dm;
                best_hz_diff = diff;
            }
        }
        dm.dmSize = sizeof(dm);
    }

    if (!found) {
        DEVMODEW cur = {};
        cur.dmSize = sizeof(cur);
        if (!EnumDisplaySettingsW(dev, ENUM_CURRENT_SETTINGS, &cur)) {
            return false;
        }
        best = cur;
        best.dmPelsWidth = width;
        best.dmPelsHeight = height;
        best.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        if (refresh_hz > 0) {
            best.dmDisplayFrequency = refresh_hz;
            best.dmFields |= DM_DISPLAYFREQUENCY;
        }
    }

    AcquireSRWLockExclusive(&g_mode_lock);
    save_original_mode_locked(dev);
    ReleaseSRWLockExclusive(&g_mode_lock);

    LONG res = ChangeDisplaySettingsExW(dev, &best, nullptr, 0, nullptr);
    return res == DISP_CHANGE_SUCCESSFUL;
}

bool lr_win_restore_display_mode(uint32_t display_id) {
    wchar_t dev[32] = {};
    if (!lr_win_get_display_device_name(display_id, dev, nullptr, nullptr)) {
        return false;
    }

    DEVMODEW orig = {};
    bool have = false;
    AcquireSRWLockExclusive(&g_mode_lock);
    for (int i = 0; i < 16; i++) {
        if (g_saved_modes[i].valid && _wcsicmp(g_saved_modes[i].device, dev) == 0) {
            orig = g_saved_modes[i].orig_mode;
            g_saved_modes[i].valid = false;
            have = true;
            break;
        }
    }
    ReleaseSRWLockExclusive(&g_mode_lock);

    if (!have) return true;
    LONG res = ChangeDisplaySettingsExW(dev, &orig, nullptr, 0, nullptr);
    return res == DISP_CHANGE_SUCCESSFUL;
}

void lr_win_restore_all_display_modes(void) {
    SavedDisplayMode to_restore[16] = {};
    int count = 0;

    AcquireSRWLockExclusive(&g_mode_lock);
    for (int i = 0; i < 16; i++) {
        if (g_saved_modes[i].valid) {
            to_restore[count++] = g_saved_modes[i];
            g_saved_modes[i].valid = false;
        }
    }
    ReleaseSRWLockExclusive(&g_mode_lock);

    for (int i = 0; i < count; i++) {
        ChangeDisplaySettingsExW(to_restore[i].device, &to_restore[i].orig_mode, nullptr, 0, nullptr);
    }
}

// ============================================================================
// Privacy DDC/CI brightness dimming & restoration
// ============================================================================

struct SavedBrightness {
    bool valid;
    HANDLE phys_handle;
    DWORD orig_value;
};

static SRWLOCK g_bright_op_lock = SRWLOCK_INIT;
static SRWLOCK g_bright_lock = SRWLOCK_INIT;
static SavedBrightness g_saved_bright[32] = {};

static void restore_brightness_unlocked(void) {
    SavedBrightness saved[32] = {};
    int count = 0;

    AcquireSRWLockExclusive(&g_bright_lock);
    for (int i = 0; i < 32; i++) {
        if (g_saved_bright[i].valid) {
            saved[count++] = g_saved_bright[i];
            g_saved_bright[i].valid = false;
            g_saved_bright[i].phys_handle = nullptr;
        }
    }
    ReleaseSRWLockExclusive(&g_bright_lock);

    for (int i = 0; i < count; i++) {
        SetMonitorBrightness(saved[i].phys_handle, saved[i].orig_value);
        DestroyPhysicalMonitor(saved[i].phys_handle);
    }
}

bool lr_win_privacy_dim_brightness(uint32_t display_id, bool full_black) {
    AcquireSRWLockExclusive(&g_bright_op_lock);
    restore_brightness_unlocked();

    MonEntry mons[16];
    int n_mon = collect_sorted_monitors(mons);
    if (n_mon <= 0) {
        ReleaseSRWLockExclusive(&g_bright_op_lock);
        return false;
    }

    SavedBrightness pending[32] = {};
    int slot = 0;
    bool any_dimmed = false;

    for (int m = 0; m < n_mon && slot < 32; m++) {
        // When display_id is specified, dim that monitor; if 0, dim all monitors.
        if (display_id != 0 && (uint32_t)(m + 1) != display_id) continue;

        DWORD count = 0;
        if (!GetNumberOfPhysicalMonitorsFromHMONITOR(mons[m].hmon, &count) || count == 0) {
            continue;
        }
        if (count > 8) count = 8;
        PHYSICAL_MONITOR pm[8] = {};
        if (!GetPhysicalMonitorsFromHMONITOR(mons[m].hmon, count, pm)) {
            continue;
        }

        for (DWORD p = 0; p < count; p++) {
            DWORD min_v = 0, cur_v = 0, max_v = 0;
            bool kept = false;
            if (slot < 32 && GetMonitorBrightness(pm[p].hPhysicalMonitor, &min_v, &cur_v, &max_v)) {
                DWORD target = full_black
                    ? min_v
                    : (min_v + (max_v > min_v ? (max_v - min_v) * 15 / 100 : 0));
                if (SetMonitorBrightness(pm[p].hPhysicalMonitor, target)) {
                    pending[slot].valid = true;
                    pending[slot].phys_handle = pm[p].hPhysicalMonitor;
                    pending[slot].orig_value = cur_v;
                    slot++;
                    kept = true;
                    any_dimmed = true;
                }
            }
            if (!kept) {
                DestroyPhysicalMonitor(pm[p].hPhysicalMonitor);
            }
        }
    }

    SavedBrightness overflow[32] = {};
    int overflow_count = 0;
    AcquireSRWLockExclusive(&g_bright_lock);
    for (int i = 0; i < slot; i++) {
        int dst = -1;
        for (int j = 0; j < 32; j++) {
            if (!g_saved_bright[j].valid) {
                dst = j;
                break;
            }
        }
        if (dst >= 0) {
            g_saved_bright[dst] = pending[i];
        } else {
            overflow[overflow_count++] = pending[i];
        }
    }
    ReleaseSRWLockExclusive(&g_bright_lock);

    for (int i = 0; i < overflow_count; i++) {
        SetMonitorBrightness(overflow[i].phys_handle, overflow[i].orig_value);
        DestroyPhysicalMonitor(overflow[i].phys_handle);
    }

    ReleaseSRWLockExclusive(&g_bright_op_lock);
    return any_dimmed;
}

void lr_win_privacy_restore_brightness(void) {
    AcquireSRWLockExclusive(&g_bright_op_lock);
    restore_brightness_unlocked();
    ReleaseSRWLockExclusive(&g_bright_op_lock);
}
