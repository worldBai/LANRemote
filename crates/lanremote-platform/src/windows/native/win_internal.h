#ifndef LANREMOTE_WINDOWS_INTERNAL_H
#define LANREMOTE_WINDOWS_INTERNAL_H

#include "windows_bridge.h"

#include <windows.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

template <typename T>
inline void SafeRelease(T *&p) {
    if (p) {
        p->Release();
        p = nullptr;
    }
}

inline void lr_win_utf16_to_utf8(const wchar_t *src, char *dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    memset(dst, 0, dst_cap);
    if (!src || !src[0]) return;
    int n = WideCharToMultiByte(CP_UTF8, 0, src, -1, dst, (int)dst_cap, nullptr, nullptr);
    if (n <= 0) {
        dst[dst_cap - 1] = '\0';
    }
}

inline void lr_win_copy_utf8(char *dst, size_t dst_cap, const char *src) {
    if (!dst || dst_cap == 0) return;
    if (!src) {
        dst[0] = '\0';
        return;
    }
    size_t len = strlen(src);
    if (len >= dst_cap) len = dst_cap - 1;
    memcpy(dst, src, len);
    dst[len] = '\0';
}

inline uint64_t lr_win_monotonic_us(void) {
    static LARGE_INTEGER freq = {};
    static volatile LONG init = 0;
    if (InterlockedCompareExchange(&init, 1, 0) == 0) {
        QueryPerformanceFrequency(&freq);
        InterlockedExchange(&init, 2);
    } else {
        while (InterlockedCompareExchange(&init, 2, 2) != 2) {
            YieldProcessor();
        }
    }
    LARGE_INTEGER now = {};
    QueryPerformanceCounter(&now);
    if (freq.QuadPart <= 0) return 0;
    return (uint64_t)((double)now.QuadPart * 1000000.0 / (double)freq.QuadPart);
}

// Shared atomic NVENC preset tier and generation counter (implemented in win_display_gpu.cpp).
int32_t lr_win_nvenc_get_preset(void);
uint64_t lr_win_nvenc_get_gen(void);

// Resolve a logical display_id (1-based sorted monitor index) to its Win32 device name,
// virtual-desktop rectangle, and HMONITOR handle (implemented in win_display_gpu.cpp).
bool lr_win_get_display_device_name(
    uint32_t display_id,
    wchar_t out_device[32],
    RECT *rect_out,
    HMONITOR *hmon_out
);

#endif // LANREMOTE_WINDOWS_INTERNAL_H
